/*
 * test_net_stress.c — servers whose clients do not cooperate: they stay idle,
 * read slowly, keep the connection open after being answered, or disappear.
 * Each case used to hang, kill, or corrupt the server on some platform. Two
 * more split the socket: one task reads and passes the data on through a channel
 * to another that writes, and the writer stops while the reader waits for room.
 *
 * Clients are plain threads with blocking sockets, so they cannot be disturbed
 * by the scheduler under test. Nothing here depends on timing.
 */
#include "scheduler.h"
#include "ty_mem.h"
#include "ty_net.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
# include <winsock2.h>
# include <ws2tcpip.h>
typedef SOCKET test_sock_t;
# define close_test_sock closesocket
#else
# include <arpa/inet.h>
# include <sys/resource.h>
# include <sys/socket.h>
# include <unistd.h>
typedef int test_sock_t;
# define close_test_sock close
#endif

/* Not assert(): these must also fire in NDEBUG builds. */
#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); abort(); } } while (0)

#define PORT 30392
#define BIG (16 * 1024 * 1024)
#define MAX_IDLE 1200 /* more than the 1024 the macOS backend used to allow */

#define MAX_STREAMS 200

static int idle_n = MAX_IDLE;
static int streams = MAX_STREAMS;
static _Atomic(int) served;

/* ── client side ─────────────────────────────────────────────────────────── */
static test_sock_t dial(void) {
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_port = htons(PORT);
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
    int rc = connect(c, (struct sockaddr*)&sa, sizeof(sa));
    if (rc != 0) perror("connect");
    CHECK(rc == 0);
    return c;
}
/* Reset instead of closing politely, so that no local port stays reserved. */
static void hang_up(test_sock_t c) {
    struct linger l = { 1, 0 };
    setsockopt(c, SOL_SOCKET, SO_LINGER, (const char*)&l, sizeof(l));
    close_test_sock(c);
}
static void put(test_sock_t c, const char* b, int n) { CHECK(send(c, b, n, 0) == n); }
static int get(test_sock_t c, char* b, int n) { /* less than n only at EOF */
    int have = 0;
    while (have < n) {
        int r = (int)recv(c, b + have, n - have, 0);
        CHECK(r >= 0);
        if (r == 0) break;
        have += r;
    }
    return have;
}

/* ── server side ─────────────────────────────────────────────────────────── */
static int write_all(void* t, TySocket* s, char* b, int n) { /* 0, or the error */
    TyResult_i32_i32 r;
    __ty_rt__Socket__write(t, s, b, n, &r);
    if (r.tag) return r.err;
    CHECK(r.value == n);
    return 0;
}
static int read_some(void* t, TySocket* s, char* b, int n) {
    TyResult_i32_i32 r;
    __ty_rt__Socket__read(t, s, b, n, &r);
    CHECK(r.tag == 0);
    return r.value;
}

/* 'a': answer the first message and close, although the client is not done. */
static void answer_and_close(void* t, TySocket* s) {
    char b[4];
    for (int have = 0; have < 4; ) {
        int n = read_some(t, s, b + have, 4 - have);
        CHECK(n > 0);
        have += n;
    }
    CHECK(write_all(t, s, b, 4) == 0);
    __ty_rt__Socket__close(t, s);
}
/* 's', chunk size, capacity: echo until EOF. 'f': the writer gives up once the
 * reader waits for room in the full channel. */
