/*
 * ty_net.c — minimal capability-gated networking for Typhoon
 *
 * Phase 4: global socket registries (g_sockets, g_listeners, g_sock_lock)
 * replaced with per-worker TyFdSet tracking. Shutdown delegates to
 * scheduler's ty_fdset_close_all per worker.
 *
 * Notes:
 * - Listener sockets are set O_NONBLOCK so accept() never blocks the
 *   worker thread.  When no connection is pending, the coroutine parks
 *   via TyIoOp ACCEPT and the IO backend wakes it on readability.
 * - `task` is accepted for future slab allocation; currently unused.
 * - Address parsing supports "host:port" (IPv4 / hostname). IPv6 literals
 * are not supported yet.
 */

#include "ty_net.h"
#include "scheduler.h"
#include "platform.h"
#include "io_driver.h"
#include "ty_io_backend.h"
#include "ty_mem.h"
#include "atomic.h"
#include <string.h>
#include <stdlib.h>
#include <stdio.h>
#include <stddef.h>
#include <stdint.h>

/*
 * TyStr itself is NOT redeclared here anymore — ty_net.h includes
 * ty_mem.h and uses TyStr* directly in its own declarations (e.g.
 * Network__listen, WriteSocket__write), so the real one must already be
 * available through that include chain. A second, separate `typedef
 * struct { ... } TyStr;` here was a real bug: two anonymous-struct
 * typedefs to the same name are never compatible in C even with
 * identical member layout, which is exactly what caused the "conflicting
 * types for '__ty_rt__ReadSocket__into_chan'" build error — the
 * redefinition corrupted type identity for everything downstream in this
 * file, not just code that directly touches TyStr. */

#if defined(_WIN32)
# define WIN32_LEAN_AND_MEAN
# include <winsock2.h>
# include <ws2tcpip.h>
# include <windows.h>
# pragma comment(lib, "Ws2_32.lib")
typedef SOCKET ty_sock_t;
static int32_t ty_net_last_error(void) { return (int32_t)WSAGetLastError(); }
static void ty_sock_close(ty_sock_t s) { closesocket(s); }
static void ty_sock_force_shutdown(ty_sock_t s) { shutdown(s, SD_BOTH); }
static void ty_sock_shutdown_send(ty_sock_t s) { shutdown(s, SD_SEND); }

static const char* ty_net_errstr_win32(int32_t code, char* buf, size_t buf_len) {
    if (buf_len == 0) return "";
    buf[0] = '\0';
    DWORD flags = FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS;
    DWORD n = FormatMessageA(
        flags,
        NULL,
        (DWORD)code,
        MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
        buf,
        (DWORD)buf_len,
        NULL);
    if (n == 0) {
        (void)snprintf(buf, buf_len, "WinSock error %ld", (long)code);
    }
    return buf;
}
#else
# include <errno.h>
# include <unistd.h>
# include <sys/types.h>
# include <sys/socket.h>
# include <netdb.h>
# include <arpa/inet.h>
# include <fcntl.h>
# include <poll.h>
typedef int ty_sock_t;
static int32_t ty_net_last_error(void) { return (int32_t)errno; }
static void ty_sock_close(ty_sock_t s) { close(s); }
static void ty_sock_force_shutdown(ty_sock_t s) { shutdown(s, SHUT_RDWR); }
static void ty_sock_shutdown_send(ty_sock_t s) { shutdown(s, SHUT_WR); }

static const char* ty_net_errstr_errno(int32_t code, char* buf, size_t buf_len) {
    (void)buf;
    (void)buf_len;
    return strerror(code);
}
#endif

#if defined(_WIN32)
# define TY_SOCK_INVALID INVALID_SOCKET
#else
# define TY_SOCK_INVALID ((ty_sock_t)(-1))
#endif

/* TyResult_i32_i32 is now defined in ty_net.h */

