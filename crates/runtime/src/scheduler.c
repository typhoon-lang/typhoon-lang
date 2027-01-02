/*
 * scheduler.c — tasks, the threads that run them, and channels
 *
 *   Workers      One OS thread per CPU, each with its own queue of tasks.
 *   WSDeque      Chase-Lev work-stealing deque (lock-free push/pop/steal).
 *   TyCoro       A task with its own 128 KB stack, see TyCtx in platform.h.
 *   SlabArena    The memory of a task (ty_mem.c).
 *   Preemption   A timer tick that compiled code and ty_safepoint() look at.
 *   Channels     A ring buffer and queues of waiting tasks.
 */

#include "scheduler.h"
#include "platform.h"
#include "atomic.h"
#include "ty_io.h"
#include "ty_mem.h"
#include "ty_io_backend.h"

#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <assert.h>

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
#define GUARD_PAGE_SIZE   ty_vm_page_size()
#define DEQUE_INITIAL_CAP 256 /* must be power of 2                  */
#define MAX_WORKERS       64
#define SIGPROF_HZ        100 /* preemption ticks per second         */
#define PREEMPT_BUDGET    2   /* safepoint ticks before forced yield  */
#define IO_BUDGET         16  /* reads and writes before forced yield */
#define SEARCH_ROUNDS     10 /* looks of the searcher before it sleeps; 60 slow Linux down */

/* ── hard abort ──────────────────────────────────────────────────────────── */

static void sched_abort(const char* msg) {
    ty_stderr_write(msg);
    TY_TRAP();
}

/* Chaos builds (-DTY_CHAOS=1) stall at the points where a race window opens. */
#if defined(TY_CHAOS) && defined(_WIN32) /* Sleep takes 1 to 16 ms there */
#  define TY_CHAOS_POINT() do { if ((ty_rand() & 15u) == 0) for (int i_ = 0; i_ < 1000; i_++) ty_cpu_relax(); } while (0)
#elif defined(TY_CHAOS)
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

/* ══════════════════════════════════════════════════════════════════════════
 *  Chase-Lev Work-Stealing Deque
 * ══════════════════════════════════════════════════════════════════════════ */

/* A thief may read a slot while the owner reuses it. The thief then loses the
 * CAS on top and drops the value, but the access itself must be atomic. */
#define DEQUE_SLOT(a, i) (&(a)->slots[(size_t)(i) & ((a)->cap - 1)])

static DequeArray* deque_array_new(size_t cap) {
    DequeArray* a = (DequeArray*)ty_vm_alloc(sizeof(DequeArray) + cap * sizeof(void*));
    if (!a) sched_abort("deque_array_new: alloc failed");
    a->cap = cap;
    return a;
}

static void deque_init(WSDeque* dq) {
    atomic_init(&dq->top, 0);
    atomic_init(&dq->bottom, 0);
    atomic_init(&dq->array, deque_array_new(DEQUE_INITIAL_CAP));
}

/* The old array is never freed, because a thief may still be reading it. All of
 * them together are smaller than the one in use. */
static DequeArray* deque_grow(WSDeque* dq, DequeArray* old, long top, long bot) {
    DequeArray* fresh = deque_array_new(old->cap * 2);
    for (long i = top; i < bot; i++)
        atomic_store_explicit(DEQUE_SLOT(fresh, i),
            atomic_load_explicit(DEQUE_SLOT(old, i), memory_order_relaxed),
            memory_order_relaxed);
    atomic_store_explicit(&dq->array, fresh, memory_order_release);
    return fresh;
}

static void deque_push(WSDeque* dq, void* item) {
    long bot = atomic_load_explicit(&dq->bottom, memory_order_relaxed);
    long top = atomic_load_explicit(&dq->top, memory_order_acquire);
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_relaxed);
    if ((size_t)(bot - top) >= a->cap - 1) a = deque_grow(dq, a, top, bot);
    atomic_store_explicit(DEQUE_SLOT(a, bot), item, memory_order_relaxed);
    atomic_thread_fence(memory_order_release);
    /* seq_cst so stealers on other cores see the updated bottom immediately */
    atomic_store_explicit(&dq->bottom, bot + 1, memory_order_seq_cst);
}

static void* deque_pop(WSDeque* dq) {
    long bot = atomic_load_explicit(&dq->bottom, memory_order_relaxed) - 1;
    atomic_store_explicit(&dq->bottom, bot, memory_order_release);
    atomic_thread_fence(memory_order_seq_cst);
    /* seq_cst, to pair with the CAS of a thief: an older top would give the same
     * element to both. */
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    if (top > bot) {
        atomic_store_explicit(&dq->bottom, bot + 1, memory_order_relaxed);
        return NULL;
    }
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_relaxed);
    void* item = atomic_load_explicit(DEQUE_SLOT(a, bot), memory_order_relaxed);
    if (top == bot) {
        long expected = top;
        if (!atomic_compare_exchange_strong_explicit(
                &dq->top, &expected, top + 1,
                memory_order_seq_cst, memory_order_relaxed))
            item = NULL;
        atomic_store_explicit(&dq->bottom, bot + 1, memory_order_relaxed);
    }
    return item;
}