static const int chunk_sizes[] = { 16, 100, 1000, 4096 };
static const int capacities[] = { 0, 1, 3, 64 };
typedef struct { TySplitResult h; struct TyChan* ch; int chunk; int give_up; } Stream;
/* Each task becomes the owner of its half. */
static void copy_reader(SlabArena* arena, void* slot) { ty_copy_chan(arena, &((Stream*)slot)->ch); ty_copy_handle(arena, &((Stream*)slot)->h.read); }
static void copy_writer(SlabArena* arena, void* slot) { ty_copy_chan(arena, &((Stream*)slot)->ch); ty_copy_handle(arena, &((Stream*)slot)->h.write); }
static void read_stream(void* t, void* arg) {
    Stream* st = (Stream*)arg;
    TyResult_Buf_i32 got;
    for (;;) {
        __ty_rt__ReadSocket__read_buf(t, st->h.read, st->chunk, &got);
        if (got.tag) break;
        CHECK(got.value->len > 0 && got.value->len <= st->chunk);
        if (!ty_chan_send_copy(t, st->ch, &got.value, ty_copy_buf)) break;
    }
    CHECK(st->give_up ? got.tag == 0 : got.tag == 1 && got.err == 0);
    ty_chan_close(st->ch);
    __ty_rt__ReadSocket__close(t, st->h.read);
}
static void write_stream(void* t, void* arg) {
    Stream* st = (Stream*)arg;
    Buf* b;
    if (st->give_up) {
        int waiting = 0;
        while (!waiting) {
            ty_yield();
            ty_mutex_lock(&st->ch->lock);
            waiting = st->ch->send_q != NULL;
            ty_mutex_unlock(&st->ch->lock);
        }
        ty_chan_close(st->ch);
    } else {
        while (ty_chan_recv_copy(t, st->ch, &b, ty_copy_buf) == 1) {
            TyStr* p = ty_buf_into_str(t, b);
            TyResult_i32_i32 r;
            __ty_rt__WriteSocket__write_str(t, st->h.write, p, &r);
            CHECK(r.tag == 0 && r.value == p->len);
        }
    }
    __ty_rt__WriteSocket__close(t, st->h.write);
    atomic_fetch_add_explicit(&served, 1, memory_order_acq_rel);
}
static void start_stream(void* t, TySocket* s, int give_up) {
    char size = 0, cap = 1;
    if (!give_up) CHECK(read_some(t, s, &size, 1) == 1 && read_some(t, s, &cap, 1) == 1);
    Stream st;
    memset(&st, 0, sizeof(st));
    __ty_rt__Socket__split(t, s, &st.h);
    st.ch = ty_chan_new_in(t, sizeof(Buf*), capacities[(int)cap]);
    st.chunk = chunk_sizes[(int)size];
    st.give_up = give_up;
    ty_spawn_closure(t, read_stream, &st, sizeof(st), copy_reader);
    ty_spawn_closure(t, write_stream, &st, sizeof(st), copy_writer);
}
/* 'b': one large write to a client that is not reading yet. */
static void write_big(void* t, TySocket* s) {
    char* b = (char*)malloc(BIG);
    for (int i = 0; i < BIG; i++) b[i] = (char)(i * 7 + (i >> 11));
    CHECK(write_all(t, s, b, BIG) == 0);
    free(b);
    __ty_rt__Socket__close(t, s);
}
/* 'e': echo until EOF. */
static void echo(void* t, TySocket* s) {
    char b[4];
    int n;
    CHECK(write_all(t, s, "e", 1) == 0);
    while ((n = read_some(t, s, b, 4)) > 0) CHECK(write_all(t, s, b, n) == 0);
    __ty_rt__Socket__close(t, s);
}
/* 'g': keep writing to a client that has gone. An error, not a signal. */
static void write_to_nobody(void* t, TySocket* s) {
    char b;
    CHECK(read_some(t, s, &b, 1) == 0);
    while (write_all(t, s, "x", 1) == 0) ty_yield();
    __ty_rt__Socket__close(t, s);
}

static void serve(void* t, void* sock) {
    TySocket* s = (TySocket*)sock;
    char kind;
    CHECK(read_some(t, s, &kind, 1) == 1);
    switch (kind) {
    case 'a': answer_and_close(t, s); break;
    case 's': start_stream(t, s, 0); return; /* its task counts it */
    case 'f': start_stream(t, s, 1); return;
    case 'b': write_big(t, s); break;
    case 'e': echo(t, s); break;
    case 'g': write_to_nobody(t, s); break;
    default: CHECK(!"unknown request");
    }
    atomic_fetch_add_explicit(&served, 1, memory_order_acq_rel);
}

/* ── the cases ───────────────────────────────────────────────────────────── */
#define ANSWERS 300
#define GONE 50

