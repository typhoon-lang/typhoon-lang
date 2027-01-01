/*
 * ty_mem.c — Typhoon memory system
 *
 * Memory layout
 * ─────────────
 *   SlabArena  (TyTask)
 *   ├── bump pages  : linked list of mmap'd pages, bump_ptr walks forward
 *   ├── free lists  : NUM_SIZE_CLASSES singly-linked lists of recycled slots
 *   └── oversized   : linked list of large mmap pages, released at arena_free
 *
 * A loop gives back what its rounds allocated before the task ends: see "loop
 * rounds" below.
 *
 * Size classes (index → max object bytes)
 *   0 →   8      4 →  128
 *   1 →  16      5 →  256
 *   2 →  32      6 →  512
 *   3 →  64      7 → 1024
 *   ≥8 → oversized: dedicated mmap page tracked for bulk-release
 *
 * Buf / TyArray use arena_alloc / arena_realloc / arena_free_slot exclusively.
 * No malloc / realloc / free anywhere in this file.
 */

#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <stdio.h>
#include "platform.h"
#include "ty_mem.h"

#ifndef _MSC_VER
#include <unistd.h>
#endif

/* ── configuration ────────────────────────────────────────────────────────────
 */

#define ARENA_PAGE_SIZE  (4 * 1024 * 1024) /* 4 MiB per bump page */
#define SMALL_PAGE_SIZE  (16 * 1024)       /* for slab_arena_new_small        */
#define NUM_SIZE_CLASSES 8
#define LARGE_THRESHOLD  1024              /* bytes; above → oversized         */

static const int32_t SIZE_CLASS_BYTES[NUM_SIZE_CLASSES] = {
    8, 16, 32, 64, 128, 256, 512, 1024
};

/* ── generation tagging (header cookie) ───────────────────────────────────────
 *
 * Each allocation gets a SlotCookie immediately before the user pointer, which
 * stores the arena's generation. No two arenas of a run have the same one, so a
 * pointer into another task's memory, or into a finished task's memory that a
 * new task now uses, has a mismatched cookie and aborts on access.
 */
typedef struct SlotCookie {
    uint64_t generation;
} SlotCookie;

#define COOKIE_SIZE  sizeof(SlotCookie)
#define COOKIE_ALIGN 8

static inline SlotCookie* cookie_of(void* user_ptr) {
    return (SlotCookie*)((uint8_t*)user_ptr - COOKIE_SIZE);
}

static inline void* user_of(SlotCookie* cookie) {
    return (void*)((uint8_t*)cookie + COOKIE_SIZE);
}

/* ── hard abort ───────────────────────────────────────────────────────────────
 */

static void ty_abort(void) { TY_TRAP(); }

/* ── helpers ──────────────────────────────────────────────────────────────────
 */

static inline uint8_t* align_up(uint8_t* ptr, size_t align) {
    uintptr_t p = (uintptr_t)ptr;
    uintptr_t a = (uintptr_t)align;
    return (uint8_t*)((p + a - 1) & ~(a - 1));
}

int32_t size_to_class(size_t size) {
    for (int32_t i = 0; i < NUM_SIZE_CLASSES; i++)
        if (size <= (size_t)SIZE_CLASS_BYTES[i]) return i;
    return NUM_SIZE_CLASSES; /* oversized */
}

/* ── virtual memory ───────────────────────────────────────────────────────────
 */

static void* vm_reserve(size_t size) {
#ifdef _WIN32
    void* p = VirtualAlloc(NULL, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!p) ty_abort();
    return p;
#else
    void* p = mmap(NULL, size, PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) ty_abort();
    return p;
#endif
}

static void vm_release(void* ptr, size_t size) {
#ifdef _WIN32
    (void)size;
    VirtualFree(ptr, 0, MEM_RELEASE);
#else
    munmap(ptr, size);
#endif
}

/* ── bump page ────────────────────────────────────────────────────────────────
 */

typedef struct BumpPage {
    struct BumpPage* next;
    uint8_t*         bump_ptr;
    uint8_t*         end;
    /* mmap data follows immediately after this header */
} BumpPage;

static BumpPage* bump_page_new(size_t capacity, int small) {
    size_t total = sizeof(BumpPage) + capacity;
    BumpPage* pg = (BumpPage*)vm_reserve(total);
    /* With 2 MB pages every task would cost 2 MB. A task that outgrows this
     * page can use them, but not for what a loop keeps, which is often little
     * and moves often. Small arenas (messages) are never big enough. */
    if (small && total == ARENA_PAGE_SIZE) ty_vm_small_pages(pg, total);
    pg->next     = NULL;
    pg->bump_ptr = (uint8_t*)(pg + 1);
    pg->end      = pg->bump_ptr + capacity;
    return pg;
}

/* ── oversized block header ───────────────────────────────────────────────────
 */

typedef struct OversizedHdr {
    struct OversizedHdr* next;
    size_t               total_size;
    size_t               kept; /* see free_rounds; keeps the header a multiple of 8 */
} OversizedHdr;

/* ── free-list node ───────────────────────────────────────────────────────────
 */

typedef struct FreeNode {
    struct FreeNode* next;
} FreeNode;

/* ── arena ────────────────────────────────────────────────────────────────────
 */

typedef struct OnFree {
    struct OnFree* next;
    void (*fn)(void*);
    void* ptr;
    int   kept;   /* see "loop rounds" */
    int   handle; /* `ptr` is a TyHandle */
} OnFree;

typedef struct Moving Moving;

