/* ty_io_uring.c — Linux backend, see ty_io_backend.h
 *
 * The submission queue is plain shared memory for a single writer, hence
 * submit_lock. Completions are drained under a try-lock: whoever holds it sees
 * all of them, so nobody else needs to wait.
 *
 * ACCEPT does not go through the ring but waits in an epoll set. A ring
 * request keeps its socket open, and when a process is killed the kernel
 * tears its ring down later, in the background: for some 10 ms the port of
 * a dead server still took connections, and a new server could not have it.
 * An epoll set does not keep its sockets open.
 *
 * CONNECT waits there too, and so do tasks that read or write a socket: see
 * socket_run() in ty_io_backend.c. Only files go through the ring, which is one for all
 * workers, and the kernel does what it is asked to under a lock. Without io_uring (an
 * old kernel, or a container that forbids it) there is no ring, and ring_fd is -1.
 */

#ifdef __linux__

#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <string.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/epoll.h>
#include <sys/stat.h>
#include <sys/eventfd.h>
#include <linux/io_uring.h>

#include "ty_io_backend.h"
#include "scheduler.h"
#include "atomic.h"

#define RING_ENTRIES 256

/* CQ ring sizing: every operation in flight needs room for its completion, or
 * the kernel falls back to an overflow list and, on older kernels, refuses new
 * work. So submit never lets more operations in than the ring has entries. The
 * first size is the kernel's maximum (1 MB); 0 is its default, 2x sq_entries,
 * for kernels that refuse to be asked. */
static const uint32_t k_cq_sizes[] = { 65536, 4096, 0 };

typedef struct {
    TyIoBackend base;
    int ring_fd;
    int wake_fd;   /* eventfd: ends a blocking poll() */
    int epoll_fd;
    void *sq_ring, *cq_ring;
    size_t sq_size, cq_size, sqes_size;
    struct io_uring_sqe* sqes;
    struct io_uring_cqe* cqes;
    uint32_t *sq_tail, *sq_array, *cq_head, *cq_tail;
    uint32_t sq_mask, cq_mask, cq_entries;
    TyMutex submit_lock;
    _Atomic(int) polling;   /* somebody drains the completions */
    _Atomic(int) in_flight; /* submitted, completion not reaped yet */
} UringBackend;

static int uring_setup(uint32_t entries, struct io_uring_params* p) {
    return (int)syscall(SYS_io_uring_setup, entries, p);
}
static int uring_enter(int fd, uint32_t to_submit, uint32_t min_complete, uint32_t flags) {
    return (int)syscall(SYS_io_uring_enter, fd, to_submit, min_complete, flags, NULL, 0);
}

/* ── submit ──────────────────────────────────────────────────────────────── */

static uint32_t epoll_events(const TyIoOp* op) {
    int out = op->type == TY_IO_OP_WRITE || op->type == TY_IO_OP_CONNECT;
    return (out ? EPOLLOUT : EPOLLIN) | EPOLLONESHOT;
}

/* Wait until op->fd is ready, on a duplicate of it: the set holds a descriptor
 * once, but two tasks may wait for one socket, and one that waits must still be
 * woken when a listener is shut down and closed. */
static int epoll_submit(UringBackend* b, TyIoOp* op) {
    if (op->type == TY_IO_OP_READ || op->type == TY_IO_OP_WRITE) {
        /* No ring. A regular file is always ready: epoll refuses those. */
        struct stat st;
        if (fstat((int)op->fd, &st) == 0 && S_ISREG(st.st_mode)) {
            ty_io_wake_coro(op->coro, ty_io_try(op));
            return 0;
        }
    }
    int fd = fcntl((int)op->fd, F_DUPFD_CLOEXEC, 0);
    if (fd < 0) return -errno;
    op->fd = fd;
    struct epoll_event ev = { .events = epoll_events(op), .data.ptr = op };
    TY_TSAN_RELEASE(op);
    /* As with the ring: do not touch `op` once this has succeeded. */
    if (epoll_ctl(b->epoll_fd, EPOLL_CTL_ADD, fd, &ev) == 0) return 0;
    int err = errno;
    close(fd);
    return -err;
}

/* Do what has become possible. */
static int epoll_done(UringBackend* b, TyIoOp* op, TySchedWakeFn wake) {
    TY_TSAN_ACQUIRE(op);
    int fd = (int)op->fd;
    int64_t result = ty_io_try(op);
    if (result == -EAGAIN) { /* somebody else was faster */
        struct epoll_event ev = { .events = epoll_events(op), .data.ptr = op };
        TY_TSAN_RELEASE(op);
        if (epoll_ctl(b->epoll_fd, EPOLL_CTL_MOD, fd, &ev) == 0) return 0;
        result = -(int64_t)errno;
    }
    /* close() alone does not: the socket itself is still open. */
    epoll_ctl(b->epoll_fd, EPOLL_CTL_DEL, fd, NULL);
    close(fd);
    wake(op->coro, result); /* do not touch op after this */
    return 1;
}