static void* deque_steal(WSDeque* dq) {
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    long bot = atomic_load_explicit(&dq->bottom, memory_order_acquire);
    if (top >= bot) return NULL;
    DequeArray* a = atomic_load_explicit(&dq->array, memory_order_acquire);
    void* item = atomic_load_explicit(DEQUE_SLOT(a, top), memory_order_relaxed);
    long expected = top;
    if (!atomic_compare_exchange_strong_explicit(
            &dq->top, &expected, top + 1,
            memory_order_seq_cst, memory_order_relaxed)) return NULL;
    return item;
}

static long deque_size(WSDeque* dq) {
    long top = atomic_load_explicit(&dq->top, memory_order_seq_cst);
    long size = atomic_load_explicit(&dq->bottom, memory_order_seq_cst) - top;
    return size > 0 ? size : 0;
}

/* ── global state ────────────────────────────────────────────────────────── */

typedef struct GlobalQueue {
    TyMutex lock;
    TyCoro* head;
    TyCoro* tail;
    _Atomic(int) count; /* mostly 0, which every worker looks at all the time */
} GlobalQueue;

static Worker workers[MAX_WORKERS];
static TY_OWN_LINE GlobalQueue global_queue;
static TY_OWN_LINE int num_workers = 0;
static _Atomic(int) sched_shutdown_flag;
static TY_OWN_LINE _Atomic(int) active_coros;
TY_OWN_LINE _Atomic(uint32_t) ty_preempt_tick; /* counts timer ticks; compiled code looks at it too */

struct Select {
    TyCoro* coro;
    Watcher* watchers;
    _Atomic(int) woken; /* whoever sets it wakes the task */
};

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

static TY_THREAD_LOCAL Worker* tl_worker = NULL;

static Worker* current_worker(void) { return tl_worker; }

Worker* ty_sched_current_worker(void) { return tl_worker; }
static TyCoro* current_coro(void) {
    Worker* w = current_worker();
    return w ? w->current : NULL;
}

static void coro_exit(void);

/* `done` is 0 when a CAS lost against another thread. */
static void coro_state_check(TyCoro* co, CoroState from, CoroState to, const char* op, int done) {
    (void)co, (void)from, (void)to, (void)op, (void)done, (void)k_coro_transition_allowed;
    TY_DEBUG("[state] op=%s coro=%p %d->%d%s\n", op, (void*)co, (int)from, (int)to, done ? "" : " lost");
    assert(k_coro_transition_allowed[from][to] && "invalid coroutine state transition");
}

static void coro_state_store(TyCoro* co, CoroState to, const char* op) {
    coro_state_check(co, atomic_load_explicit(&co->state, memory_order_acquire), to, op, 1);
    atomic_store_explicit(&co->state, to, memory_order_release);
}

static int coro_state_cas(TyCoro* co, CoroState from, CoroState to, const char* op) {
    int won = atomic_compare_exchange_strong_explicit(
        &co->state, &from, to, memory_order_acq_rel, memory_order_relaxed);
    coro_state_check(co, from, to, op, won);
    return won;
}

/* ── coroutine trampoline ────────────────────────────────────────────────── */

TY_NO_ASAN
static void coro_trampoline(uint32_t hi, uint32_t lo) {
    ctx_entered(NULL);
    ty_crash_reserve();
    uintptr_t ptr = ((uintptr_t)hi << 32) | (uintptr_t)lo;
    TyCoro* co = (TyCoro*)ptr;
    co->fn(co->arena, co->arg);
    coro_exit();
}

/* ── coroutine lifecycle ─────────────────────────────────────────────────── */

/* Tasks live in blocks of 64 slots, so that starting one is not a system call:
 *
 *   [guard page | stack | TyCoro | first part of its arena]
 *
 * The TyCoro is inside a page that the stack and the arena also use, so a small
 * task touches one page. On Windows a fiber brings its own stack, and stays with the slot.
 * A worker keeps a few slots to itself, and passes them on in batches: one worker
 * often starts the tasks that others end. What is too many for that goes back to its
 * block and the system, and a block with no tasks left is unmapped. */
#define BLOCK_SLOTS 64
#define SLOT_ARENA_SIZE (14 * 1024) /* at least: a slot is whole pages */
#ifdef TY_WINDOWS
#  define SLOT_CORO_OFFSET ((size_t)0)
#else
#  define SLOT_CORO_OFFSET (GUARD_PAGE_SIZE + CORO_STACK_SIZE + 2048)
#endif
#define SLOT_SIZE ((SLOT_CORO_OFFSET + SLOT_ARENA_SIZE + GUARD_PAGE_SIZE - 1) & ~(GUARD_PAGE_SIZE - 1))
#define SLOT_CACHE 64
#define SLOT_BATCH (SLOT_CACHE / 2)
/* shortcut: these keep the memory that their last tasks used, 16 KB for most but 72 MB
 * in all after 512 deep recursions; discard the deep ones if that is ever too much. */