/* ── Fixed-slot lock-free pool for cross-coroutine resources ────────────────
 *
 * Socket/Listener/consume-closure structs must have independent lifetime,
 * not task-arena lifetime (see D5 exemption in typhoon_io_redesign.md) —
 * they're routinely handed from an accepting/owning coroutine to a
 * different spawned coroutine.  malloc/free is correct but not fast here:
 * with the M:N work-stealing scheduler, allocation happens on the
 * accepting worker thread and free happens on whatever thread later runs
 * Socket__close — very likely a different OS thread. That's glibc
 * malloc's slow path (cross-thread free forces arena migration/locking).
 *
 * A fixed-slot pool sidesteps this: alloc/free are a single CAS on a
 * per-slot flag, O(1) regardless of which thread performs them, no lock.
 * Same technique as ty_io_kqueue.c's KqPending pool, with an added
 * rotating search hint so allocation stays ~O(1) instead of O(n) under
 * high occupancy. Falls back to malloc/free if the pool is exhausted —
 * degrades gracefully rather than failing the accept.
 */

#define TY_NET_POOL_CAP 8192 /* must be a power of 2 */

#define TY_NET_DEFINE_POOL(NAME, TYPE)                                       \
    static TYPE NAME##_slots[TY_NET_POOL_CAP];                               \
    static _Atomic(int) NAME##_in_use[TY_NET_POOL_CAP];                      \
    static _Atomic(int) NAME##_hint;                                         \
    static TYPE* NAME##_alloc(void) {                                        \
        int start = atomic_fetch_add_explicit(&NAME##_hint, 1,               \
            memory_order_relaxed) & (TY_NET_POOL_CAP - 1);                   \
        for (int i = 0; i < TY_NET_POOL_CAP; i++) {                          \
            int idx = (start + i) & (TY_NET_POOL_CAP - 1);                   \
            int exp = 0;                                                     \
            if (atomic_compare_exchange_strong_explicit(                     \
                    &NAME##_in_use[idx], &exp, 1,                            \
                    memory_order_acquire, memory_order_relaxed))             \
                return &NAME##_slots[idx];                                   \
        }                                                                    \
        return (TYPE*)malloc(sizeof(TYPE)); /* pool exhausted — fallback */  \
    }                                                                        \
    static void NAME##_free(TYPE* p) {                                      \
        if (!p) return;                                                      \
        uintptr_t base = (uintptr_t)NAME##_slots;                            \
        uintptr_t addr = (uintptr_t)p;                                       \
        if (addr < base || addr >= base + sizeof(NAME##_slots)) {            \
            free(p); return; /* came from the malloc fallback path */        \
        }                                                                    \
        size_t idx = (addr - base) / sizeof(TYPE);                           \
        atomic_store_explicit(&NAME##_in_use[idx], 0, memory_order_release); \
    }

TY_NET_DEFINE_POOL(g_socket_pool, TySocket)
TY_NET_DEFINE_POOL(g_listener_pool, TyListener)
TY_NET_DEFINE_POOL(g_read_pool, TyReadSocket)
TY_NET_DEFINE_POOL(g_write_pool, TyWriteSocket)

static TyNetwork g_net = { 0x4E45544Eu }; /* 'NETN' */
static int g_initialized = 0;

void ty_net_init(void) {
    if (!g_initialized) {
        g_initialized = 1;
    }
#if defined(_WIN32)
    WSADATA wsa;
    (void)WSAStartup(MAKEWORD(2, 2), &wsa);
#endif
}

void ty_net_shutdown(void) {
    /*
     * Phase 4: per-worker fd cleanup is handled by ty_sched_shutdown(),
     * which calls ty_fdset_close_all on every worker's fd_set.
     * Here we only do the platform-level network teardown.
     */
#if defined(_WIN32)
    (void)WSACleanup();
#endif
    g_initialized = 0;
}


TyNetwork* ty_net_global(void) {
    return &g_net;
}

#define TY_NET_HOST_BUF_CAP 256

static int split_host_port(TyStr* addr, char* host_buf, char** port_out) {
    if (!addr || !addr->ptr || addr->len <= 0) return 0;

    /* Find the last ':' within [0, addr->len) explicitly -- NOT strrchr,
     * which scans for a null terminator Str no longer guarantees in
     * general (it's a fat pointer with an explicit length now, not a
     * null-terminated C string). This was the actual bug behind
     * "listen invalid addr=<garbage>": this function still took a raw
     * char* and was handed the address of a %struct.Str instead of the
     * string's bytes. */
    int32_t colon = -1;
    for (int32_t i = addr->len - 1; i >= 0; i--) {
        if (addr->ptr[i] == ':') { colon = i; break; }
    }
    if (colon < 0) return 0;

    int32_t host_len = colon;
    int32_t port_len = addr->len - colon - 1;
    if (port_len <= 0) return 0;

    /* host_buf is owned by the CALLER (a fixed-size stack array declared
     * in listen(), TY_NET_HOST_BUF_CAP bytes) -- this function only writes
     * into it, it doesn't own or return a pointer to any buffer of its
     * own. Returning a pointer to a *local* buffer here would dangle
     * the instant this call returns; that was caught before it shipped.
     *
     * Not malloc'd or arena-allocated either, per Phase 3 DoD ("no
     * malloc in ty_net.c"): host never needs to outlive one call to
     * listen(), so a plain caller-owned stack buffer is sufficient and
     * avoids both the malloc violation and the task-validity problem
     * arena allocation hit here (task is not guaranteed to be a valid
     * SlabArena* at listen()'s call site -- tried that first, it crashed
     * every net test with STATUS_BREAKPOINT via slab_alloc_sized's
     * `if (!arena) ty_abort()` guard).
     *
     * TY_NET_HOST_BUF_CAP (256) covers any realistic hostname (DNS max
     * is 253) or IPv6 literal with room to spare; reject anything
     * longer rather than silently truncating. */
    if (host_len >= TY_NET_HOST_BUF_CAP) return 0;
    memcpy(host_buf, addr->ptr, (size_t)host_len);
    host_buf[host_len] = '\0';

    /* port_out points directly into addr->ptr, not a separate copy --
     * matches the original (pre-fat-pointer) behavior. Relies on the
     * same trailing-'\0' invariant used in ty_io.c's fs::open: every
     * current Str-producing path (codegen.rs's emit_string for literals,
     * ty_buf_into_str) keeps one byte past len as '\0', so the substring
     * starting after the colon is still validly null-terminated. Breaks
     * silently if Str slicing is ever added and can produce a view that
     * doesn't end at the original buffer's terminator. */
    *port_out = addr->ptr + colon + 1;
    return 1;
}

/* ── Set up a socket for async IO ───────────────────────────────────────────── */

static void ty_sock_prepare(ty_sock_t s) {
#if defined(_WIN32)
    u_long mode = 1;
    (void)ioctlsocket(s, FIONBIO, &mode);
#else
    int flags = fcntl(s, F_GETFL, 0);
    if (flags >= 0) {
        (void)fcntl(s, F_SETFL, flags | O_NONBLOCK);
    }
# ifdef SO_NOSIGPIPE
    int on = 1; /* writing to a peer that has gone is an error, not a signal */
    (void)setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on));
