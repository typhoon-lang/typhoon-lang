/*
 * test_sched_races.c — regressions for park/wake ordering, channel close and
 * ordering, slab cookies, and 1000 sequential connections.
 *
 * Runs with one worker per CPU, then re-runs itself with TY_WORKERS=1.
 * To hunt for new races, configure CMake with -DTY_CHAOS=ON and
 * -DTY_SANITIZER=thread or address.
 */
#include "io_driver.h"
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
# include <sys/socket.h>
# include <unistd.h>
typedef int test_sock_t;
# define close_test_sock close
#endif

/* Not assert(): these must also fire in NDEBUG builds. */
#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); abort(); } } while (0)

static _Atomic(int) done;
static _Atomic(int) hits;

/* Yielding while waiting also checks that a yield loop starves nobody. */
static void wait_done(int n) {
    while (atomic_load_explicit(&done, memory_order_acquire) < n) ty_yield();
    atomic_store_explicit(&done, 0, memory_order_release);
}
static void mark_done(void) { atomic_fetch_add_explicit(&done, 1, memory_order_acq_rel); }

/* ── a yielded coroutine must not be stolen before its context is saved ── */
static void yielder(void* t, void* a) {
    (void)t; (void)a;
    for (int i = 0; i < 1000; i++) {
        atomic_fetch_add_explicit(&hits, 1, memory_order_relaxed);
        ty_yield();
    }
    mark_done();
}

/* ── same for a coroutine parked on a channel ── */
#define PING_N 2000
static void ping_send(void* t, void* ch) {
    for (int i = 0; i < PING_N; i++) ty_chan_send(t, ch, &i);
    mark_done();
}
static void ping_recv(void* t, void* ch) {
    for (int i = 0; i < PING_N; i++) {
        int v = -1;
        CHECK(ty_chan_recv(t, ch, &v) == 1 && v == i);
    }
    mark_done();
}

/* ── a value delivered to a parked receiver survives an immediate close ── */
static _Atomic(int) started;
static void recv_one(void* t, void* ch) {
    int v = 0;
    atomic_fetch_add_explicit(&started, 1, memory_order_acq_rel);
    CHECK(ty_chan_recv(t, ch, &v) == 1 && v == 42);
    CHECK(ty_chan_recv(t, ch, &v) == -1);
    mark_done();
}

/* ── parked senders are served first come, first served ── */
static struct TyChan* fifo_ch;
static void fifo_send(void* t, void* arg) {
    int v = (int)(intptr_t)arg;
    atomic_fetch_add_explicit(&started, 1, memory_order_acq_rel);
    ty_chan_send(t, fifo_ch, &v);
}
static void wait_started(int n) {
    while (atomic_load_explicit(&started, memory_order_acquire) < n) ty_yield();
    /* give it time to go from "started" to parked */
    for (int i = 0; i < 3; i++) { ty_yield(); ty_sleep_ns(1000000); }
}

/* ── sequential connections through into_chan ── */
#define CONNS 1000
#define PORT 30391
static struct TyChan* turn; /* server -> client: ready for the next one */

static void conn_client(void* t, void* a) {
    (void)a;
    for (int i = 0; i < CONNS; i++) {
        int go;
        CHECK(ty_chan_recv(t, turn, &go) == 1);
        struct sockaddr_in sa;
        memset(&sa, 0, sizeof(sa));
        sa.sin_family = AF_INET;
        sa.sin_port = htons(PORT);
        sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
        int rc = connect(c, (struct sockaddr*)&sa, sizeof(sa));
        if (rc != 0) perror("connect"); /* EADDRNOTAVAIL: out of ephemeral ports */
        CHECK(rc == 0);
        CHECK(send(c, "hello typhoon", 13, 0) == 13);
        close_test_sock(c);
    }
    mark_done();
}