#define WARM_SLOTS 512

typedef struct SlotBlock {
    struct SlotBlock* next; /* among those with a free slot */
    struct SlotBlock* prev;
    char* mem;
    int free_count;
    unsigned char free_slots[BLOCK_SLOTS];
} SlotBlock;

static TyMutex blocks_lock;
static SlotBlock* open_blocks;
static TyCoro* warm_slots[WARM_SLOTS]; /* under blocks_lock too */
static int warm_count;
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

/* With blocks_lock. The slot is poisoned. */
static TyCoro* slot_take(void) {
    if (warm_count > 0) return warm_slots[--warm_count];
    if (!open_blocks) block_link(block_new());
    SlotBlock* b = open_blocks;
    char* base = b->mem + b->free_slots[--b->free_count] * SLOT_SIZE;
    if (b->free_count == 0) block_unlink(b);
    TyCoro* co = (TyCoro*)(base + SLOT_CORO_OFFSET);
    slot_unpoison(base, SLOT_SIZE);
    co->block = b;
    co->stack_base = base;
    slot_poison(base, SLOT_SIZE);
    return co;
}

static TyCoro* slot_alloc(void) {
    Worker* w = current_worker();
    TyCoro* co;
    if (w && slot_cache[w->id].count > 0) {
        co = slot_cache[w->id].co[--slot_cache[w->id].count];
    } else {
        ty_mutex_lock(&blocks_lock);
        co = slot_take();
        /* Only warm ones: a new slot costs nothing until a task uses it. */
        while (w && warm_count > 0 && slot_cache[w->id].count < SLOT_BATCH)
            slot_cache[w->id].co[slot_cache[w->id].count++] = slot_take();
        ty_mutex_unlock(&blocks_lock);
    }
    slot_unpoison((char*)co - SLOT_CORO_OFFSET, SLOT_SIZE);
    return co;
}

static void slot_free(TyCoro* co) {
    Worker* w = current_worker();
    SlotBlock* b = co->block;
    char* base = co->stack_base;
    if (w && slot_cache[w->id].count == SLOT_CACHE) {
        ty_mutex_lock(&blocks_lock);
        while (warm_count < WARM_SLOTS && slot_cache[w->id].count > SLOT_BATCH)
            warm_slots[warm_count++] = slot_cache[w->id].co[--slot_cache[w->id].count];
        ty_mutex_unlock(&blocks_lock);
    }
    if (w && slot_cache[w->id].count < SLOT_CACHE) {
        slot_cache[w->id].co[slot_cache[w->id].count++] = co;
        slot_poison(base, SLOT_SIZE);
        return;
    }
    ty_ctx_free(&co->ctx);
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
    co->sched_next   = NULL;
    co->arena        = slab_arena_init(mem, (size_t)(end - mem));
    atomic_init(&co->io_result, 0);
    atomic_init(&co->state, CORO_RUNNABLE);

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
#ifdef _WIN32
    /* TODO: slab_arena_free() can hang here on Windows during ty_sched_shutdown(),
     * which only the C tests call. Until we know why, leak it. */
    if (!atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire))
#endif
    slab_arena_free(co->arena);
    ctx_san_destroy(&co->ctx);
    /* Stopped halfway, or perhaps in chan_park(): the next task cannot start there. */
    if (co->fn || atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) ty_ctx_free(&co->ctx);
    slot_free(co); /* from here on another thread may start a task in this slot */
    /* Here, not in coro_exit(): until now the task was still there. */
    int after = atomic_fetch_sub_explicit(&active_coros, 1, memory_order_seq_cst) - 1;
    TY_DEBUG("[sched] task ends, %d left\n", after);
    if (after == 0) idle_wake_all(); /* the main loop waits for this */
}

/* ── scheduling helpers ──────────────────────────────────────────────────── */

static void global_queue_push(TyCoro* co) {
    ty_mutex_lock(&global_queue.lock);
    co->sched_next = NULL;
    if (global_queue.tail) global_queue.tail->sched_next = co;
    else                   global_queue.head = co;
    global_queue.tail = co;
    atomic_fetch_add_explicit(&global_queue.count, 1, memory_order_seq_cst);
    ty_mutex_unlock(&global_queue.lock);
}

static int global_queue_has_work(void) {
    return atomic_load_explicit(&global_queue.count, memory_order_seq_cst) > 0;
}

