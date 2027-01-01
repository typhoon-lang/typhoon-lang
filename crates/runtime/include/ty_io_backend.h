/* ty_io_backend.h — how a task waits for reads, writes and connections.
 *
 * Each platform has one backend, shared by all workers: kqueue on macOS, io_uring
 * and epoll on Linux, IOCP on Windows. Any worker may submit, and whichever polls next
 * delivers what has completed, no matter who submitted it. */

#pragma once
#include "platform.h"
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>

#ifdef __cplusplus
extern "C" {
#endif

enum { TY_IO_OP_READ = 1, TY_IO_OP_WRITE, TY_IO_OP_ACCEPT, TY_IO_OP_CONNECT };

/* Lives on the stack of the task that waits for it, so it is valid until then. */
typedef struct TyIoOp {
  int type;
  ty_fd_t fd;
  void* buf; /* CONNECT: the address */
  size_t len;
  void* coro;          /* filled in by ty_io_run() */
  struct TyFile* file; /* NULL: `fd` is a socket */
} TyIoOp;

typedef void (*TySchedWakeFn)(void* coro, int64_t result);

typedef struct TyIoBackend {
  /* Returns 0, or -errno if the operation will not complete. */
  int (*submit)(struct TyIoBackend* backend, TyIoOp* op);
  /* Deliver what has completed. With `block`, first wait until something has or
   * interrupt() is called; only one thread at a time may block. */
  int (*poll)(struct TyIoBackend* backend, TySchedWakeFn wake, int block);
  /* End the blocking poll(), or the next one if none is in progress. */
  void (*interrupt)(struct TyIoBackend* backend);
} TyIoBackend;

/* Of this platform; NULL if the system is out of memory or descriptors. */
TyIoBackend* ty_io_backend_new(void);
void ty_io_backend_destroy(TyIoBackend* backend);

extern TyIoBackend* ty_io_backend;

/* Runs `op` and waits for it; other tasks run meanwhile. Returns the bytes
 * transferred, the accepted socket or 0 for CONNECT, or -errno. */
int64_t ty_io_run(TyIoOp* op);
/* POSIX: do it now that the system says `fd` is ready. -EAGAIN: it is not. */
int64_t ty_io_try(const TyIoOp* op);
int ty_io_poll(void);

/* `op` reaches the thread that completes it through the kernel: tell TSan. */
#ifdef TY_TSAN
#  include <sanitizer/tsan_interface.h>
#  define TY_TSAN_RELEASE(p) __tsan_release((void*)(p))
#  define TY_TSAN_ACQUIRE(p) __tsan_acquire((void*)(p))
#else
#  define TY_TSAN_RELEASE(p) ((void)0)
#  define TY_TSAN_ACQUIRE(p) ((void)0)
#endif

#ifdef __cplusplus
}
#endif
