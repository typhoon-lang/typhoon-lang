/* ty_io_backend.c — see ty_io_backend.h */

#include "ty_io_backend.h"
#include "scheduler.h"
#ifdef _WIN32
#include "ty_io.h"
#include <io.h>
#else
#include <errno.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

TyIoBackend* ty_io_backend;

#ifdef _WIN32
#define IO_NOT_READY (-(int64_t)WSAEWOULDBLOCK)

/* A file is opened for overlapped use, so it has no position of its own. */
static int64_t file_try(const TyIoOp* op) {
    HANDLE h = (HANDLE)_get_osfhandle((int)op->fd);
    if (h == INVALID_HANDLE_VALUE) return -(int64_t)ERROR_INVALID_HANDLE;
    OVERLAPPED ol = {0};
    ol.hEvent = CreateEvent(NULL, TRUE, FALSE, NULL);
    ol.Offset = (DWORD)(op->file->pos & 0xFFFFFFFF);
    ol.OffsetHigh = (DWORD)(op->file->pos >> 32);
    DWORD done = 0;
    BOOL ok = op->type == TY_IO_OP_READ ? ReadFile(h, op->buf, (DWORD)op->len, &done, &ol)
                                        : WriteFile(h, op->buf, (DWORD)op->len, &done, &ol);
    if (!ok && GetLastError() == ERROR_IO_PENDING) ok = GetOverlappedResult(h, &ol, &done, TRUE);
    DWORD err = ok ? 0 : GetLastError();
    CloseHandle(ol.hEvent);
    if (!ok) return err == ERROR_HANDLE_EOF ? 0 : -(int64_t)err;
    op->file->pos += done;
    return done;
}

static int64_t io_try(const TyIoOp* op) {
    if (op->file) return file_try(op);
    SOCKET s = (SOCKET)op->fd;
    int64_t n;
    if (op->type == TY_IO_OP_READ) n = recv(s, (char*)op->buf, (int)op->len, 0);
    else if (op->type == TY_IO_OP_ACCEPT) n = (int64_t)accept(s, NULL, NULL);
    else n = send(s, (const char*)op->buf, (int)op->len, 0);
    return n < 0 ? -(int64_t)WSAGetLastError() : n;
}
#else
#define IO_NOT_READY (-(int64_t)EAGAIN)

/* noinline: a coroutine may resume on another thread after ty_yield(), and the
 * compiler may otherwise keep using the address of the old thread's errno. */
__attribute__((noinline))
static int64_t io_try(const TyIoOp* op) {
    int64_t n;
    do {
        if (op->type == TY_IO_OP_READ) n = read((int)op->fd, op->buf, op->len);
        else if (op->type == TY_IO_OP_ACCEPT) n = accept((int)op->fd, NULL, NULL);
        else if (!op->file) n = send((int)op->fd, op->buf, op->len, TY_MSG_NOSIGNAL);
        else n = write((int)op->fd, op->buf, op->len);
    } while (n < 0 && errno == EINTR);
    return n < 0 ? -(int64_t)errno : n;
}
#endif

int64_t ty_io_run(TyIoOp* op) {
    int64_t n;
    if (!ty_current_coro_raw()) {
        ty_stderr_write("typhoon: I/O outside a task\n");
        TY_TRAP();
    }
    if (!ty_io_backend) { /* no io_uring: an old kernel, or a container that blocks it */
        /* shortcut: polls while the socket is not ready, so an idle server uses CPU.
         * Add an epoll backend if that matters. */
        while ((n = io_try(op)) == IO_NOT_READY) ty_yield();
        return n;
    }
#ifdef __APPLE__
    /* Always ready, but kqueue never says so at the end of the file. */
    struct stat st;
    if (op->file && fstat((int)op->fd, &st) == 0 && S_ISREG(st.st_mode)) return io_try(op);
#endif
#ifndef _WIN32
    /* Take a connection that is already waiting without parking, so that a burst
     * of them does not overflow the listen queue. Listeners are non-blocking. */
    if (op->type == TY_IO_OP_ACCEPT && (n = io_try(op)) != IO_NOT_READY) return n;
#endif
    return ty_io_park(op);
}

int ty_io_poll(void) {
    return ty_io_backend ? ty_io_backend->poll(ty_io_backend, ty_io_wake_coro, 0) : 0;
}
