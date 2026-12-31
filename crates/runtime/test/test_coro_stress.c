/*
 * test_coro_stress.c — many coroutines at once, with every result checked.
 *
 *   test_coro_stress [SEED]
 *
 * The seed picks sizes and orders; it is printed first, so that a failure can
 * be repeated. Like test_sched_races.c this finds most when built with
 * -DTY_CHAOS=ON and -DTY_SANITIZER=address or thread, as CI does.
 */
#include "scheduler.h"
#include "ty_mem.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Not assert(): these must also fire in NDEBUG builds. */
#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); abort(); } } while (0)
#define ADD(p, n) atomic_fetch_add_explicit(p, n, memory_order_acq_rel)
#define GET(p) atomic_load_explicit(p, memory_order_acquire)
#define SET(p, v) atomic_store_explicit(p, v, memory_order_release)

static uint32_t seed;
static uint32_t rnd(uint32_t* s) { *s ^= *s << 13; *s ^= *s >> 17; *s ^= *s << 5; return *s; }
static uint32_t rnd_from(int id) { return (seed * 31 + (uint32_t)id * 2654435761u) | 1; }

static void run(void (*fn)(void*, void*), void* arg) {
    ty_sched_init();
    ty_spawn(NULL, fn, arg);
    ty_sched_run(); /* returns only when no task is left */
    ty_sched_shutdown();
}

/* ── tasks that spawn tasks: none may be lost ── */
#define DEPTH 7
static _Atomic(int) nodes;
static void tree(void* t, void* depth) {
    int d = (int)(intptr_t)depth;
    uint32_t s = rnd_from(ADD(&nodes, 1));
    for (int i = 0; d > 0 && i < 3; i++) {
        ty_spawn(t, tree, (void*)(intptr_t)(d - 1));
        if (rnd(&s) % 4 == 0) ty_yield();
    }
}

/* ── thousands waiting on one channel, woken together ── */
#define WAITING 3000
static struct TyChan* gate;
static _Atomic(int) arrived, woken;
static void wait_at_gate(void* t, void* arg) {
    (void)arg;
    int v = 7;
    ADD(&arrived, 1);
    CHECK(ty_chan_recv(t, gate, &v) == -1 && v == 0);
    ADD(&woken, 1);
}
static void open_gate(void* t, void* arg) {
    (void)arg;
    gate = ty_chan_new(sizeof(int), 0);
    for (int i = 0; i < WAITING; i++) ty_spawn(t, wait_at_gate, NULL);
    while (GET(&arrived) < WAITING) ty_yield();
    ty_chan_close(gate);
}

/* ── many senders and receivers per channel: every message arrives once,
 *    unchanged, and in the order its sender sent it ── */
#define GROUPS 6
#define MAX_PEERS 12
#define MAX_EACH 200
typedef struct {
    struct TyChan* ch;
    int id, senders, receivers, each;
    _Atomic(int) sending, got;
    _Atomic(int) seen[MAX_PEERS * MAX_EACH];
} Group;
typedef struct { Group* g; int id; } Peer;
typedef struct { TyStr* text; int from, seq; SlabArena* mem; } Msg; /* mem: the runtime's */
static Group groups[GROUPS];
static Peer peers[GROUPS][2][MAX_PEERS];

static void copy_msg(SlabArena* arena, void* slot) { ty_copy_str(arena, &((Msg*)slot)->text); }