static TyCoro* global_queue_pop(void) {
    if (!global_queue_has_work()) return NULL;
    ty_mutex_lock(&global_queue.lock);
    TyCoro* co = global_queue.head;
    if (co) {
        global_queue.head = co->sched_next;
        if (!global_queue.head) global_queue.tail = NULL;
        atomic_fetch_sub_explicit(&global_queue.count, 1, memory_order_seq_cst);
    }
    ty_mutex_unlock(&global_queue.lock);
    return co;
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
 * it searched is seen either way.
 *
 * A task that is alone in a queue was most likely woken by the one that runs there
 * and is about to wait, so its worker gets to it at once. The searcher leaves it for
 * some microseconds, and then takes it. Other workers leave it to the searcher, also
 * in their last look. A worker that runs out of work becomes the searcher itself if
 * there is none. tests/correctness/formal/Idle.tla has all of this. */
static TY_OWN_LINE _Atomic(int) io_waits; /* tasks that wait for I/O */

static struct TY_OWN_LINE {
    TyCondMutex lock;
    TyCond cond;
    Worker* poller;
    int sleepers, tokens;    /* waiting on cond; of those, told to wake up */
    int interrupted;         /* the poller has been told to wake up */
    TY_OWN_LINE _Atomic(int) count; /* idle workers, asleep or about to be */
    _Atomic(int) seq;
    _Atomic(int) searching;
    _Atomic(int) unpolled;   /* there is no poller */
    _Atomic(int) left;       /* how often a worker stopped being idle */
} idle;

static void idle_init(void) {
    ty_cond_mutex_init(&idle.lock);
    ty_cond_init(&idle.cond);
    idle.poller = NULL;
    idle.sleepers = idle.tokens = idle.interrupted = 0;
    atomic_init(&idle.count, 0);
    atomic_init(&idle.seq, 0);
    atomic_init(&idle.searching, 0);
    atomic_init(&idle.unpolled, 1);
    atomic_init(&idle.left, 0);
    atomic_init(&io_waits, 0);
}

/* Call with idle.lock held, and `searching` already raised for the poller. */
static void idle_interrupt_poller(void) {
    idle.interrupted = 1;
    ty_io_backend->interrupt(ty_io_backend);
}

static void idle_wake_one(void) {
    int none = 0;
    if (!atomic_compare_exchange_strong_explicit(&idle.searching, &none, 1,
            memory_order_seq_cst, memory_order_relaxed)) return;
    ty_cond_mutex_lock(&idle.lock);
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
    ty_cond_mutex_unlock(&idle.lock);
}

/* For what every idle worker must notice: shutdown, and the last coroutine. */
static void idle_wake_all(void) {
    ty_cond_mutex_lock(&idle.lock);
    /* `seq`, not tokens: a worker that wakes and sleeps again would take the
     * token of one that has not run yet. */
    atomic_fetch_add_explicit(&idle.seq, 1, memory_order_seq_cst);
    ty_cond_broadcast(&idle.cond);
    if (idle.poller && !idle.interrupted) {
        atomic_fetch_add_explicit(&idle.searching, 1, memory_order_seq_cst);
        idle_interrupt_poller();
    }
    ty_cond_mutex_unlock(&idle.lock);
}

/* Call after adding work. */
static void idle_notify(void) {
    atomic_thread_fence(memory_order_seq_cst);
    TY_CHAOS_POINT();
    if (atomic_load_explicit(&idle.count, memory_order_seq_cst) > 0 &&
        atomic_load_explicit(&idle.searching, memory_order_seq_cst) == 0)
        idle_wake_one();
}

static int any_queue_above(long size) {
    for (int i = 0; i < num_workers; i++)
        if (deque_size(&workers[i].deque) > size) return 1;
    return global_queue_has_work();
}

static int any_queue_has_work(void) { return any_queue_above(0); }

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
                  : deque_size(&w->deque) > 0 || global_queue_has_work()))
        idle_wake_one();
}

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
        for (Watcher* n = ch->watchers; n; n = n->next) receive += n == n->select->watchers;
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
    /* First whether there is a searcher: it looks at every queue after it stops. */
    int leave = atomic_load_explicit(&idle.searching, memory_order_seq_cst) > 0;
    if (atomic_load_explicit(stop, memory_order_seq_cst) != stop_at && !any_queue_above(leave)) {
        TY_CHAOS_POINT();
        if (all_tasks_wait()) report_deadlock();
        ty_cond_mutex_lock(&idle.lock);
        if (atomic_load_explicit(&idle.seq, memory_order_seq_cst) != seq) {
            /* something happened meanwhile: look again */
        } else if (!idle.poller) {
            idle.poller = w;
            atomic_store_explicit(&idle.unpolled, 0, memory_order_relaxed);
            ty_cond_mutex_unlock(&idle.lock);
            w->polling = 1;
            ty_io_backend->poll(ty_io_backend, ty_io_wake_coro, 1);
            w->polling = 0;
            ty_cond_mutex_lock(&idle.lock);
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
        ty_cond_mutex_unlock(&idle.lock);
    }
    /* In this order, and before taking work: see all_tasks_wait(). */
    atomic_fetch_sub_explicit(&idle.count, 1, memory_order_seq_cst);
    atomic_fetch_add_explicit(&idle.left, 1, memory_order_seq_cst);
}

/* A Chase-Lev deque has one producer, its owner, so only ever push onto the
 * calling worker's own deque. Threads that are not workers use the global queue. */
static void sched_push(TyCoro* co) {
    Worker* w = current_worker();
    if (w) deque_push(&w->deque, co);
    else   global_queue_push(co);
    if (w && w->polling) return; /* it runs one next, and idle_leave() sees to the rest */
    idle_notify();
}

