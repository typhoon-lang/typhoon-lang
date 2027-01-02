/* ty_net.c — TCP sockets, see ty_net.h
 *
 * All sockets are non-blocking: ty_io_run() waits, and other tasks run meanwhile.
 * shortcut: no IPv6 literals ("[::1]:80") in addresses, parse them when somebody asks. */

#include "ty_net.h"
#include "ty_io.h"
#include "scheduler.h"
#include "platform.h"
#include "ty_io_backend.h"
#include "ty_mem.h"
#include "atomic.h"
#include <string.h>
#include <stdlib.h>

#if defined(_WIN32)
# include <ws2tcpip.h>
static int32_t net_error(void) { return (int32_t)WSAGetLastError(); }
static ty_fd_t net_socket(const struct addrinfo* a) {
    return (ty_fd_t)WSASocketW(a->ai_family, a->ai_socktype, a->ai_protocol, NULL, 0, WSA_FLAG_OVERLAPPED);
}
# define SHUT_WR SD_SEND
# define SHUT_RDWR SD_BOTH
# define NET_ABORTED WSAECONNABORTED
# define NET_RETRY WSAEWOULDBLOCK
#else
# include <errno.h>
# include <sys/types.h>
# include <sys/socket.h>
# include <netdb.h>
# include <netinet/in.h>
# include <fcntl.h>
/* noinline: a task may be on another thread after waiting, and the compiler may
 * otherwise keep using the address of the old thread's errno. */
__attribute__((noinline)) static int32_t net_error(void) { return (int32_t)errno; }
static ty_fd_t net_socket(const struct addrinfo* a) {
    return socket(a->ai_family, a->ai_socktype, a->ai_protocol);
}
# define NET_ABORTED ECONNABORTED
# define NET_RETRY EINVAL /* from accept() while the listener is being closed */
#endif

static TyNetwork g_net = { 0x4E45544Eu }; /* 'NETN' */

void ty_net_init(void) {
#if defined(_WIN32)
    WSADATA wsa;
    (void)WSAStartup(MAKEWORD(2, 2), &wsa);
#endif
}

TyNetwork* ty_net_global(void) {
    return &g_net;
}

/* ── opening ─────────────────────────────────────────────────────────────── */

#define HOST_CAP 256 /* a DNS name has at most 253 characters */

/* "host:port". The port points into `addr`: every Str is followed by a '\0'. */
static int split_host_port(const TyStr* addr, char* host, const char** port) {
    if (!addr || !addr->ptr) return 0;
    int32_t colon = addr->len - 1;
    while (colon >= 0 && addr->ptr[colon] != ':') colon--;
    if (colon < 0 || colon == addr->len - 1 || colon >= HOST_CAP) return 0;
    memcpy(host, addr->ptr, (size_t)colon);
    host[colon] = '\0';
    *port = addr->ptr + colon + 1;
    return 1;
}

static void sock_prepare(ty_fd_t s) {
#if defined(_WIN32)
    u_long mode = 1;
    (void)ioctlsocket((SOCKET)s, FIONBIO, &mode);
#else
    int flags = fcntl(s, F_GETFL, 0);
    if (flags >= 0) (void)fcntl(s, F_SETFL, flags | O_NONBLOCK);
# ifdef SO_NOSIGPIPE
    int on = 1; /* writing to a peer that has gone is an error, not a signal */
    (void)setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on));
# endif
#endif
}

/* Both return 0 or the error. */
static int32_t try_connect(ty_fd_t s, const struct addrinfo* a) {
    sock_prepare(s);
    TyIoOp op = { .type = TY_IO_OP_CONNECT, .fd = s, .buf = a->ai_addr, .len = (size_t)a->ai_addrlen };
    return (int32_t)-ty_io_run(&op);
}

static int32_t try_listen(ty_fd_t s, const struct addrinfo* a) {
    int yes = 1;
    (void)setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&yes, (socklen_t)sizeof(yes));
    if (a->ai_family == AF_INET6) { /* take IPv4 connections too */
        int v6only = 0;
        (void)setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, (const char*)&v6only, (socklen_t)sizeof(v6only));
    }
    return bind(s, a->ai_addr, (socklen_t)a->ai_addrlen) == 0 && listen(s, 128) == 0 ? 0 : net_error();
}

typedef struct {
    const char *host, *port;
    struct addrinfo hints, *all;
} Lookup;

static int64_t look_up(void* arg) {
    Lookup* l = (Lookup*)arg;
    return getaddrinfo(l->host[0] ? l->host : NULL, l->port, &l->hints, &l->all);
}