static void send_all(void* t, void* arg) {
    Peer* p = (Peer*)arg;
    Group* g = p->g;
    uint32_t s = rnd_from(g->id * 100 + p->id);
    for (int i = 0; i < g->each; i++) {
        char b[500];
        TyStr text = { b, (int32_t)(rnd(&s) % sizeof(b)) };
        memset(b, 'a' + i % 26, sizeof(b));
        Msg m = { &text, p->id, i, NULL };
        if (rnd(&s) % 4 != 0) ty_chan_send_copy(t, g->ch, &m, copy_msg);
        else while (ty_chan_try_send_copy(t, g->ch, &m, copy_msg) != 1) ty_yield();
        memset(b, '#', sizeof(b)); /* the receiver has its own copy */
        if (rnd(&s) % 8 == 0) ty_yield();
    }
    if (ADD(&g->sending, -1) == 1) ty_chan_close(g->ch);
}
static void receive_all(void* t, void* arg) {
    Peer* p = (Peer*)arg;
    Group* g = p->g;
    uint32_t s = rnd_from(g->id * 100 + 50 + p->id);
    int last[MAX_PEERS];
    for (int i = 0; i < MAX_PEERS; i++) last[i] = -1;
    for (;;) {
        Msg m;
        int block = rnd(&s) % 4 != 0;
        int r = block ? ty_chan_recv_copy(t, g->ch, &m, copy_msg) : ty_chan_try_recv_copy(t, g->ch, &m, copy_msg);
        if (r == -1) return;
        if (r == 0) {
            CHECK(!block);
            ty_yield();
            continue;
        }
        CHECK(m.from >= 0 && m.from < g->senders);
        CHECK(m.seq > last[m.from] && m.seq < g->each);
        last[m.from] = m.seq;
        for (int i = 0; i < m.text->len; i++) CHECK(m.text->ptr[i] == 'a' + m.seq % 26);
        CHECK(ADD(&g->seen[m.from * MAX_EACH + m.seq], 1) == 0);
        ADD(&g->got, 1);
    }
}
static void start_groups(void* t, void* arg) {
    static const int caps[] = { 0, 1, 2, 3, 64 };
    (void)arg;
    for (int i = 0; i < GROUPS; i++) {
        Group* g = &groups[i];
        uint32_t s = rnd_from(1000 + i);
        g->id = i;
        g->senders = 1 + rnd(&s) % MAX_PEERS;
        g->receivers = 1 + rnd(&s) % MAX_PEERS;
        g->each = 20 + rnd(&s) % (MAX_EACH - 20);
        g->ch = ty_chan_new(sizeof(Msg), caps[rnd(&s) % 5]);
        SET(&g->sending, g->senders);
        for (int k = 0; k < MAX_PEERS; k++) {
            Peer p = { g, k };
            peers[i][0][k] = peers[i][1][k] = p;
            if (k < g->senders) ty_spawn(t, send_all, &peers[i][0][k]);
            if (k < g->receivers) ty_spawn(t, receive_all, &peers[i][1][k]);
        }
    }
}

/* ── most of a stack in use while the task moves between threads ── */
#define DEEP_TASKS 200
static void deep(int d, uint32_t v) {
    volatile uint32_t b[1024];
    double f = d * 1.5 + v;
    for (int i = 0; i < 1024; i++) b[i] = v ^ i;
    if (d > 0) deep(d - 1, v * 31 + 1);
    ty_yield();
    for (int i = 0; i < 1024; i++) CHECK(b[i] == (v ^ i));
    CHECK(f == d * 1.5 + v);
}
static void deep_task(void* t, void* arg) { (void)t; deep(18, seed + (uint32_t)(uintptr_t)arg); }
static void start_deep(void* t, void* arg) {
    (void)arg;
    for (int i = 0; i < DEEP_TASKS; i++) ty_spawn(t, deep_task, (void*)(intptr_t)i);
}