typedef struct SlabArena {
    BumpPage*     current_page;
    BumpPage*     first_page; /* the caller's, see slab_arena_init, or NULL */
    BumpPage*     spare;      /* an empty page for the next time, or NULL */
    OnFree*       on_free;
    OversizedHdr* oversized;
    FreeNode*     free_lists[NUM_SIZE_CLASSES];
    uint64_t      generation;
    size_t        page_size;
    size_t        grown;  /* bytes in oversized blocks and in all pages but the current */
    Moving*       moving; /* set while a loop frees its rounds */
    size_t        call_limit;   /* see ty_call_wanted */
    size_t        return_limit; /* see ty_call_full */
    Buf*          out;    /* what this task is printing */
} SlabArena;

/* ── forward declarations ─────────────────────────────────────────────────────
 */

extern void ty_out_write(void* buf);

static void* arena_alloc(SlabArena* arena, size_t size, size_t align);
static void arena_free_slot(SlabArena* arena, void* ptr, size_t size);
static void* arena_realloc(SlabArena* arena, void* ptr,
                           size_t old_size, size_t new_size, size_t align);

/* ── arena lifecycle ──────────────────────────────────────────────────────────
 */

/*
 * slab_arena_new — called once by main(); the returned pointer is the
 * "task" token threaded through every compiled function as the hidden
 * first i8* argument.
 *
 * The SlabArena header is carved from the start of the first bump page
 * so no allocation outside the arena is ever needed.
 */
static SlabArena* arena_init(BumpPage* pg, size_t page_size) {
    static _Atomic(uint64_t) last_generation; /* 0 = uninitialized / freed */
    uint8_t* ptr = align_up(pg->bump_ptr, 16);
    SlabArena* arena = (SlabArena*)ptr;
    pg->bump_ptr = ptr + sizeof(SlabArena);

    arena->current_page = pg;
    arena->first_page = NULL;
    arena->spare = NULL;
    arena->on_free = NULL;
    arena->oversized = NULL;
    arena->generation = (uint64_t)atomic_fetch_add_explicit(&last_generation, 1, memory_order_relaxed) + 1;
    arena->page_size = page_size;
    arena->grown = 0;
    arena->moving = NULL;
    arena->call_limit = arena->return_limit = 0;
    arena->out = NULL;
    for (int i = 0; i < NUM_SIZE_CLASSES; i++)
        arena->free_lists[i] = NULL;
    return arena;
}

static SlabArena* arena_new(size_t page_size) {
    return arena_init(bump_page_new(page_size - sizeof(BumpPage), 1), page_size);
}

SlabArena* slab_arena_new(void) { return arena_new(ARENA_PAGE_SIZE); }
SlabArena* slab_arena_new_small(void) { return arena_new(SMALL_PAGE_SIZE); }

SlabArena* slab_arena_init(void* mem, size_t size) {
    BumpPage* pg = (BumpPage*)mem;
    pg->next     = NULL;
    pg->bump_ptr = (uint8_t*)(pg + 1);
    pg->end      = (uint8_t*)mem + size;
    SlabArena* arena = arena_init(pg, ARENA_PAGE_SIZE);
    arena->first_page = pg;
    return arena;
}

void slab_arena_on_free(SlabArena* arena, void (*fn)(void*), void* ptr) {
    OnFree* f = (OnFree*)arena_alloc(arena, sizeof(OnFree), 8);
    f->next = arena->on_free;
    f->fn = fn;
    f->ptr = ptr;
    f->kept = f->handle = 0;
    arena->on_free = f;
}

/* ── files and sockets ────────────────────────────────────────────────────────
 * One that nobody closed is closed when its owner lets go of it: a task that ends,
 * a loop round, or a message that nobody received. */

/* Counts as this much memory, so that a loop lets go of them before a system that
 * allows 256 open files runs out. */
#define HANDLE_BYTES 4096

void ty_handle_own(SlabArena* arena, void (*release)(void*), void* handle) {
    TyHandle* h = (TyHandle*)handle;
    h->owner = NULL;
    if (!arena) return;
    slab_arena_on_free(arena, release, h);
    arena->on_free->handle = 1;
    arena->grown += HANDLE_BYTES;
    h->owner = arena->on_free;
}

void ty_handle_disown(void* handle) {
    TyHandle* h = (TyHandle*)handle;
    if (h->owner) *h->owner = (OnFree){ .next = h->owner->next };
    h->owner = NULL;
}

/* There is only one of each, so the other task or the message becomes its owner. */
void ty_copy_handle(SlabArena* arena, void* slot) {
    TyHandle* h = *(TyHandle**)slot;
    if (!h || slab_arena_keep(arena, h) || !h->owner) return;
    void (*release)(void*) = h->owner->fn;
    ty_handle_disown(h);
    ty_handle_own(arena, release, h);
}

int slab_arena_cancel(SlabArena* arena, void (*fn)(void*), void* ptr) {
    for (OnFree** p = &arena->on_free; *p; p = &(*p)->next) {
        OnFree* f = *p;
        if (f->fn != fn || f->ptr != ptr) continue;
        *p = f->next;
        arena_free_slot(arena, f, sizeof(OnFree));
        return 1;
    }
    return 0;
}

/*
 * slab_arena_free — release the entire arena in three passes:
 *   1. everything registered with slab_arena_on_free
 *   2. all dedicated oversized pages
 *   3. all bump pages (the first page holds the SlabArena header)
 * Individual slab_free calls before this are optional.
 */
void slab_arena_free(SlabArena* arena) {
    if (!arena) return;

    if (arena->out) ty_out_write(arena->out);
    for (OnFree* f = arena->on_free; f; f = f->next)
        if (f->fn) f->fn(f->ptr);

    /* No cookie is 0, so any pointer still in use fails its next check. */
    arena->generation = 0;

    OversizedHdr* oh = arena->oversized;
    while (oh) {
        OversizedHdr* next = oh->next;
        size_t sz = oh->total_size;
        vm_release(oh, sz);
        oh = next;
    }

    if (arena->spare) vm_release(arena->spare, (size_t)(arena->spare->end - (uint8_t*)arena->spare));
    BumpPage* first = arena->first_page;
    BumpPage* pg = arena->current_page;
    while (pg != first) { /* the oldest page: the caller's, or NULL after ours */
        BumpPage* prev = pg->next;
        size_t sz = (size_t)(pg->end - (uint8_t*)pg);
        vm_release(pg, sz);
        pg = prev;
    }
}

