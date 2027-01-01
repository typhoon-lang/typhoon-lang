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
 */

#ifdef __linux__

#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <string.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/socket.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <poll.h>
#include <linux/io_uring.h>

#include "ty_io_backend.h"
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
    int accept_fd; /* epoll set of the listeners waited on */
    void *sq_ring, *cq_ring;
    size_t sq_size, cq_size, sqes_size;
    struct io_uring_sqe* sqes;
    struct io_uring_cqe* cqes;
    uint32_t *sq_tail, *sq_array, *cq_head, *cq_tail;
    uint32_t sq_mask, cq_mask, cq_entries;
    TyMutex submit_lock;
    _Atomic(int) polling;   /* somebody drains the completions */
    _Atomic(int) in_flight; /* submitted, completion not reaped yet */
    _Atomic(int) accepting; /* tasks waiting in accept_fd */
} UringBackend;

static int uring_setup(uint32_t entries, struct io_uring_params* p) {
    return (int)syscall(SYS_io_uring_setup, entries, p);
}
static int uring_enter(int fd, uint32_t to_submit, uint32_t min_complete, uint32_t flags) {
    return (int)syscall(SYS_io_uring_enter, fd, to_submit, min_complete, flags, NULL, 0);
}

/* ── submit ──────────────────────────────────────────────────────────────── */

/* Wait for a connection, on a duplicate of the listener: the set holds a
 * descriptor once, but two coroutines may accept on one listener, and one that
 * waits must still be woken when the listener is shut down and closed. */
static int accept_submit(UringBackend* b, TyIoOp* op) {
    int fd = fcntl((int)op->fd, F_DUPFD_CLOEXEC, 0);
    if (fd < 0) return -errno;
    op->fd = fd;
    struct epoll_event ev = { .events = EPOLLIN | EPOLLONESHOT, .data.ptr = op };
    TY_TSAN_RELEASE(op);
    atomic_fetch_add_explicit(&b->accepting, 1, memory_order_relaxed);
    /* As with the ring: do not touch `op` once this has succeeded. */
    if (epoll_ctl(b->accept_fd, EPOLL_CTL_ADD, fd, &ev) == 0) return 0;
    int err = errno;
    atomic_fetch_sub_explicit(&b->accepting, 1, memory_order_relaxed);
    close(fd);
    return -err;
}

/* Take the connections that have arrived. Call while `polling`. */
static int accept_poll(UringBackend* b, TySchedWakeFn wake) {
    struct epoll_event ready[64];
    int n = epoll_wait(b->accept_fd, ready, 64, 0), count = 0;
    for (int i = 0; i < n; i++) {
        TyIoOp* op = (TyIoOp*)ready[i].data.ptr;
        TY_TSAN_ACQUIRE(op);
        int fd = (int)op->fd;
        int64_t result = accept(fd, NULL, NULL);
        if (result < 0) result = -(int64_t)errno;
        if (result == -EAGAIN || result == -EINTR) { /* somebody else took it */
            struct epoll_event ev = { .events = EPOLLIN | EPOLLONESHOT, .data.ptr = op };
            TY_TSAN_RELEASE(op);
            if (epoll_ctl(b->accept_fd, EPOLL_CTL_MOD, fd, &ev) == 0) continue;
            result = -(int64_t)errno;
        }
        /* close() alone does not: the listener itself is still open. */
        epoll_ctl(b->accept_fd, EPOLL_CTL_DEL, fd, NULL);
        close(fd);
        atomic_fetch_sub_explicit(&b->accepting, 1, memory_order_relaxed);
        wake(op->coro, result); /* do not touch op after this */
        count++;
    }
    return count;
}

static int uring_submit(TyIoBackend* base, TyIoOp* op) {
    UringBackend* b = (UringBackend*)base;
    if (op->type == TY_IO_OP_ACCEPT) return accept_submit(b, op);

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

static int uring_poll(TyIoBackend* base, TySchedWakeFn wake, int block) {
    UringBackend* b = (UringBackend*)base;
    if (block) {
        /* The ring is readable while it holds completions. Not a blocking
         * io_uring_enter(): that would keep the other workers from reaping. */
        struct pollfd p[3] = { { b->ring_fd, POLLIN, 0 }, { b->wake_fd, POLLIN, 0 }, { b->accept_fd, POLLIN, 0 } };
        poll(p, 3, -1);
        uint64_t n;
        if (p[1].revents) { ssize_t r = read(b->wake_fd, &n, sizeof(n)); (void)r; }
    }

    int expected = 0;
    if (!atomic_compare_exchange_strong_explicit(&b->polling, &expected, 1,
            memory_order_acquire, memory_order_relaxed)) return 0;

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

    if (atomic_load_explicit(&b->accepting, memory_order_relaxed) > 0)
        count += accept_poll(b, wake);

    atomic_store_explicit(&b->polling, 0, memory_order_release);
    return count;
}

/* ── create ──────────────────────────────────────────────────────────────── */

static void* map_ring(int fd, size_t size, off_t offset) {
    void* p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, fd, offset);
    return p == MAP_FAILED ? NULL : p;
}

TyIoBackend* ty_io_backend_new(void) {
    UringBackend* b = (UringBackend*)calloc(1, sizeof(UringBackend));
    if (!b) return NULL;
    b->base = (TyIoBackend){ uring_submit, uring_poll, uring_interrupt };
    b->wake_fd = b->accept_fd = b->ring_fd = -1;
    ty_mutex_init(&b->submit_lock);

    struct io_uring_params params;
    for (size_t i = 0; b->ring_fd < 0 && i < sizeof(k_cq_sizes) / sizeof(k_cq_sizes[0]); i++) {
        memset(&params, 0, sizeof(params));
        params.cq_entries = k_cq_sizes[i];
        if (params.cq_entries) params.flags = IORING_SETUP_CQSIZE;
        b->ring_fd = uring_setup(RING_ENTRIES, &params);
    }
    if (b->ring_fd >= 0) {
        b->wake_fd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
        b->accept_fd = epoll_create1(EPOLL_CLOEXEC);
        b->sq_size = params.sq_off.array + params.sq_entries * sizeof(uint32_t);
        b->cq_size = params.cq_off.cqes + params.cq_entries * sizeof(struct io_uring_cqe);
        b->sqes_size = params.sq_entries * sizeof(struct io_uring_sqe);
        b->sq_ring = map_ring(b->ring_fd, b->sq_size, IORING_OFF_SQ_RING);
        b->cq_ring = map_ring(b->ring_fd, b->cq_size, IORING_OFF_CQ_RING);
        b->sqes = (struct io_uring_sqe*)map_ring(b->ring_fd, b->sqes_size, IORING_OFF_SQES);
    }
    if (b->wake_fd < 0 || b->accept_fd < 0 || !b->sq_ring || !b->cq_ring || !b->sqes) {
        ty_io_backend_destroy(&b->base);
        return NULL;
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
    return &b->base;
}

void ty_io_backend_destroy(TyIoBackend* base) {
    UringBackend* b = (UringBackend*)base;
    if (b->sq_ring) munmap(b->sq_ring, b->sq_size);
    if (b->cq_ring) munmap(b->cq_ring, b->cq_size);
    if (b->sqes) munmap(b->sqes, b->sqes_size);
    if (b->ring_fd >= 0) close(b->ring_fd);
    if (b->wake_fd >= 0) close(b->wake_fd);
    if (b->accept_fd >= 0) close(b->accept_fd);
    ty_mutex_destroy(&b->submit_lock);
    free(b);
}

#endif /* __linux__ */