# endif
#endif
}

/* What the owner does in the end, whether somebody closed it or not. */
static void release_listener(void* handle) {
    TyListener* h = (TyListener*)handle;
    h->handle.owner = NULL;
    if (h->closed) g_listener_pool_free(h);
    else __ty_rt__Listener__close(NULL, h);
}

static void release_socket(void* handle) {
    TySocket* h = (TySocket*)handle;
    h->handle.owner = NULL;
    if (h->closed) g_socket_pool_free(h);
    else __ty_rt__Socket__close(NULL, h);
}

static void release_read_half(void* handle) {
    TyReadSocket* h = (TyReadSocket*)handle;
    h->handle.owner = NULL;
    if (h->closed) g_read_pool_free(h);
    else __ty_rt__ReadSocket__close(NULL, h);
}

static void release_write_half(void* handle) {
    TyWriteSocket* h = (TyWriteSocket*)handle;
    h->handle.owner = NULL;
    if (h->closed) g_write_pool_free(h);
    else __ty_rt__WriteSocket__close(NULL, h);
}

/* Wrap a connected socket. Takes ownership of `s`; NULL if out of memory. */
static TySocket* socket_new(void* task, ty_sock_t s) {
    TySocket* sock = g_socket_pool_alloc();
    if (!sock) {
        ty_sock_close(s);
        return NULL;
    }
    ty_sock_prepare(s);
    sock->sock = s;
    sock->closed = 0;
    atomic_init(&sock->half_count, 1);
    Worker* w = ty_sched_current_worker();
    sock->fds = w ? &w->fd_set : NULL;
    if (sock->fds) ty_fdset_add(sock->fds, (ty_fd_t)s);
    ty_handle_own((SlabArena*)task, release_socket, sock);
    return sock;
}

static void accept_done(TyResult_Socket_i32* out, TySocket* sock) {
    out->tag = sock ? 0 : 1;
    out->value = sock;
    out->err = sock ? 0 : -3;
}

