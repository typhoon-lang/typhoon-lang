/*
 * scheduler.c — Typhoon M:N coroutine scheduler
 *
 * All platform-specific calls are routed through platform.h.
 * This file is pure portable C11 + the TY_* macros.
 *
 * Architecture
 * ────────────
 *   Workers      One OS thread per logical CPU.  Each owns a WSDeque.
 *   WSDeque      Chase-Lev work-stealing deque (lock-free push/pop/steal).
 *   TyCoro       Stackful coroutine via TyCtx (ucontext on POSIX, Fiber on Win).
 *                Stack: [guard page | 128 KB data].
 *   SlabArena    Each coroutine owns one arena (runtime.c).
 *   Preemption   SIGPROF on POSIX; timer-queue callback on Windows.
 *   Channels     Bounded ring-buffer + cooperative wait queues.
 */

#include "scheduler.h"
#include "platform.h"
#include "atomic.h"
#include "ty_mem.h"
#include "ty_io_backend.h"
#include "io_driver.h" /* ty_io_wake_coro — used by the deferred-submit
                         * failure path in worker_resume_coro() below */

/* Platform-specific IO backend headers */
#if defined(_WIN32)
#include "ty_io_iocp.h"
#elif defined(__APPLE__)
#include "ty_io_kqueue.h"
#elif defined(__linux__)
#include "ty_io_uring.h"
#endif

#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
#include <assert.h>

#ifndef _MSC_VER
#include <unistd.h>
#endif

#ifdef TY_ASAN
#  include <sanitizer/asan_interface.h>
#  include <sanitizer/common_interface_defs.h>
#endif
#ifdef TY_TSAN
#  include <sanitizer/tsan_interface.h>
#endif

#if defined(TY_ASAN) && !defined(_MSC_VER)
#  define TY_NO_ASAN __attribute__((no_sanitize("address")))
#else
#  define TY_NO_ASAN
#endif

/* ── configuration ───────────────────────────────────────────────────────── */

#define CORO_STACK_SIZE   (128 * 1024) /* 128 KB coroutine stack data          */
/* Real system page size (mmap/VirtualAlloc always align to this — NOT
 * necessarily 4096; Apple Silicon macOS uses 16KB pages). Was a hardcoded
 * `4096` here, which made the guard-page address non-page-aligned
 * on 16KB-page systems, so mprotect failed with EINVAL and every
 * coroutine silently ran with no guard page at all. ty_vm_page_size()
 * caches the syscall result, so this is cheap to use as a macro. */
#define GUARD_PAGE_SIZE   ty_vm_page_size()
#define DEQUE_INITIAL_CAP 256 /* must be power of 2                  */
#define MAX_WORKERS       64
#define SIGPROF_HZ        100 /* preemption ticks per second         */
#define PREEMPT_BUDGET    2   /* safepoint ticks before forced yield  */
#define STEAL_RETRIES     4 /* steal attempts before sleeping       */
#define EBR_RECLAIM_THRESHOLD 64
#define EBR_EXTERNAL_SLOT MAX_WORKERS
#define EBR_SLOT_COUNT (MAX_WORKERS + 1)

/* ── hard abort ──────────────────────────────────────────────────────────── */

static void sched_abort(const char* msg) {
    ty_stderr_write(msg);
    TY_TRAP();
}

/* Chaos builds (-DTY_CHAOS=1) stall at the points where a race window opens. */
#ifdef TY_CHAOS
#  define TY_CHAOS_POINT() do { if ((ty_rand() & 15u) == 0) ty_sleep_ns(20000); } while (0)
#else
#  define TY_CHAOS_POINT() ((void)0)
#endif

/* ── context switch ──────────────────────────────────────────────────────── */

/* Every stack switch goes through here so ASan and TSan can follow it.
 * `dying`: the stack we are leaving is never resumed. */
TY_NO_ASAN
static void ctx_switch(TyCtx* from, TyCtx* to, int dying) {
    (void)dying;
    TY_CHAOS_POINT();
#ifdef TY_ASAN
    void* fake = NULL;
    __sanitizer_start_switch_fiber(dying ? NULL : &fake, to->san_bottom, to->san_size);
#endif
#ifdef TY_TSAN
    __tsan_switch_to_fiber(to->tsan_fiber, 0);
#endif
    ty_ctx_swap(from, to);
#ifdef TY_ASAN
    __sanitizer_finish_switch_fiber(fake, NULL, NULL);
#endif
}

/* First thing to run on a fresh stack. `prev`, if given, learns the bounds of
 * the stack we came from (the only way to get them for an OS thread stack). */
TY_NO_ASAN
static void ctx_entered(TyCtx* prev) {
    (void)prev;
#ifdef TY_ASAN
    const void* bottom;
    size_t size;
    __sanitizer_finish_switch_fiber(NULL, &bottom, &size);
    if (prev) { prev->san_bottom = bottom; prev->san_size = size; }
#endif
}

static void ctx_san_init(TyCtx* ctx, void* bottom, size_t size) {
    (void)ctx; (void)bottom; (void)size;
#if defined(TY_ASAN) || defined(TY_TSAN)
    ctx->san_bottom = bottom;
    ctx->san_size = size;
#endif
#ifdef TY_TSAN
    ctx->tsan_fiber = __tsan_create_fiber(0);
#endif
}

static void ctx_san_destroy(TyCtx* ctx) {
    (void)ctx;
#ifdef TY_ASAN
    __asan_unpoison_memory_region(ctx->san_bottom, ctx->san_size);
#endif
#ifdef TY_TSAN
    __tsan_destroy_fiber(ctx->tsan_fiber);
#endif
}

/* Tasks reuse memory, so tell ASan when nobody may touch it. */
static void slot_poison(void* p, size_t size) {
    (void)p; (void)size;
#ifdef TY_ASAN
    __asan_poison_memory_region(p, size);
#endif
}
static void slot_unpoison(void* p, size_t size) {
    (void)p; (void)size;
#ifdef TY_ASAN
    __asan_unpoison_memory_region(p, size);
#endif
}

typedef struct DequeRetiredNode {
    DequeArray* array;
    size_t cap;
    uint64_t retire_epoch;
    struct DequeRetiredNode* next;
} DequeRetiredNode;

static int ebr_worker_id(void);
static void ebr_enter_worker(int worker_id);
static void ebr_exit_worker(int worker_id);
static void ebr_retire_array(DequeArray* array, size_t cap);

/* ══════════════════════════════════════════════════════════════════════════
 *  Chase-Lev Work-Stealing Deque
 * ══════════════════════════════════════════════════════════════════════════ */

/* A thief may read a slot while the owner reuses it. The thief then loses the
 * CAS on top and drops the value, but the access itself must be atomic. */
#define DEQUE_SLOT(buf, i, cap) (&((_Atomic(void*)*)(buf))[(size_t)(i) & ((cap) - 1)])

static DequeArray* deque_array_new(size_t cap) {
    size_t total = sizeof(DequeArray) + cap * sizeof(void*);
    DequeArray* da = (DequeArray*)ty_vm_alloc(total);
    if (!da) sched_abort("deque_array_new: alloc failed");
    atomic_init(&da->cap, cap);
    void** raw = (void**)((char*)da + sizeof(DequeArray));
    atomic_init(&da->buf, raw);
    return da;
}

static void deque_init(WSDeque* dq) {
    atomic_init(&dq->top, 0);
    atomic_init(&dq->bottom, 0);
    atomic_init(&dq->array, deque_array_new(DEQUE_INITIAL_CAP));
}

static void deque_grow(WSDeque* dq, DequeArray* old, long top, long bot) {
    size_t old_cap = atomic_load_explicit(&old->cap, memory_order_relaxed);
    size_t new_cap = old_cap * 2;
    DequeArray* fresh = deque_array_new(new_cap);
    void** ob = atomic_load_explicit(&old->buf, memory_order_relaxed);
    void** nb = atomic_load_explicit(&fresh->buf, memory_order_relaxed);
    for (long i = top; i < bot; i++)
        atomic_store_explicit(DEQUE_SLOT(nb, i, new_cap),
            atomic_load_explicit(DEQUE_SLOT(ob, i, old_cap), memory_order_relaxed),
            memory_order_relaxed);
    atomic_store_explicit(&dq->array, fresh, memory_order_release);
    ebr_retire_array(old, old_cap);
}

static void deque_push(WSDeque* dq, void* item) {
    int ebr_id = ebr_worker_id();
    ebr_enter_worker(ebr_id);
    long bot = atomic_load_explicit(&dq->bottom, memory_order_relaxed);
    long top = atomic_load_explicit(&dq->top, memory_order_acquire);
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_relaxed);
    size_t cap = atomic_load_explicit(&a->cap, memory_order_relaxed);
    if ((size_t)(bot - top) >= cap - 1) {
        deque_grow(dq, a, top, bot);
        a = atomic_load_explicit(&dq->array, memory_order_relaxed);
        cap = atomic_load_explicit(&a->cap, memory_order_relaxed);
    }
    void** buf = atomic_load_explicit(&a->buf, memory_order_relaxed);
    atomic_store_explicit(DEQUE_SLOT(buf, bot, cap), item, memory_order_relaxed);
    atomic_thread_fence(memory_order_release);
    /* seq_cst so stealers on other cores see the updated bottom immediately */
    atomic_store_explicit(&dq->bottom, bot + 1, memory_order_seq_cst);
    ebr_exit_worker(ebr_id);
}

static void* deque_pop(WSDeque* dq) {
    int ebr_id = ebr_worker_id();
    ebr_enter_worker(ebr_id);
    long bot = atomic_load_explicit(&dq->bottom, memory_order_relaxed) - 1;
    atomic_store_explicit(&dq->bottom, bot, memory_order_release);
    atomic_thread_fence(memory_order_seq_cst);
    /* Use seq_cst load for top to pair with stealer's seq_cst CAS.
     * The acquire load was insufficient — it doesn't participate in the
     * global seq_cst order, so owner could see a stale top while stealer's
     * seq_cst CAS succeeds, giving both the same element (use-after-free). */
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    if (top > bot) {
        atomic_store_explicit(&dq->bottom, bot + 1, memory_order_relaxed);
        ebr_exit_worker(ebr_id);
        return NULL;
    }
    /* Load array AFTER fence — pairs with release store in deque_grow.
     * Loading before the fence (old code) could observe a stale array pointer
     * that a concurrent grow() has already retired and freed via EBR. */
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_acquire);
    size_t cap = atomic_load_explicit(&a->cap, memory_order_relaxed);
    void** buf = atomic_load_explicit(&a->buf, memory_order_relaxed);
    void* item = atomic_load_explicit(DEQUE_SLOT(buf, bot, cap), memory_order_relaxed);
    if (top == bot) {
        long expected = top;
        if (!atomic_compare_exchange_strong_explicit(
                &dq->top, &expected, top + 1,
                memory_order_seq_cst, memory_order_relaxed))
            item = NULL;
        atomic_store_explicit(&dq->bottom, bot + 1, memory_order_relaxed);
    }
    ebr_exit_worker(ebr_id);
    return item;
}