/* ── internal allocator ───────────────────────────────────────────────────────
 */

/* The cookie must sit directly below the user pointer, where cookie_of() looks:
 * align the user pointer first, then place the cookie. `align` must be >= 8. */
static void* bump_take(BumpPage* pg, uint64_t generation, size_t size, size_t align) {
    uint8_t* user_ptr = align_up(pg->bump_ptr + COOKIE_SIZE, align);
    if (user_ptr + size > pg->end) return NULL;
    cookie_of(user_ptr)->generation = generation;
    pg->bump_ptr = user_ptr + size;
    return user_ptr;
}

static void* arena_bump_raw(SlabArena* arena, size_t size, size_t align) {
    void* p = bump_take(arena->current_page, arena->generation, size, align);
    if (p) return p;

    /* page full — chain a new one */
    size_t new_cap = arena->page_size - sizeof(BumpPage);
    if (size + align + COOKIE_SIZE > new_cap)
        new_cap = size + align + COOKIE_SIZE;

    BumpPage* np = arena->spare;
    if (np && new_cap <= (size_t)(np->end - np->bump_ptr)) arena->spare = NULL;
    else np = bump_page_new(new_cap, arena->moving || arena->current_page == arena->first_page);
    np->next = arena->current_page;
    arena->grown += (size_t)(np->next->bump_ptr - (uint8_t*)np->next);
    arena->current_page = np;
    return bump_take(np, arena->generation, size, align);
}

static void* arena_alloc(SlabArena* arena, size_t size, size_t align) {
    if (!arena) ty_abort();
    if (size == 0) size = 1;
    if (align == 0) align = 1;

    void* ptr = NULL;
    int32_t cls = size_to_class(size);

    if (cls < NUM_SIZE_CLASSES) {
        FreeNode* head = arena->free_lists[cls];
        if (head) {
            arena->free_lists[cls] = head->next;
            ptr = (void*)head;
            /* Free-list slot already has a valid cookie from original allocation.
             * Just verify it matches current generation (should always match for
             * same-arena allocations). */
        } else {
            size_t slot = (size_t)SIZE_CLASS_BYTES[cls];
            size_t al = align < 8 ? 8 : align;
            ptr = arena_bump_raw(arena, slot, al);
        }
        if (ptr)
            memset(ptr, 0, (cls < NUM_SIZE_CLASSES) ? (size_t)SIZE_CLASS_BYTES[cls] : size);
    } else {
        /* oversized: dedicated mmap page with cookie */
        size_t total = sizeof(OversizedHdr) + COOKIE_SIZE + size;
        size_t pgsz = (total + 4095) & ~(size_t)4095;
        OversizedHdr* hdr = (OversizedHdr*)vm_reserve(pgsz);
        hdr->total_size = pgsz;
        hdr->kept = 0;
        arena->grown += pgsz;
        hdr->next = arena->oversized;
        arena->oversized = hdr;
        /* Place cookie after OversizedHdr, before user data */
        SlotCookie* cookie = (SlotCookie*)((uint8_t*)(hdr + 1));
        cookie->generation = arena->generation;
        ptr = user_of(cookie);
    }

    return ptr;
}

static void arena_free_slot(SlabArena* arena, void* ptr, size_t size) {
    if (!arena || !ptr) return;
    int32_t cls = size_to_class(size);
    if (cls >= NUM_SIZE_CLASSES) return; /* oversized — released at arena_free */
    /* Verify cookie before recycling */
    SlotCookie* cookie = cookie_of(ptr);
    if (cookie->generation != arena->generation) {
        ty_abort(); /* stale pointer freed into wrong generation */
    }
    FreeNode* node = (FreeNode*)ptr;
    node->next = arena->free_lists[cls];
    arena->free_lists[cls] = node;
}

static void* arena_realloc(SlabArena* arena, void* ptr, size_t old_size,
    size_t new_size, size_t align) {
    if (!ptr) return arena_alloc(arena, new_size, align);
    if (!new_size) {
        arena_free_slot(arena, ptr, old_size);
        return NULL;
    }

    void* fresh = arena_alloc(arena, new_size, align);
    size_t copy = old_size < new_size ? old_size : new_size;
    memcpy(fresh, ptr, copy);
    arena_free_slot(arena, ptr, old_size);
    return fresh;
}

/* ── public slab API (called from emitted LLVM IR) ────────────────────────────
 */

void* slab_alloc(SlabArena* arena, int32_t size_class) {
    if (!arena) ty_abort();
    if (size_class < 0 || size_class >= NUM_SIZE_CLASSES) return arena_alloc(arena, (size_t)LARGE_THRESHOLD * 2, 8);

    FreeNode* head = arena->free_lists[size_class];
    if (head) {
        arena->free_lists[size_class] = head->next;
        memset(head, 0, (size_t)SIZE_CLASS_BYTES[size_class]);
        return (void*)head;
    }
    void* p = arena_bump_raw(arena, (size_t)SIZE_CLASS_BYTES[size_class], 16);
    if (!p) {
        // Try to grow the arena or allocate a new chunk here
        TY_DEBUG("DEBUG: Arena bump failed. Current page: %p\n", (void*)arena->current_page);
    }
    if (p)
        memset(p, 0, (size_t)SIZE_CLASS_BYTES[size_class]);
    if (p == NULL) {
        TY_DEBUG("FATAL: slab_alloc returned NULL\n");
    }
    return p;
}