void __ty_rt__Network__listen(void* task, TyNetwork* self, TyStr* addr, TyResult_Listener_i32* out) {
    (void)task;
    (void)self;

    TyResult_Listener_i32 result;
    result.tag = 1;
    result.value = NULL;
    result.err = -1;

    TY_DEBUG("[net] listen enter addr_ptr=%p out_ptr=%p\n", (void*)addr, &result);

    char host[TY_NET_HOST_BUF_CAP];
    char* port = NULL;
    if (!split_host_port(addr, host, &port)) {
        result.err = -2;
        /* %.*s with an explicit length, not %s — addr->ptr has no
         * null-termination guarantee to stop at in general (see
         * split_host_port's comment). Printing it as if it were a plain
         * C string is exactly what produced garbled/binary output
         * before this function took TyStr* instead of raw char*. */
        TY_DEBUG("[net] listen invalid addr=\"%.*s\" (expected host:port)\n",
            addr ? addr->len : 0, addr ? addr->ptr : "(null)");
        *out = result;
        return;
    }

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    /* Use AF_INET for wildcard addresses (0.0.0.0 / empty host) to ensure
     * IPv4 loopback connections work. AF_UNSPEC returns IPv6 first, and
     * even with IPV6_V6ONLY=0 some CI environments don't properly support
     * IPv4-mapped IPv6 connections on IPv6 listeners. For explicit IPv6
     * addresses (e.g. "[::]") we still use AF_UNSPEC to allow IPv6. */
    if (host[0] == '\0' || strcmp(host, "0.0.0.0") == 0) {
        hints.ai_family = AF_INET;
    } else {
        hints.ai_family = AF_UNSPEC;
    }
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;
    hints.ai_flags = AI_PASSIVE;

    struct addrinfo* res = NULL;
    int gai = getaddrinfo((host[0] == '\0') ? NULL : host, port, &hints, &res);
    if (gai != 0 || !res) {
        /* host is a caller-owned stack array (see split_host_port) — no free here. */
        result.err = (int32_t)gai;
#if defined(_WIN32)
        TY_DEBUG("[net] listen getaddrinfo failed addr=\"%s\" gai=%d (%s)\n",
            addr ? addr : "(null)", gai, gai_strerrorA(gai));
#else
        TY_DEBUG("[net] listen getaddrinfo failed addr=\"%s\" gai=%d (%s)\n",
            addr ? addr : "(null)", gai, gai_strerror(gai));
#endif
        *out = result;
        return;
    }

    ty_sock_t s = (ty_sock_t)(-1);
    int32_t last_err = 0;
    struct addrinfo* it = res;
    for (; it; it = it->ai_next) {
#if defined(_WIN32)
        s = (ty_sock_t)WSASocketW(it->ai_family, it->ai_socktype, it->ai_protocol, NULL, 0, WSA_FLAG_OVERLAPPED);
#else
        s = (ty_sock_t)socket(it->ai_family, it->ai_socktype, it->ai_protocol);
#endif
#if defined(_WIN32)
        if (s == INVALID_SOCKET) { last_err = ty_net_last_error(); continue; }
#else
        if (s < 0) { last_err = ty_net_last_error(); continue; }
#endif

        int yes = 1;
        (void)setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&yes, (socklen_t)sizeof(yes));

        /* For IPv6 sockets: explicitly enable dual-stack so IPv4 loopback
         * connections (127.0.0.1) reach the listener via mapped addresses.
         * macOS defaults to V6ONLY=0 but some CI environments override it;
         * Windows also defaults to V6ONLY=0 but we set it explicitly. */
        if (it->ai_family == AF_INET6) {
            int v6only = 0;
#if defined(_WIN32)
            setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY,
                       (const char*)&v6only, (socklen_t)sizeof(v6only));
#else
            setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY,
                       &v6only, (socklen_t)sizeof(v6only));