/* EPOLLET: once per change, until fd is closed. */
static int uring_watch(TyIoBackend* base, int fd, TyIoWatch* watch) {
    struct epoll_event ev = { .events = EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLET, .data.u64 = (uint64_t)(uintptr_t)watch | 1 };
    return epoll_ctl(((UringBackend*)base)->epoll_fd, EPOLL_CTL_ADD, fd, &ev) == 0 || errno == EEXIST ? 0 : -errno;
}

static int uring_submit(TyIoBackend* base, TyIoOp* op) {
    UringBackend* b = (UringBackend*)base;
    if (b->ring_fd < 0 || op->type == TY_IO_OP_ACCEPT || op->type == TY_IO_OP_CONNECT) return epoll_submit(b, op);

    if (atomic_fetch_add_explicit(&b->in_flight, 1, memory_order_relaxed) >= (int)b->cq_entries) {
        atomic_fetch_sub_explicit(&b->in_flight, 1, memory_order_relaxed);
        return -ENOBUFS;
    }
    ty_mutex_lock(&b->submit_lock);
    uint32_t tail = *b->sq_tail;
    uint32_t idx = tail & b->sq_mask;
    struct io_uring_sqe* sqe = &b->sqes[idx];
    memset(sqe, 0, sizeof(*sqe));
    sqe->fd = (int)op->fd;
    sqe->user_data = (uint64_t)(uintptr_t)op;
    sqe->addr = (uint64_t)(uintptr_t)op->buf;
    sqe->len = (uint32_t)op->len;
    if (op->type == TY_IO_OP_WRITE && !op->file) {
        sqe->opcode = IORING_OP_SEND;
        sqe->msg_flags = TY_MSG_NOSIGNAL;
    } else {
        sqe->opcode = op->type == TY_IO_OP_WRITE ? IORING_OP_WRITE : IORING_OP_READ;
        sqe->off = (uint64_t)-1; /* where the file is now; 0 would be its start */
    }

    /* Do not touch `op` once the kernel can see it. It lives on the parked
     * coroutine's stack, and another worker may reap the completion, resume
     * that coroutine and free the stack before uring_enter() returns here. */
    TY_TSAN_RELEASE(op);
    b->sq_array[idx] = idx;
    __sync_synchronize();
    *b->sq_tail = tail + 1;
    __sync_synchronize();

    int err = uring_enter(b->ring_fd, 1, 0, 0) < 0 ? errno : 0;
    /* A failed enter consumed nothing. Take the entry back, or a later enter
     * would run it after the caller has seen the error and freed `op`. The
     * kernel reads the tail only inside enter, and we hold submit_lock. */
    if (err) *b->sq_tail = tail;
    ty_mutex_unlock(&b->submit_lock);

    if (err) atomic_fetch_sub_explicit(&b->in_flight, 1, memory_order_relaxed);
    return -err;
}

/* ── poll ────────────────────────────────────────────────────────────────── */

static void uring_interrupt(TyIoBackend* base) {
    uint64_t one = 1;
    ssize_t r = write(((UringBackend*)base)->wake_fd, &one, sizeof(one));
    (void)r; /* cannot fail short of 2^64 pending interrupts */
}

/* Take the completions. Call while `polling`. */
static int ring_poll(UringBackend* b, TySchedWakeFn wake) {
    /* GETEVENTS makes the kernel post what it has finished but not yet put in the
     * ring. Waits for nothing: min_complete is 0. */
    uring_enter(b->ring_fd, 0, 0, IORING_ENTER_GETEVENTS);

    __sync_synchronize();
    uint32_t head = *b->cq_head;
    uint32_t tail = *b->cq_tail;
    __sync_synchronize();

    int count = 0;
    for (; head != tail; head++, count++) {
        struct io_uring_cqe* cqe = &b->cqes[head & b->cq_mask];
        TyIoOp* op = (TyIoOp*)(uintptr_t)cqe->user_data;
        TY_TSAN_ACQUIRE(op);
        wake(op->coro, cqe->res); /* do not touch op after this */
    }

    __sync_synchronize();
    *b->cq_head = head;
    atomic_fetch_sub_explicit(&b->in_flight, count, memory_order_relaxed);
    return count;
}

static int uring_poll(TyIoBackend* base, TySchedWakeFn wake, int block) {
    UringBackend* b = (UringBackend*)base;
    struct epoll_event ready[64];
    int n = epoll_wait(b->epoll_fd, ready, 64, block ? -1 : 0), count = 0;
    for (int i = 0; i < n; i++) {
        uint32_t what = ready[i].events;
        if (ready[i].data.u64 <= INT32_MAX) { /* see wait_for(); for the ring, look below */
            uint64_t ignored;
            if (block && ready[i].data.u64 == (uint64_t)b->wake_fd && read(b->wake_fd, &ignored, sizeof(ignored)) < 0) {}
        } else if (ready[i].data.u64 & 1) {
            int gone = (what & (EPOLLERR | EPOLLHUP)) != 0;
            ty_io_ready((TyIoWatch*)(uintptr_t)(ready[i].data.u64 - 1), gone || (what & (EPOLLIN | EPOLLRDHUP)),
                gone || (what & EPOLLOUT), wake);
            count++;
        } else {
            count += epoll_done(b, (TyIoOp*)ready[i].data.ptr, wake);
        }
    }

    int expected = 0;
    if (atomic_load_explicit(&b->in_flight, memory_order_relaxed) > 0 &&
        atomic_compare_exchange_strong_explicit(&b->polling, &expected, 1, memory_order_acquire, memory_order_relaxed)) {
        count += ring_poll(b, wake);
        atomic_store_explicit(&b->polling, 0, memory_order_release);
    }
    return count;
}