/* Wake a parked coroutine. See the park protocol at k_coro_transition_allowed. */
static void sched_enqueue_wake(TyCoro* co) {
    TY_CHAOS_POINT();
    if (coro_state_cas(co, CORO_PARKING, CORO_RUNNABLE, "wake_early"))
        return; /* still on its stack: its worker enqueues it after the switch */
    if (!coro_state_cas(co, CORO_BLOCKED, CORO_RUNNABLE, "wake_enqueue"))
        return;
    sched_push(co);
}

void ty_io_wake_coro(void* coro, int64_t result) {
    atomic_store_explicit(&((TyCoro*)coro)->io_result, result, memory_order_release);
    sched_enqueue_wake((TyCoro*)coro);
}

static void poll_io(void) {
    if (atomic_load_explicit(&io_waits, memory_order_relaxed) > 0) (void)ty_io_poll();
}

static TyCoro* sched_next_coro(Worker* w) {
    TyCoro* co;

    /* 0. Every 64th pick, poll IO and serve the global queue first, so a busy
     *    local deque or a yield loop cannot starve either. */
    if ((++w->sched_tick & 63u) == 0) {
        poll_io();
        co = global_queue_pop();
        if (co) return co;
    }

    /* 1. Own deque — cheapest, no contention. */
    co = (TyCoro*)deque_pop(&w->deque);
    if (co) return co;

    /* 2. Global queue — yielded coroutines and external spawns. */
    co = global_queue_pop();
    if (co) return co;

    /* 3. Steal. For a task that is alone, see "idle workers". */
    int others = num_workers - 1 - atomic_load_explicit(&idle.count, memory_order_relaxed);
    int none = 0;
    if (!w->searching && others > 0 &&
        atomic_load_explicit(&idle.searching, memory_order_relaxed) == 0 &&
        atomic_compare_exchange_strong_explicit(&idle.searching, &none, 1,
            memory_order_seq_cst, memory_order_relaxed))
        w->searching = 1;
    for (int round = w->searching && others > 0 ? SEARCH_ROUNDS : 1; round > 0; round--) {
        int leave = round > 1 || !w->searching;
        for (int i = 1; i < num_workers; i++) {
            WSDeque* dq = &workers[(w->id + i) % num_workers].deque;
            if (deque_size(dq) <= leave || !(co = (TyCoro*)deque_steal(dq))) continue;
            /* Half of them, or every task would be a fight over the same queue. */
            for (long n = deque_size(dq) / 2; n > 0; n--) {
                TyCoro* more = (TyCoro*)deque_steal(dq);
                if (!more) break;
                deque_push(&w->deque, more);
            }
            return co;
        }
        if ((co = global_queue_pop())) return co;
        if (round > 1) for (int i = 0; i < 10; i++) ty_cpu_relax();
    }
    return NULL;
}

/* ── preemption ──────────────────────────────────────────────────────────── */

static void preempt_tick(void) {
    atomic_fetch_add_explicit(&ty_preempt_tick, 1, memory_order_relaxed);
}

void ty_safepoint(void) {
    Worker* w = tl_worker;
    if (!w || !w->current) return;

    uint32_t now = atomic_load_explicit(&ty_preempt_tick, memory_order_relaxed);
    uint32_t ticks = now - w->tick_seen;
    if (ticks == 0) return; /* another task may have used this tick */
    w->tick_seen = now;

    poll_io(); /* bounds IO latency while every worker is busy */

    w->ticks_used += ticks;
    if (w->ticks_used >= PREEMPT_BUDGET) ty_yield();
}

/* Before each read or write of a socket. One that always has data would otherwise keep
 * its worker until the timer says so, and the other connections wait that long. */
void ty_io_turn(void) {
    Worker* w = current_worker();
    if (++w->io_done <= IO_BUDGET) return;
    poll_io();
    ty_yield();
}

/* ── worker run / loop ───────────────────────────────────────────────────── */

TY_NO_ASAN
static void worker_resume_coro(Worker* w, TyCoro* co) {
    idle_leave(w);
    w->current = co;
    coro_state_store(co, CORO_RUNNING, "resume");
    w->ticks_used = w->io_done = 0;
    w->tick_seen = atomic_load_explicit(&ty_preempt_tick, memory_order_relaxed);

    ctx_switch(&w->sched_ctx, &co->ctx, 0);

    w->current = NULL;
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
        assert(seen == CORO_RUNNABLE);
        global_queue_push(co); /* idle_leave() tells the others */
    }

    /* It waits for this. Not submitted by the coroutine itself: the operation may
     * complete at once, and another worker would resume it while it was still
     * running here. */
    TyIoOp* op = w->pending_op;
    if (op) {
        w->pending_op = NULL;
        void* coro = op->coro;
        int rc = ty_io_submit(op);
        if (rc < 0) ty_io_wake_coro(coro, rc); /* nobody else will */
    }
}