static void conn_server(void* t, void* a) {
    (void)a;
    TyStr addr = { (char*)"127.0.0.1:30391", 15 };
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(t, ty_net_global(), &addr, &l);
    CHECK(l.tag == 0);
    for (int i = 0; i < CONNS; i++) {
        ty_chan_send(t, turn, &i);
        TyResult_Socket_i32 s;
        __ty_rt__Listener__accept(t, l.value, &s);
        CHECK(s.tag == 0);
        TySplitResult h;
        __ty_rt__Socket__split(t, s.value, &h);
        struct TyChan* chunks = __ty_rt__ReadSocket__into_chan(t, h.read, 4, 2);
        char got[32];
        int len = 0;
        Buf* b;
        while (ty_chan_recv(t, chunks, &b) == 1) {
            TyStr* p = ty_buf_into_str(t, b);
            CHECK(len + p->len <= (int)sizeof(got));
            memcpy(got + len, p->ptr, (size_t)p->len);
            len += p->len;
            ty_str_free_heap(p);
        }
        CHECK(len == 13 && memcmp(got, "hello typhoon", 13) == 0);
        __ty_rt__ReadSocket__close(t, h.read);
        __ty_rt__WriteSocket__close(t, h.write);
    }
    __ty_rt__Listener__close(t, l.value);
    mark_done();
}

static void root(void* t, void* a) {
    (void)a;
    for (int i = 0; i < 100; i++) ty_spawn(t, yielder, NULL);
    wait_done(100);
    CHECK(atomic_load_explicit(&hits, memory_order_relaxed) == 100 * 1000);
    puts("yield PASS");

    for (int i = 0; i < 8; i++) {
        struct TyChan* ch = ty_chan_new(sizeof(int), 0);
        ty_spawn(t, ping_send, ch);
        ty_spawn(t, ping_recv, ch);
    }
    wait_done(16);
    puts("channel park PASS");

    for (int i = 0; i < 20; i++) {
        struct TyChan* ch = ty_chan_new(sizeof(int), 4);
        atomic_store_explicit(&started, 0, memory_order_release);
        ty_spawn(t, recv_one, ch);
        wait_started(1);
        int v = 42;
        ty_chan_send(t, ch, &v);
        ty_chan_close(ch);
        wait_done(1);
    }
    puts("send then close PASS");

    fifo_ch = ty_chan_new(sizeof(int), 0);
    atomic_store_explicit(&started, 0, memory_order_release);
    for (int i = 0; i < 5; i++) {
        ty_spawn(t, fifo_send, (void*)(intptr_t)i);
        wait_started(i + 1);
    }
    for (int i = 0; i < 5; i++) {
        int v = -1;
        CHECK(ty_chan_recv(t, fifo_ch, &v) == 1 && v == i);
    }
    puts("sender order PASS");

    turn = ty_chan_new(sizeof(int), 1);
    ty_spawn(t, conn_server, NULL);
    ty_spawn(t, conn_client, NULL);
    wait_done(2);
    puts("1000 connections PASS");
}

/* Every slot must carry its cookie where slab_free() looks for it. */
static void test_slab_cookies(void) {
    SlabArena* arena = slab_arena_new();
    for (int32_t cls = 0; cls < 8; cls++) {
        void* p[4];
        for (int i = 0; i < 4; i++) {
            p[i] = slab_alloc(arena, cls);
            CHECK(slab_verify_generation(arena, p[i]));
        }
        for (int i = 0; i < 4; i++) slab_free(arena, p[i], cls);
    }
    slab_arena_free(arena);
    puts("slab cookies PASS");
}

int main(int argc, char** argv) {
    (void)argc; (void)argv;
    setbuf(stdout, NULL);
    test_slab_cookies();
    ty_net_init();
    ty_sched_init();
    ty_spawn(NULL, root, NULL);
    ty_sched_run();
    ty_sched_shutdown();
    ty_net_shutdown();
    /* Every compiled program does this. With no I/O pending, the poll thread
     * must still notice the shutdown (it used to hang on Linux). */
    ty_io_subsystem_init();
    ty_io_subsystem_shutdown();
#if !defined(_WIN32)
    if (!getenv("TY_WORKERS")) {
        puts("again with TY_WORKERS=1");
        setenv("TY_WORKERS", "1", 1);
        execv(argv[0], argv);
        CHECK(!"execv failed");
    }
#endif
    return 0;
}
