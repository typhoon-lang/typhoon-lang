/* ty_io_iocp.c — Windows backend, see ty_io_backend.h
 *
 * A handle belongs to one completion port for its whole life, hence one port for
 * all workers. Adding it to that port again does nothing, so submit always does.
 *
 * ACCEPT uses AcceptEx and CONNECT uses ConnectEx: a port does not say when a plain
 * accept() would succeed. */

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
#define ADDRESS_ROOM (sizeof(SOCKADDR_STORAGE) + 16) /* as AcceptEx wants it */

typedef struct {
    TyIoBackend base;
    HANDLE iocp;
    LPFN_ACCEPTEX accept_ex; /* found by the first who needs it */
    LPFN_CONNECTEX connect_ex;
} IocpBackend;

typedef struct {
    OVERLAPPED ol; /* first: the port hands back a pointer to it */
    int type;
    void* coro;
    struct TyFile* file;
    SOCKET sock, accept_sock;
    char accept_buf[2 * ADDRESS_ROOM];
} IocpReq;

/* These two functions are not in a library: the system says where they are. */
static void* extension(SOCKET s, GUID guid) {
    void* fn = NULL;
    DWORD bytes = 0;
    int rc = WSAIoctl(s, SIO_GET_EXTENSION_FUNCTION_POINTER,
                      &guid, sizeof(guid), &fn, sizeof(fn), &bytes, NULL, NULL);
    return rc == 0 ? fn : NULL;
}

static int pending_or_error(BOOL ok) {
    int err = ok ? 0 : WSAGetLastError();
    return err == ERROR_IO_PENDING ? 0 : -err;
}

static int post_accept(IocpBackend* b, TyIoOp* op, IocpReq* req) {
    SOCKET listener = (SOCKET)op->fd;
    if (!b->accept_ex) b->accept_ex = (LPFN_ACCEPTEX)extension(listener, (GUID)WSAID_ACCEPTEX);
    if (!b->accept_ex) return -WSAGetLastError();
    /* The new socket must be of the same family as the listener. */
    SOCKADDR_STORAGE at;
    int len = sizeof(at);
    if (getsockname(listener, (struct sockaddr*)&at, &len) != 0) return -WSAGetLastError();
    SOCKET s = WSASocketW(at.ss_family, SOCK_STREAM, IPPROTO_TCP, NULL, 0, WSA_FLAG_OVERLAPPED);
    if (s == INVALID_SOCKET) return -WSAGetLastError();
    CreateIoCompletionPort((HANDLE)s, b->iocp, 0, 0);
    CreateIoCompletionPort((HANDLE)listener, b->iocp, 0, 0);

    /* Before posting: another worker can complete and free `req` before AcceptEx
     * even returns here. */
    req->sock = listener;
    req->accept_sock = s;
    DWORD received = 0;
    int rc = pending_or_error(b->accept_ex(listener, s, req->accept_buf, 0,
                                        ADDRESS_ROOM, ADDRESS_ROOM, &received, &req->ol));
    if (rc < 0) closesocket(s);
    return rc;
}

static int post_connect(IocpBackend* b, TyIoOp* op, IocpReq* req) {
    SOCKET s = (SOCKET)op->fd;
    if (!b->connect_ex) b->connect_ex = (LPFN_CONNECTEX)extension(s, (GUID)WSAID_CONNECTEX);
    if (!b->connect_ex) return -WSAGetLastError();
    /* ConnectEx wants a bound socket: any address, any port. */
    SOCKADDR_STORAGE any;
    memset(&any, 0, sizeof(any));
    any.ss_family = ((const struct sockaddr*)op->buf)->sa_family;
    if (bind(s, (struct sockaddr*)&any, (int)op->len) != 0) return -WSAGetLastError();
    CreateIoCompletionPort((HANDLE)s, b->iocp, 0, 0);
    req->sock = s;
    return pending_or_error(b->connect_ex(s, (const struct sockaddr*)op->buf, (int)op->len, NULL, 0, NULL, &req->ol));
}

static int post_transfer(IocpBackend* b, TyIoOp* op, IocpReq* req) {
    int reads = op->type == TY_IO_OP_READ;
    DWORD err = 0;
    if (!op->file) {
        SOCKET s = req->sock = (SOCKET)op->fd;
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
    int rc = op->type == TY_IO_OP_ACCEPT ? post_accept(b, op, req)
           : op->type == TY_IO_OP_CONNECT ? post_connect(b, op, req) : post_transfer(b, op, req);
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
        if (failed && !req->file) { /* `Internal` is an NTSTATUS, which nobody knows */
            DWORD n_bytes, flags;
            WSAGetOverlappedResult(req->sock, &req->ol, &n_bytes, FALSE, &flags);
            result = -(int64_t)WSAGetLastError();
        } else if (failed) result = -(int64_t)(req->ol.Internal & 0xFFFF);
        if (req->type == TY_IO_OP_ACCEPT) {
            if (failed) {
                closesocket(req->accept_sock);
            } else {
                /* Without this getpeername() and shutdown() do not work on it. */
                setsockopt(req->accept_sock, SOL_SOCKET, SO_UPDATE_ACCEPT_CONTEXT,
                           (char*)&req->sock, sizeof(req->sock));
                result = (int64_t)req->accept_sock;
            }
        } else if (req->type == TY_IO_OP_CONNECT) {
            if (!failed) setsockopt(req->sock, SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, NULL, 0); /* the same */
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