/* ── create ──────────────────────────────────────────────────────────────── */

static void* map_ring(int fd, size_t size, off_t offset) {
    void* p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, fd, offset);
    return p == MAP_FAILED ? NULL : p;
}

static void ring_close(UringBackend* b) {
    if (b->sq_ring) munmap(b->sq_ring, b->sq_size);
    if (b->cq_ring) munmap(b->cq_ring, b->cq_size);
    if (b->sqes) munmap(b->sqes, b->sqes_size);
    if (b->ring_fd >= 0) close(b->ring_fd);
    b->sq_ring = b->cq_ring = b->sqes = NULL;
    b->ring_fd = -1;
}

/* Readable while there is something in it. A small number: not a pointer. */
static int wait_for(UringBackend* b, int fd) {
    struct epoll_event ev = { .events = EPOLLIN, .data.u64 = (uint64_t)fd };
    return epoll_ctl(b->epoll_fd, EPOLL_CTL_ADD, fd, &ev);
}

TyIoBackend* ty_io_backend_new(void) {
    UringBackend* b = (UringBackend*)calloc(1, sizeof(UringBackend));
    if (!b) return NULL;
    b->base = (TyIoBackend){ uring_submit, uring_poll, uring_interrupt, uring_watch };
    b->ring_fd = -1;
    b->wake_fd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    b->epoll_fd = epoll_create1(EPOLL_CLOEXEC);
    ty_mutex_init(&b->submit_lock);

    struct io_uring_params params;
    for (size_t i = 0; b->ring_fd < 0 && i < sizeof(k_cq_sizes) / sizeof(k_cq_sizes[0]); i++) {
        memset(&params, 0, sizeof(params));
        params.cq_entries = k_cq_sizes[i];
        if (params.cq_entries) params.flags = IORING_SETUP_CQSIZE;
        b->ring_fd = uring_setup(RING_ENTRIES, &params);
    }
    if (b->ring_fd >= 0) {
        b->sq_size = params.sq_off.array + params.sq_entries * sizeof(uint32_t);
        b->cq_size = params.cq_off.cqes + params.cq_entries * sizeof(struct io_uring_cqe);
        b->sqes_size = params.sq_entries * sizeof(struct io_uring_sqe);
        b->sq_ring = map_ring(b->ring_fd, b->sq_size, IORING_OFF_SQ_RING);
        b->cq_ring = map_ring(b->ring_fd, b->cq_size, IORING_OFF_CQ_RING);
        b->sqes = (struct io_uring_sqe*)map_ring(b->ring_fd, b->sqes_size, IORING_OFF_SQES);
    }
    if (b->wake_fd < 0 || b->epoll_fd < 0 || wait_for(b, b->wake_fd) < 0) {
        ty_io_backend_destroy(&b->base);
        return NULL;
    }
    if (!b->sq_ring || !b->cq_ring || !b->sqes) {
        ring_close(b);
        return &b->base;
    }

    uint8_t *sq = (uint8_t*)b->sq_ring, *cq = (uint8_t*)b->cq_ring;
    b->sq_tail = (uint32_t*)(sq + params.sq_off.tail);
    b->sq_array = (uint32_t*)(sq + params.sq_off.array);
    b->sq_mask = *(uint32_t*)(sq + params.sq_off.ring_mask);
    b->cq_head = (uint32_t*)(cq + params.cq_off.head);
    b->cq_tail = (uint32_t*)(cq + params.cq_off.tail);
    b->cq_mask = *(uint32_t*)(cq + params.cq_off.ring_mask);
    b->cqes = (struct io_uring_cqe*)(cq + params.cq_off.cqes);
    b->cq_entries = params.cq_entries;
    /* Not a blocking io_uring_enter(): that would keep the other workers from reaping. */
    if (wait_for(b, b->ring_fd) < 0) ring_close(b);
    return &b->base;
}

void ty_io_backend_destroy(TyIoBackend* base) {
    UringBackend* b = (UringBackend*)base;
    ring_close(b);
    if (b->wake_fd >= 0) close(b->wake_fd);
    if (b->epoll_fd >= 0) close(b->epoll_fd);
    ty_mutex_destroy(&b->submit_lock);
    free(b);
}

#endif /* __linux__ */