#endif
        }

        if (bind(s, it->ai_addr, (socklen_t)it->ai_addrlen) != 0) {
            last_err = ty_net_last_error();
            TY_DEBUG("[net] Listen failed: bind: %s\n", strerror(last_err));
            ty_sock_close(s);
            s = (ty_sock_t)(-1);
            continue;
        }
        if (listen(s, 128) != 0) {
            last_err = ty_net_last_error();
            TY_DEBUG("[net] Listen failed: listen: %s\n", strerror(last_err));
            ty_sock_close(s);
            s = (ty_sock_t)(-1);
            continue;
        }

        /* Set the listener socket non-blocking so accept() never stalls
         * the worker thread.  The coroutine parks via TyIoOp ACCEPT and
         * the IO backend wakes it when a connection is pending. */
        /* On Windows: do NOT set FIONBIO on the listener. AcceptEx
         * uses overlapped I/O for async notification — FIONBIO
         * conflicts with IOCP completion and prevents AcceptEx
         * completions from arriving. The IOCP backend handles async
         * accept entirely via AcceptEx; non-blocking is unnecessary. */
#if !defined(_WIN32)
        ty_sock_prepare(s);
#endif

        break;
    }

    freeaddrinfo(res);
    /* host is a caller-owned stack array (see split_host_port) — no free here. */

#if defined(_WIN32)
    if (s == INVALID_SOCKET) {
        result.err = last_err ? last_err : ty_net_last_error();
        char msg[256];
        TY_DEBUG("[net] listen failed addr=\"%s\" wsa=%ld (%s)\n",
            addr ? addr : "(null)", (long)result.err,
            ty_net_errstr_win32(result.err, msg, sizeof(msg)));
        *out = result;
        return;
    }
#else
    if (s < 0) {
        result.err = last_err ? last_err : ty_net_last_error();
        TY_DEBUG("[net] listen failed addr=\"%s\" errno=%d (%s)\n",
            addr ? addr : "(null)", (int)result.err, ty_net_errstr_errno(result.err, NULL, 0));
        *out = result;
        return;
    }
#endif

    TyListener* listener = g_listener_pool_alloc();
    if (!listener) {
        ty_sock_close(s);
        result.err = -3;
        TY_DEBUG("[net] listen OOM allocating listener for addr=\"%s\"\n",
            addr ? addr : "(null)");
        *out = result;
        return;
    }
    listener->sock = s;
    listener->closed = 0;
    Worker* w = ty_sched_current_worker();
    listener->fds = w ? &w->fd_set : NULL;
    if (listener->fds) ty_fdset_add(listener->fds, (ty_fd_t)s);
    ty_handle_own((SlabArena*)task, release_listener, listener);

    result.tag = 0;
    result.value = listener;
    result.err = 0;
    *out = result;
}

void __ty_rt__Network__dial(void* task, TyNetwork* self, TyStr* addr, TyResult_Socket_i32* out) {
    (void)task;
    (void)self;

    TyResult_Socket_i32 result;
    result.tag = 1;
    result.value = NULL;
    result.err = -1;

    char host[TY_NET_HOST_BUF_CAP];
    char* port = NULL;
    if (!split_host_port(addr, host, &port)) {
        result.err = -2;
        *out = result;
        return;
    }

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;
    hints.ai_flags = 0;

    struct addrinfo* res = NULL;
    int gai = getaddrinfo((host[0] == '\0') ? NULL : host, port, &hints, &res);
    if (gai != 0 || !res) {
        result.err = (int32_t)gai;
        *out = result;
        return;
    }

    ty_sock_t s = (ty_sock_t)(-1);
    int32_t last_err = 0;
    struct addrinfo* it = res;
    for (; it; it = it->ai_next) {
#if defined(_WIN32)
        s = (ty_sock_t)WSASocketW(it->ai_family, it->ai_socktype, it->ai_protocol, NULL, 0, WSA_FLAG_OVERLAPPED);
#else
        s = (ty_sock_t)socket(it->ai_family, it->ai_socktype, it->ai_protocol);
#endif
#if defined(_WIN32)
        if (s == INVALID_SOCKET) { last_err = ty_net_last_error(); continue; }
#else
        if (s < 0) { last_err = ty_net_last_error(); continue; }
#endif

        if (connect(s, it->ai_addr, (socklen_t)it->ai_addrlen) != 0) {
            last_err = ty_net_last_error();
            ty_sock_close(s);
            s = (ty_sock_t)(-1);
            continue;
        }

        break;
    }

    freeaddrinfo(res);

#if defined(_WIN32)
    if (s == INVALID_SOCKET) {
        result.err = last_err ? last_err : ty_net_last_error();
        *out = result;
        return;
    }
#else
    if (s < 0) {
        result.err = last_err ? last_err : ty_net_last_error();
        *out = result;
        return;
    }
#endif

    accept_done(out, socket_new(task, s));
}