static void* deque_steal(WSDeque* dq) {
    int ebr_id = ebr_worker_id();
    ebr_enter_worker(ebr_id);
    /* Use seq_cst load for top to pair with seq_cst CAS below.
     * The acquire load + explicit fence was correct in theory but
     * seq_cst load provides stronger guarantee: it participates in
     * the global seq_cst order, ensuring the subsequent bottom load
     * sees all stores before any seq_cst fence in other threads
     * (including owner's release store to bottom + seq_cst fence). */
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    long bot = atomic_load_explicit(&dq->bottom, memory_order_acquire);
    if (top >= bot) {
        ebr_exit_worker(ebr_id);
        return NULL;
    }
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_acquire);
    size_t cap = atomic_load_explicit(&a->cap, memory_order_relaxed);
    void** buf = atomic_load_explicit(&a->buf, memory_order_relaxed);
    void* item = atomic_load_explicit(DEQUE_SLOT(buf, top, cap), memory_order_relaxed);
    long expected = top;
    if (!atomic_compare_exchange_strong_explicit(
            &dq->top, &expected, top + 1,
            memory_order_seq_cst, memory_order_relaxed)) {
        ebr_exit_worker(ebr_id);
        return NULL;
    }
    ebr_exit_worker(ebr_id);
    return item;
}

/* ── global state ────────────────────────────────────────────────────────── */

typedef struct GlobalQueue {
    TyMutex lock;
    TyCoro* head;
    TyCoro* tail;
} GlobalQueue;

static Worker workers[MAX_WORKERS];
static GlobalQueue global_queue;
static int num_workers = 0;
static _Atomic(int) sched_shutdown_flag;
static _Atomic(int) active_coros;
/* Monotonically-incrementing tick driven by preempt_tick().
 * Each worker compares against its own last-seen value to detect a new tick
 * and decrement its safepoint budget, replacing the old broadcast-flag model. */
_Atomic(uint32_t) ty_preempt_tick; /* compiled loops look at it too */
static TyCtx worker_host_ctx[MAX_WORKERS];
/* B2: per-worker safepoint budget state (only touched by the owning worker). */
static int  worker_preempt_budget[MAX_WORKERS];
static uint32_t worker_preempt_tick_seen[MAX_WORKERS];
static _Atomic(long) dbg_spawned;
static _Atomic(long) dbg_freed;
static _Atomic(long) dbg_blocked;
static _Atomic(long) dbg_woken;
static _Atomic(long) dbg_deque_retired;
static _Atomic(long) dbg_deque_reclaimed;
static _Atomic(long) dbg_ebr_epoch_advance;
static _Atomic(uint64_t) ebr_global_epoch;
static _Atomic(uint64_t) ebr_announced_epoch[EBR_SLOT_COUNT];
static _Atomic(int) ebr_active[EBR_SLOT_COUNT];
static DequeRetiredNode* ebr_retired[EBR_SLOT_COUNT];
static size_t ebr_retired_count[EBR_SLOT_COUNT];

/* Global channel registry. Shutdown closes all channels to wake parked coros.
 * Without this, shutdown drain loop can hang forever when only chan_park'd
 * coroutines remain. */
static TyMutex all_chans_lock;
static struct TyChan* all_chans_head;

/* Park protocol — the one rule every blocking path follows:
 *
 *   RUNNING -> PARKING    the coroutine, before anything can wake it
 *   PARKING -> BLOCKED    its worker, once ctx_switch() has saved its context
 *   PARKING -> RUNNABLE   a waker that got there first; it does NOT enqueue,
 *                         the worker does, after the switch
 *   BLOCKED -> RUNNABLE   a waker; the CAS winner enqueues
 *
 * So a coroutine is never on a run queue while a thread is still on its stack. */
#define CORO_STATE_COUNT 5
static const unsigned char k_coro_transition_allowed[CORO_STATE_COUNT][CORO_STATE_COUNT] = {
    /*                 RUNNABLE RUNNING BLOCKED DONE PARKING */
    /* from RUNNABLE */ { 1,      1,      0,     0,   0 },
    /* from RUNNING  */ { 1,      0,      0,     1,   1 },
    /* from BLOCKED  */ { 1,      0,      0,     0,   0 },
    /* from DONE     */ { 0,      0,      0,     1,   0 },
    /* from PARKING  */ { 1,      1,      1,     0,   0 }
};
static _Atomic(int) coro_invalid_logged[CORO_STATE_COUNT][CORO_STATE_COUNT];

enum {
    WORKER_PHASE_INIT = 0,
    WORKER_PHASE_START = 1,
    WORKER_PHASE_LOOP = 2,
    WORKER_PHASE_SEEN_SHUTDOWN = 3,
    WORKER_PHASE_EXIT_LOOP = 4,
    WORKER_PHASE_RETURN_HOST = 5
};

static TY_THREAD_LOCAL Worker* tl_worker = NULL;

static Worker* current_worker(void) { return tl_worker; }

Worker* ty_sched_current_worker(void) { return tl_worker; }
static TyCoro* current_coro(void) {
    Worker* w = current_worker();
    return w ? w->current : NULL;
}

static int coro_transition_valid(CoroState from, CoroState to) {
    if ((int)from < 0 || (int)from >= CORO_STATE_COUNT) return 0;
    if ((int)to < 0 || (int)to >= CORO_STATE_COUNT) return 0;
    return k_coro_transition_allowed[from][to] != 0;
}

static void coro_report_invalid_transition(
    TyCoro* co, CoroState from, CoroState to, const char* op, Worker* w) {
    int worker_id = w ? w->id : -1;

    TY_DEBUG(
        "[sched] invalid state transition op=%s worker=%d coro=%p from=%d to=%d\n",
        op, worker_id, (void*)co, (int)from, (int)to);
    assert(!"invalid coroutine state transition");
}

static void coro_state_store(TyCoro* co, CoroState to, const char* op) {
    Worker* w = current_worker();
    CoroState from = atomic_load_explicit(&co->state, memory_order_acquire);
    if (!coro_transition_valid(from, to)) {
        coro_report_invalid_transition(co, from, to, op, w);
        return;
    }
    atomic_store_explicit(&co->state, to, memory_order_release);
    TY_DEBUG("[state] op=%s worker=%d coro=%p %d->%d\n",
        op, w ? w->id : -1, (void*)co, (int)from, (int)to);
}

static int coro_state_cas(TyCoro* co, CoroState from, CoroState to, const char* op) {
    Worker* w = current_worker();
    if (!coro_transition_valid(from, to)) {
        coro_report_invalid_transition(co, from, to, op, w);
        return 0;
    }

    CoroState expected = from;
    if (atomic_compare_exchange_strong_explicit(
            &co->state, &expected, to,
            memory_order_acq_rel, memory_order_relaxed)) {
        TY_DEBUG("[state] op=%s worker=%d coro=%p %d->%d\n",
            op, w ? w->id : -1, (void*)co, (int)from, (int)to);
        return 1;
    }

    if (!coro_transition_valid(expected, to))
        coro_report_invalid_transition(co, expected, to, op, w);
    return 0;
}

static int ebr_worker_id(void) {
    Worker* w = current_worker();
    return w ? w->id : EBR_EXTERNAL_SLOT;
}

static void ebr_enter_worker(int worker_id) {
    if (worker_id < 0 || worker_id >= EBR_SLOT_COUNT) return;
    if (worker_id != EBR_EXTERNAL_SLOT && worker_id >= num_workers) return;
    uint64_t epoch = atomic_load_explicit(&ebr_global_epoch, memory_order_acquire);
    atomic_store_explicit(&ebr_announced_epoch[worker_id], epoch, memory_order_release);
    atomic_store_explicit(&ebr_active[worker_id], 1, memory_order_release);
}

static void ebr_exit_worker(int worker_id) {
    if (worker_id < 0 || worker_id >= EBR_SLOT_COUNT) return;
    if (worker_id != EBR_EXTERNAL_SLOT && worker_id >= num_workers) return;
    atomic_store_explicit(&ebr_active[worker_id], 0, memory_order_release);
}

static uint64_t ebr_min_active_epoch(void) {
    uint64_t min_epoch = atomic_load_explicit(&ebr_global_epoch, memory_order_acquire);
    for (int i = 0; i < num_workers; i++) {
        if (!atomic_load_explicit(&ebr_active[i], memory_order_acquire))
            continue;
        uint64_t announced = atomic_load_explicit(&ebr_announced_epoch[i], memory_order_acquire);
        if (announced < min_epoch) min_epoch = announced;
    }
    if (atomic_load_explicit(&ebr_active[EBR_EXTERNAL_SLOT], memory_order_acquire)) {
        uint64_t announced = atomic_load_explicit(
            &ebr_announced_epoch[EBR_EXTERNAL_SLOT], memory_order_acquire);
        if (announced < min_epoch) min_epoch = announced;
    }
    return min_epoch;
}

static void ebr_advance_epoch(void) {
    atomic_fetch_add_explicit(&ebr_global_epoch, 1, memory_order_acq_rel);
    atomic_fetch_add_explicit(&dbg_ebr_epoch_advance, 1, memory_order_relaxed);
}

static void ebr_try_reclaim_worker(int worker_id) {
    if (worker_id < 0 || worker_id >= EBR_SLOT_COUNT) return;
    if (worker_id != EBR_EXTERNAL_SLOT && worker_id >= num_workers) return;
    uint64_t safe_epoch = ebr_min_active_epoch();

    DequeRetiredNode* node = ebr_retired[worker_id];
    DequeRetiredNode* keep_head = NULL;
    DequeRetiredNode* keep_tail = NULL;
    size_t keep_count = 0;

    while (node) {
        DequeRetiredNode* next = node->next;
        if (node->retire_epoch < safe_epoch) {
            size_t bytes = sizeof(DequeArray) + node->cap * sizeof(void*);
            ty_vm_free(node->array, bytes);
            ty_vm_free(node, sizeof(*node));
            atomic_fetch_add_explicit(&dbg_deque_reclaimed, 1, memory_order_relaxed);
        } else {
            node->next = NULL;
            if (keep_tail) keep_tail->next = node;
            else keep_head = node;
            keep_tail = node;
            keep_count++;
        }
        node = next;
    }

    ebr_retired[worker_id] = keep_head;
    ebr_retired_count[worker_id] = keep_count;
}

static void ebr_retire_array(DequeArray* array, size_t cap) {
    int worker_id = ebr_worker_id();
    if (worker_id < 0 || worker_id >= EBR_SLOT_COUNT) return;

    DequeRetiredNode* node = (DequeRetiredNode*)ty_vm_alloc(sizeof(DequeRetiredNode));
    if (!node) sched_abort("ebr_retire_array: alloc failed");
    node->array = array;
    node->cap = cap;
    node->retire_epoch = atomic_load_explicit(&ebr_global_epoch, memory_order_acquire);
    node->next = ebr_retired[worker_id];
    ebr_retired[worker_id] = node;
    ebr_retired_count[worker_id]++;
    atomic_fetch_add_explicit(&dbg_deque_retired, 1, memory_order_relaxed);

    if (ebr_retired_count[worker_id] >= EBR_RECLAIM_THRESHOLD) {
        ebr_advance_epoch();
        ebr_try_reclaim_worker(worker_id);
    }
}

