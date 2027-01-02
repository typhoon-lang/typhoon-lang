/* ty_io_backend.c — see ty_io_backend.h */

#ifndef _GNU_SOURCE
#define _GNU_SOURCE /* preadv2 */
#endif
#include "ty_io_backend.h"
#include "scheduler.h"
#include "ty_io.h" /* TyFile */
#ifndef _WIN32
#include <errno.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <unistd.h>
#endif

TyIoBackend* ty_io_backend;

#ifndef _WIN32
/* noinline: see net_error() in ty_net.c. */
__attribute__((noinline)) int64_t ty_io_try(const TyIoOp* op) {
    int fd = (int)op->fd;
    int64_t n;
    do {
        if (op->type == TY_IO_OP_READ) n = read(fd, op->buf, op->len);
        else if (op->type == TY_IO_OP_ACCEPT) n = accept(fd, NULL, NULL);
        else if (op->type == TY_IO_OP_CONNECT) {
            int err = 0;
            socklen_t len = sizeof(err);
            n = getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len);
            if (n == 0 && err != 0) return -(int64_t)err;
            /* macOS may wake us just before it stores the error: no peer, no connection. */
            struct sockaddr_storage peer;
            len = sizeof(peer);
            if (n == 0 && getpeername(fd, (struct sockaddr*)&peer, &len) != 0) return -EAGAIN;
        }
        else if (!op->file) n = send(fd, op->buf, op->len, TY_MSG_NOSIGNAL);
        else n = write(fd, op->buf, op->len);
    } while (n < 0 && errno == EINTR);
    return n < 0 ? -(int64_t)errno : n;
}

/* ── sockets ─────────────────────────────────────────────────────────────── */

#define WATCH_BLOCK 1024

/* By descriptor. Never freed: news about a closed socket can still arrive. */
static TyIoWatch* watch_of(int fd) {
    static _Atomic(TyIoWatch*) blocks[4096];
    if (fd < 0 || fd >= 4096 * WATCH_BLOCK) return NULL;
    _Atomic(TyIoWatch*)* at = &blocks[fd / WATCH_BLOCK];
    TyIoWatch* block = atomic_load_explicit(at, memory_order_acquire);
    if (!block) {
        TyIoWatch* fresh = (TyIoWatch*)calloc(WATCH_BLOCK, sizeof(TyIoWatch));
        if (!fresh) return NULL;
        if (atomic_compare_exchange_strong_explicit(at, &block, fresh, memory_order_acq_rel, memory_order_acquire))
            block = fresh;
        else free(fresh); /* another task was faster */
    }
    return &block[fd % WATCH_BLOCK];
}

void ty_io_ready(TyIoWatch* watch, int read, int write, TySchedWakeFn wake) {
    _Atomic(uintptr_t)* slots[2] = { read ? &watch->reader : NULL, write ? &watch->writer : NULL };
    for (int i = 0; i < 2; i++) {
        if (!slots[i]) continue;
        uintptr_t was = atomic_exchange_explicit(slots[i], TY_IO_READY, memory_order_seq_cst);
        if (was != 0 && was != TY_IO_READY) wake(((TyIoOp*)was)->coro, 0);
    }
}

/* Read or write at once, which nearly always works, and wait only if it does not. */
static int64_t socket_run(TyIoOp* op) {
    ty_io_turn();
    for (;;) {
        int64_t n = ty_io_try(op);
#ifdef __APPLE__ /* is short of network memory for a moment, and the connection is fine */
        if (n == -ENOBUFS) {
            ty_yield();
            continue;
        }
#endif
        if (n != -EAGAIN) return n;
        TyIoWatch* watch = watch_of((int)op->fd);
        if (!watch) return -ENOMEM;
        if (!atomic_load_explicit(op->watched, memory_order_acquire)) {
            /* The reader and the writer may both come here: that does no harm. */
            int rc = ty_io_backend->watch(ty_io_backend, (int)op->fd, watch);
            if (rc < 0) return rc;
            atomic_store_explicit(op->watched, 1, memory_order_release);
        }
        op->slot = op->type == TY_IO_OP_WRITE ? &watch->writer : &watch->reader;
        uintptr_t ready = TY_IO_READY;
        if (atomic_compare_exchange_strong_explicit(op->slot, &ready, 0, memory_order_seq_cst, memory_order_seq_cst))
            continue; /* perhaps since we tried */
        ty_io_park(op);
        atomic_store_explicit(op->slot, 0, memory_order_seq_cst); /* before we try */
    }
}

static int slot_wait(TyIoOp* op) {
    void* coro = op->coro; /* once it is in the slot, the task may run and end */
    uintptr_t none = 0;
    if (!atomic_compare_exchange_strong_explicit(op->slot, &none, (uintptr_t)op, memory_order_seq_cst, memory_order_seq_cst)) {
        TY_ASSERT(none == TY_IO_READY, "two tasks read or write one socket");
        ty_io_wake_coro(coro, 0);
    }
    return 0;
}
#endif

#ifndef _WIN32
/* -EAGAIN: it has to come from the disk, so wait for it without keeping a worker. Writing
 * only fills the system's memory. On macOS reads may keep a worker for a moment: kqueue
 * never says that the end of a file is ready.
 * shortcut: a disk that is too slow for what is written does too; give writes a thread if
 * that is ever noticed. */
static int64_t file_try(const TyIoOp* op) {
#if defined(__linux__) && defined(RWF_NOWAIT)
    if (op->type == TY_IO_OP_READ) {
        struct iovec to = { op->buf, op->len };
        ssize_t n = preadv2((int)op->fd, &to, 1, -1, RWF_NOWAIT);
        return n < 0 ? -EAGAIN : n; /* not every file system can: io_uring does it then */
    }
#endif
    return ty_io_try(op);
}
#endif

static void* call_thread(void* arg) {
    TyIoOp* op = (TyIoOp*)arg;
    int64_t result = op->call(op->buf);
    ty_io_wake_coro(op->coro, result); /* do not touch op after this */
    return NULL;
}

int ty_io_submit(TyIoOp* op) {
    if (op->type == TY_IO_OP_CALL) {
        /* shortcut: as many threads as calls, use a few for all if programs make thousands */
        TyThread t;
        if (ty_thread_create(&t, call_thread, op)) ty_thread_detach(t);
        else call_thread(op);
        return 0;
    }
#ifndef _WIN32
    if (op->slot) return slot_wait(op);
#endif
    return ty_io_backend->submit(ty_io_backend, op);
}

int64_t ty_io_run(TyIoOp* op) {
    if (!ty_current_coro_raw()) {
        ty_stderr_write("typhoon: I/O outside a task\n");
        TY_TRAP();
    }
#ifndef _WIN32
    if (op->file && op->file->regular) {
        ty_io_turn();
        int64_t n = file_try(op);
        if (n != -EAGAIN) return n;
    }
    if (op->watched) return socket_run(op);
    if (op->type == TY_IO_OP_ACCEPT) {
        /* Take a connection that is already waiting without parking, so that a burst
         * of them does not overflow the listen queue. Listeners are non-blocking. */
        int64_t n = ty_io_try(op);
        if (n != -EAGAIN) return n;
    }
    if (op->type == TY_IO_OP_CONNECT) {
        if (connect((int)op->fd, (const struct sockaddr*)op->buf, (socklen_t)op->len) == 0) return 0;
        if (errno != EINPROGRESS && errno != EINTR) return -(int64_t)errno;
    }
#endif
    return ty_io_park(op);
}

int ty_io_poll(void) {
    return ty_io_backend->poll(ty_io_backend, ty_io_wake_coro, 0);
}