static void* clients(void* arg) {
    (void)arg;
    static test_sock_t c[MAX_IDLE];
    static char b[65536];

    for (int i = 0; i < ANSWERS; i++) {
        c[i] = dial();
        put(c[i], "aping", 5);
        CHECK(get(c[i], b, 5) == 4 && memcmp(b, "ping", 4) == 0);
        if (i & 1) (void)send(c[i], "ignored", 7, 0);
    }
    for (int i = 0; i < ANSWERS; i++) hang_up(c[i]);
    puts("server closes first PASS");

    test_sock_t slow = dial();
    put(slow, "b", 1);
    CHECK(get(slow, b, 1) == 1 && b[0] == 0); /* the write has begun */
    test_sock_t quick = dial();
    put(quick, "e", 1);
    CHECK(get(quick, b, 1) == 1);
    for (int i = 0; i < 600; i++) { /* more writes than the old driver had slots */
        put(quick, "ping", 4);
        CHECK(get(quick, b, 4) == 4 && memcmp(b, "ping", 4) == 0);
    }
    shutdown(quick, 1);
    CHECK(get(quick, b, 1) == 0);
    hang_up(quick);
    int have = 1, n;
    while ((n = get(slow, b, sizeof(b))) > 0) {
        for (int i = 0; i < n; i++, have++) CHECK(b[i] == (char)(have * 7 + (have >> 11)));
    }
    CHECK(have == BIG);
    hang_up(slow);
    puts("slow reader PASS");

    for (int i = 0; i < idle_n; i++) {
        c[i] = dial();
        put(c[i], "e", 1);
    }
    for (int i = 0; i < idle_n; i++) CHECK(get(c[i], b, 1) == 1);
    for (int i = 0; i < idle_n; i++) {
        memcpy(b, &i, 4);
        put(c[i], b, 4);
    }
    for (int i = idle_n - 1; i >= 0; i--) {
        CHECK(get(c[i], b, 4) == 4 && memcmp(b, &i, 4) == 0);
        shutdown(c[i], 1 /* our side is done */);
    }
    for (int i = 0; i < idle_n; i++) {
        CHECK(get(c[i], b, 1) == 0);
        hang_up(c[i]);
    }
    printf("%d idle connections PASS\n", idle_n);

    /* Byte k of stream i is (i * 31 + k * 7 + (k >> 8)): order and origin show. */
    int sent = 0;
    for (int i = 0; i < streams; i++) {
        char hello[3] = { 's', (char)(i % 4), (char)(i / 4 % 4) };
        c[i] = dial();
        put(c[i], hello, 3);
    }
    for (int round = 0; round < 12; round++) {
        int len = 1 + round * 397 % 1500;
        for (int i = 0; i < streams; i++) {
            for (int k = 0; k < len; k++) b[k] = (char)(i * 31 + (sent + k) * 7 + ((sent + k) >> 8));
            put(c[i], b, len);
        }
        for (int i = streams - 1; i >= 0; i--) {
            CHECK(get(c[i], b, len) == len);
            for (int k = 0; k < len; k++) CHECK(b[k] == (char)(i * 31 + (sent + k) * 7 + ((sent + k) >> 8)));
        }
        sent += len;
    }
    for (int i = 0; i < streams; i++) shutdown(c[i], 1);
    for (int i = 0; i < streams; i++) {
        CHECK(get(c[i], b, 1) == 0);
        hang_up(c[i]);
    }
    printf("%d streams through channels PASS\n", streams);

    memset(b, 'x', 4000);
    for (int i = 0; i < streams; i++) {
        c[i] = dial();
        put(c[i], "f", 1);
        put(c[i], b, 4000);
    }
    for (int i = 0; i < streams; i++) {
        while (recv(c[i], b, sizeof(b), 0) > 0) {} /* ends in EOF or a reset */
        hang_up(c[i]);
    }
    puts("closed with a full channel PASS");

    for (int i = 0; i < GONE; i++) {
        test_sock_t g = dial();
        put(g, "g", 1);
        close_test_sock(g);
    }
    return NULL;
}

static void server(void* t, void* thread) {
    TyStr addr = { (char*)"127.0.0.1:30392", 15 };
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(t, ty_net_global(), &addr, &l);
    CHECK(l.tag == 0);
    CHECK(ty_thread_create((TyThread*)thread, clients, NULL));
    int total = ANSWERS + 2 + idle_n + 2 * streams + GONE;
    for (int i = 0; i < total; i++) {
        TyResult_Socket_i32 s;
        __ty_rt__Listener__accept(NULL, l.value, &s); /* `serve` closes it */
        CHECK(s.tag == 0);
        ty_spawn(t, serve, s.value);
    }
    __ty_rt__Listener__close(t, l.value);
}

int main(void) {
    setbuf(stdout, NULL);
#if !defined(_WIN32)
    /* Two descriptors per connection, and macOS allows 256 by default. */
    struct rlimit r;
    getrlimit(RLIMIT_NOFILE, &r);
    rlim_t want = 2 * MAX_IDLE + 100;
    if (r.rlim_cur < want) {
        r.rlim_cur = r.rlim_max < want ? r.rlim_max : want;
        setrlimit(RLIMIT_NOFILE, &r);
        getrlimit(RLIMIT_NOFILE, &r);
        if (r.rlim_cur < want) idle_n = (int)(r.rlim_cur - 100) / 2;
        if (streams > idle_n) streams = idle_n;
    }
#endif
    TyThread client;
    ty_net_init();
    ty_sched_init();
    ty_spawn(NULL, server, &client);
    ty_sched_run(); /* returns only when no task is left waiting */
    ty_thread_join(client);
    CHECK(atomic_load_explicit(&served, memory_order_acquire) == ANSWERS + 2 + idle_n + 2 * streams + GONE);
    puts("vanished client PASS");
    ty_sched_shutdown();
    ty_net_shutdown();
    return 0;
}
