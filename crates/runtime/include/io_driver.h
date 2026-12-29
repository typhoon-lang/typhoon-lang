/*
 * io_driver.h — hands I/O results to coroutines.
 *
 * Operations are submitted with ty_io_submit() (ty_io_backend.h), which parks
 * the calling coroutine. The platform backend finishes the operation and calls
 * ty_io_wake_coro(); the coroutine then reads the result with ty_io_take_result().
 */

#pragma once
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Bytes transferred (or the accepted socket), or -errno. */
int64_t ty_io_take_result(void* coro);
void ty_coro_set_io_result(void* coro, int64_t res);
void ty_io_wake_coro(void* coro, int64_t result); /* callable from any thread */

#ifdef __cplusplus
}
#endif