void slab_free(SlabArena* arena, void* ptr, int32_t size_class) {
    if (!arena || !ptr) return;
    if (size_class < 0 || size_class >= NUM_SIZE_CLASSES) return;
    /* Verify cookie before recycling */
    SlotCookie* cookie = cookie_of(ptr);
    if (cookie->generation != arena->generation) {
        ty_abort(); /* stale pointer freed into wrong generation */
    }
    FreeNode* node = (FreeNode*)ptr;
    node->next = arena->free_lists[size_class];
    arena->free_lists[size_class] = node;
}

/* ── generation tag validation (for debug / compiler-inserted checks) ──────────
 *
 * Returns 1 if ptr's cookie matches arena's current generation, 0 otherwise.
 * Safe to call with any pointer (NULL returns 0).
 */
int slab_verify_generation(SlabArena* arena, void* ptr) {
    if (!arena || !ptr) return 0;
    SlotCookie* cookie = cookie_of(ptr);
    return cookie->generation == arena->generation;
}

/*
 * slab_alloc_sized — like slab_alloc, but takes a real byte size instead
 * of a size_class index.
 *
 * slab_alloc(arena, size_class) is lossy above 1024 bytes: size_to_class()
 * collapses every size >1024 into a single sentinel class (8), and
 * slab_alloc has no way to recover the real size from that — it silently
 * allocates a fixed 2048 bytes regardless of what was actually needed.
 * Any caller requesting >2048 bytes via slab_alloc(arena,
 * size_to_class(n)) under-allocates and the caller's subsequent write
 * overflows the slot. This bit ty_net.c's 4096-byte socket read buffer
 * (2048 allocated, 4096-byte recv() told to fill it) and is a latent bug
 * anywhere else that pattern is used for a dynamic or >2048-byte size.
 *
 * Use this instead whenever the requested size isn't a small
 * compile-time-known constant guaranteed to fit a size class.
 */
void* slab_alloc_sized(SlabArena* arena, int64_t size) {
    if (!arena) ty_abort();
    if (size <= 0) size = 1;
    return arena_alloc(arena, (size_t)size, 8);
}

/* ── Buf
 * ─────────────────────────────────────────────────────────────────────── */

static void ty_buf_grow(SlabArena* arena, Buf* b, int64_t extra) {
    if (!b) return;
    int64_t need = b->len + extra + 1;
    if (need <= b->cap) return;

    int64_t new_cap = b->cap ? b->cap : 64;
    while (new_cap < need) new_cap *= 2;

    b->data = (char*)arena_realloc(arena, b->data, (size_t)b->cap, (size_t)new_cap, 1);
    b->cap = new_cap;
}

Buf* ty_buf_new(SlabArena* arena) {
    Buf* b = (Buf*)arena_alloc(arena, sizeof(Buf), 8);
    b->len = 0;
    b->cap = 64;
    b->data = (char*)arena_alloc(arena, 64, 1);
    b->data[0] = '\0';
    b->heap_owned = 0;
    return b;
}

/*
 * ty_buf_new_sized — like ty_buf_new, but pre-allocates `cap` bytes
 * instead of the fixed 64-byte default and growing from there.
 *
 * For who knows the size: one allocation instead of doubling up to it.
 * Caller is responsible for setting b->len (and the trailing '\0', at
 * b->data[b->len]) after filling b->data directly.
 *
 * NOTE: arena-allocated, single-owner only — see ty_buf_new_heap below
 * for the version safe to allocate on one coroutine and consume on
 * another (e.g. across a channel).
 */
Buf* ty_buf_new_sized(SlabArena* arena, int64_t cap) {
    if (cap < 0) cap = 0;
    Buf* b = (Buf*)arena_alloc(arena, sizeof(Buf), 8);
    b->len = 0;
    b->cap = cap;
    b->data = (char*)arena_alloc(arena, (size_t)cap + 1, 1);
    b->data[0] = '\0';
    b->heap_owned = 0;
    return b;
}

/*
 * ty_buf_new_heap — same shape as ty_buf_new_sized, but backed by plain
 * malloc instead of any SlabArena. SlabArena's bump/free-list allocator
 * has no locking (by design — it's meant to be single-coroutine-owned,
 * which is what makes it cheap), so it isn't safe for a Buf that's
 * produced by one coroutine and consumed by a different one, since the
 * M:N scheduler can genuinely run those two coroutines on different OS
 * worker threads concurrently. malloc/free are thread-safe on every
 * platform this runtime targets, at the cost of losing the arena's bump
 * allocation speed — an acceptable trade specifically for data crossing
 * a coroutine boundary, which
 * doesn't benefit from arena locality anyway since the two ends don't
 * share an arena.
 */
Buf* ty_buf_new_heap(int64_t cap) {
    if (cap < 0) cap = 0;
    Buf* b = (Buf*)malloc(sizeof(Buf));
    if (!b) return NULL;
    b->data = (char*)malloc((size_t)cap + 1);
    if (!b->data) { free(b); return NULL; }
    b->len = 0;
    b->cap = cap;
    b->heap_owned = 1;
    b->data[0] = '\0';
    return b;
}

void ty_buf_push_str(SlabArena* arena, Buf* b, TyStr* s) {
    if (!b || !s) return;
    ty_buf_grow(arena, b, (int64_t)s->len);
    memcpy(b->data + b->len, s->ptr, (size_t)s->len);
    b->len += (int64_t)s->len;
    b->data[b->len] = '\0';
}

void ty_buf_push_byte(SlabArena* arena, Buf* b, char c) {
    if (!b) return;
    ty_buf_grow(arena, b, 1);
    b->data[b->len] = c;
    b->len += 1;
    b->data[b->len] = '\0';
}