/* ── ordinary threads sending, receiving and spawning next to the tasks ── */
#define THREADS 6
#define PER_THREAD 1000
static struct TyChan *to_tasks, *to_threads;
static _Atomic(int) threads_done, sum;
static void pass_on(void* t, void* arg) {
    (void)arg;
    int v;
    while (ty_chan_recv(t, to_tasks, &v) == 1) ty_chan_send(t, to_threads, &v);
}
static void add_one(void* t, void* arg) { (void)t; (void)arg; ADD(&sum, 1); }
static void* thread_send(void* arg) {
    for (int i = 1; i <= PER_THREAD; i++) {
        ty_chan_send(NULL, to_tasks, &i);
        if (i % 10 == 0) ty_spawn(NULL, add_one, NULL);
    }
    ADD(&threads_done, 1);
    return arg;
}
static void* thread_receive(void* arg) {
    for (int i = 0; i < PER_THREAD; i++) {
        int v;
        CHECK(ty_chan_recv(NULL, to_threads, &v) == 1);
        ADD(&sum, v);
    }
    ADD(&threads_done, 1);
    return arg;
}
static void with_threads(void* t, void* arg) {
    TyThread* threads = (TyThread*)arg;
    to_tasks = ty_chan_new(sizeof(int), 3);
    to_threads = ty_chan_new(sizeof(int), 0);
    for (int i = 0; i < THREADS; i++) ty_spawn(t, pass_on, NULL);
    for (int i = 0; i < THREADS; i++) CHECK(ty_thread_create(&threads[i], i % 2 ? thread_receive : thread_send, NULL));
    while (GET(&threads_done) < THREADS) ty_yield();
    ty_chan_close(to_tasks);
}

/* ── stopping while hundreds of tasks run, send, receive and wait ── */
static _Atomic(int) passed, stopping;
static void send_until_stop(void* t, void* ch) {
    TyStr text = { (char*)"hello", 5 };
    Msg m = { &text, 0, 0, NULL };
    while (!GET(&stopping)) { /* a closed channel does not stop a sender */
        ty_chan_send_copy(t, (struct TyChan*)ch, &m, copy_msg);
        if (ADD(&passed, 1) % 16 == 0) ty_yield();
    }
}
static void receive_until_closed(void* t, void* ch) {
    Msg m;
    while (ty_chan_recv_copy(t, (struct TyChan*)ch, &m, copy_msg) == 1) CHECK(m.text->len == 5);
}
static void stop_while_busy(void) {
    uint32_t s = rnd_from(2000);
    for (int round = 0; round < 20; round++) {
        SET(&passed, 0);
        SET(&stopping, 0);
        ty_sched_init();
        for (int i = 0; i < 80; i++) {
            struct TyChan* ch = ty_chan_new(sizeof(Msg), i % 4);
            ty_spawn(NULL, send_until_stop, ch);
            ty_spawn(NULL, receive_until_closed, ch);
            ty_spawn(NULL, receive_until_closed, ty_chan_new(sizeof(Msg), 0)); /* never gets one */
        }
        int stop_at = rnd(&s) % 5000;
        while (GET(&passed) < stop_at) {}
        SET(&stopping, 1);
        ty_sched_shutdown();
    }
}

int main(int argc, char** argv) {
    setbuf(stdout, NULL);
    seed = argc > 1 ? (uint32_t)strtoul(argv[1], NULL, 10) : 1;
    printf("seed %u\n", (unsigned)seed);

    run(tree, (void*)(intptr_t)DEPTH);
    int expected = 0;
    for (int d = 0, level = 1; d <= DEPTH; d++, level *= 3) expected += level;
    CHECK(GET(&nodes) == expected);
    puts("tasks that spawn tasks PASS");

    run(open_gate, NULL);
    CHECK(GET(&woken) == WAITING);
    puts("waiting together PASS");

    run(start_groups, NULL);
    for (int i = 0; i < GROUPS; i++) CHECK(GET(&groups[i].got) == groups[i].senders * groups[i].each);
    puts("many senders and receivers PASS");

    run(start_deep, NULL);
    puts("deep stacks PASS");

    TyThread threads[THREADS];
    run(with_threads, threads);
    for (int i = 0; i < THREADS; i++) ty_thread_join(threads[i]);
    CHECK(GET(&sum) == THREADS / 2 * (PER_THREAD * (PER_THREAD + 1) / 2 + PER_THREAD / 10));
    puts("ordinary threads PASS");

    stop_while_busy();
    puts("stop while busy PASS");
    return 0;
}