void __ty_rt__Listener__accept(void* task, TyListener* self, TyResult_Socket_i32* out) {
    TyResult_Socket_i32 result;
    result.tag = 1;
    result.value = NULL;
    result.err = -1;

    if (!self) {
        result.err = -2;
        *out = result;
        return;
    }

    /* ── Async accept path (inside coroutine with IO backend) ────────────
     *
     * The listener socket is O_NONBLOCK (set at listen() time), so
     * accept() returns immediately.  If no connection is pending we
     * submit a TY_IO_OP_ACCEPT to the per-worker backend, park the
     * coroutine, and resume when the backend signals readability.
     * The backend's poll() callback calls accept() and stores the
     * accepted fd as the io_result.
     */
    void* coro = ty_current_coro_raw();
    if (coro) {
        for (;;) {
            TyIoOp op;
            memset(&op, 0, sizeof(op));
            op.type = TY_IO_OP_ACCEPT;
            op.fd = (ty_fd_t)self->sock;
            op.coro = coro;
            ty_io_submit(&op); /* parks; the backend calls accept() */
            int64_t got = ty_io_take_result(coro);
            if (got >= 0) {
                accept_done(out, socket_new(task, (ty_sock_t)got));
                return;
            }
#if defined(_WIN32)
            if (got == -WSAEWOULDBLOCK) continue;
#else
            /* The client gave up before we got to it: not the server's error. */
            if (got == -ECONNABORTED) continue;
            /* EINVAL can come from io_uring POLL_ADD on older kernels
             * or from accept() on a socket that lost its listen state.
             * Fall back to yield-and-retry instead of aborting. */
            if (got == -EINVAL) {
                ty_yield();
                continue;
            }
#endif
            result.err = (int32_t)(-got);
            *out = result;
            return;
        }
    }

    /* ── Sync fallback (outside coroutine) ─────────────────────────────
     *
     * self->sock is always O_NONBLOCK (set unconditionally in listen(),
     * see comment there) — there is no "blocking listener" to fall back
     * to. The async path above handles EAGAIN by parking on the
     * scheduler; here there is no scheduler to park on, so we have to
     * wait for readability ourselves with poll()/WSAPoll() and retry,
     * the same thing a real blocking accept() would do internally.
     *
     * A single accept() call with no wait (the previous version of this
     * function) was a genuine race: on loopback the client's connect()
     * and this thread's accept() run concurrently, and there is no
     * guarantee the handshake has landed in the accept queue by the
     * time this line runs. It usually does — which is exactly what
     * made this intermittent rather than a reliable failure — but noth-
     * ing here has to be a race. See test_phase2_write_read_roundtrip.c:138.
     *
     * TY_ACCEPT_SYNC_TIMEOUT_MS bounds the wait so a genuinely-stuck
     * caller (nothing ever connects) still returns an error instead of
     * hanging the process forever. */
#define TY_ACCEPT_SYNC_TIMEOUT_MS 10000
    ty_sock_t c = (ty_sock_t)(-1);
    for (;;) {
        c = (ty_sock_t)accept(self->sock, NULL, NULL);
#if defined(_WIN32)
        if (c != INVALID_SOCKET) break;
        int32_t acc_err = ty_net_last_error();
        if (acc_err != WSAEWOULDBLOCK) {
            result.err = acc_err;
            *out = result;
            return;
        }
        WSAPOLLFD pfd;
        pfd.fd = self->sock;
        pfd.events = POLLRDNORM;
        pfd.revents = 0;
        int prc = WSAPoll(&pfd, 1, TY_ACCEPT_SYNC_TIMEOUT_MS);
#else
        if (c >= 0) break;
        int32_t acc_err = ty_net_last_error();
        if (acc_err != EAGAIN && acc_err != EWOULDBLOCK) {
            result.err = acc_err;
            *out = result;
            return;
        }
        struct pollfd pfd;
        pfd.fd = self->sock;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int prc = poll(&pfd, 1, TY_ACCEPT_SYNC_TIMEOUT_MS);
#endif
        if (prc == 0) {
            /* Timed out waiting for a connection. */
            result.err = -4;
            *out = result;
            return;
        }
        if (prc < 0) {
            result.err = ty_net_last_error();
            *out = result;
            return;
        }
        /* Readable (or at least worth retrying) — loop back to accept(). */
    }
#undef TY_ACCEPT_SYNC_TIMEOUT_MS

    accept_done(out, socket_new(task, c));
}

