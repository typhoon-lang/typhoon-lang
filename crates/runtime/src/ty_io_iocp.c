/* ty_io_iocp.c — Windows backend, see ty_io_backend.h
 *
 * A handle belongs to one completion port for its whole life, hence one port for
 * all workers. Adding it to that port again does nothing, so submit always does.
 *
 * ACCEPT uses AcceptEx: a port does not say when a plain accept() would succeed. */

#ifdef _WIN32

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winsock2.h>
#include <ws2tcpip.h>
#include <mswsock.h>
#include <string.h>
#include <stdlib.h>
#include <io.h> /* _get_osfhandle */
#include "ty_io_backend.h"
#include "ty_io.h" /* TyFile */

#define MAX_DRAIN 64

typedef struct {
    TyIoBackend base;
    HANDLE iocp;
    LPFN_ACCEPTEX acceptex; /* loaded by the first accept */
} IocpBackend;

typedef struct {
    OVERLAPPED ol; /* first: the port hands back a pointer to it */
    int type;
    void* coro;
    struct TyFile* file;
    SOCKET listen_sock, accept_sock;
    char accept_buf[256]; /* the two addresses */
} IocpReq;

static int load_acceptex(IocpBackend* b) {
    if (b->acceptex) return 0;
    GUID guid = WSAID_ACCEPTEX;
    LPFN_ACCEPTEX fn = NULL;
    DWORD bytes = 0;
    SOCKET tmp = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP); /* any socket will do */
    int rc = WSAIoctl(tmp, SIO_GET_EXTENSION_FUNCTION_POINTER,
                      &guid, sizeof(guid), &fn, sizeof(fn), &bytes, NULL, NULL);
    closesocket(tmp);
    if (rc == SOCKET_ERROR) return -1;
    b->acceptex = fn;
    return 0;
}

static int post_acceptex(IocpBackend* b, TyIoOp* op, IocpReq* req) {
    if (load_acceptex(b) < 0) return -1;
    SOCKET s = WSASocketW(AF_INET, SOCK_STREAM, IPPROTO_TCP, NULL, 0, WSA_FLAG_OVERLAPPED);
    if (s == INVALID_SOCKET) /* the listener might be IPv6 */
        s = WSASocketW(AF_INET6, SOCK_STREAM, IPPROTO_TCP, NULL, 0, WSA_FLAG_OVERLAPPED);
    if (s == INVALID_SOCKET) return -1;
    if (!CreateIoCompletionPort((HANDLE)s, b->iocp, 0, 0)) {
        closesocket(s);
        return -1;
    }
    CreateIoCompletionPort((HANDLE)op->fd, b->iocp, 0, 0);

    /* Before posting: another worker can complete and free `req` before AcceptEx
     * even returns here. */
    req->listen_sock = (SOCKET)op->fd;
    req->accept_sock = s;
    DWORD received = 0;
    if (!b->acceptex((SOCKET)op->fd, s, req->accept_buf, 0,
            sizeof(SOCKADDR_IN) + 16, sizeof(SOCKADDR_IN) + 16, &received, &req->ol)
        && WSAGetLastError() != ERROR_IO_PENDING) {
        closesocket(s);
        return -1;
    }
    return 0;
}

