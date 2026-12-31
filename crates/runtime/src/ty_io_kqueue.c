/*
 * ty_io_kqueue.c — macOS kqueue backend for Typhoon IO
 *
 * REWRITTEN: single shared kqueue fd for the whole process, not one per
 * scheduler worker thread. This is the direct macOS translation of the
 * shared-reactor pattern Go's netpoller and Tokio's mio reactor both
 * use — kevent() is explicitly documented as safe for concurrent calls
 * from multiple threads against the same kq fd, so this is the natural
 * fit, not a workaround.
 *
 * Why this changed from one-kq-per-worker: with a private kq per
 * worker, an op registered by whichever worker happened to call
 * submit() could only ever be seen by that SAME worker's own poll()
 * loop. A coroutine that submitted a read and then got stolen to a
 * different worker (completely normal, expected work-stealing) left
 * its readiness event sitting unseen in its *original* worker's kq
 * until that worker got back around to polling — a latency/fairness
 * gap, not a hard failure the way the equivalent bug was on Windows
 * (see ty_io_iocp.c's rewrite), but a real gap all the same, present
 * on every op that outlives a steal.
 *
 * submit() registers EVFILT_READ/EVFILT_WRITE with EV_ONESHOT + udata=op
 * against the one shared kq. poll() calls kevent64 with zero timeout,
 * then performs the actual read()/write()/accept() syscall (kqueue is
 * readiness-based, not completion-based), and wakes the coro. Whichever
 * worker happens to call poll() next picks up whatever's ready,
 * regardless of which worker originally submitted it — the kernel's
 * own readiness delivery does the work-stealing-equivalent distribution
 * for us, so nothing else in this file needed to change to get that
 * property.
 */

#ifdef __APPLE__

#include <sys/types.h>
#include <sys/event.h>
#include <sys/time.h>
#include <unistd.h>
#include <errno.h>
#include <string.h>
#include <stdlib.h>
#include <sys/socket.h>

#include "ty_io_kqueue.h"
#include "io_driver.h"
#include "atomic.h"
#include "platform.h" /* TyMutex — guards the singleton create/destroy path */

#define MAX_EVENTS 64

/* Wake us when op->fd is ready. `op` lives on the stack of the coroutine that
 * waits for it, so it stays valid until that coroutine is woken: there is no
 * request pool that could run out. */
static int kq_submit(TyIoBackend* base, const TyIoOp* op) {
    TyKqBackend* b = (TyKqBackend*)base;
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.ident = (uint64_t)op->fd;
    ev.filter = op->type == TY_IO_OP_WRITE ? EVFILT_WRITE : EVFILT_READ; /* ACCEPT: READ */
    /* One registration per waiting task, not per fd, or a second task that waits
     * for the same fd would replace the first. VANISHED: closing the fd wakes them. */
    ev.flags = EV_ADD | EV_ENABLE | EV_ONESHOT | EV_DISPATCH2 | EV_VANISHED;
    ev.udata = (uint64_t)(uintptr_t)op;
    TY_TSAN_RELEASE(op);
    /* kevent64() is safe for concurrent use on one kq. */
    return kevent64(b->kq, &ev, 1, NULL, 0, 0, NULL) < 0 ? -errno : 0;
}

/* ── poll ─────────────────────────────────────────────────────────────────── */

/* Whichever worker calls this next drains whatever is ready on the shared kq. */
static void kq_interrupt(TyIoBackend* base) {
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.filter = EVFILT_USER;
    ev.fflags = NOTE_TRIGGER;
    kevent64(((TyKqBackend*)base)->kq, &ev, 1, NULL, 0, 0, NULL);
}