static void ebr_force_reclaim_all(void) {
    ebr_advance_epoch();
    ebr_advance_epoch();
    for (int i = 0; i < num_workers; i++)
        ebr_try_reclaim_worker(i);
    ebr_try_reclaim_worker(EBR_EXTERNAL_SLOT);
}

/* ── coroutine trampoline ────────────────────────────────────────────────── */

TY_NO_ASAN
static void coro_trampoline(uint32_t hi, uint32_t lo) {
    ctx_entered(NULL);
    ty_crash_reserve();
    TY_DEBUG("[tramp] entered hi=%u lo=%u\n", hi, lo);
    uintptr_t ptr = ((uintptr_t)hi << 32) | (uintptr_t)lo;
    TY_DEBUG("[tramp] co=%p\n", (void*)ptr);
    TyCoro* co = (TyCoro*)ptr;
    TY_DEBUG("[tramp] fn=%p arena=%p arg=%p\n", (void*)co->fn, (void*)co->arena, co->arg);
    co->fn(co->arena, co->arg);
    TY_DEBUG("[tramp] fn returned, calling ty_coro_exit\n");
    ty_coro_exit();
}

/* ── coroutine lifecycle ─────────────────────────────────────────────────── */

/* Tasks live in blocks of 64 slots, so that starting one is not a system call:
 *
 *   [guard page | stack | TyCoro | first part of its arena]
 *
 * The TyCoro is inside a page that the stack and the arena also use, so a small
 * task touches one page. On Windows a fiber brings its own stack.
 * A worker keeps a few slots to itself; the rest go back to their block, and a
 * block with no tasks left is unmapped. */
#define BLOCK_SLOTS 64
#define SLOT_ARENA_SIZE (14 * 1024) /* at least: a slot is whole pages */
#ifdef TY_WINDOWS
#  define SLOT_CORO_OFFSET ((size_t)0)
#else
#  define SLOT_CORO_OFFSET (GUARD_PAGE_SIZE + CORO_STACK_SIZE + 2048)
#endif
#define SLOT_SIZE ((SLOT_CORO_OFFSET + SLOT_ARENA_SIZE + GUARD_PAGE_SIZE - 1) & ~(GUARD_PAGE_SIZE - 1))
#define SLOT_CACHE 64

typedef struct SlotBlock {
    struct SlotBlock* next; /* among those with a free slot */
    struct SlotBlock* prev;
    char* mem;
    int free_count;
    unsigned char free_slots[BLOCK_SLOTS];
} SlotBlock;

static TyMutex blocks_lock;
static SlotBlock* open_blocks;
static struct { TyCoro* co[SLOT_CACHE]; int count; } slot_cache[MAX_WORKERS];

static SlotBlock* block_new(void) {
    SlotBlock* b = (SlotBlock*)calloc(1, sizeof(SlotBlock));
    size_t total = SLOT_SIZE * BLOCK_SLOTS;
    if (b) b->mem = (char*)ty_vm_alloc(total);
    if (!b || !b->mem) sched_abort("out of memory for a new task");
    ty_vm_small_pages(b->mem, total);
    for (int i = 0; i < BLOCK_SLOTS; i++) {
#ifndef TY_WINDOWS
        /* Can fail in a sandbox: then an overflow is not caught. */
        (void)ty_vm_guard(b->mem + (size_t)i * SLOT_SIZE, GUARD_PAGE_SIZE);
#endif
        b->free_slots[i] = (unsigned char)(BLOCK_SLOTS - 1 - i);
    }
    b->free_count = BLOCK_SLOTS;
    return b;
}

static void block_link(SlotBlock* b) {
    b->prev = NULL;
    b->next = open_blocks;
    if (b->next) b->next->prev = b;
    open_blocks = b;
}

static void block_unlink(SlotBlock* b) {
    if (b->prev) b->prev->next = b->next;
    else         open_blocks = b->next;
    if (b->next) b->next->prev = b->prev;
}

static TyCoro* slot_alloc(void) {
    Worker* w = current_worker();
    if (w && slot_cache[w->id].count > 0) {
        TyCoro* co = slot_cache[w->id].co[--slot_cache[w->id].count];
        slot_unpoison((char*)co - SLOT_CORO_OFFSET, SLOT_SIZE);
        return co;
    }
    ty_mutex_lock(&blocks_lock);
    if (!open_blocks) block_link(block_new());
    SlotBlock* b = open_blocks;
    char* base = b->mem + b->free_slots[--b->free_count] * SLOT_SIZE;
    if (b->free_count == 0) block_unlink(b);
    ty_mutex_unlock(&blocks_lock);
    slot_unpoison(base, SLOT_SIZE);
    TyCoro* co = (TyCoro*)(base + SLOT_CORO_OFFSET);
    co->block = b;
    co->stack_base = base;
    return co;
}

static void slot_free(TyCoro* co) {
    Worker* w = current_worker();
    SlotBlock* b = co->block;
    char* base = co->stack_base;
    if (w && slot_cache[w->id].count < SLOT_CACHE) {
        slot_cache[w->id].co[slot_cache[w->id].count++] = co;
        slot_poison(base, SLOT_SIZE);
        return;
    }
    size_t guard = SLOT_CORO_OFFSET ? GUARD_PAGE_SIZE : 0;
    ty_vm_discard(base + guard, SLOT_SIZE - guard);
    slot_poison(base, SLOT_SIZE);
    ty_mutex_lock(&blocks_lock);
    if (b->free_count == 0) block_link(b);
    b->free_slots[b->free_count++] = (unsigned char)((size_t)(base - b->mem) / SLOT_SIZE);
    /* Keep the last open block, or one task at a time would map one each. */
    int unused = b->free_count == BLOCK_SLOTS && (b->next || b->prev);
    if (unused) block_unlink(b);
    ty_mutex_unlock(&blocks_lock);
    if (unused) {
        slot_unpoison(b->mem, SLOT_SIZE * BLOCK_SLOTS);
        ty_vm_free(b->mem, SLOT_SIZE * BLOCK_SLOTS);
        free(b);
    }
}

static TyCoro* coro_new(void (*fn)(void*, void*), void* arg) {
    TyCoro* co = slot_alloc();
    char* mem = (char*)(co + 1);
    char* end = co->stack_base + SLOT_SIZE;
    co->fn  = fn;
    co->arg = arg;
    atomic_init((_Atomic(struct TyCoro*)*)&co->waiters, NULL);
    atomic_init(&co->waiters_lock, 0);
    co->waiter_next  = NULL;
    co->sched_next   = NULL;
    co->arena        = slab_arena_init(mem, (size_t)(end - mem));
    atomic_init(&co->io_result, 0);
    atomic_init(&co->state, CORO_RUNNABLE);
    atomic_init(&co->ref, 1);

#ifdef TY_WINDOWS
    char* stack = NULL;
    size_t stack_size = CORO_STACK_SIZE;
#else
    char* stack = co->stack_base + GUARD_PAGE_SIZE;
    size_t stack_size = (size_t)((char*)co - stack);
#endif
    uintptr_t ptr = (uintptr_t)co;
    ty_ctx_init(&co->ctx,
        stack, stack_size,
        coro_trampoline,
        (uint32_t)(ptr >> 32),
        (uint32_t)(ptr & 0xFFFFFFFFu));
    ctx_san_init(&co->ctx, stack, stack_size);
    TY_DEBUG("[coro_new] co=%p stack=%p size=%zu\n", (void*)co, (void*)stack, stack_size);

    return co;
}

/* Runs in a signal handler. Any crash outside the task's guard page is not a
 * stack overflow and is left alone. NULL: Windows already knows that it is one. */
static void report_stack_overflow(const void* addr) {
    if (addr) {
        TyCoro* co = tl_worker ? tl_worker->current : NULL;
        if (!co) return;
        uintptr_t guard = (uintptr_t)co->stack_base;
        if ((uintptr_t)addr < guard || (uintptr_t)addr >= guard + GUARD_PAGE_SIZE) return;
    }
    ty_stderr_write("stack overflow: a task ran out of stack space. "
        "The usual cause is recursion that is too deep or never ends.");
}

static void idle_wake_all(void);

static void coro_free(TyCoro* co) {
    if (!co) return;
    /* Decrement here, not in ty_coro_exit — a coroutine blocked on a channel
     * is still alive (CORO_BLOCKED).  Decrementing at exit caused the shutdown
     * loop to see active_coros==0 while receivers were still parked. */
    int after = atomic_fetch_sub_explicit(&active_coros, 1, memory_order_seq_cst) - 1;
    if (after == 0) idle_wake_all(); /* the main loop waits for this */
    TY_DEBUG("[sched] coro_free coro=%p active=%d\n", (void*)co, after);
    atomic_fetch_add_explicit(&dbg_freed, 1, memory_order_relaxed);
    TY_DEBUG("[sched] coro_free:free_arena coro=%p arena=%p\n", (void*)co, (void*)co->arena);
#if defined(_WIN32)
    /* TODO: Investigate why slab_arena_free can hang on Windows during shutdown
       drain. For now, avoid blocking shutdown; leak is bounded to remaining
       live coroutines at shutdown. */
    if (!atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) {
        slab_arena_free(co->arena);
    } else {
        TY_DEBUG("[sched] coro_free:skip_arena_free_windows_shutdown coro=%p\n", (void*)co);
    }
#else
    slab_arena_free(co->arena);
#endif
    ctx_san_destroy(&co->ctx);
    ty_ctx_free(&co->ctx);
    /* Last: from here on another thread may start a task in this slot. */
    slot_free(co);
}

/* ── scheduling helpers ──────────────────────────────────────────────────── */

static void global_queue_push(TyCoro* co) {
    ty_mutex_lock(&global_queue.lock);
    co->sched_next = NULL;
    if (global_queue.tail) global_queue.tail->sched_next = co;
    else                   global_queue.head = co;
    global_queue.tail = co;
    ty_mutex_unlock(&global_queue.lock);
}

static TyCoro* global_queue_pop(void) {
    ty_mutex_lock(&global_queue.lock);
    TyCoro* co = global_queue.head;
    if (co) {
        global_queue.head = co->sched_next;
        if (!global_queue.head) global_queue.tail = NULL;
    }
    ty_mutex_unlock(&global_queue.lock);
    return co;
}

static long deque_size_snapshot(WSDeque* dq) {
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    long bottom = atomic_load_explicit(&dq->bottom, memory_order_seq_cst);
    long size = bottom - top;
    return size > 0 ? size : 0;
}