static int post_transfer(IocpBackend* b, TyIoOp* op, IocpReq* req) {
    int reads = op->type == TY_IO_OP_READ;
    DWORD err = 0;
    if (!op->file) {
        SOCKET s = (SOCKET)op->fd;
        CreateIoCompletionPort((HANDLE)s, b->iocp, 0, 0);
        WSABUF wb = { (ULONG)op->len, (CHAR*)op->buf };
        DWORD flags = 0;
        int rc = reads ? WSARecv(s, &wb, 1, NULL, &flags, &req->ol, NULL)
                       : WSASend(s, &wb, 1, NULL, 0, &req->ol, NULL);
        if (rc != 0) err = (DWORD)WSAGetLastError();
    } else {
        HANDLE h = (HANDLE)_get_osfhandle((int)op->fd);
        if (h == INVALID_HANDLE_VALUE) return -ERROR_INVALID_HANDLE;
        CreateIoCompletionPort(h, b->iocp, 0, 0);
        req->file = op->file;
        req->ol.Offset = (DWORD)(op->file->pos & 0xFFFFFFFF);
        req->ol.OffsetHigh = (DWORD)(op->file->pos >> 32);
        BOOL ok = reads ? ReadFile(h, op->buf, (DWORD)op->len, NULL, &req->ol)
                        : WriteFile(h, op->buf, (DWORD)op->len, NULL, &req->ol);
        if (!ok) err = GetLastError();
        if (err == ERROR_HANDLE_EOF) { /* 0 bytes, not an error */
            req->ol.Internal = 0;
            return PostQueuedCompletionStatus(b->iocp, 0, 0, &req->ol) ? 0 : -(int)GetLastError();
        }
    }
    /* One that is done at once still arrives through the port. */
    return err && err != ERROR_IO_PENDING ? -(int)err : 0;
}

static int iocp_submit(TyIoBackend* base, TyIoOp* op) {
    IocpBackend* b = (IocpBackend*)base;
    IocpReq* req = (IocpReq*)calloc(1, sizeof(IocpReq)); /* freed by iocp_poll() */
    if (!req) return -1;
    req->type = op->type;
    req->coro = op->coro;
    int rc = op->type == TY_IO_OP_ACCEPT ? post_acceptex(b, op, req) : post_transfer(b, op, req);
    if (rc < 0) free(req);
    return rc;
}

static void iocp_interrupt(TyIoBackend* base) {
    PostQueuedCompletionStatus(((IocpBackend*)base)->iocp, 0, 0, NULL);
}

static int iocp_poll(TyIoBackend* base, TySchedWakeFn wake, int block) {
    OVERLAPPED_ENTRY entries[MAX_DRAIN];
    ULONG n = 0;
    if (!GetQueuedCompletionStatusEx(((IocpBackend*)base)->iocp, entries, MAX_DRAIN, &n,
            block ? INFINITE : 0, FALSE)) return 0;

    int count = 0;
    for (ULONG i = 0; i < n; i++) {
        IocpReq* req = (IocpReq*)entries[i].lpOverlapped;
        if (!req) {
            if (!block) iocp_interrupt(base); /* meant for the thread that blocks */
            continue;
        }
        int64_t result = entries[i].dwNumberOfBytesTransferred;
        int at_end = req->file && (DWORD)req->ol.Internal == 0xC0000011; /* STATUS_END_OF_FILE */
        int failed = result == 0 && req->ol.Internal != 0 && !at_end;
        if (failed) result = -(int64_t)(req->ol.Internal & 0xFFFF); /* an NTSTATUS */
        if (req->type == TY_IO_OP_ACCEPT) {
            if (failed) {
                closesocket(req->accept_sock);
            } else {
                /* Without this getpeername() and shutdown() do not work on it. */
                setsockopt(req->accept_sock, SOL_SOCKET, SO_UPDATE_ACCEPT_CONTEXT,
                           (char*)&req->listen_sock, sizeof(req->listen_sock));
                result = (int64_t)req->accept_sock;
            }
        } else if (req->file && !failed) {
            req->file->pos += result;
        }
        wake(req->coro, result);
        free(req);
        count++;
    }
    return count;
}

TyIoBackend* ty_io_backend_new(void) {
    IocpBackend* b = (IocpBackend*)calloc(1, sizeof(IocpBackend));
    if (!b) return NULL;
    b->base = (TyIoBackend){ iocp_submit, iocp_poll, iocp_interrupt };
    /* 64, as many as there can be workers: the port holds packets back while this
     * many threads that took one are still running, and ours run coroutines. */
    b->iocp = CreateIoCompletionPort(INVALID_HANDLE_VALUE, NULL, 0, 64);
    if (!b->iocp) {
        free(b);
        return NULL;
    }
    return &b->base;
}

void ty_io_backend_destroy(TyIoBackend* base) {
    CloseHandle(((IocpBackend*)base)->iocp);
    free(base);
}

#endif /* _WIN32 */