static void push_chars(SlabArena* arena, Buf* b, const char* chars) {
    TyStr s = { (char*)chars, (int32_t)strlen(chars) };
    ty_buf_push_str(arena, b, &s);
}

void ty_buf_push_int(SlabArena* arena, Buf* b, int64_t n) {
    char text[24];
    snprintf(text, sizeof text, "%lld", (long long)n);
    push_chars(arena, b, text);
}

void ty_buf_push_bool(SlabArena* arena, Buf* b, int32_t value) {
    push_chars(arena, b, value ? "true" : "false");
}

/* The fewest digits that read back as the same number: 0.1, 1.0, 1e+30.
 * shortcut: a Float16 gets the digits of a Float32, add its own if they bother. */
void ty_buf_push_float(SlabArena* arena, Buf* b, double v, int32_t is_64_bit) {
    char text[40];
    if (!isfinite(v)) {
        push_chars(arena, b, isnan(v) ? "nan" : v < 0 ? "-inf" : "inf");
        return;
    }
    int digits = 0;
    do {
        snprintf(text, sizeof text, "%.*e", digits, v);
    } while ((is_64_bit ? strtod(text, NULL) != v : strtof(text, NULL) != (float)v) && ++digits < 17);
    int exponent = atoi(strchr(text, 'e') + 1);
    if (exponent >= -5 && exponent < 16) {
        int decimals = digits - exponent;
        snprintf(text, sizeof text, "%.*f", decimals > 1 ? decimals : 1, v);
    }
    push_chars(arena, b, text);
}

int64_t ty_buf_len(SlabArena* arena, Buf* b) {
    (void)arena;
    return b ? b->len : 0;
}

char ty_buf_byte(SlabArena* arena, Buf* b, int64_t idx) {
    (void)arena;
    if (!b || idx < 0 || idx >= b->len) return 0;
    return b->data[idx];
}

/*
 * ty_buf_into_str — wraps the Buf's data in a TyStr fat pointer instead
 * of handing back a bare char*. Data pointer transfers as before (no
 * copy); the Buf stays behind empty until the task ends, because a struct
 * that holds it can still be copied for `conc`. Class 1 (16 bytes) for the
 * TyStr wrapper itself, matching codegen's own literal-Str allocation
 * (see emit_string in codegen.rs) so both sides agree on layout AND
 * allocation size class.
 */
TyStr* ty_buf_into_str(SlabArena* arena, Buf* b) {
    if (!b) return NULL;

    if (b->heap_owned) {
        /* Cross-coroutine chunk (see ty_buf_new_heap) — not part of any
         * SlabArena. Recycling it through arena_free_slot(arena, ...)
         * here would push this malloc'd pointer onto the CALLING
         * coroutine's own arena free-list, and a later arena_alloc of
         * the same size class would hand it back out as if it were
         * arena memory — corrupting that arena. Wrap and release with
         * plain malloc/free instead; `arena` is unused on this path. */
        TyStr* s = (TyStr*)malloc(sizeof(TyStr));
        if (!s) return NULL;
        s->ptr = b->data; /* ownership of the data buffer transfers to s */
        s->len = (int32_t)b->len;
        slab_arena_on_free(arena, free, b);
        b->data = NULL;
        b->len = b->cap = 0;
        return s;
    }

    TyStr* s = (TyStr*)slab_alloc(arena, 1);
    s->ptr = b->data;
    s->len = (int32_t)b->len;
    b->data = NULL;
    b->len = b->cap = 0;
    return s;
}

Buf* slab_arena_out(SlabArena* arena) {
    if (!arena->out) arena->out = ty_buf_new(arena);
    return arena->out;
}

/* See ty_mem.h — only ever call this on a TyStr that came from
 * ty_buf_into_str() on a heap_owned Buf. */
void ty_str_free_heap(TyStr* s) {
    if (!s) return;
    free(s->ptr);
    free(s);
}

int64_t ty_str_len(TyStr* s) {
    if (!s) return 0;
    return (int64_t)s->len;
}

int32_t ty_str_eq(TyStr* a, TyStr* b) {
    int64_t len = ty_str_len(a);
    return len == ty_str_len(b) && (len == 0 || memcmp(a->ptr, b->ptr, (size_t)len) == 0);
}

TyStr* ty_str_join(SlabArena* arena, TyStr* a, TyStr* b) {
    Buf* joined = ty_buf_new_sized(arena, ty_str_len(a) + ty_str_len(b) + 1);
    ty_buf_push_str(arena, joined, a);
    ty_buf_push_str(arena, joined, b);
    return ty_buf_into_str(arena, joined);
}

char ty_str_byte(TyStr* s, int64_t idx) {
    if (!s || idx < 0 || idx >= (int64_t)s->len) return 0;
    return s->ptr[(size_t)idx];
}

/* ── String helpers
 * ─────────────────────────────────────────────────────────────────── */

TyArray* ty_array_from_fixed(SlabArena* arena, void* data, int64_t len,
    int64_t elem_size, int64_t elem_align, TyCopyFn copy_elem) {
    if (len < 0) ty_abort();
    if (elem_size <= 0) ty_abort();

    TyArray* arr = (TyArray*)arena_alloc(arena, sizeof(TyArray), 8);
    arr->len = len;
    arr->cap = len;
    arr->elem_size = elem_size;
    arr->elem_align = elem_align;
    atomic_init(&arr->shared, 0);
    arr->copy_elem = copy_elem;
    arr->next_kept = NULL;

    if (len == 0) {
        arr->data = NULL;
        return arr;
    }

    size_t bytes = (size_t)(len * elem_size);
    arr->data = arena_alloc(arena, bytes, (size_t)elem_align);
    if (data) memcpy(arr->data, data, bytes);
    return arr;
}