/* Each worker's scheduler loop runs on its own scheduler stack. */
static void worker_sched_loop(uint32_t hi, uint32_t lo) {
    Worker* w = (Worker*)(((uintptr_t)hi << 32) | (uintptr_t)lo);
    ctx_entered(&w->host_ctx);
    for (;;) {
        /* On shutdown, finish our own deque and leave the rest to worker 0. */
        int down = atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire);
        TyCoro* co = down ? (TyCoro*)deque_pop(&w->deque) : sched_next_coro(w);
        if (co) worker_resume_coro(w, co);
        else if (down) break;
        else idle_wait(w, &sched_shutdown_flag, 1);
    }
    idle_stop_searching(w);
    idle_wake_all(); /* what we left in the global queue is for worker 0 */
    ctx_switch(&w->sched_ctx, &w->host_ctx, 1);
}

/* The same for worker 0, until no tasks are left. */
static void run_sched_loop(uint32_t hi, uint32_t lo) {
    Worker* w = (Worker*)(((uintptr_t)hi << 32) | (uintptr_t)lo);
    ctx_entered(&w->host_ctx);
    while (atomic_load_explicit(&active_coros, memory_order_acquire) > 0) {
        TyCoro* co = sched_next_coro(w);
        if (co) worker_resume_coro(w, co);
        else idle_wait(w, &active_coros, 0);
    }
    idle_leave(w); /* we may be the searcher that new work relies on */
    ctx_switch(&w->sched_ctx, &w->host_ctx, 1);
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
    w->host_ctx.tsan_fiber = __tsan_get_current_fiber();
#endif
    void* crash_stack = ty_crash_stack_new();
    ctx_switch(&w->host_ctx, &w->sched_ctx, 0);
    ty_crash_stack_free(crash_stack);
    ctx_san_destroy(&w->sched_ctx);
    ty_ctx_free(&w->sched_ctx);
    ty_vm_free(stack, size);
}

static void* worker_thread(void* arg) {
    Worker* w = (Worker*)arg;
    tl_worker = w;
#ifdef TY_WINDOWS
    ty_ctx_init_sched(&w->host_ctx);
#endif
    run_on_sched_stack(w, worker_sched_loop);
    return NULL;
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
    atomic_store_explicit(&sched_shutdown_flag, 1, memory_order_seq_cst);
    idle_wake_all();
    close_all_channels_for_shutdown();
    ty_sched_run();
    for (int i = 1; i < num_workers; i++) ty_thread_join(workers[i].thread);
    ty_io_backend_destroy(ty_io_backend);
    ty_io_backend = NULL;
    ty_preempt_stop();
}

/* ══════════════════════════════════════════════════════════════════════════
 *  Public API
 * ══════════════════════════════════════════════════════════════════════════ */

void ty_sched_init(void) {
    atomic_init(&sched_shutdown_flag, 0);
    atomic_init(&active_coros, 0);
    atomic_init(&ty_preempt_tick, 0);
    ty_mutex_init(&global_queue.lock);
    global_queue.head = NULL;
    global_queue.tail = NULL;
    atomic_init(&global_queue.count, 0);
    ty_mutex_init(&blocks_lock);
    ty_mutex_init(&all_chans_lock);
    all_chans_head = NULL;

    num_workers = ty_cpu_count();
    const char* env_workers = getenv("TY_WORKERS"); /* like GOMAXPROCS */
    if (env_workers) num_workers = atoi(env_workers);
    if (num_workers > MAX_WORKERS) num_workers = MAX_WORKERS;
    if (num_workers < 1) num_workers = 1;

    ty_crash_install(report_stack_overflow);
    ty_preempt_install(preempt_tick, SIGPROF_HZ);

    for (int i = 0; i < num_workers; i++) {
        Worker* w = &workers[i];
        memset(w, 0, sizeof(*w));
        w->id = i;
        deque_init(&w->deque);
    }
    tl_worker = &workers[0];
#ifdef TY_WINDOWS
    ty_ctx_init_sched(&workers[0].host_ctx);
#endif
    ty_io_backend = ty_io_backend_new();
    if (!ty_io_backend) sched_abort("typhoon: out of memory or descriptors at the start\n");
    idle_init();

    /* Last: a worker reads its peers' deques immediately. */
    for (int i = 1; i < num_workers; i++)
        if (!ty_thread_create(&workers[i].thread, worker_thread, &workers[i]))
            sched_abort("ty_sched_init: thread_create failed");
}

static TyCoro* coro_start(TyCoro* co) {
    int n = atomic_fetch_add_explicit(&active_coros, 1, memory_order_relaxed) + 1;
    (void)n;
    TY_DEBUG("[sched] task %p starts, %d in all\n", (void*)co, n);
    sched_push(co);
    return co;
}

TyCoro* ty_spawn(SlabArena* arena, void (*fn)(void*, void*), void* arg) {
    (void)arena;
    return coro_start(coro_new(fn, arg));
}

TyCoro* ty_spawn_closure(SlabArena* arena, void (*fn)(void*, void*),
                         void* closure, size_t closure_size, TyCopyFn copy) {
    (void)arena;
    /* In the memory of the new task: this one may end first. */
    TyCoro* co = coro_new(fn, NULL);
    co->arg = slab_alloc_sized(co->arena, (int64_t)closure_size);
    memcpy(co->arg, closure, closure_size);
    if (copy) copy(co->arena, co->arg); /* and all it points to */
    return coro_start(co);
}

