// A submit the kernel refuses must leave nothing in the ring: the caller gets
// the error and may free the request, so running it later is a use-after-free.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
#include "ty_io_backend.h"

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)

static int refuse_next;

/* Stands in for libc's syscall(), which the backend uses to reach io_uring. */
long syscall(long n, ...) {
    static long (*real)(long, ...);
    if (!real) real = (long (*)(long, ...))dlsym(RTLD_NEXT, "syscall");
    long a[6];
    va_list ap;
    va_start(ap, n);
    for (int i = 0; i < 6; i++) a[i] = va_arg(ap, long);
    va_end(ap);
    if (n == SYS_io_uring_enter && refuse_next) {
        refuse_next = 0;
        errno = EAGAIN;
        return -1;
    }
    return real(n, a[0], a[1], a[2], a[3], a[4], a[5]);
}

static void* woken[4];
static int wakes;
static void on_wake(void* coro, int64_t result) {
    CHECK(result == 1 && wakes < 4);
    woken[wakes++] = coro;
}

static TyIoOp read_op(int fd, char* buf) {
    TyIoOp op;
    memset(&op, 0, sizeof(op));
    op.type = TY_IO_OP_READ;
    op.fd = fd;
    op.buf = buf;
    op.len = 1;
    op.coro = buf; /* only handed back to on_wake */
    return op;
}

int main(void) {
    if (syscall(SYS_io_uring_setup, 0, NULL) < 0 && (errno == ENOSYS || errno == EPERM)) { printf("io_uring failed submit SKIP (no io_uring)\n"); return 0; }
    TyIoBackend* b = ty_io_backend_new();
    CHECK(b);

    int refused[2], ok[2];
    CHECK(pipe(refused) == 0 && pipe(ok) == 0);
    CHECK(write(refused[1], "r", 1) == 1 && write(ok[1], "k", 1) == 1);
    char rbuf = 0, kbuf = 0;
    TyIoOp r = read_op(refused[0], &rbuf), k = read_op(ok[0], &kbuf);

    refuse_next = 1;
    CHECK(b->submit(b, &r) == -EAGAIN);
    CHECK(b->submit(b, &k) == 0);
    for (int i = 0; i < 100000 && !wakes; i++) b->poll(b, on_wake, 0);

    CHECK(wakes == 1 && woken[0] == &kbuf);
    CHECK(kbuf == 'k' && rbuf == 0);
    ty_io_backend_destroy(b);
    printf("io_uring failed submit PASS\n");
    return 0;
}
