/* ty_io_kqueue.c — macOS backend, see ty_io_backend.h
 *
 * kqueue says when an fd is ready, not when an operation is done: poll() makes
 * the actual read, write or accept. kevent64() is safe to call from any thread. */

#ifdef __APPLE__

#include <sys/types.h>
#include <sys/event.h>
#include <sys/time.h>
#include <unistd.h>
#include <errno.h>
#include <string.h>
#include <stdlib.h>
#include <sys/socket.h>
#include "ty_io_backend.h"

#define MAX_EVENTS 64

typedef struct {
    TyIoBackend base;
    int kq;
} KqBackend;

/* Wake us when op->fd is ready. */
static int kq_submit(TyIoBackend* base, TyIoOp* op) {
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.ident = (uint64_t)op->fd;
    ev.filter = op->type == TY_IO_OP_WRITE ? EVFILT_WRITE : EVFILT_READ; /* ACCEPT: READ */
    /* One registration per waiting task, not per fd, or a second task that waits
     * for the same fd would replace the first. VANISHED: closing the fd wakes them. */
    ev.flags = EV_ADD | EV_ENABLE | EV_ONESHOT | EV_DISPATCH2 | EV_VANISHED;
    ev.udata = (uint64_t)(uintptr_t)op;
    TY_TSAN_RELEASE(op);
    return kevent64(((KqBackend*)base)->kq, &ev, 1, NULL, 0, 0, NULL) < 0 ? -errno : 0;
}

static void kq_interrupt(TyIoBackend* base) {
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.filter = EVFILT_USER;
    ev.fflags = NOTE_TRIGGER;
    kevent64(((KqBackend*)base)->kq, &ev, 1, NULL, 0, 0, NULL);
}

static int kq_poll(TyIoBackend* base, TySchedWakeFn wake, int block) {
    struct kevent64_s events[MAX_EVENTS];
    struct timespec now = { 0, 0 };
    int n = kevent64(((KqBackend*)base)->kq, NULL, 0, events, MAX_EVENTS, 0, block ? NULL : &now);

    for (int i = 0; i < n; i++) {
        if (events[i].filter == EVFILT_USER) {
            if (!block) kq_interrupt(base); /* meant for the thread that blocks */
            continue;
        }
        TyIoOp* op = (TyIoOp*)(uintptr_t)events[i].udata;
        TY_TSAN_ACQUIRE(op);
        int64_t result;
        if (events[i].flags & EV_VANISHED) {
            wake(op->coro, -EBADF); /* the number may belong to a new fd by now */
            continue;
        }
        if (op->type == TY_IO_OP_WRITE)       result = write((int)op->fd, op->buf, op->len);
        else if (op->type == TY_IO_OP_ACCEPT) result = accept((int)op->fd, NULL, NULL);
        else                                  result = read((int)op->fd, op->buf, op->len);
        if (result < 0) result = -(int64_t)errno;
        /* Not ready after all, interrupted, or macOS is short of network memory
         * for a moment (the connection is fine): wait for the next event. */
        if (result == -EAGAIN || result == -EINTR || result == -ENOBUFS) {
            result = kq_submit(base, op);
            if (result == 0) continue;
        }
        wake(op->coro, result); /* do not touch op after this */
    }
    return n < 0 ? 0 : n;
}

TyIoBackend* ty_io_backend_new(void) {
    KqBackend* b = (KqBackend*)calloc(1, sizeof(KqBackend));
    if (!b) return NULL;
    b->base = (TyIoBackend){ kq_submit, kq_poll, kq_interrupt };
    b->kq = kqueue();
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.filter = EVFILT_USER; /* for kq_interrupt() */
    ev.flags = EV_ADD | EV_CLEAR;
    if (b->kq < 0 || kevent64(b->kq, &ev, 1, NULL, 0, 0, NULL) < 0) {
        ty_io_backend_destroy(&b->base);
        return NULL;
    }
    return &b->base;
}

void ty_io_backend_destroy(TyIoBackend* base) {
    KqBackend* b = (KqBackend*)base;
    if (b->kq >= 0) close(b->kq);
    free(b);
}

#endif /* __APPLE__ */