/* ── idle workers ────────────────────────────────────────────────────────────
 *
 * A worker without work blocks until there is some: one of them, the poller, in
 * the I/O backend, the others on a condition variable.
 *
 * No wake-up may be lost. A worker counts itself in `count`, then looks at every
 * queue once more, then sleeps. Whoever adds work adds it, then looks at `count`.
 * So one of the two sees the other. `seq` covers a worker that is between that
 * last look and its sleep: when it changes, the worker does not sleep.
 *
 * At most one worker is woken at a time, as a searcher, and nobody else is woken
 * while there is one. A searcher that finds work wakes the next (idle_leave); one
 * that finds none stops searching before its own last look. So work added while
 * it searched is seen either way. */
static _Atomic(int) io_waits; /* tasks that wait for I/O */

static struct {
    TyMutex lock;
    TyCond cond;
    TyIoBackend* be;         /* NULL: no backend, so there is no poller */
    Worker* poller;
    int sleepers, tokens;    /* waiting on cond; of those, told to wake up */
    int interrupted;         /* the poller has been told to wake up */
    _Atomic(int) count;      /* idle workers, asleep or about to be */
    _Atomic(int) seq;
    _Atomic(int) searching;
    _Atomic(int) unpolled;   /* there is a backend, and no poller */
    _Atomic(int) left;       /* how often a worker stopped being idle */
} idle;

static void idle_init(TyIoBackend* be) {
    ty_mutex_init(&idle.lock);
    ty_cond_init(&idle.cond);
    idle.be = be;
    idle.poller = NULL;
    idle.sleepers = idle.tokens = idle.interrupted = 0;
    atomic_init(&idle.count, 0);
    atomic_init(&idle.seq, 0);
    atomic_init(&idle.searching, 0);
    atomic_init(&idle.unpolled, be != NULL);
    atomic_init(&idle.left, 0);
    atomic_init(&io_waits, 0);
}

/* Call with idle.lock held, and `searching` already raised for the poller. */
static void idle_interrupt_poller(void) {
    idle.interrupted = 1;
    idle.be->interrupt(idle.be);
}

static void idle_wake_one(void) {
    int none = 0;
    if (!atomic_compare_exchange_strong_explicit(&idle.searching, &none, 1,
            memory_order_seq_cst, memory_order_relaxed)) return;
    ty_mutex_lock(&idle.lock);
    if (idle.tokens < idle.sleepers) {
        idle.tokens++;
        ty_cond_signal(&idle.cond);
    } else if (idle.poller && idle.poller != current_worker() && !idle.interrupted) {
        idle_interrupt_poller();
    } else {
        /* Nobody is asleep. Lower `searching` first: see `seq` above. */
        atomic_fetch_sub_explicit(&idle.searching, 1, memory_order_seq_cst);
        atomic_fetch_add_explicit(&idle.seq, 1, memory_order_seq_cst);
    }
    ty_mutex_unlock(&idle.lock);
}

/* For what every idle worker must notice: shutdown, and the last coroutine. */
static void idle_wake_all(void) {
    ty_mutex_lock(&idle.lock);
    /* `seq`, not tokens: a worker that wakes and sleeps again would take the
     * token of one that has not run yet. */
    atomic_fetch_add_explicit(&idle.seq, 1, memory_order_seq_cst);
    ty_cond_broadcast(&idle.cond);
    if (idle.poller && !idle.interrupted) {
        atomic_fetch_add_explicit(&idle.searching, 1, memory_order_seq_cst);
        idle_interrupt_poller();
    }
    ty_mutex_unlock(&idle.lock);
}

/* Call after adding work. */
static void idle_notify(void) {
    atomic_thread_fence(memory_order_seq_cst);
    TY_CHAOS_POINT();
    if (atomic_load_explicit(&idle.count, memory_order_seq_cst) > 0 &&
        atomic_load_explicit(&idle.searching, memory_order_seq_cst) == 0)
        idle_wake_one();
}

static int global_queue_has_work(void) {
    ty_mutex_lock(&global_queue.lock);
    int some = global_queue.head != NULL;
    ty_mutex_unlock(&global_queue.lock);
    return some;
}

static int any_queue_has_work(void) {
    for (int i = 0; i < num_workers; i++)
        if (deque_size_snapshot(&workers[i].deque) > 0) return 1;
    return global_queue_has_work();
}

static int idle_stop_searching(Worker* w) {
    if (!w->searching) return 0;
    w->searching = 0;
    atomic_fetch_sub_explicit(&idle.searching, 1, memory_order_seq_cst);
    atomic_thread_fence(memory_order_seq_cst);
    return 1;
}

/* Call when w has taken work: if it leaves some behind, or nobody waits for I/O
 * now, that is for an idle worker. */
static void idle_leave(Worker* w) {
    int searched = idle_stop_searching(w);
    if (atomic_load_explicit(&idle.count, memory_order_seq_cst) == 0 ||
        atomic_load_explicit(&idle.searching, memory_order_seq_cst) > 0) return;
    if (atomic_load_explicit(&idle.unpolled, memory_order_relaxed) ||
        (searched ? any_queue_has_work()
                  : deque_size_snapshot(&w->deque) > 0 || global_queue_has_work()))
        idle_wake_one();
}

void ty_io_waits_add(int n) { atomic_fetch_add_explicit(&io_waits, n, memory_order_seq_cst); }

extern void ty_program_end(int32_t code); /* ty_io.c */

/* Whether no task can ever run again. Only a worker that is not idle adds work, and
 * the I/O that a task waits for. If all were idle at the first look and none has left
 * since, nothing changed in between, and what we saw holds for good. A task counts as
 * waiting for I/O until it runs again: its worker then looks here later. */
static int all_tasks_wait(void) {
    int left = atomic_load_explicit(&idle.left, memory_order_seq_cst);
    return atomic_load_explicit(&idle.count, memory_order_seq_cst) == num_workers
        && atomic_load_explicit(&io_waits, memory_order_seq_cst) == 0
        && !any_queue_has_work()
        && atomic_load_explicit(&active_coros, memory_order_seq_cst) > 0
        && !atomic_load_explicit(&sched_shutdown_flag, memory_order_seq_cst)
        && atomic_load_explicit(&idle.left, memory_order_seq_cst) == left;
}

static void report_deadlock(void) {
    static _Atomic(int) reported;
    if (atomic_fetch_add_explicit(&reported, 1, memory_order_seq_cst)) return;
    int receive = 0, send = 0;
    ty_mutex_lock(&all_chans_lock);
    for (struct TyChan* ch = all_chans_head; ch; ch = ch->all_next) {
        for (WaitNode* n = ch->recv_q; n; n = n->next) receive++;
        for (WaitNode* n = ch->send_q; n; n = n->next) send++;
    }
    ty_mutex_unlock(&all_chans_lock);
    fprintf(stderr, "deadlock: all tasks are waiting, %d to receive and %d to send, and none is left to "
        "wake them. The usual cause is a channel that nobody closes.\n", receive, send);
    ty_program_end(2);
}

/* Block until there may be work, or `*stop` is `stop_at`. */
static void idle_wait(Worker* w, _Atomic(int)* stop, int stop_at) {
    idle_stop_searching(w);
    atomic_fetch_add_explicit(&idle.count, 1, memory_order_seq_cst);
    int seq = atomic_load_explicit(&idle.seq, memory_order_seq_cst);
    atomic_thread_fence(memory_order_seq_cst);
    if (atomic_load_explicit(stop, memory_order_seq_cst) != stop_at && !any_queue_has_work()) {
        TY_CHAOS_POINT();
        if (all_tasks_wait()) report_deadlock();
        ty_mutex_lock(&idle.lock);
        if (atomic_load_explicit(&idle.seq, memory_order_seq_cst) != seq) {
            /* something happened meanwhile: look again */
        } else if (idle.be && !idle.poller) {
            idle.poller = w;
            atomic_store_explicit(&idle.unpolled, 0, memory_order_relaxed);
            ty_mutex_unlock(&idle.lock);
            idle.be->poll(idle.be, ty_io_wake_coro, 1);
            ty_mutex_lock(&idle.lock);
            idle.poller = NULL;
            atomic_store_explicit(&idle.unpolled, 1, memory_order_relaxed);
            w->searching = idle.interrupted;
            idle.interrupted = 0;
        } else {
            idle.sleepers++;
            while (idle.tokens == 0 && atomic_load_explicit(&idle.seq, memory_order_seq_cst) == seq)
                ty_cond_wait(&idle.cond, &idle.lock);
            idle.sleepers--;
            if (idle.tokens > 0) {
                idle.tokens--;
                w->searching = 1;
            }
        }
        ty_mutex_unlock(&idle.lock);
    }
    /* In this order, and before taking work: see all_tasks_wait(). */
    atomic_fetch_sub_explicit(&idle.count, 1, memory_order_seq_cst);
    atomic_fetch_add_explicit(&idle.left, 1, memory_order_seq_cst);
}

/* A Chase-Lev deque has one producer, its owner, so only ever push onto the
 * calling worker's own deque. Threads that are not workers use the global queue. */
static void sched_push(TyCoro* co) {
    Worker* w = current_worker();
    TY_DEBUG("[sched] enqueue coro=%p worker=%d\n", (void*)co, w ? w->id : -1);
    if (w) deque_push(&w->deque, co);
    else   global_queue_push(co);
    idle_notify();
}

/* Wake a parked coroutine. See the park protocol at k_coro_transition_allowed. */
void sched_enqueue_wake(TyCoro* co) {
    TY_CHAOS_POINT();
    if (coro_state_cas(co, CORO_PARKING, CORO_RUNNABLE, "wake_early")) {
        atomic_fetch_add_explicit(&dbg_woken, 1, memory_order_relaxed);
        return; /* still on its stack: its worker enqueues it after the switch */
    }
    if (!coro_state_cas(co, CORO_BLOCKED, CORO_RUNNABLE, "wake_enqueue"))
        return;
    atomic_fetch_add_explicit(&dbg_woken, 1, memory_order_relaxed);
    sched_push(co);
}

/* We build a steal sequence that checks "nearby" workers first (adjacent IDs
 * as a cheap proxy for shared L2/L3 cache on most OS schedulers) before
 * falling back to random victims.  The global queue is checked between the
 * local pop and any stealing so that externally-queued work is visible
 * quickly without being hidden behind a full steal scan. */