void* ty_array_get_ptr(TyArray* arr, int64_t idx) {
    if (!arr) return NULL;
    if (idx < 0 || idx >= arr->len) return NULL;
    if (!arr->data) return NULL;
    return (void*)((uint8_t*)arr->data + (size_t)(idx * arr->elem_size));
}

TyArray* ty_array_share(TyArray* arr) {
    if (arr) atomic_store_explicit(&arr->shared, 1, memory_order_relaxed);
    return arr;
}

TyArray* ty_array_copy(SlabArena* arena, TyArray* arr) {
    if (!arr) ty_abort();
    return ty_array_from_fixed(arena, arr->data, arr->len, arr->elem_size, arr->elem_align,
        arr->copy_elem);
}

/* ── copies for another task (see TyCopyFn) ─────────────────────────────────── */

static void keep_str(SlabArena* arena, TyStr** slot);
static void keep_buf(SlabArena* arena, Buf** slot);
static void keep_array(SlabArena* arena, TyArray** slot);

void ty_copy_str(SlabArena* arena, void* slot) {
    TyStr* s = *(TyStr**)slot;
    if (!s) return;
    if (arena->moving) { keep_str(arena, (TyStr**)slot); return; }
    TyStr* c = (TyStr*)arena_alloc(arena, sizeof(TyStr), 8);
    c->len = s->len;
    c->ptr = (char*)arena_alloc(arena, (size_t)s->len + 1, 1);
    memcpy(c->ptr, s->ptr, (size_t)s->len);
    c->ptr[s->len] = '\0';
    *(TyStr**)slot = c;
}

void ty_copy_buf(SlabArena* arena, void* slot) {
    Buf* b = *(Buf**)slot;
    if (!b) return;
    if (arena->moving) { keep_buf(arena, (Buf**)slot); return; }
    Buf* c = ty_buf_new_sized(arena, b->len);
    c->len = b->len;
    memcpy(c->data, b->data, (size_t)b->len);
    c->data[c->len] = '\0';
    *(Buf**)slot = c;
}

void ty_copy_array(SlabArena* arena, void* slot) {
    TyArray* arr = *(TyArray**)slot;
    if (!arr) return;
    if (arena->moving) { keep_array(arena, (TyArray**)slot); return; }
    TyArray* c = ty_array_copy(arena, arr);
    if (c->copy_elem)
        for (int64_t i = 0; i < c->len; i++) c->copy_elem(arena, ty_array_get_ptr(c, i));
    *(TyArray**)slot = c;
}

/* ── loop rounds ──────────────────────────────────────────────────────────────
 *
 * What a loop allocates is newer than the place the arena had reached when the
 * loop began. When a round ends, only the variables from outside the loop can
 * still hold any of it. So once there is enough of it, the compiled loop calls
 *
 *     ty_rounds_free_begin();  ty_copy_X(each such variable);  ty_rounds_free_end();
 *
 * With `moving` set, the ty_copy functions do not copy a value: they move the
 * new parts of it out of the way and correct the pointers to them, also inside
 * older parts, which stay where they are. Then all that is left is released.
 *
 * A moved object leaves its new address in its cookie, so what was shared stays
 * shared. Oversized blocks are not moved but marked as kept.
 */

#ifndef TY_ROUNDS_MIN
#ifdef TY_DEBUG_ENABLED
#define TY_ROUNDS_MIN 1 /* as often as possible, so that tests notice a lost pointer */
#else
#define TY_ROUNDS_MIN (64 * 1024)
#endif
#endif

typedef struct NewRange {
    uint8_t *start, *end;
    OversizedHdr* big; /* NULL: part of a page */
} NewRange;

struct Moving {
    NewRange* ranges; /* sorted */
    size_t n_ranges, last_range;
    OnFree** on_free; /* sorted by ptr */
    size_t n_on_free;
    BumpPage* pages;
    OversizedHdr* oversized;
    TyArray *first, *last; /* the arrays found so far, linked by next_kept; the last links to itself */
    size_t work;           /* bytes moved or looked through */
};

static size_t arena_used(SlabArena* arena) {
    BumpPage* pg = arena->current_page;
    return arena->grown + (size_t)(pg->bump_ptr - (uint8_t*)pg);
}

void ty_rounds_enter(SlabArena* arena, TyRounds* r) {
    r->page = arena->current_page;
    r->start = arena->current_page->bump_ptr;
    r->oversized = arena->oversized;
    r->on_free = arena->on_free;
    r->grown = arena->grown;
    r->limit = arena_used(arena) + TY_ROUNDS_MIN;
}

int ty_rounds_full(SlabArena* arena, TyRounds* r) {
    return arena_used(arena) >= r->limit;
}

/* Every call that frees takes some stack, so most calls of a deep recursion do not:
 * only one after each CALL_STEP that was allocated. */
#ifdef TY_DEBUG_ENABLED
#define CALL_STEP 256
#else
#define CALL_STEP (TY_ROUNDS_MIN / 4)
#endif

int ty_call_wanted(SlabArena* arena) {
    return arena_used(arena) >= arena->call_limit;
}

void ty_call_enter(SlabArena* arena, TyCall* c) {
    ty_rounds_enter(arena, &c->rounds);
    c->outer = arena->call_limit;
    arena->call_limit = arena_used(arena) + CALL_STEP;
}

/* `return_limit`: a large result is not moved again by each caller that returns it. */
int ty_call_full(SlabArena* arena, TyCall* c) {
    arena->call_limit = c->outer;
    return ty_rounds_full(arena, &c->rounds) && arena_used(arena) >= arena->return_limit;
}

static int by_start(const void* a, const void* b) {
    const uint8_t *x = ((const NewRange*)a)->start, *y = ((const NewRange*)b)->start;
    return (x > y) - (x < y);
}