/* ── Socket.split() ───────────────────────────────────────────────────────────
 *
 * The two halves share the fd, so that one task can read while another writes.
 * TySocket.half_count tracks when both have closed.
 */

/*
 * Socket__split — consumes a whole Socket, returns two directional halves.
 *
 * ABI: out-pointer, like every other struct-returning __ty_rt__ function.
 * Returning a 16-byte struct by value works on SysV and AAPCS64 but not on
 * Windows x64, where C expects a hidden first argument that the generated
 * LLVM call does not pass. codegen/types.rs applies the same rule.
 */
void __ty_rt__Socket__split(void* task, TySocket* self, TySplitResult* out) {
    atomic_store_explicit(&self->half_count, 2, memory_order_relaxed);
    ty_handle_disown(self); /* the last half closes it */

    TyReadSocket* r = g_read_pool_alloc();
    TyWriteSocket* w = g_write_pool_alloc();
    r->sock = self;
    r->closed = 0;
    w->sock = self;
    w->closed = 0;
    ty_handle_own((SlabArena*)task, release_read_half, r);
    ty_handle_own((SlabArena*)task, release_write_half, w);

    out->read = r;
    out->write = w;
}

/* ReadSocket__close / WriteSocket__close — release this half. The
 * underlying fd is only actually closed once both halves have closed
 * (half_count reaches 0); until then the other half keeps using it. */