static TyCoro* sched_next_coro(Worker* w) {
    TyCoro* co;

    /* 0. Every 64th pick, poll IO and serve the global queue first, so a busy
     *    local deque or a yield loop cannot starve either. */
    if ((++w->sched_tick & 63u) == 0) {
        (void)ty_io_poll();
        co = global_queue_pop();
        if (co) return co;
    }

    /* 1. Own deque — cheapest, no contention. */
    co = (TyCoro*)deque_pop(&w->deque);
    if (co) return co;

    /* 2. Global queue — yielded coroutines and external spawns. */
    co = global_queue_pop();
    if (co) return co;

    /* 3. Topology-aware stealing: try the two nearest neighbours first
     *    (IDs wrap around), then fall back to random victims.
     *    Adjacent worker IDs tend to share physical cores/caches on Linux
     *    and Windows because the OS assigns threads to cores in ID order. */
    {
        int nb0 = (w->id + 1) % num_workers;
        int nb1 = (w->id - 1 + num_workers) % num_workers;
        int si;

        if (nb0 != w->id) {
            co = (TyCoro*)deque_steal(&workers[nb0].deque);
            if (co) {
                TY_DEBUG("[sched] steal:near worker=%d victim=%d coro=%p\n",
                    w->id, nb0, (void*)co);
                return co;
            }
        }
        if (nb1 != w->id && nb1 != nb0) {
            co = (TyCoro*)deque_steal(&workers[nb1].deque);
            if (co) {
                TY_DEBUG("[sched] steal:near worker=%d victim=%d coro=%p\n",
                    w->id, nb1, (void*)co);
                return co;
            }
        }

        /* 4. Random victims for remaining STEAL_RETRIES attempts. */
        for (si = 0; si < STEAL_RETRIES; si++) {
            int v = (int)(ty_rand() % (uint32_t)num_workers);
            if (v == w->id || v == nb0 || v == nb1) continue;
            co = (TyCoro*)deque_steal(&workers[v].deque);
            if (co) {
                TY_DEBUG("[sched] steal:random worker=%d victim=%d coro=%p\n",
                    w->id, v, (void*)co);
                return co;
            }
        }
    }

    return NULL;
}

/* ── preemption ──────────────────────────────────────────────────────────── */

/* preempt_tick now advances a global epoch rather than broadcasting a
 * per-worker flag.  Each worker samples this counter at every safepoint and
 * decrements its own budget; when budget reaches zero the coroutine yields.
 * This keeps the signal handler O(1) and makes preemption auditable/deterministic. */
static void preempt_tick(void) {
    atomic_fetch_add_explicit(&ty_preempt_tick, 1, memory_order_relaxed);
}

void ty_safepoint(void) {
    Worker* w = tl_worker;
    if (!w || !w->current) return;

    int wid = w->id;

    /* Consume any new ticks that arrived since we last checked. */
    uint32_t global = atomic_load_explicit(&ty_preempt_tick, memory_order_relaxed);

    uint32_t delta  = global - worker_preempt_tick_seen[wid];
    if (delta == 0) return; /* every loop iteration comes here: keep it cheap */
    worker_preempt_tick_seen[wid] = global;

    /* Bounds IO latency while every worker is busy. */
    (void)ty_io_poll();

    /* Each tick costs one budget unit.  When the budget is exhausted the
     * coroutine is marked preemption-eligible and yields cooperatively. */
    if (delta >= (uint32_t)worker_preempt_budget[wid]) {
        worker_preempt_budget[wid] = PREEMPT_BUDGET; /* reset for next coroutine */
        TY_DEBUG("[sched] safepoint:preempt worker=%d coro=%p\n",
            wid, (void*)w->current);
        atomic_store_explicit(&w->preempt_flag, 1, memory_order_relaxed);
        ty_yield();
        atomic_store_explicit(&w->preempt_flag, 0, memory_order_relaxed);
    } else {
        worker_preempt_budget[wid] -= (int)delta;
    }
}

/* ── worker run / loop ───────────────────────────────────────────────────── */

TY_NO_ASAN
static void worker_resume_coro(Worker* w, TyCoro* co) {
    idle_leave(w);
    w->current = co;
    atomic_store_explicit(&w->in_coro, 1, memory_order_release);
    coro_state_store(co, CORO_RUNNING, "resume");
    /* each coroutine starts with a fresh preemption budget. */
    worker_preempt_budget[w->id]    = PREEMPT_BUDGET;
    worker_preempt_tick_seen[w->id] =
        atomic_load_explicit(&ty_preempt_tick, memory_order_relaxed);

    ctx_switch(&w->sched_ctx, &co->ctx, 0);

    w->current = NULL;
    atomic_store_explicit(&w->in_coro, 0, memory_order_release);
    if (co->fn == NULL) {
        coro_free(co);
        return;
    }

    /* co's context is saved, so other threads may have it now. Once either
     * branch below publishes it, another worker can resume and even free it:
     * do not touch co after this block. */
    CoroState seen = CORO_PARKING;
    if (!atomic_compare_exchange_strong_explicit(&co->state, &seen, CORO_BLOCKED,
            memory_order_acq_rel, memory_order_acquire)) {
        /* Yielded, or woken before it finished parking. Global queue, not our
         * own deque: that is LIFO and would hand a yielder straight back. */
        if (seen == CORO_RUNNABLE) global_queue_push(co); /* idle_leave() tells the others */
        else coro_report_invalid_transition(co, seen, CORO_BLOCKED, "park", w);
    }

    /* If the coroutine we just ran parked itself via
     * ty_io_park_coro_deferred(), its (be, op) is waiting for us here.
     * Fire the real kernel submit now — co->ctx was just captured by
     * the ty_ctx_swap() above, so co is now genuinely safe to be woken
     * and resumed by any worker. Submitting any earlier (from inside
     * the coroutine's own stack, before this swap) is the bug that
     * dropped the phase2 backpressure test's final chunk: a fast
     * completion (io_uring against already-buffered loopback data can
     * complete in microseconds) could wake and resume the coroutine on
     * a different worker while this thread was still physically
     * executing on its stack — two OS threads running the same
     * coroutine concurrently. */
    if (w->pending_submit_op) {
        TyIoBackend* be = w->pending_submit_be;
        TyIoOp* op = w->pending_submit_op;
        TY_DEBUG("[sched] deferred: submitting pending op worker=%d op=%p type=%d coro=%p\n",
            w->id, (void*)op, op->type, (void*)op->coro);
        w->pending_submit_be = NULL;
        w->pending_submit_op = NULL;
        int rc = be->submit(be, op);
        if (rc < 0) {
            /* Nothing was queued with the kernel, so nothing will ever
             * wake this coroutine on its own. Deliver the failure
             * through the same wake+result path a real completion
             * would use, rather than leaking a coroutine parked
             * forever with no rescuer. */
             TY_DEBUG("[sched] deferred: submit failed rc=%d, waking coro=%p\n", rc, (void*)op->coro);
            ty_io_wake_coro(op->coro, (int64_t)rc);
        }
    }
}

/* Each worker's scheduler loop runs on its own scheduler stack. */
static void worker_sched_loop(uint32_t hi, uint32_t lo) {
    uintptr_t ptr = ((uintptr_t)hi << 32) | (uintptr_t)lo;
    Worker* w = (Worker*)ptr;
    ctx_entered(&worker_host_ctx[w->id]);
    atomic_store_explicit(&w->last_phase, WORKER_PHASE_LOOP, memory_order_release);
    TY_DEBUG("[sched] worker:loop_start id=%d\n", w->id);

    for (;;) {
        atomic_store_explicit(&w->preempt_flag, 0, memory_order_relaxed);
        atomic_store_explicit(
            &w->local_deque_size_snapshot,
            deque_size_snapshot(&w->deque),
            memory_order_release);

        /* On shutdown, finish our own deque and leave the rest to worker 0. */
        int down = atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire);
        TyCoro* co = down ? (TyCoro*)deque_pop(&w->deque) : sched_next_coro(w);
        if (co) {
            worker_resume_coro(w, co);
            continue;
        }
        if (down) {
            atomic_store_explicit(&w->last_phase, WORKER_PHASE_SEEN_SHUTDOWN, memory_order_release);
            TY_DEBUG("[sched] worker:seen_shutdown id=%d\n", w->id);
            break;
        }
        idle_wait(w, &sched_shutdown_flag, 1);
    }
    idle_stop_searching(w);
    idle_wake_all(); /* what we left in the global queue is for worker 0 */

    atomic_store_explicit(&w->last_phase, WORKER_PHASE_EXIT_LOOP, memory_order_release);
    TY_DEBUG("[sched] worker:exit_loop id=%d\n", w->id);
    atomic_store_explicit(&w->running, 0, memory_order_release);
    ctx_switch(&w->sched_ctx, &worker_host_ctx[w->id], 1);
}

/* Run `loop` for worker w on a dedicated scheduler stack until it switches back. */
static void run_on_sched_stack(Worker* w, void (*loop)(uint32_t, uint32_t)) {
    size_t size = 64 * 1024;
    char* stack = (char*)ty_vm_alloc(size);
    if (!stack) sched_abort("run_on_sched_stack: alloc failed");
    uintptr_t wptr = (uintptr_t)w;
    ty_ctx_init(&w->sched_ctx, stack, size, loop,
        (uint32_t)(wptr >> 32), (uint32_t)(wptr & 0xFFFFFFFFu));
    ctx_san_init(&w->sched_ctx, stack, size);
#ifdef TY_TSAN
    worker_host_ctx[w->id].tsan_fiber = __tsan_get_current_fiber();
#endif
    void* crash_stack = ty_crash_stack_new();
    ctx_switch(&worker_host_ctx[w->id], &w->sched_ctx, 0);
    ty_crash_stack_free(crash_stack);
    ctx_san_destroy(&w->sched_ctx);
    ty_vm_free(stack, size);
}

static void* worker_thread(void* arg) {
    Worker* w = (Worker*)arg;
    tl_worker = w;
    atomic_store_explicit(&w->last_phase, WORKER_PHASE_START, memory_order_release);
    TY_DEBUG("[sched] worker:start id=%d\n", w->id);

#ifdef TY_WINDOWS
    ty_ctx_init_sched(&worker_host_ctx[w->id]);
#endif

    run_on_sched_stack(w, worker_sched_loop);
    atomic_store_explicit(&w->last_phase, WORKER_PHASE_RETURN_HOST, memory_order_release);
    TY_DEBUG("[sched] worker:return_host id=%d\n", w->id);
    return NULL;
}

static void shutdown_sched_loop(uint32_t hi, uint32_t lo) {
    uintptr_t ptr = ((uintptr_t)hi << 32) | (uintptr_t)lo;
    Worker* w = (Worker*)ptr;
    ctx_entered(&worker_host_ctx[w->id]);
    TY_DEBUG("[sched] shutdown:drain_loop_start worker=%d active=%d\n", w->id,
        atomic_load_explicit(&active_coros, memory_order_relaxed));

    while (atomic_load_explicit(&active_coros, memory_order_acquire) > 0) {
        atomic_store_explicit(
            &w->local_deque_size_snapshot,
            deque_size_snapshot(&w->deque),
            memory_order_release);
        TyCoro* co = sched_next_coro(w);
        if (!co) {
            idle_wait(w, &active_coros, 0);
            continue;
        }

        TY_DEBUG("[sched] shutdown loop: active_coros=%d\n",
            atomic_load_explicit(&active_coros, memory_order_relaxed));
        TY_DEBUG("[sched] shutdown:drain_pick coro=%p state=%d fn=%p\n",
            (void*)co,
            (int)atomic_load_explicit(&co->state, memory_order_relaxed),
            (void*)co->fn);
        worker_resume_coro(w, co);
        TY_DEBUG("[sched] shutdown:after_resume active=%d\n",
            atomic_load_explicit(&active_coros, memory_order_relaxed));
    }

    /* EBR lists are reclaimed after the join: workers may still be using them. */
    TY_DEBUG("[sched] shutdown:drain_loop_done worker=%d\n", w->id);
    ctx_switch(&w->sched_ctx, &worker_host_ctx[w->id], 1);
}