static int by_ptr(const void* a, const void* b) {
    uintptr_t x = (uintptr_t)(*(OnFree* const*)a)->ptr, y = (uintptr_t)(*(OnFree* const*)b)->ptr;
    return (x > y) - (x < y);
}

void ty_rounds_free_begin(SlabArena* arena, TyRounds* r) {
    BumpPage* entry = (BumpPage*)r->page;
    size_t n = 1, held = 0;
    for (BumpPage* pg = arena->current_page; pg != entry; pg = pg->next) n++;
    for (OversizedHdr* o = arena->oversized; o != r->oversized; o = o->next) n++;
    for (OnFree* f = arena->on_free; f != r->on_free; f = f->next) held += f->fn != NULL;

    Moving* m = (Moving*)malloc(sizeof(Moving) + n * sizeof(NewRange) + held * sizeof(OnFree*));
    if (!m) ty_abort();
    m->ranges = (NewRange*)(m + 1);
    m->on_free = (OnFree**)(m->ranges + n);
    m->n_ranges = m->last_range = m->n_on_free = m->work = 0;
    m->first = m->last = NULL;

    m->pages = arena->current_page;
    for (BumpPage* pg = m->pages; pg != entry; pg = pg->next)
        m->ranges[m->n_ranges++] = (NewRange){ (uint8_t*)pg, pg->bump_ptr, NULL };
    m->oversized = arena->oversized;
    for (OversizedHdr* o = m->oversized; o != r->oversized; o = o->next)
        m->ranges[m->n_ranges++] = (NewRange){ (uint8_t*)o, (uint8_t*)o + o->total_size, o };
    for (OnFree* f = arena->on_free; f != r->on_free; f = f->next)
        if (f->fn) m->on_free[m->n_on_free++] = f;

    /* What is kept goes behind `start` in the first page, or into a new page if
     * the last time or the first rounds left something there. */
    if (entry->bump_ptr != (uint8_t*)r->start) {
        m->ranges[m->n_ranges++] = (NewRange){ (uint8_t*)r->start, entry->bump_ptr, NULL };
        entry->bump_ptr = entry->end;
    }
    qsort(m->ranges, m->n_ranges, sizeof(NewRange), by_start);
    qsort(m->on_free, m->n_on_free, sizeof(OnFree*), by_ptr);

    arena->current_page = entry;
    arena->oversized = (OversizedHdr*)r->oversized;
    arena->on_free = (OnFree*)r->on_free;
    /* They may point into what is about to be released. */
    for (int i = 0; i < NUM_SIZE_CLASSES; i++) arena->free_lists[i] = NULL;
    arena->moving = m;
}

/* The place of `ptr` from now on. Moves its first `used` bytes if it is new. */
static void* keep(SlabArena* arena, void* ptr, size_t size, size_t used, size_t align) {
    Moving* m = arena->moving;
    size_t lo = 0, hi = m->n_ranges, mid = m->last_range; /* neighbours are common */
    for (; lo < hi; mid = (lo + hi) / 2) {
        if ((uint8_t*)ptr < m->ranges[mid].start) hi = mid;
        else if ((uint8_t*)ptr >= m->ranges[mid].end) lo = mid + 1;
        else {
            m->last_range = mid;
            if (m->ranges[mid].big) {
                m->ranges[mid].big->kept = 1;
                return ptr;
            }
            SlotCookie* cookie = cookie_of(ptr);
            if (cookie->generation == arena->generation) {
                int32_t cls = size_to_class(size); /* not arena_alloc(): it clears the memory */
                void* fresh = cls < NUM_SIZE_CLASSES
                    ? arena_bump_raw(arena, (size_t)SIZE_CLASS_BYTES[cls], align < 8 ? 8 : align)
                    : arena_alloc(arena, size, align);
                memcpy(fresh, ptr, used);
                m->work += size;
                cookie->generation = (uint64_t)(uintptr_t)fresh;
            }
            return (void*)(uintptr_t)cookie->generation;
        }
    }
    return ptr; /* older than the loop, or a constant */
}

static void keep_str(SlabArena* arena, TyStr** slot) {
    TyStr* s = *slot = (TyStr*)keep(arena, *slot, sizeof(TyStr), sizeof(TyStr), 8);
    size_t size = (size_t)s->len + 1;
    char* data = s->ptr ? (char*)keep(arena, s->ptr, size, size, 1) : NULL;
    if (data != s->ptr) s->ptr = data;
}

static void keep_buf(SlabArena* arena, Buf** slot) {
    Buf* b = *slot = (Buf*)keep(arena, *slot, sizeof(Buf), sizeof(Buf), 8);
    size_t used = (size_t)b->len + 1, size = (size_t)b->cap > used ? (size_t)b->cap : used;
    if (b->data) b->data = (char*)keep(arena, b->data, size, used, 1);
}

/* The elements wait for ty_rounds_free_end: arrays can be nested deeper than a
 * task has stack. */
static void keep_array(SlabArena* arena, TyArray** slot) {
    Moving* m = arena->moving;
    TyArray* arr = *slot = (TyArray*)keep(arena, *slot, sizeof(TyArray), sizeof(TyArray), 8);
    if (arr->next_kept) return;
    if (arr->data)
        arr->data = keep(arena, arr->data, (size_t)(arr->cap * arr->elem_size),
            (size_t)(arr->len * arr->elem_size), (size_t)arr->elem_align);
    if (m->last) m->last->next_kept = arr;
    else m->first = arr;
    m->last = arr->next_kept = arr;
}

int slab_arena_keep(SlabArena* arena, void* ptr) {
    Moving* m = arena->moving;
    if (!m) return 0;
    size_t lo = 0, hi = m->n_on_free;
    while (lo < hi) {
        size_t mid = (lo + hi) / 2;
        if ((uintptr_t)m->on_free[mid]->ptr < (uintptr_t)ptr) lo = mid + 1;
        else hi = mid;
    }
    if (lo < m->n_on_free && m->on_free[lo]->ptr == ptr) m->on_free[lo]->kept = 1;
    return 1;
}