void ty_yield(void) {
    Worker* w = current_worker();
    if (!w || !w->current) {
        ty_sleep_ns(1000000); /* a plain thread: 1 ms */
        return;
    }
    TyCoro* co = w->current;
    coro_state_store(co, CORO_RUNNABLE, "yield"); /* enqueued by worker_resume_coro */
    ctx_switch(&co->ctx, &w->sched_ctx, 0);
}

int64_t ty_io_park(TyIoOp* op) {
    Worker* w = current_worker();
    TyCoro* me = w->current;
    op->coro = me;
    w->pending_op = op; /* submitted by worker_resume_coro(), once our context is saved */
    atomic_fetch_add_explicit(&io_waits, 1, memory_order_seq_cst);
    coro_state_store(me, CORO_PARKING, "io_park");
    ctx_switch(&me->ctx, &w->sched_ctx, 0);
    atomic_fetch_sub_explicit(&io_waits, 1, memory_order_seq_cst); /* not the one who wakes us: see all_tasks_wait() */
    return atomic_load_explicit(&me->io_result, memory_order_acquire);
}

/* Ends the current task. Runs on its stack, so worker_resume_coro() frees it. */
static void coro_exit(void) {
    Worker* w = current_worker();
    TyCoro* co = w->current;
    coro_state_store(co, CORO_DONE, "exit");
    co->fn = NULL; /* tells worker_resume_coro() */
    ctx_switch(&co->ctx, &w->sched_ctx, 1);
#ifndef TY_WINDOWS /* there the fiber has been given to the next task */
    TY_TRAP();
#endif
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
    atomic_init(&ch->refs, 1);
    atomic_init(&ch->holds, CHAN_HOLDS_NOTHING);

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
        ty_buf_free_heap(*(Buf* const*)elem);
    } else if (holds == CHAN_HOLDS_ARENAS) {
        SlabArena* mem;
        memcpy(&mem, (const char*)elem + msg_value_size(ch), sizeof(mem));
        slab_arena_free(mem);
    }
}

static size_t chan_next(struct TyChan* ch, size_t i) { return i + 1 == ch->room ? 0 : i + 1; }

#define CHAN_KEEP 1024 /* room for so many is not given back */

/* Move what waits to a buffer with other room, with ch->lock held. */
static void chan_resize(struct TyChan* ch, size_t room) {
    char* buf = (char*)malloc(room * ch->elem_size);
    if (!buf) sched_abort("chan: no memory for the values that wait in it");
    size_t first = ch->room - ch->head; /* up to the end, then from the start */
    if (first > ch->len) first = ch->len;
    if (ch->len > 0) {
        memcpy(buf, ch->buf + ch->head * ch->elem_size, first * ch->elem_size);
        memcpy(buf + first * ch->elem_size, ch->buf, (ch->len - first) * ch->elem_size);
    }
    free(ch->buf);
    ch->buf = buf;
    ch->room = room;
    ch->head = 0;
    ch->tail = ch->len;
}

/* Nobody can reach the channel any more, so nobody is waiting on it either. */
static void chan_free(struct TyChan* ch) {
    for (; ch->len > 0; ch->len--) {
        msg_free(ch, ch->buf + ch->head * ch->elem_size);
        ch->head = chan_next(ch, ch->head);
    }
    ty_mutex_destroy(&ch->lock);
    free(ch->buf);
    free(ch);
}

static void chan_retain(struct TyChan* ch) {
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
    if ((int64_t)cap < 0) sched_abort("chan: the number of values it holds cannot be negative");
    struct TyChan* ch = ty_chan_new(elem_size, cap);
    slab_arena_on_free(owner, release_chan, ch);
    return ch;
}

void ty_copy_chan(SlabArena* arena, void* slot) {
    struct TyChan* ch = *(struct TyChan**)slot;
    if (!ch || slab_arena_keep(arena, ch)) return;
    chan_retain(ch);
    slab_arena_on_free(arena, release_chan, ch);
}

void ty_chan_drop(SlabArena* arena, struct TyChan* ch) {
    if (slab_arena_cancel(arena, release_chan, ch)) ty_chan_release(ch);
}

/* Something can be received now. Called with ch->lock held, which keeps the watchers
 * there: each is on the stack or in the memory of a task that removes it first. */
static void chan_wake_watchers(struct TyChan* ch) {
    for (Watcher* n = ch->watchers; n; n = n->next)
        if (!atomic_exchange_explicit(&n->select->woken, 1, memory_order_acq_rel))
            sched_enqueue_wake(n->select->coro);
}

static int chan_ready(struct TyChan* ch) { return ch->len > 0 || ch->send_q || ch->closed; }

/* Park the current coroutine at the back of `queue`. Called with ch->lock held;
 * releases it. Returns 1 if a peer completed the transfer, 0 if closed. */