static void run_sched_loop(uint32_t hi, uint32_t lo) {
    uintptr_t ptr = ((uintptr_t)hi << 32) | (uintptr_t)lo;
    Worker* w = (Worker*)ptr;

    ctx_entered(&worker_host_ctx[w->id]);

    while (atomic_load_explicit(&active_coros, memory_order_acquire) > 0) {
        atomic_store_explicit(
            &w->local_deque_size_snapshot,
            deque_size_snapshot(&w->deque),
            memory_order_release);

        TyCoro* co = sched_next_coro(w);
        if (!co) {
            idle_wait(w, &active_coros, 0);
            continue;
        }

        worker_resume_coro(w, co);
    }

    idle_leave(w); /* we may be the searcher that new work relies on */
    ctx_switch(&w->sched_ctx, &worker_host_ctx[w->id], 1);
}

void ty_sched_run(void) {
    run_on_sched_stack(&workers[0], run_sched_loop);
}

static void close_all_channels_for_shutdown(void) {
    ty_mutex_lock(&all_chans_lock);
    for (struct TyChan* ch = all_chans_head; ch; ch = ch->all_next)
        ty_chan_close(ch);
    ty_mutex_unlock(&all_chans_lock);
}

void ty_sched_shutdown(void) {
    TY_DEBUG("[sched] shutdown:start active=%d\n",
        atomic_load_explicit(&active_coros, memory_order_relaxed));
    atomic_store_explicit(&sched_shutdown_flag, 1, memory_order_seq_cst);
    idle_wake_all();
    close_all_channels_for_shutdown();
    TY_DEBUG("[sched] shutdown:enter_drain active=%d\n",
        atomic_load_explicit(&active_coros, memory_order_relaxed));

    run_on_sched_stack(&workers[0], shutdown_sched_loop);

    TY_DEBUG("[sched] shutdown:join_workers\n");
    for (int i = 1; i < num_workers; i++)
        ty_thread_join(workers[i].thread);

    /* Shutdown per-worker IO backends. */
    for (int i = 0; i < num_workers; i++) {
        if (workers[i].io_backend) {
#if defined(_WIN32)
            ty_iocp_backend_destroy((TyIocpBackend*)workers[i].io_backend);
#elif defined(__APPLE__)
            ty_kq_backend_destroy((TyKqBackend*)workers[i].io_backend);
#elif defined(__linux__)
            ty_uring_backend_destroy((TyUringBackend*)workers[i].io_backend);
#endif
            workers[i].io_backend = NULL;
        }
    }

    /* Close all per-worker fds. */
    for (int i = 0; i < num_workers; i++) {
        ty_fdset_close_all(&workers[i].fd_set);
        ty_fdset_destroy(&workers[i].fd_set);
    }

    ebr_force_reclaim_all();
    ty_preempt_stop();
    TY_DEBUG("[sched] shutdown:done active=%d spawned=%ld freed=%ld blocked=%ld woken=%ld deque_retired=%ld deque_reclaimed=%ld ebr_epoch_advance=%ld\n",
        atomic_load_explicit(&active_coros, memory_order_relaxed),
        atomic_load_explicit(&dbg_spawned, memory_order_relaxed),
        atomic_load_explicit(&dbg_freed, memory_order_relaxed),
        atomic_load_explicit(&dbg_blocked, memory_order_relaxed),
        atomic_load_explicit(&dbg_woken, memory_order_relaxed),
        atomic_load_explicit(&dbg_deque_retired, memory_order_relaxed),
        atomic_load_explicit(&dbg_deque_reclaimed, memory_order_relaxed),
        atomic_load_explicit(&dbg_ebr_epoch_advance, memory_order_relaxed));
}

/* ══════════════════════════════════════════════════════════════════════════
 *  Public API
 * ══════════════════════════════════════════════════════════════════════════ */

void ty_sched_init(void) {
    atomic_init(&sched_shutdown_flag, 0);
    atomic_init(&active_coros, 0);
    atomic_init(&ty_preempt_tick, 0);
    atomic_init(&dbg_spawned, 0);
    atomic_init(&dbg_freed, 0);
    atomic_init(&dbg_blocked, 0);
    atomic_init(&dbg_woken, 0);
    atomic_init(&dbg_deque_retired, 0);
    atomic_init(&dbg_deque_reclaimed, 0);
    atomic_init(&dbg_ebr_epoch_advance, 0);
    atomic_init(&ebr_global_epoch, 1);
    ty_mutex_init(&global_queue.lock);
    global_queue.head = NULL;
    global_queue.tail = NULL;
    ty_mutex_init(&blocks_lock);
    ty_mutex_init(&all_chans_lock);
    all_chans_head = NULL;

    num_workers = ty_cpu_count();
    const char* env_workers = getenv("TY_WORKERS"); /* like GOMAXPROCS */
    if (env_workers) num_workers = atoi(env_workers);
    if (num_workers > MAX_WORKERS) num_workers = MAX_WORKERS;
    if (num_workers < 1) num_workers = 1;

    for (int i = 0; i < EBR_SLOT_COUNT; i++) {
        atomic_init(&ebr_announced_epoch[i], 0);
        atomic_init(&ebr_active[i], 0);
        ebr_retired[i] = NULL;
        ebr_retired_count[i] = 0;
    }

    ty_crash_install(report_stack_overflow);
    ty_preempt_install(preempt_tick, SIGPROF_HZ);

    // main thread
    workers[0].id = 0;
    deque_init(&workers[0].deque);
    atomic_init(&workers[0].preempt_flag, 0);
    atomic_init(&workers[0].running, 1);
    atomic_init(&workers[0].last_phase, WORKER_PHASE_INIT);
    atomic_init(&workers[0].in_coro, 0);
    atomic_init(&workers[0].local_deque_size_snapshot, 0);
    workers[0].current = NULL;
    workers[0].searching = 0;
    ty_fdset_init(&workers[0].fd_set);
    worker_preempt_budget[0]   = PREEMPT_BUDGET;
    worker_preempt_tick_seen[0] = 0;
    TY_DEBUG("[sched] worker:start id=0\n");

    for (int i = 1; i < num_workers; i++) {
        workers[i].id = i;
        deque_init(&workers[i].deque);
        atomic_init(&workers[i].preempt_flag, 0);
        atomic_init(&workers[i].running, 1);
        atomic_init(&workers[i].last_phase, WORKER_PHASE_INIT);
        atomic_init(&workers[i].in_coro, 0);
        atomic_init(&workers[i].local_deque_size_snapshot, 0);
        workers[i].current = NULL;
        workers[i].searching = 0;
        ty_fdset_init(&workers[i].fd_set);
        worker_preempt_budget[i]   = PREEMPT_BUDGET;
        worker_preempt_tick_seen[i] = 0;
    }

    tl_worker = &workers[0];

    /* Initialize per-worker IO backend. Each worker gets its own platform
     * backend (IOCP on Windows, kqueue on macOS, io_uring on Linux). */
    for (int i = 0; i < num_workers; i++) {
#if defined(_WIN32)
        workers[i].io_backend = (struct TyIoBackend*)ty_iocp_backend_new();
#elif defined(__APPLE__)
        workers[i].io_backend = (struct TyIoBackend*)ty_kq_backend_new();
#elif defined(__linux__)
        workers[i].io_backend = (struct TyIoBackend*)ty_uring_backend_new();
#else
        workers[i].io_backend = NULL;
#endif
        if (!workers[i].io_backend) {
            TY_DEBUG("[sched] warning: IO backend alloc failed for worker %d\n", i);
        }
    }
#ifdef TY_WINDOWS
    ty_ctx_init_sched(&worker_host_ctx[0]);
#endif

    idle_init(workers[0].io_backend);

    /* Last: a worker reads its peers' deques and its backend immediately. */
    for (int i = 1; i < num_workers; i++)
        if (!ty_thread_create(&workers[i].thread, worker_thread, &workers[i]))
            sched_abort("ty_sched_init: thread_create failed");
}

TyCoro* ty_spawn_closure(SlabArena* parent_arena,
                         void (*fn)(void*, void*),
                         void* closure, size_t closure_size, TyCopyFn copy)
{
    (void)parent_arena;
    TyCoro* co = coro_new(fn, NULL);   /* arg=NULL for now */

    /* Copy the closure into the child's own arena before it runs.
     * The child's arena is freshly allocated in coro_new and will
     * only be freed when the child itself exits, so this is safe
     * regardless of when the parent dies.
     *
     * slab_alloc_sized, not slab_alloc(arena, size_to_class(...)):
     * size_to_class collapses everything above 1024 bytes into one
     * sentinel class, and slab_alloc always services that with a fixed
     * 2048-byte allocation regardless of the real closure_size — any
     * closure over ~2048 bytes would silently overflow here. Same bug
     * class as the ty_net.c socket-read buffer overflow. */
    void* child_copy = slab_alloc_sized(co->arena, (int64_t)closure_size);
    memcpy(child_copy, closure, closure_size);
    if (copy) copy(co->arena, child_copy); /* and all it points to */
    co->arg = child_copy;

    atomic_fetch_add_explicit(&dbg_spawned, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&active_coros, 1, memory_order_relaxed);
    TY_DEBUG("[sched] spawn coro=%p active=%d\n", (void*)co,
        atomic_load_explicit(&active_coros, memory_order_relaxed));
    sched_push(co);
    return co;
}

TyCoro* ty_spawn(SlabArena* arena, void (*fn)(void*, void*), void* arg) {
    (void)arena;
    TyCoro* co = coro_new(fn, arg);
    atomic_fetch_add_explicit(&dbg_spawned, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&active_coros, 1, memory_order_relaxed);
    TY_DEBUG("[sched] spawn coro=%p active=%d\n", (void*)co,
        atomic_load_explicit(&active_coros, memory_order_relaxed));
    sched_push(co);
    return co;
}

void ty_yield(void) {
    Worker* w = current_worker();
    if (!w || !w->current) {
        /* If called from the main thread, help out and be cooperative.
         * We sleep a bit to not hog the CPU so real workers can run. */
        ty_sleep_ns(1000000); /* 1 ms */
        return;
    }
    TyCoro* co = w->current;
    coro_state_store(co, CORO_RUNNABLE, "yield"); /* enqueued by worker_resume_coro */
    ctx_switch(&co->ctx, &w->sched_ctx, 0);
}

