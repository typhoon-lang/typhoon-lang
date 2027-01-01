/* ty_mem.h — the memory of a task, and Buf, Str and arrays in it */

#pragma once
#include <stdint.h>
#include <stddef.h>
#include "atomic.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SlabArena SlabArena;

SlabArena* slab_arena_new(void);
SlabArena* slab_arena_new_small(void); /* same, for a few small values */
/* The same, starting in `size` bytes at `mem`, which stay the caller's. */
SlabArena* slab_arena_init(void* mem, size_t size);
void       slab_arena_free(SlabArena* arena);

/* Calls fn(ptr) when the arena is freed: for things it uses but does not hold. */
void slab_arena_on_free(SlabArena* arena, void (*fn)(void*), void* ptr);
/* Takes back one such request, the latest. Returns 0 if there is none. */
int  slab_arena_cancel(SlabArena* arena, void (*fn)(void*), void* ptr);

/* ── Loop rounds (see ty_mem.c) ─────────────────────────────────────────────── */

/* Where the arena was when a loop began: 6 words in types.rs. */
typedef struct TyRounds {
    void *page, *start, *oversized, *on_free;
    size_t grown, limit;
} TyRounds;

void ty_rounds_enter(SlabArena* arena, TyRounds* r);
int  ty_rounds_full(SlabArena* arena, TyRounds* r); /* worth freeing now? */
void ty_rounds_free_begin(SlabArena* arena, TyRounds* r);
void ty_rounds_free_end(SlabArena* arena, TyRounds* r);
/* The same for a call of a function that can reach itself: 7 words in recursion.rs. */
typedef struct TyCall {
    TyRounds rounds;
    size_t outer;
} TyCall;

int  ty_call_wanted(SlabArena* arena); /* should the next call free what it allocates? */
void ty_call_enter(SlabArena* arena, TyCall* c);
int  ty_call_full(SlabArena* arena, TyCall* c); /* on return: worth freeing now? */
void ty_call_free_end(SlabArena* arena, TyCall* c); /* after ty_rounds_free_begin */

/* For the TyCopyFn of something registered with slab_arena_on_free. Returns 1 if
 * the value is being kept, not copied; then `ptr` is not freed with the round. */
int  slab_arena_keep(SlabArena* arena, void* ptr);

/* A file or socket starts with this. `close` ends its use at once; the handle itself
 * stays until `release`, so that no other file takes its place while a name for it is
 * left. Without an arena nobody else closes it. */
typedef struct TyHandle { struct OnFree* owner; } TyHandle;
void ty_handle_own(SlabArena* arena, void (*release)(void*), void* handle);
void ty_handle_disown(void* handle);
void ty_copy_handle(SlabArena* arena, void* slot); /* a TyCopyFn */

/* ── allocating: memory starts out as zeros ─────────────────────────────────── */

int32_t size_to_class(size_t size);
void* slab_alloc(SlabArena* arena, int32_t size_class);
void  slab_free(SlabArena* arena, void* ptr, int32_t size_class);
void* slab_alloc_sized(SlabArena* arena, int64_t size);
/* Whether `arena` allocated `ptr`. */
int slab_verify_generation(SlabArena* arena, void* ptr);

/* Must match "%struct.Str" in the compiler. A '\0' follows the text, for C, but is
 * not part of it. */
typedef struct {
    char* ptr;
    int32_t len;
} TyStr;

/* ── Buf (string builder) ───────────────────────────────────────────────────── */

typedef struct Buf {
    char*   data;
    int64_t len;
    int64_t cap;
} Buf;

Buf*  ty_buf_new(SlabArena* arena);
Buf*  ty_buf_new_sized(SlabArena* arena, int64_t cap);
Buf*  ty_buf_from(SlabArena* arena, const char* bytes, int64_t len);
/* Outside any task's memory: on its way through a channel. Only to be read. */
Buf*  ty_buf_new_heap(const char* bytes, int64_t len);
void  ty_buf_free_heap(Buf* b);
void  ty_buf_push_str(SlabArena* arena, Buf* b, TyStr* s);
void  ty_buf_push_byte(SlabArena* arena, Buf* b, char c);
/* What "{value}" puts in a text. */
void  ty_buf_push_int(SlabArena* arena, Buf* b, int64_t n);
void  ty_buf_push_bool(SlabArena* arena, Buf* b, int32_t value);
void  ty_buf_push_float(SlabArena* arena, Buf* b, double v, int32_t is_64_bit);
TyStr* ty_buf_into_str(SlabArena* arena, Buf* b);
Buf*   slab_arena_out(SlabArena* arena); /* what the task is printing */
int64_t ty_buf_len(SlabArena* arena, Buf* b);
char    ty_buf_byte(SlabArena* arena, Buf* b, int64_t idx); /* 0 when out of range */

int64_t ty_str_len(TyStr* s);
int32_t ty_str_eq(TyStr* a, TyStr* b);
TyStr*  ty_str_join(SlabArena* arena, TyStr* a, TyStr* b);
char    ty_str_byte(TyStr* s, int64_t idx);

/* ── TyArray (dynamic array) ────────────────────────────────────────────────── */

/* Replaces the value in `slot` with a deep copy that lives in `arena`. Values
 * are copied this way when they cross to another task, because each task's
 * memory is freed when it finishes. The compiler generates one per type. */
typedef void (*TyCopyFn)(SlabArena* arena, void* slot);
void ty_copy_str(SlabArena* arena, void* slot);
void ty_copy_buf(SlabArena* arena, void* slot);
void ty_copy_array(SlabArena* arena, void* slot);

typedef struct TyArray {
    void*   data;
    int64_t len;
    int64_t cap;
    int64_t elem_size;
    int64_t elem_align;
    /* Set once another name may refer to this array. Arrays are values in the
     * language, so a shared one is copied before it is changed. */
    _Atomic(int32_t) shared;
    TyCopyFn copy_elem; /* NULL when elements hold no task memory */
    struct TyArray* next_kept; /* NULL except while a loop frees its rounds */
} TyArray;

/* data == NULL: the caller fills in arr->data */
TyArray* ty_array_from_fixed(SlabArena* arena, void* data,
                              int64_t len, int64_t elem_size, int64_t elem_align,
                              TyCopyFn copy_elem);
void*    ty_array_get_ptr(TyArray* arr, int64_t idx);
void*    ty_array_at(TyArray* arr, int64_t idx); /* aborts when out of range */
void     ty_array_push(SlabArena* arena, TyArray* arr, void* elem_bytes);
void     ty_array_extend(SlabArena* arena, TyArray* arr, TyArray* other);
TyArray* ty_array_share(TyArray* arr);
TyArray* ty_array_copy(SlabArena* arena, TyArray* arr);
TyArray* ty_array_slice(SlabArena* arena, TyArray* arr, int64_t from, int64_t len); /* a copy */
TyArray* ty_array_own(SlabArena* arena, TyArray* arr); /* arr, or a copy if shared */
void     ty_array_set(TyArray* arr, int64_t idx, void* elem_bytes); /* aborts when out of range */

#ifdef __cplusplus
}
#endif
