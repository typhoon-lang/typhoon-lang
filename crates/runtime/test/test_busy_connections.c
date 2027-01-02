// Connections that always have something to read must not keep a quiet one waiting. C code
// has no safepoints, so without ty_io_turn() the busy tasks would keep all workers forever.
#include "scheduler.h"
#include "ty_mem.h"
#include "ty_net.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define ROUNDS 200

typedef struct { TySocket *a, *b; } Pair;
static _Atomic(int) busy, stop, rounds, ended;

static int get(_Atomic(int)* n) { return atomic_load_explicit(n, memory_order_acquire); }
static void add(_Atomic(int)* n) { atomic_fetch_add_explicit(n, 1, memory_order_acq_rel); }

/* From the main thread ty_yield() sleeps 1 ms. */
static void reach(_Atomic(int)* n, int want, const char* what) {
    for (int ms = 0; get(n) < want; ms++) {
        if (ms > 10000) { fprintf(stderr, "FAIL %s: %d of %d\n", what, get(n), want); exit(1); }
        ty_yield();
    }
}

static void pass_on(TySocket* from, TySocket* to, int len) {
    char out[1024] = { 1 }, in[1024];
    TyResult_i32_i32 n;
    __ty_rt__Socket__write(NULL, from, out, len, &n);
    CHECK(n.tag == 0 && n.value == len);
    for (int got = 0; got < len; got += n.value) {
        __ty_rt__Socket__read(NULL, to, in, len - got, &n);
        CHECK(n.tag == 0 && n.value > 0);
    }
}

static void finish(Pair* p) {
    __ty_rt__Socket__close(NULL, p->a);
    __ty_rt__Socket__close(NULL, p->b);
    free(p);
    add(&ended);
}

static void keep_busy(void* task, void* arg) {
    (void)task;
    char ahead[16384] = { 1 }; /* so that reading never waits for what was just written */
    TyResult_i32_i32 n;
    __ty_rt__Socket__write(NULL, ((Pair*)arg)->a, ahead, sizeof(ahead), &n);
    CHECK(n.tag == 0);
    add(&busy);
    while (!get(&stop)) pass_on(((Pair*)arg)->a, ((Pair*)arg)->b, 1024);
    finish((Pair*)arg);
}

static void answer(void* task, void* arg) {
    (void)task;
    for (int i = 0; i < ROUNDS; i++) {
        char c;
        TyResult_i32_i32 n;
        __ty_rt__Socket__read(NULL, ((Pair*)arg)->b, &c, 1, &n);
        CHECK(n.tag == 0 && n.value == 1);
        __ty_rt__Socket__write(NULL, ((Pair*)arg)->b, &c, 1, &n);
        CHECK(n.tag == 0 && n.value == 1);
    }
    add(&ended);
}

static void ask(void* task, void* arg) {
    (void)task;
    for (int i = 0; i < ROUNDS; i++) {
        pass_on(((Pair*)arg)->a, ((Pair*)arg)->a, 1); /* the other task sends it back */
        add(&rounds);
    }
    add(&ended);
}

static void start(void* task, void* arg) {
    (void)task;
    TyStr at = { "127.0.0.1:28701", 15 };
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(NULL, ty_net_global(), &at, &l);
    CHECK(l.tag == 0);
    int n = *(int*)arg;
    for (int i = 0; i <= n; i++) {
        TyResult_Socket_i32 a, b;
        __ty_rt__Network__dial(NULL, ty_net_global(), &at, &a);
        CHECK(a.tag == 0);
        __ty_rt__Listener__accept(NULL, l.value, &b);
        CHECK(b.tag == 0);
        Pair* p = (Pair*)malloc(sizeof(Pair));
        CHECK(p);
        *p = (Pair){ a.value, b.value };
        if (i == 0) { ty_spawn(NULL, answer, p); ty_spawn(NULL, ask, p); }
        else ty_spawn(NULL, keep_busy, p);
    }
    __ty_rt__Listener__close(NULL, l.value);
}

int main(void) {
    ty_sched_init();
    ty_net_init();
    int n = 2 * ty_cpu_count();
    ty_spawn(NULL, start, &n);
    reach(&busy, n, "busy connections");
    reach(&rounds, ROUNDS, "round trips of a quiet connection beside busy ones");
    atomic_store_explicit(&stop, 1, memory_order_release);
    reach(&ended, n + 2, "tasks that end");
    printf("ok: a quiet connection beside %d busy ones\n", n);
    ty_sched_shutdown();
    return 0;
}