static void coro_lock(TyCoro* co) {
    int zero;
    do {
        zero = 0;
    } while (!atomic_compare_exchange_weak_explicit(
        &co->waiters_lock, &zero, 1,
        memory_order_acquire, memory_order_relaxed));
}
static void coro_unlock(TyCoro* co) {
    atomic_store_explicit(&co->waiters_lock, 0, memory_order_release);
}

void ty_await(SlabArena* arena, TyCoro* target) {
    (void)arena;
    if (!target) return;
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) return;

    coro_lock(target);
    if (atomic_load_explicit(&target->state, memory_order_acquire) == CORO_DONE) {
        coro_unlock(target);
        return;
    }
    me->waiter_next = atomic_load_explicit(&target->waiters, memory_order_relaxed);
    atomic_store_explicit(&target->waiters, me, memory_order_relaxed);
    coro_state_store(me, CORO_PARKING, "await_park");
    atomic_fetch_add_explicit(&dbg_blocked, 1, memory_order_relaxed);
    coro_unlock(target);

    ctx_switch(&me->ctx, &w->sched_ctx, 0);
}

void ty_coro_set_blocked(void) {
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) return;
    coro_state_store(me, CORO_PARKING, "io_pre_submit");
}

/* Undo counterpart to ty_coro_set_blocked(), for callers that
 * pre-emptively mark PARKING before a submit call that can then fail.
 * If submit fails, nothing was queued with the kernel/backend, so
 * nothing will ever wake this coroutine back up — it must go back to
 * RUNNING (matching its actual state — still executing, right here)
 * rather than park with no rescuer. */
void ty_coro_set_running(void) {
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) return;
    coro_state_store(me, CORO_RUNNING, "io_submit_failed_unblock");
}

/* Arms a deferred IO submit and parks the current coroutine.
 *
 * Callers that need to hand an op to a kernel-async backend (io_uring,
 * IOCP, kqueue) MUST NOT call be->submit() themselves before parking —
 * see worker_resume_coro()'s comment for the full race that creates.
 * Call ty_coro_set_blocked() first (as before), then this instead of
 * submitting directly: it stashes (be, op) on the current worker and
 * yields. The actual submit happens from worker_resume_coro(), safely
 * after this coroutine's context has been captured by its own
 * ty_ctx_swap() — so no completion can possibly race a resume ahead of
 * that swap, because the op hasn't been handed to the kernel yet.
 *
 * `op` must remain valid (and unwritten by anyone else) until the
 * deferred submit fires and a result comes back — true here because it
 * lives on this coroutine's own stack, which stays untouched while
 * parked, same lifetime guarantee the direct-submit path always relied
 * on (see ty_io_uring.c's uring_submit_op comment on user_data).
 */
void ty_io_park_coro_deferred(SlabArena* arena, struct TyIoBackend* be, TyIoOp* op) {
    (void)arena;
    Worker* w = current_worker();
    if (!w) {
        /* No worker context (bare-main call) — nothing to defer onto.
         * Fall back to the old, narrower-window behavior rather than
         * silently dropping the op; bare-main callers aren't part of
         * the M:N work-stealing pool this race depends on anyway. */
        TY_DEBUG("[sched] deferred: no worker, submitting directly op=%p coro=%p\n", (void*)op, (void*)op->coro);
        be->submit(be, op);
        ty_coro_block_and_yield();
        return;
    }
    if (w->pending_submit_op) {
        TY_DEBUG("[sched] ERROR: pending_submit overwrite worker=%d old_op=%p new_op=%p coro=%p\n",
            w->id, (void*)w->pending_submit_op, (void*)op, (void*)op->coro);
        assert(!"pending deferred IO submit overwrite");
    }
    TY_DEBUG("[sched] deferred: setting pending_submit worker=%d op=%p type=%d coro=%p\n",
        w->id, (void*)op, op->type, (void*)op->coro);
    w->pending_submit_be = be;
    w->pending_submit_op = op;
    ty_coro_block_and_yield();
}

void ty_coro_exit(void) {
    Worker* w = current_worker();
    TyCoro* co = w ? w->current : NULL;
    if (!co) return;

    /* NOTE: active_coros is decremented in coro_free(), not here.
     * Decrementing here caused premature shutdown when blocked coroutines
     * (CORO_BLOCKED on a channel recv) were still alive. */
    CoroState cur = atomic_load_explicit(&co->state, memory_order_acquire);
    if (cur == CORO_RUNNING) {
        coro_state_store(co, CORO_DONE, "coro_exit");
    } else if (cur == CORO_RUNNABLE) {
        TY_DEBUG("[sched] coro_exit race: coro=%p was RUNNABLE (already woken?), skipping state transition\n", (void*)co);
    } else if (cur != CORO_DONE) {
        coro_state_store(co, CORO_DONE, "coro_exit");
    }

    TY_DEBUG("[sched] coro_exit coro=%p active=%d (decrements at coro_free)\n",
        (void*)co, atomic_load_explicit(&active_coros, memory_order_relaxed));

    coro_lock(co);
    TyCoro* waiter = atomic_load_explicit(&co->waiters, memory_order_relaxed);
    atomic_store_explicit(&co->waiters, NULL, memory_order_relaxed);
    coro_unlock(co);
    while (waiter) {
        TyCoro* next = waiter->waiter_next;
        sched_enqueue_wake(waiter);
        waiter = next;
    }

    co->fn = NULL; /* sentinel for coro_free in worker_resume_coro */
    ctx_switch(&co->ctx, &w->sched_ctx, 1);
    TY_TRAP(); /* unreachable */
}

SlabArena* ty_current_arena(void) {
    TyCoro* co = current_coro();
    if (co) return co->arena;
    static SlabArena* main_arena = NULL;
    if (!main_arena) main_arena = slab_arena_new();
    return main_arena;
}

/* ══════════════════════════════════════════════════════════════════════════
 *  Channel
 * ══════════════════════════════════════════════════════════════════════════ */

static size_t msg_value_size(struct TyChan* ch) { return ch->elem_size - sizeof(SlabArena*); }

struct TyChan* ty_chan_new(size_t elem_size, size_t cap) {
    /* calloc, not ty_vm_alloc: that rounds each part up to a page. */
    struct TyChan* ch = (struct TyChan*)calloc(1, sizeof(struct TyChan));
    if (!ch) sched_abort("ty_chan_new: alloc failed");
    ty_mutex_init(&ch->lock);
    ch->elem_size = elem_size;
    ch->cap = cap;
    ch->len = ch->head = ch->tail = 0;
    ch->send_q = ch->recv_q = NULL;
    ch->send_tail = ch->recv_tail = NULL;
    ch->closed = 0;
    atomic_init(&ch->refs, 1);
    atomic_init(&ch->holds, CHAN_HOLDS_NOTHING);
    ch->buf = NULL;
    if (cap > 0) {
        ch->buf = (char*)calloc(cap, elem_size);
        if (!ch->buf)
            sched_abort("ty_chan_new: alloc buf failed");
    }

    ty_mutex_lock(&all_chans_lock);
    ch->all_next = all_chans_head;
    ch->all_link = &all_chans_head;
    if (ch->all_next) ch->all_next->all_link = &ch->all_next;
    all_chans_head = ch;
    ty_mutex_unlock(&all_chans_lock);
    return ch;
}

static void msg_free(struct TyChan* ch, const void* elem) {
    int holds = atomic_load_explicit(&ch->holds, memory_order_relaxed);
    if (holds == CHAN_HOLDS_BUFS) {
        Buf* b = *(Buf* const*)elem;
        free(b->data);
        free(b);
    } else if (holds == CHAN_HOLDS_ARENAS) {
        SlabArena* mem;
        memcpy(&mem, (const char*)elem + msg_value_size(ch), sizeof(mem));
        slab_arena_free(mem);
    }
}

/* Nobody can reach the channel any more, so nobody is waiting on it either. */
static void chan_free(struct TyChan* ch) {
    for (; ch->len > 0; ch->len--) {
        msg_free(ch, ch->buf + ch->head * ch->elem_size);
        ch->head = (ch->head + 1) % ch->cap;
    }
    ty_mutex_destroy(&ch->lock);
    free(ch->buf);
    free(ch);
}

void ty_chan_retain(struct TyChan* ch) {
    atomic_fetch_add_explicit(&ch->refs, 1, memory_order_relaxed);
}

/* An unread message can hold the last use of another channel, and so on for any
 * number of channels. Free those one after another, not inside each other. */
void ty_chan_release(struct TyChan* ch) {
    static TY_THREAD_LOCAL struct TyChan* pending;
    static TY_THREAD_LOCAL int freeing;
    if (atomic_fetch_sub_explicit(&ch->refs, 1, memory_order_acq_rel) != 1) return;

    ty_mutex_lock(&all_chans_lock); /* waits while shutdown walks the list */
    *ch->all_link = ch->all_next;
    if (ch->all_next) ch->all_next->all_link = ch->all_link;
    ty_mutex_unlock(&all_chans_lock);

    ch->all_next = pending;
    pending = ch;
    if (freeing) return;
    freeing = 1;
    while ((ch = pending)) {
        pending = ch->all_next;
        chan_free(ch);
    }
    freeing = 0;
}

static void release_chan(void* ch) { ty_chan_release((struct TyChan*)ch); }

struct TyChan* ty_chan_new_in(SlabArena* owner, size_t elem_size, size_t cap) {
    struct TyChan* ch = ty_chan_new(elem_size, cap);
    slab_arena_on_free(owner, release_chan, ch);
    return ch;
}

void ty_copy_chan(SlabArena* arena, void* slot) {
    struct TyChan* ch = *(struct TyChan**)slot;
    if (!ch || slab_arena_keep(arena, ch)) return;
    ty_chan_retain(ch);
    slab_arena_on_free(arena, release_chan, ch);
}

void ty_chan_drop(SlabArena* arena, struct TyChan* ch) {
    if (slab_arena_cancel(arena, release_chan, ch)) ty_chan_release(ch);
}

/* Park the current coroutine at the back of `queue`. Called with ch->lock held;
 * releases it. Returns 1 if a peer completed the transfer, 0 if closed. */
static int chan_park(struct TyChan* ch, WaitNode** queue, WaitNode** tail, void* elem) {
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) sched_abort("chan_park: not in a coroutine");

    /* During shutdown nobody is left to wake us, so do not park. */
    if (atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) {
        ty_mutex_unlock(&ch->lock);
        ty_coro_exit();
    }

    /* On our own stack: it stays put while we are parked, and a waker never
     * touches the node after waking us. */
    WaitNode node = { me, elem, NULL, 0 };
    if (*queue) (*tail)->next = &node;
    else        *queue = &node;
    *tail = &node;

    coro_state_store(me, CORO_PARKING, "chan_park");
    atomic_fetch_add_explicit(&dbg_blocked, 1, memory_order_relaxed);
    ty_mutex_unlock(&ch->lock);

    ctx_switch(&me->ctx, &w->sched_ctx, 0);
    return node.ok;
}