static int kq_poll(TyIoBackend* base, TySchedWakeFn wake, int block) {
    TyKqBackend* b = (TyKqBackend*)base;
    struct kevent64_s events[MAX_EVENTS];
    struct timespec now = { 0, 0 };
    int n = kevent64(b->kq, NULL, 0, events, MAX_EVENTS, 0, block ? NULL : &now);

    for (int i = 0; i < n; i++) {
        if (events[i].filter == EVFILT_USER) {
            if (!block) kq_interrupt(base); /* meant for the thread that blocks */
            continue;
        }
        TyIoOp* op = (TyIoOp*)(uintptr_t)events[i].udata;
        TY_TSAN_ACQUIRE(op);
        int64_t result;
        /* kqueue is readiness-based: perform the actual syscall now. */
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

/* ── shared singleton kq fd ──────────────────────────────────────────────
 *
 * Every worker calls ty_kq_backend_new() once during its own startup
 * (unchanged call site — the scheduler doesn't need to know this became
 * a singleton). First caller actually creates the kqueue fd; every
 * caller after that gets the SAME TyKqBackend* back and a bumped
 * refcount. ty_kq_backend_destroy() only actually closes the fd once
 * every worker that got a reference has released it.
 *
 * Double-checked locking under g_lock: cheap fast path once created
 * (a single atomic load), only ever contends during the brief startup
 * window while workers are spinning up.
 * ────────────────────────────────────────────────────────────────────── */

static TyMutex g_lock;
static TyKqBackend* g_backend = NULL;
static int g_refcount = 0;

/* Guards first-ever init of g_lock itself. A plain int flag here would
 * be a genuine data race if two threads ever called
 * ty_kq_backend_new() for the first time concurrently — both could see
 * "not yet initialized" and both call ty_mutex_init() on the same
 * TyMutex simultaneously, which is undefined behavior. The current
 * scheduler.c happens to call this from a single serial loop on the
 * main thread during ty_sched_init(), not concurrently from each
 * worker's own thread, so this race isn't live against today's actual
 * caller — but a singleton's whole point is to be correct regardless
 * of caller pattern, not to quietly depend on that. CAS-based
 * once-guard instead: exactly one thread wins the race to actually
 * call ty_mutex_init(); everyone else spins on the state flag until
 * it's ready, rather than racing the init call itself. */
static _Atomic(int) g_lock_state = 0; /* 0=uninit, 1=initializing, 2=ready */

static void ensure_lock_inited(void) {
    int expected = 0;
    if (atomic_compare_exchange_strong_explicit(&g_lock_state, &expected, 1,
            memory_order_acq_rel, memory_order_acquire)) {
        ty_mutex_init(&g_lock);
        atomic_store_explicit(&g_lock_state, 2, memory_order_release);
        return;
    }
    while (atomic_load_explicit(&g_lock_state, memory_order_acquire) != 2) {
        /* busy-wait — this window is one mutex_init() call, contended
         * only during the brief process-startup race, if ever. */
    }
}

TyKqBackend* ty_kq_backend_new(void) {
    ensure_lock_inited();
    ty_mutex_lock(&g_lock);

    if (g_backend) {
        g_refcount++;
        ty_mutex_unlock(&g_lock);
        return g_backend;
    }

    TyKqBackend* b = (TyKqBackend*)malloc(sizeof(TyKqBackend));
    if (!b) {
        ty_mutex_unlock(&g_lock);
        return NULL;
    }
    memset(b, 0, sizeof(*b));

    b->kq = kqueue();
    struct kevent64_s ev;
    memset(&ev, 0, sizeof(ev));
    ev.filter = EVFILT_USER; /* for kq_interrupt() */
    ev.flags = EV_ADD | EV_CLEAR;
    if (b->kq < 0 || kevent64(b->kq, &ev, 1, NULL, 0, 0, NULL) < 0) {
        if (b->kq >= 0) close(b->kq);
        free(b);
        ty_mutex_unlock(&g_lock);
        return NULL;
    }

    b->base.impl = b;
    b->base.submit = kq_submit;
    b->base.poll = kq_poll;
    b->base.interrupt = kq_interrupt;
    b->base.readiness_based = 1;

    g_backend = b;
    g_refcount = 1;
    ty_mutex_unlock(&g_lock);
    return b;
}

void ty_kq_backend_destroy(TyKqBackend* b) {
    if (!b) return;
    ensure_lock_inited();
    ty_mutex_lock(&g_lock);

    if (b != g_backend) {
        /* Not the singleton — shouldn't happen given every caller gets
         * the same pointer back from ty_kq_backend_new(), but fail
         * safe rather than double-free something unexpected. */
        ty_mutex_unlock(&g_lock);
        return;
    }

    g_refcount--;
    if (g_refcount > 0) {
        ty_mutex_unlock(&g_lock);
        return; /* other workers still holding a reference */
    }

    if (b->kq >= 0) {
        close(b->kq);
        b->kq = -1;
    }
    free(b);
    g_backend = NULL;
    ty_mutex_unlock(&g_lock);
}

#endif /* __APPLE__ */
