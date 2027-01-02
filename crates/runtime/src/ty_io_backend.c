/* ty_io_backend.c — see ty_io_backend.h */

#include "ty_io_backend.h"
#include "scheduler.h"
#ifndef _WIN32
#include <errno.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

TyIoBackend* ty_io_backend;

#ifndef _WIN32
int64_t ty_io_try(const TyIoOp* op) {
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
#endif

int64_t ty_io_run(TyIoOp* op) {
    if (!ty_current_coro_raw()) {
        ty_stderr_write("typhoon: I/O outside a task\n");
        TY_TRAP();
    }
#ifdef __APPLE__
    /* Always ready, but kqueue never says so at the end of the file. */
    struct stat st;
    if (op->file && fstat((int)op->fd, &st) == 0 && S_ISREG(st.st_mode)) return ty_io_try(op);
    /* There is nearly always room, and sockets are non-blocking. Not on Linux: io_uring
     * writes for half the time in the kernel. */
    if (op->type == TY_IO_OP_WRITE && !op->file) {
        int64_t n = ty_io_try(op);
        if (n != -EAGAIN) return n;
    }
#endif
#ifndef _WIN32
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
