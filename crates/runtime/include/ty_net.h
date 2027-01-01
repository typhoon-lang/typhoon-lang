/* ty_net.h — TCP sockets, as crates/stdlib/src/std/net.ty declares them */

#pragma once
#include <stdint.h>
#include "atomic.h"
#include "platform.h"
#include "ty_mem.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct TyNetwork { uint32_t _tag; } TyNetwork;

typedef struct TyListener {
    TyHandle handle;
    ty_fd_t sock;
    int closed;
    _Atomic(int) uses; /* 1, and 1 for each task in accept(): the last one frees it */
} TyListener;
typedef struct TySocket {
    TyHandle handle;
    ty_fd_t sock;
    int closed;
    _Atomic(int) half_count; /* halves of a split() that are still open */
} TySocket;
typedef struct TyReadSocket  { TyHandle handle; TySocket* sock; int closed; } TyReadSocket;
typedef struct TyWriteSocket { TyHandle handle; TySocket* sock; int closed; } TyWriteSocket;

/* How the compiler lays out `enum Result<T, E> { Ok(T), Err(E) }` in result.ty: the
 * tag, then one slot per variant.
 *
 * Returned through a last parameter, never by value: on Windows x64 a struct over 8
 * bytes crosses by a hidden pointer. The compiler does the same, see
 * `needs_out_result_abi`. */
typedef struct TyResult_Listener_i32 {
	int32_t tag; /* 0 = Ok, 1 = Err */
	TyListener* value;
	int32_t err;
} TyResult_Listener_i32;

typedef struct TyResult_Socket_i32 {
	int32_t tag;
	TySocket* value;
	int32_t err;
} TyResult_Socket_i32;

typedef struct TyResult_Buf_i32 {
	int32_t tag;
	struct Buf* value;
	int32_t err; /* 0 when the other side closed */
} TyResult_Buf_i32;

typedef struct TyResult_i32_i32 {
	int32_t tag;
	int32_t value;
	int32_t err;
} TyResult_i32_i32;

typedef struct {
    TyReadSocket*  read;
    TyWriteSocket* write;
} TySplitResult;

void ty_net_init(void);
TyNetwork* ty_net_global(void);

void __ty_rt__Network__listen(void* task, TyNetwork* self, TyStr* addr, TyResult_Listener_i32* out);
void __ty_rt__Network__dial(void* task, TyNetwork* self, TyStr* addr, TyResult_Socket_i32* out);
void __ty_rt__Listener__accept(void* task, TyListener* self, TyResult_Socket_i32* out);
void __ty_rt__Listener__close(void* task, TyListener* self);
void __ty_rt__Socket__close(void* task, TySocket* self);
void __ty_rt__Socket__split(void* task, TySocket* self, TySplitResult* out);
void __ty_rt__ReadSocket__close(void* task, TyReadSocket* self);
void __ty_rt__WriteSocket__close(void* task, TyWriteSocket* self);

void __ty_rt__Socket__read_buf(void* task, TySocket* self, int64_t max, TyResult_Buf_i32* out);
void __ty_rt__ReadSocket__read_buf(void* task, TyReadSocket* self, int64_t max, TyResult_Buf_i32* out);
void __ty_rt__Socket__write_str(void* task, TySocket* self, TyStr* s, TyResult_i32_i32* out);
void __ty_rt__WriteSocket__write_str(void* task, TyWriteSocket* self, TyStr* s, TyResult_i32_i32* out);
/* What those call. */
void __ty_rt__Socket__read(void* task, TySocket* self, char* buf, int32_t cap, TyResult_i32_i32* out);
void __ty_rt__Socket__write(void* task, TySocket* self, char* buf, int32_t len, TyResult_i32_i32* out);

#ifdef __cplusplus
}
#endif