/* Hand *elem to a waiting receiver or put it in the buffer. Called with ch->lock
 * held. Returns 1 if done, 0 if there is no room; *wake is the task to wake
 * once the lock is released. */
static int chan_put(struct TyChan* ch, const void* elem, TyCoro** wake) {
    *wake = NULL;
    if (ch->recv_q) {
        WaitNode* r = ch->recv_q;
        ch->recv_q = r->next;
        memcpy(r->elem, elem, ch->elem_size);
        r->ok = 1;
        *wake = r->coro;
        return 1;
    }
    if (ch->len == ch->cap) return 0;
    memcpy(ch->buf + ch->tail * ch->elem_size, elem, ch->elem_size);
    ch->tail = (ch->tail + 1) % ch->cap;
    ch->len++;
    return 1;
}

/* The reverse: take the oldest element, and let a waiting sender move up.
 * Returns 1 if received, 0 if empty, -1 if closed and drained. */
static int chan_take(struct TyChan* ch, void* out, TyCoro** wake) {
    WaitNode* s = ch->send_q;
    *wake = NULL;
    if (ch->len == 0 && !s) {
        if (!ch->closed) return 0;
        memset(out, 0, ch->elem_size);
        return -1;
    }
    void* free_slot = out; /* unbuffered: straight from the sender */
    if (ch->len > 0) {
        free_slot = ch->buf + ch->head * ch->elem_size;
        memcpy(out, free_slot, ch->elem_size);
        ch->head = (ch->head + 1) % ch->cap;
        ch->len--;
    }
    if (s) {
        ch->send_q = s->next;
        memcpy(free_slot, s->elem, ch->elem_size);
        s->ok = 1;
        *wake = s->coro;
        if (ch->cap > 0) { /* the buffer was full, so the slot just freed is the tail */
            ch->tail = (ch->tail + 1) % ch->cap;
            ch->len++;
        }
    }
    return 1;
}

int ty_chan_send_open(struct SlabArena* arena, struct TyChan* ch, void* elem) {
    (void)arena;
    TyCoro* wake;
    for (;;) {
        ty_mutex_lock(&ch->lock);
        if (ch->closed) {
            ty_mutex_unlock(&ch->lock);
            return 0;
        }
        if (chan_put(ch, elem, &wake)) {
            ty_mutex_unlock(&ch->lock);
            if (wake) sched_enqueue_wake(wake);
            return 1;
        }
        if (current_coro()) return chan_park(ch, &ch->send_q, &ch->send_tail, elem) ? 1 : -1;
        ty_mutex_unlock(&ch->lock);
        ty_sleep_ns(1000); /* a plain thread cannot park */
    }
}

int ty_chan_send(struct SlabArena* arena, struct TyChan* ch, void* elem) {
    return ty_chan_send_open(arena, ch, elem) == 1;
}

/* The return value is the only way to tell a real zero from a closed channel. */
int ty_chan_try_send(struct SlabArena* arena, struct TyChan* ch, void* elem) {
    (void)arena;
    TyCoro* wake = NULL;
    ty_mutex_lock(&ch->lock);
    int sent = ch->closed ? -1 : chan_put(ch, elem, &wake);
    ty_mutex_unlock(&ch->lock);
    if (wake) sched_enqueue_wake(wake);
    return sent;
}

int ty_chan_recv(struct SlabArena* arena, struct TyChan* ch, void* out) {
    (void)arena;
    TyCoro* wake;
    for (;;) {
        ty_mutex_lock(&ch->lock);
        int got = chan_take(ch, out, &wake);
        /* Once parked, do not re-check ch->closed: the sender may have delivered
         * our value and closed right after, and that must not read as EOF. */
        if (got == 0 && current_coro())
            return chan_park(ch, &ch->recv_q, &ch->recv_tail, out) ? 1 : -1;
        ty_mutex_unlock(&ch->lock);
        if (wake) sched_enqueue_wake(wake);
        if (got) return got;
        ty_sleep_ns(1000); /* a plain thread cannot park */
    }
}

int ty_chan_try_recv(struct SlabArena* arena, struct TyChan* ch, void* out) {
    (void)arena;
    TyCoro* wake;
    ty_mutex_lock(&ch->lock);
    int got = chan_take(ch, out, &wake);
    ty_mutex_unlock(&ch->lock);
    if (wake) sched_enqueue_wake(wake);
    return got;
}

/* ── values that point into task memory ───────────────────────────────────────
 *
 * The sender may finish before the value is received, so the message owns its
 * memory: each element is followed by a small arena that holds everything it
 * points to. The receiver copies the value out and frees that arena.
 *
 * chan<Buf> has no trailer. Its elements are malloc'd Bufs. */

typedef int (*ChanSendFn)(SlabArena*, struct TyChan*, void*);

/* `elem` holds memory for the receiver; free it if there will be none. */
static int send_msg(SlabArena* arena, struct TyChan* ch, void* elem, TyChanHolds holds, ChanSendFn send) {
    atomic_store_explicit(&ch->holds, holds, memory_order_relaxed);
    int sent = send(arena, ch, elem);
    if (sent != 1) msg_free(ch, elem);
    return sent;
}

static int chan_send_copy(SlabArena* arena, struct TyChan* ch, void* elem, TyCopyFn copy, ChanSendFn send) {
    if (copy == ty_copy_buf) {
        Buf* b = *(Buf**)elem;
        Buf* h = ty_buf_new_heap(b->len);
        if (!h) sched_abort("ty_chan_send_copy: out of memory");
        memcpy(h->data, b->data, (size_t)b->len);
        h->len = b->len;
        h->data[h->len] = '\0';
        return send_msg(arena, ch, &h, CHAN_HOLDS_BUFS, send);
    }
    size_t size = msg_value_size(ch);
    SlabArena* mem = slab_arena_new_small();
    char* msg = (char*)slab_alloc_sized(mem, (int64_t)ch->elem_size);
    memcpy(msg, elem, size);
    copy(mem, msg);
    memcpy(msg + size, &mem, sizeof(mem));
    return send_msg(arena, ch, msg, CHAN_HOLDS_ARENAS, send); /* the receiver may already have freed mem */
}

int ty_chan_send_copy(SlabArena* arena, struct TyChan* ch, void* elem, TyCopyFn copy) {
    return chan_send_copy(arena, ch, elem, copy, ty_chan_send);
}

int ty_chan_try_send_copy(SlabArena* arena, struct TyChan* ch, void* elem, TyCopyFn copy) {
    return chan_send_copy(arena, ch, elem, copy, ty_chan_try_send);
}

static int chan_recv_copy(SlabArena* arena, struct TyChan* ch, void* out, TyCopyFn copy,
    int (*recv)(SlabArena*, struct TyChan*, void*)) {
    if (copy == ty_copy_buf) {
        int got = recv(arena, ch, out);
        if (got == 1) {
            Buf* h = *(Buf**)out;
            ty_copy_buf(arena, out);
            free(h->data);
            free(h);
        }
        return got;
    }
    char* msg = (char*)slab_alloc_sized(arena, (int64_t)ch->elem_size);
    int got = recv(arena, ch, msg);
    if (got == 1) {
        size_t size = msg_value_size(ch);
        SlabArena* mem;
        memcpy(out, msg, size);
        memcpy(&mem, msg + size, sizeof(mem));
        copy(arena, out);
        slab_arena_free(mem);
    }
    slab_free(arena, msg, size_to_class(ch->elem_size));
    return got;
}

int ty_chan_recv_copy(SlabArena* arena, struct TyChan* ch, void* out, TyCopyFn copy) {
    return chan_recv_copy(arena, ch, out, copy, ty_chan_recv);
}

int ty_chan_try_recv_copy(SlabArena* arena, struct TyChan* ch, void* out, TyCopyFn copy) {
    return chan_recv_copy(arena, ch, out, copy, ty_chan_try_recv);
}

void ty_chan_close(struct TyChan* ch) {
    ty_mutex_lock(&ch->lock);
    ch->closed = 1;
    WaitNode* r = ch->recv_q;
    ch->recv_q = NULL;
    WaitNode* s = ch->send_q;
    ch->send_q = NULL;
    ty_mutex_unlock(&ch->lock);
    while (r) {
        WaitNode* next = r->next;
        memset(r->elem, 0, ch->elem_size);
        sched_enqueue_wake(r->coro);
        r = next;
    }
    while (s) {
        WaitNode* next = s->next;
        sched_enqueue_wake(s->coro);
        s = next;
    }
}

void ty_coro_block_and_yield(void) {
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) return;
    if (atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) {
        TY_DEBUG("[sched] shutdown:block_and_yield worker=%d coro=%p state=%d active=%d\n",
            w->id,
            (void*)me,
            (int)atomic_load_explicit(&me->state, memory_order_relaxed),
            atomic_load_explicit(&active_coros, memory_order_relaxed));
    }
    /* IO callers already set PARKING, and may already have been woken. */
    if (atomic_load_explicit(&me->state, memory_order_acquire) == CORO_RUNNING)
        coro_state_store(me, CORO_PARKING, "block_and_yield");
    atomic_fetch_add_explicit(&dbg_blocked, 1, memory_order_relaxed);
    ctx_switch(&me->ctx, &w->sched_ctx, 0);
}

void* ty_current_coro_raw(void) {
    return (void*)current_coro();
}

Worker* ty_current_worker_ptr(void) {
    return current_worker();
}

/* ── TyFdSet helpers ────────────────────────────────────────────────────── */

void ty_fdset_init(TyFdSet* set) {
    set->len = 0;
    set->cap = TY_FDSET_INIT_CAP;
    set->fds = (ty_fd_t*)malloc(sizeof(ty_fd_t) * set->cap);
    ty_mutex_init(&set->lock);
}

void ty_fdset_destroy(TyFdSet* set) {
    free(set->fds);
    set->fds = NULL;
    ty_mutex_destroy(&set->lock);
}

void ty_fdset_add(TyFdSet* set, ty_fd_t fd) {
    ty_mutex_lock(&set->lock);
    if (set->len >= set->cap) {
        set->cap *= 2;
        set->fds = (ty_fd_t*)realloc(set->fds, sizeof(ty_fd_t) * set->cap);
    }
    set->fds[set->len++] = fd;
    ty_mutex_unlock(&set->lock);
}

int ty_fdset_remove(TyFdSet* set, ty_fd_t fd) {
    ty_mutex_lock(&set->lock);
    for (size_t i = 0; i < set->len; i++) {
        if (set->fds[i] == fd) {
            set->fds[i] = set->fds[set->len - 1];
            set->len--;
            ty_mutex_unlock(&set->lock);
            return 1;
        }
    }
    ty_mutex_unlock(&set->lock);
    return 0;
}

void ty_fdset_close_all(TyFdSet* set) {
    ty_mutex_lock(&set->lock);
    for (size_t i = 0; i < set->len; i++) {
        ty_fd_close(set->fds[i]);
    }
    set->len = 0;
    ty_mutex_unlock(&set->lock);
}
