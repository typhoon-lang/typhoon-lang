#include "ty_io_backend.h"
#include "io_driver.h"
#include "scheduler.h"
#include "atomic.h"
#include <string.h>
#ifndef _WIN32
#include <errno.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

/*
 * IO backend dispatcher: the mock (unit tests), else the platform backend
 * (IOCP/kqueue/io_uring), else plain system calls where the platform backend
 * could not start (containers often forbid io_uring).
 */

/* ── Mock backend for testing ─────────────────────────────────────────────── */

#define MOCK_CAP 1024
static TyIoOp mock_ops[MOCK_CAP];
static int mock_head = 0;
static int mock_count = 0;
static int use_mock = 0;

void ty_io_backend_use_mock(int use) {
    use_mock = use;
    if (!use) {
        mock_head = 0;
        mock_count = 0;
        memset(mock_ops, 0, sizeof(mock_ops));
    }
}

int ty_io_mock_count(void) { return mock_count; }

const TyIoOp* ty_io_mock_get(int idx) {
    if (idx < 0 || idx >= mock_count) return NULL;
    int i = (mock_head + idx) % MOCK_CAP;
    return &mock_ops[i];
}

void ty_io_mock_complete(int idx, int64_t result) {
    if (idx < 0 || idx >= mock_count) return;
    int i = (mock_head + idx) % MOCK_CAP;
    void* coro = mock_ops[i].coro;
    ty_io_wake_coro(coro, result);
}

/* ── plain system calls ──────────────────────────────────────────────────── */

#ifndef _WIN32
/* noinline: a coroutine may resume on another thread after ty_yield(), and the
 * compiler may otherwise keep using the address of the old thread's errno. */
__attribute__((noinline))
static int64_t io_try(const TyIoOp* op) {
    int64_t n;
    do {
        if (op->type == TY_IO_OP_READ) n = read((int)op->fd, op->buf, op->len);
        else if (op->type == TY_IO_OP_ACCEPT) n = accept((int)op->fd, NULL, NULL);
        else if (op->is_socket) n = send((int)op->fd, op->buf, op->len, TY_MSG_NOSIGNAL);
        else n = write((int)op->fd, op->buf, op->len);
    } while (n < 0 && errno == EINTR);
    return n < 0 ? -(int64_t)errno : n;
}
#endif

/* shortcut: polls while the socket is not ready, so an idle server uses CPU.
 * Add an epoll backend if running without io_uring matters. */
static int64_t io_without_backend(const TyIoOp* op) {
#ifdef _WIN32
    (void)op;
    return -(int64_t)ERROR_NOT_SUPPORTED;
#else
    int64_t n;
    while ((n = io_try(op)) == -EAGAIN) ty_yield();
    return n;
#endif
}

/* ── submit ───────────────────────────────────────────────────────────────── */

void ty_io_submit(const TyIoOp* op) {
    if (use_mock) {
        if (mock_count >= MOCK_CAP) {
            ty_coro_set_io_result(op->coro, -1);
            return;
        }
        mock_ops[(mock_head + mock_count) % MOCK_CAP] = *op;
        mock_count++;
        return;
    }

    Worker* w = ty_sched_current_worker();
    TyIoBackend* be = w ? w->io_backend : NULL;
    if (!be) {
        ty_coro_set_io_result(op->coro, io_without_backend(op));
        return;
    }

#ifndef _WIN32
    /* Take a connection that is already waiting without parking, so that a burst
     * of them does not overflow the listen queue. Listeners are non-blocking. */
    if (op->type == TY_IO_OP_ACCEPT) {
        int64_t n = io_try(op);
        if (n != -EAGAIN) {
            ty_coro_set_io_result(op->coro, n);
            return;
        }
    }
#endif

    ty_io_waits_add(1);
    ty_coro_set_blocked();
    if (!be->readiness_based) {
        /* io_uring, IOCP: the operation may complete, and this coroutine resume
         * on another worker, at any moment after the submit. So the scheduler
         * submits, once our context is saved (worker_resume_coro). */
        ty_io_park_coro_deferred((SlabArena*)ty_current_arena(), be, (TyIoOp*)op);
        ty_io_waits_add(-1);
        return;
    }
    int rc = be->submit(be, op);
    if (rc < 0) {
        ty_io_waits_add(-1);
        ty_coro_set_running(); /* nothing will wake us: we never parked */
        ty_coro_set_io_result(op->coro, rc);
        return;
    }
    ty_coro_block_and_yield();
    ty_io_waits_add(-1); /* not the one who wakes us: see all_tasks_wait() */
}

/* ── poll ─────────────────────────────────────────────────────────────────── */

int ty_io_poll(void) {
    if (use_mock) return 0;
    Worker* w = ty_sched_current_worker();
    TyIoBackend* be = w ? w->io_backend : NULL;
    return be ? be->poll(be, ty_io_wake_coro, 0) : 0;
}