static int chan_park(struct TyChan* ch, WaitNode** queue, WaitNode** tail, void* elem) {
    Worker* w = current_worker();
    TyCoro* me = w ? w->current : NULL;
    if (!me) sched_abort("chan_park: not in a coroutine");

    /* During shutdown nobody is left to wake us, so do not park. */
    if (atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) {
        ty_mutex_unlock(&ch->lock);
        coro_exit();
    }

    /* On our own stack: it stays put while we are parked, and a waker never
     * touches the node after waking us. */
    WaitNode node = { me, elem, NULL, 0 };
    if (*queue) (*tail)->next = &node;
    else        *queue = &node;
    *tail = &node;
    if (queue == &ch->send_q) chan_wake_watchers(ch);

    coro_state_store(me, CORO_PARKING, "chan_park");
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
    if (ch->len == ch->room) {
        size_t room = ch->room ? ch->room * 2 : 16;
        chan_resize(ch, room < ch->cap ? room : ch->cap);
    }
    memcpy(ch->buf + ch->tail * ch->elem_size, elem, ch->elem_size);
    ch->tail = chan_next(ch, ch->tail);
    ch->len++;
    chan_wake_watchers(ch);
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
        ch->head = chan_next(ch, ch->head);
        ch->len--;
    }
    if (s) {
        ch->send_q = s->next;
        memcpy(free_slot, s->elem, ch->elem_size);
        s->ok = 1;
        *wake = s->coro;
        if (ch->cap > 0) { /* the buffer was full, so the slot just freed is the tail */
            ch->tail = chan_next(ch, ch->tail);
            ch->len++;
        }
    } else if (ch->room > CHAN_KEEP && ch->len <= ch->room / 4) {
        chan_resize(ch, ch->room / 2); /* not to len: the next message would need more again */
    }
    return 1;
}

int ty_chan_send(struct SlabArena* arena, struct TyChan* ch, void* elem) {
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
        if (current_coro()) return chan_park(ch, &ch->send_q, &ch->send_tail, elem);
        ty_mutex_unlock(&ch->lock);
        ty_sleep_ns(1000); /* a plain thread cannot park */
    }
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

/* Parks until one of the channels may be ready. Not part of ty_chan_select(), where the
 * compiler would keep the address of a thread-local variable from before the switch. */
TY_NOINLINE static void select_park(SlabArena* arena, struct TyChan** chans, int count) {
    if (atomic_load_explicit(&sched_shutdown_flag, memory_order_acquire)) coro_exit(); /* as in chan_park() */
    Worker* w = current_worker();
    TyCoro* me = w->current;
    size_t size = (size_t)count * sizeof(Watcher);
    struct Select select = { me, (Watcher*)slab_alloc_sized(arena, (int64_t)size), 0 };
    /* From here on a waker can come, before we have left the stack too. */
    coro_state_store(me, CORO_PARKING, "select");
    int ready = 0;
    for (int i = 0; i < count; i++) {
        Watcher* n = &select.watchers[i];
        struct TyChan* ch = chans[i];
        ty_mutex_lock(&ch->lock);
        *n = (Watcher){ &select, ch->watchers, &ch->watchers };
        if (n->next) n->next->link = &n->next;
        ch->watchers = n;
        ready |= chan_ready(ch);
        ty_mutex_unlock(&ch->lock);
        TY_CHAOS_POINT();
    }
    if (ready && !atomic_exchange_explicit(&select.woken, 1, memory_order_acq_rel))
        coro_state_store(me, CORO_RUNNING, "select_ready");
    else
        ctx_switch(&me->ctx, &w->sched_ctx, 0);
    for (int i = 0; i < count; i++) {
        Watcher* n = &select.watchers[i];
        ty_mutex_lock(&chans[i]->lock);
        *n->link = n->next;
        if (n->next) n->next->link = n->link;
        ty_mutex_unlock(&chans[i]->lock);
    }
    slab_free(arena, select.watchers, size_to_class(size));
}

TY_NOINLINE static int select_ready(struct TyChan** chans, int count) {
    int first = (int)(ty_rand() % (uint32_t)count); /* so that a busy channel cannot hide the others */
    for (int i = 0; i < count; i++) {
        int at = (first + i) % count;
        ty_mutex_lock(&chans[at]->lock);
        int ready = chan_ready(chans[at]);
        ty_mutex_unlock(&chans[at]->lock);
        if (ready) return at;
    }
    return -1;
}

/* shortcut: try_send to a channel without a buffer does not see a task that waits here,
 * only one in ty_chan_recv. Queue up in recv_q as well when a program needs that. */
int ty_chan_select(SlabArena* arena, struct TyChan** chans, int count, int wait) {
    int in_task = current_coro() != NULL;
    for (;;) {
        int at = select_ready(chans, count);
        if (at >= 0 || !wait) return at;
        if (!in_task) ty_sleep_ns(1000); /* a plain thread cannot park */
        else select_park(arena, chans, count);
    }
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
        Buf* h = ty_buf_new_heap(b->data, b->len);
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
            ty_buf_free_heap(h);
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
    chan_wake_watchers(ch);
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

void* ty_current_coro_raw(void) {
    return (void*)current_coro();
}