/* A socket for which `start` succeeded, or TY_FD_INVALID and *err. */
static ty_fd_t net_open(const TyStr* addr, int passive, int32_t (*start)(ty_fd_t, const struct addrinfo*),
    int32_t* err) {
    char host[HOST_CAP];
    Lookup l = { .host = host };
    *err = -2;
    if (!split_host_port(addr, host, &l.port)) return TY_FD_INVALID;

    /* Listen for IPv4 unless an address says otherwise: some systems have no
     * IPv6 listener that also takes IPv4. */
    int any = host[0] == '\0' || strcmp(host, "0.0.0.0") == 0;
    l.hints.ai_family = passive && any ? AF_INET : AF_UNSPEC;
    l.hints.ai_socktype = SOCK_STREAM;
    l.hints.ai_protocol = IPPROTO_TCP;
    int flags = passive ? AI_PASSIVE : 0;
    l.hints.ai_flags = flags | (host[0] ? AI_NUMERICHOST : 0);
    *err = (int32_t)look_up(&l);
    if (*err != 0 && host[0]) { /* not an address but a name: asking for it can take seconds */
        l.hints.ai_flags = flags;
        TyIoOp op = { .type = TY_IO_OP_CALL, .buf = &l, .call = look_up };
        *err = (int32_t)ty_io_run(&op);
    }
    if (*err != 0) return TY_FD_INVALID;

    ty_fd_t s = TY_FD_INVALID;
    for (struct addrinfo* a = l.all; a && s == TY_FD_INVALID; a = a->ai_next) {
        s = net_socket(a);
        *err = s == TY_FD_INVALID ? net_error() : start(s, a);
        if (*err == 0) break;
        ty_fd_close(s);
        s = TY_FD_INVALID;
    }
    freeaddrinfo(l.all);
    return s;
}

static void listener_free(TyListener* l) {
    if (atomic_fetch_sub_explicit(&l->uses, 1, memory_order_acq_rel) == 1) free(l);
}

/* What the owner does in the end, whether somebody closed it or not. */
#define RELEASE(NAME, TYPE, FREE, CLOSE)            \
    static void NAME(void* handle) {          \
        TYPE* h = (TYPE*)handle;              \
        h->handle.owner = NULL;               \
        if (h->closed) FREE(h);               \
        else CLOSE(NULL, h);                  \
    }
RELEASE(release_listener, TyListener, listener_free, __ty_rt__Listener__close)
RELEASE(release_socket, TySocket, free, __ty_rt__Socket__close)
RELEASE(release_read_half, TyReadSocket, free, __ty_rt__ReadSocket__close)
RELEASE(release_write_half, TyWriteSocket, free, __ty_rt__WriteSocket__close)

void __ty_rt__Network__listen(void* task, TyNetwork* self, TyStr* addr, TyResult_Listener_i32* out) {
    (void)self;
    out->tag = 1;
    out->value = NULL;
    ty_fd_t s = net_open(addr, 1, try_listen, &out->err);
    if (s == TY_FD_INVALID) return;
    TyListener* l = (TyListener*)calloc(1, sizeof(TyListener));
    if (!l) {
        ty_fd_close(s);
        out->err = -3;
        return;
    }
#if !defined(_WIN32) /* AcceptEx waits in the completion port instead */
    sock_prepare(s);
#endif
    l->sock = s;
    atomic_init(&l->uses, 1);
    ty_handle_own((SlabArena*)task, release_listener, l);
    out->tag = out->err = 0;
    out->value = l;
}

/* Wrap a connected socket, which is non-blocking already. */
static void socket_new(void* task, ty_fd_t s, TyResult_Socket_i32* out) {
    TySocket* sock = (TySocket*)calloc(1, sizeof(TySocket));
    out->tag = sock ? 0 : 1;
    out->value = sock;
    out->err = sock ? 0 : -3;
    if (!sock) {
        ty_fd_close(s);
        return;
    }
    sock->sock = s;
    atomic_init(&sock->half_count, 1);
    ty_handle_own((SlabArena*)task, release_socket, sock);
}

void __ty_rt__Network__dial(void* task, TyNetwork* self, TyStr* addr, TyResult_Socket_i32* out) {
    (void)self;
    out->tag = 1;
    out->value = NULL;
    ty_fd_t s = net_open(addr, 0, try_connect, &out->err);
    if (s != TY_FD_INVALID) socket_new(task, s, out);
}

void __ty_rt__Listener__accept(void* task, TyListener* self, TyResult_Socket_i32* out) {
    int64_t got;
    atomic_fetch_add_explicit(&self->uses, 1, memory_order_relaxed);
    for (;;) {
        TyIoOp op = { .type = TY_IO_OP_ACCEPT, .fd = self->sock }; /* invalid once closed */
        got = ty_io_run(&op);
        TY_TSAN_ACQUIRE(self);
        if (got == -NET_RETRY) ty_yield();
        else if (got != -NET_ABORTED) break; /* the client gave up before we got to it: not our error */
    }
    listener_free(self);
    if (got >= 0) {
        sock_prepare((ty_fd_t)got);
        socket_new(task, (ty_fd_t)got, out);
        return;
    }
    out->tag = 1;
    out->value = NULL;
    out->err = (int32_t)-got;
}