void __ty_rt__ReadSocket__close(void* task, TyReadSocket* self) {
    (void)task;
    if (!self) return;
    TY_ASSERT(!self->closed, "ReadSocket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;

    TySocket* sock = self->sock;
    self->sock = NULL;
    if (sock && atomic_fetch_sub_explicit(&sock->half_count, 1, memory_order_acq_rel) == 1) {
        __ty_rt__Socket__close(task, sock);
    }
    if (!self->handle.owner) g_read_pool_free(self);
}

void __ty_rt__WriteSocket__close(void* task, TyWriteSocket* self) {
    (void)task;
    if (!self) return;
    TY_ASSERT(!self->closed, "WriteSocket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;

    TySocket* sock = self->sock;
    self->sock = NULL;
    /* Send FIN now: the fd stays open until the read half closes too, and
     * without this the peer would wait for EOF forever. */
    if (sock) ty_sock_shutdown_send(sock->sock);
    if (sock && atomic_fetch_sub_explicit(&sock->half_count, 1, memory_order_acq_rel) == 1) {
        __ty_rt__Socket__close(task, sock);
    }
    if (!self->handle.owner) g_write_pool_free(self);
}

/* `Err(0)` means that the other side closed. Only what arrived takes memory in
 * the task, not `max`, and a task that waits holds no more than MAX_READ. */
#define MAX_READ (1 << 20)
void __ty_rt__Socket__read_buf(void* task, TySocket* self, int64_t max, TyResult_Buf_i32* out) {
    out->tag = 1;
    out->value = NULL;
    out->err = -3;
    int32_t room = max < 1 ? 1 : max > MAX_READ ? MAX_READ : (int32_t)max;
    char* bytes = (char*)malloc((size_t)room);
    if (!bytes) return;
    TyResult_i32_i32 got;
    __ty_rt__Socket__read(task, self, bytes, room, &got);
    if (got.tag || got.value == 0) {
        out->err = got.err;
    } else {
        Buf* b = ty_buf_new_sized((SlabArena*)task, got.value);
        memcpy(b->data, bytes, (size_t)got.value);
        b->len = got.value;
        b->data[b->len] = '\0';
        out->tag = 0;
        out->value = b;
    }
    free(bytes);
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

void __ty_rt__Socket__write(void* task, TySocket* self, char* buf, int32_t len, TyResult_i32_i32* out) {
    (void)task;
    TyResult_i32_i32 result;
    result.tag = 1;
    result.value = 0;
    result.err = -1;

    if (!self || !buf) { *out = result; return; }

    void* coro = ty_current_coro_raw();
    if (coro) {
        /* The system may take only part of it; the caller has no way to resend
         * the rest, so finish here. */
        int32_t sent = 0;
        while (sent < len) {
            TyIoOp op;
            memset(&op, 0, sizeof(op));
            op.type = TY_IO_OP_WRITE;
            op.fd = self->sock;
            op.buf = buf + sent;
            op.len = (size_t)(len - sent);
            op.coro = coro;
            op.is_socket = 1;
            ty_io_submit(&op);
            int64_t r = ty_io_take_result(coro);
            if (r <= 0) {
                result.err = r < 0 ? (int32_t)(-r) : -1;
                *out = result;
                return;
            }
            sent += (int32_t)r;
        }
        result.tag = 0;
        result.value = sent;
        result.err = 0;
        *out = result;
        return;
    }

    /* sync fallback */
    int r = send(self->sock, buf, len, TY_MSG_NOSIGNAL);
    if (r < 0) {
        result.err = ty_net_last_error();
        *out = result;
        return;
    }

    result.tag = 0;
    result.value = r;
    result.err = 0;
    *out = result;
}

/*
 * Socket__read — Phase 4 canonical async read via TyIoOp.
 *
 * Reads up to `cap` bytes into slab-allocated `buf`. When inside a coroutine
 * with the IO driver present, submits via TyIoOp and parks; otherwise blocking.
 * Returns (Socket, buf, Result<Int32, IoError>) — Socket returned so liveness
 * checker can track the resource after the call.
 */
void __ty_rt__Socket__read(void* task, TySocket* self, char* buf, int32_t cap, TyResult_i32_i32* out) {
    TyResult_i32_i32 result;
    result.tag = 1;
    result.value = 0;
    result.err = -1;

    if (!self || !buf) { *out = result; return; }

    void* coro = ty_current_coro_raw();

    if (coro) {
        /* Submit via TyIoOp — the canonical Phase 4 path.
         *
         * ty_io_submit now always parks the coroutine before returning
         * (the per-worker backend path used to return without parking,
         * but that bug is now fixed in ty_io_backend.c). */
        TyIoOp op;
        memset(&op, 0, sizeof(op));
        op.type = TY_IO_OP_READ;
        op.fd = self->sock;
        op.buf = buf;
        op.len = (size_t)cap;
        op.coro = coro;
        ty_io_submit(&op);
        /* Coroutine is parked by ty_io_submit; resumes when completion fires. */
        int64_t r = ty_io_take_result(coro);
        if (r < 0) {
            result.err = (int32_t)(-r);
            *out = result;
            return;
        }
        result.tag = 0;
        result.value = (int32_t)r;
        result.err = 0;
        *out = result;
        return;
    }

    /* sync fallback — outside coroutine context */
#if defined(_WIN32)
    int n = recv((SOCKET)self->sock, buf, (int)cap, 0);
#else
    ssize_t n;
    do { n = recv(self->sock, buf, (size_t)cap, 0); } while (n < 0 && errno == EINTR);
#endif
    if (n < 0) {
        result.err = ty_net_last_error();
        *out = result;
        return;
    }
    result.tag = 0;
    result.value = (int32_t)n;
    result.err = 0;
    *out = result;
}

void __ty_rt__Listener__close(void* task, TyListener* self) {
    (void)task;
    if (!self) return;

    if (self->closed) return;
    self->closed = 1;

    /* Phase 4: remove from per-worker fd set and close. */
    ty_sock_t fd_to_close = self->sock;
    self->sock = TY_SOCK_INVALID;

    if (fd_to_close != TY_SOCK_INVALID) {
        if (self->fds) ty_fdset_remove(self->fds, (ty_fd_t)fd_to_close);
        ty_sock_force_shutdown(fd_to_close);
        ty_sock_close(fd_to_close);
    }
    if (!self->handle.owner) g_listener_pool_free(self);
}

void __ty_rt__Socket__close(void* task, TySocket* self) {
    (void)task;
    if (!self) return;

    /* ── Debug guard: catch double-close from liveness checker bugs ── */
    TY_ASSERT(!self->closed, "Socket__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;
    /* Not the current worker's set: we may have moved since socket_new(). */
    if (self->fds) ty_fdset_remove(self->fds, (ty_fd_t)self->sock);
    ty_sock_close(self->sock);
    self->sock = TY_SOCK_INVALID;
    if (!self->handle.owner) g_socket_pool_free(self);
}