/* Returns how much work it was, in bytes. */
static size_t free_end(SlabArena* arena, TyRounds* r) {
    Moving* m = arena->moving;
    BumpPage* entry = (BumpPage*)r->page;
    if (arena->out) keep_buf(arena, &arena->out);

    for (TyArray *arr = m->first, *prev = NULL; arr != prev; prev = arr, arr = arr->next_kept) {
        if (!arr->copy_elem) continue;
        for (int64_t i = 0; i < arr->len; i++) arr->copy_elem(arena, ty_array_get_ptr(arr, i));
        m->work += (size_t)(arr->len * arr->elem_size);
    }
    for (TyArray* arr = m->first; arr;) {
        TyArray* next = arr->next_kept;
        arr->next_kept = NULL;
        arr = next == arr ? NULL : next;
    }
    arena->moving = NULL;

    size_t handles = 0;
    for (size_t i = 0; i < m->n_on_free; i++) {
        OnFree* f = m->on_free[i];
        if (!f->kept) f->fn(f->ptr);
        else if (f->handle) ty_handle_own(arena, f->fn, f->ptr), handles++;
        else slab_arena_on_free(arena, f->fn, f->ptr);
    }
    m->work += handles * HANDLE_BYTES;

    arena->grown = r->grown + handles * HANDLE_BYTES;
    for (OversizedHdr *o = m->oversized, *next; o != r->oversized; o = next) {
        next = o->next;
        if (o->kept) {
            o->kept = 0;
            o->next = arena->oversized;
            arena->oversized = o;
            arena->grown += o->total_size;
        } else vm_release(o, o->total_size);
    }
    for (BumpPage *pg = m->pages, *next; pg != entry; pg = next) {
        next = pg->next;
#ifndef TY_DEBUG_ENABLED /* a lost pointer must crash there */
        size_t used = (size_t)(pg->bump_ptr - (uint8_t*)pg);
        if (!arena->spare && used <= 4 * TY_ROUNDS_MIN) {
            pg->bump_ptr = (uint8_t*)(pg + 1);
            arena->spare = pg;
            continue;
        }
#endif
        vm_release(pg, (size_t)(pg->end - (uint8_t*)pg));
    }
    for (size_t i = 0; i < m->n_ranges; i++) {
        if (m->ranges[i].start != (uint8_t*)r->start) continue;
#ifdef TY_DEBUG_ENABLED
        memset(r->start, 0xDD, (size_t)(m->ranges[i].end - m->ranges[i].start));
#endif
        entry->bump_ptr = (uint8_t*)r->start;
    }
    for (BumpPage* pg = arena->current_page; pg != entry;) {
        pg = pg->next;
        arena->grown += (size_t)(pg->bump_ptr - (uint8_t*)pg);
    }
    /* In proportion to the work, or a loop that keeps much would do little else. */
    size_t work = m->work;
    r->limit = arena_used(arena) + (2 * work > TY_ROUNDS_MIN ? 2 * work : TY_ROUNDS_MIN);
    free(m);
    return work;
}

void ty_rounds_free_end(SlabArena* arena, TyRounds* r) {
    free_end(arena, r);
    if (arena->return_limit > arena_used(arena)) arena->return_limit = arena_used(arena);
}

void ty_call_free_end(SlabArena* arena, TyCall* c) {
    size_t work = free_end(arena, &c->rounds);
    arena->return_limit = arena_used(arena) + 2 * work;
}

TyArray* ty_array_own(SlabArena* arena, TyArray* arr) {
    if (!arr) ty_abort();
    if (!atomic_load_explicit(&arr->shared, memory_order_relaxed)) return arr;
    return ty_array_copy(arena, arr);
}

void* ty_array_at(TyArray* arr, int64_t idx) {
    void* slot = ty_array_get_ptr(arr, idx);
    if (!slot) {
        fprintf(stderr, "array assignment: index %lld is out of range for length %lld\n",
            (long long)idx, arr ? (long long)arr->len : 0LL);
        ty_abort();
    }
    return slot;
}

void ty_array_set(TyArray* arr, int64_t idx, void* elem_bytes) {
    memcpy(ty_array_at(arr, idx), elem_bytes, (size_t)arr->elem_size);
}

/* Adds `count` elements from `src`, or from the array itself when src is NULL. */
static void array_append(SlabArena* arena, TyArray* arr, const void* src, int64_t count) {
    if (arr->len + count > arr->cap) {
        int64_t new_cap = arr->cap ? arr->cap * 2 : 8;
        if (new_cap < arr->len + count) new_cap = arr->len + count;
        size_t old_bytes = (size_t)(arr->cap * arr->elem_size);
        size_t new_bytes = (size_t)(new_cap * arr->elem_size);

        arr->data = arena_realloc(arena, arr->data, old_bytes, new_bytes,
            (size_t)arr->elem_align);
        arr->cap = new_cap;
    }

    memcpy((uint8_t*)arr->data + (size_t)(arr->len * arr->elem_size),
        src ? src : arr->data, (size_t)(count * arr->elem_size));
    arr->len += count;
}

void ty_array_push(SlabArena* arena, TyArray* arr, void* elem_bytes) {
    if (!arr || arr->elem_size <= 0) ty_abort();
    array_append(arena, arr, elem_bytes, 1);
}

void ty_array_extend(SlabArena* arena, TyArray* arr, TyArray* other) {
    if (!arr || !other) ty_abort();
    if (other->len == 0) return;
    if (arr->elem_size != other->elem_size) ty_abort();
    array_append(arena, arr, other == arr ? NULL : other->data, other->len);
}