/* ── reading and writing ─────────────────────────────────────────────────── */

static void io_done(int64_t n, TyResult_i32_i32* out) {
    out->tag = n < 0;
    out->value = n < 0 ? 0 : (int32_t)n;
    out->err = n < 0 ? (int32_t)-n : 0;
}

void __ty_rt__Socket__read(void* task, TySocket* self, char* buf, int32_t cap, TyResult_i32_i32* out) {
    (void)task;
    TyIoOp op = { .type = TY_IO_OP_READ, .fd = self->sock, .buf = buf, .len = (size_t)cap, .watched = &self->watched };
    io_done(ty_io_run(&op), out);
}

/* The system may take only part of it; the caller has no way to resend the rest,
 * so finish here. */
void __ty_rt__Socket__write(void* task, TySocket* self, char* buf, int32_t len, TyResult_i32_i32* out) {
    (void)task;
    int32_t sent = 0;
    while (sent < len) {
        TyIoOp op = { .type = TY_IO_OP_WRITE, .fd = self->sock, .buf = buf + sent, .len = (size_t)(len - sent),
            .watched = &self->watched };
        int64_t n = ty_io_run(&op);
        if (n <= 0) {
            io_done(n < 0 ? n : -1, out);
            return;
        }
        sent += (int32_t)n;
    }
    io_done(sent, out);
}

void __ty_rt__Socket__read_buf(void* task, TySocket* self, int64_t max, TyResult_Buf_i32* out) {
    TyIoOp op = { .type = TY_IO_OP_READ, .fd = self->sock, .watched = &self->watched };
    ty_io_read_buf(task, op, max, out);
}

void __ty_rt__ReadSocket__read_buf(void* task, TyReadSocket* self, int64_t max, TyResult_Buf_i32* out) {
    __ty_rt__Socket__read_buf(task, self->sock, max, out);
}

void __ty_rt__Socket__write_str(void* task, TySocket* self, TyStr* s, TyResult_i32_i32* out) {
    __ty_rt__Socket__write(task, self, s->ptr, s->len, out);
}

void __ty_rt__WriteSocket__write_str(void* task, TyWriteSocket* self, TyStr* s, TyResult_i32_i32* out) {
    __ty_rt__Socket__write_str(task, self->sock, s, out);
}

/* ── closing ─────────────────────────────────────────────────────────────── */

/* One with an owner is not freed yet: see TyHandle. */
void __ty_rt__Listener__close(void* task, TyListener* self) {
    (void)task;
    if (self->closed) return;
    self->closed = 1;
    ty_fd_t s = self->sock;
    self->sock = TY_FD_INVALID; /* first: who is woken looks at it */
    TY_TSAN_RELEASE(self);      /* TSan does not see that the system wakes them */
    shutdown(s, SHUT_RDWR);     /* wakes the tasks that wait in accept() */
    ty_fd_close(s);
    if (!self->handle.owner) listener_free(self);
}

void __ty_rt__Socket__close(void* task, TySocket* self) {
    (void)task;
    TY_ASSERT(!self->closed, "Socket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;
    ty_fd_close(self->sock);
    self->sock = TY_FD_INVALID; /* the number may soon belong to another */
    if (!self->handle.owner) free(self);
}

/* Two halves, so that one task can read while another writes. The last one to
 * close also closes the socket. */
void __ty_rt__Socket__split(void* task, TySocket* self, TySplitResult* out) {
    atomic_store_explicit(&self->half_count, 2, memory_order_relaxed);
    ty_handle_disown(self);
    out->read = (TyReadSocket*)calloc(1, sizeof(TyReadSocket));
    out->write = (TyWriteSocket*)calloc(1, sizeof(TyWriteSocket));
    if (!out->read || !out->write) abort();
    out->read->sock = out->write->sock = self;
    ty_handle_own((SlabArena*)task, release_read_half, out->read);
    ty_handle_own((SlabArena*)task, release_write_half, out->write);
}

static void half_closed(TySocket* sock) {
    if (atomic_fetch_sub_explicit(&sock->half_count, 1, memory_order_acq_rel) == 1)
        __ty_rt__Socket__close(NULL, sock);
}

void __ty_rt__ReadSocket__close(void* task, TyReadSocket* self) {
    (void)task;
    TY_ASSERT(!self->closed, "ReadSocket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;
    half_closed(self->sock);
    if (!self->handle.owner) free(self);
}

void __ty_rt__WriteSocket__close(void* task, TyWriteSocket* self) {
    (void)task;
    TY_ASSERT(!self->closed, "WriteSocket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;
    /* Tell the other side now: the read half may stay open for long. */
    shutdown(self->sock->sock, SHUT_WR);
    half_closed(self->sock);
    if (!self->handle.owner) free(self);
}
