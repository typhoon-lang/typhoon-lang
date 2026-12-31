// Waits that several tasks share must each end: two tasks that accept on one listener,
// tasks that accept while another closes it, and tasks started after ty_sched_run().
// A bug here is a hang, so every wait has a limit.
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

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define TASKS 4
#define ROUNDS 200

static _Atomic(int) started, served, refused, ran;
static TyListener* listener;
static struct sockaddr_in at;

static int get(_Atomic(int)* n) { return atomic_load_explicit(n, memory_order_acquire); }
static void add(_Atomic(int)* n) { atomic_fetch_add_explicit(n, 1, memory_order_acq_rel); }

/* From the main thread ty_yield() sleeps 1 ms. */
static void reach(_Atomic(int)* n, int want, const char* what) {
    for (int ms = 0; get(n) < want; ms++) {
        if (ms > 10000) { fprintf(stderr, "FAIL %s: %d of %d\n", what, get(n), want); exit(1); }
        ty_yield();
    }
}

static void open_listener(void) {
    char text[32];
    TyResult_Listener_i32 l;
    for (int port = 28600; ; port++) {
        CHECK(port < 28700);
        snprintf(text, sizeof(text), "127.0.0.1:%d", port);
        TyStr addr;
        addr.ptr = text;
        addr.len = (int32_t)strlen(text);
        __ty_rt__Network__listen(NULL, ty_net_global(), &addr, &l);
        if (l.tag != 0) continue;
        memset(&at, 0, sizeof(at));
        at.sin_family = AF_INET;
        at.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        at.sin_port = htons((uint16_t)port);
        break;
    }
    listener = l.value;
}

static void accept_one(void* task, void* arg) {
    (void)arg;
    TyListener* l = listener;
    add(&started);
    TyResult_Socket_i32 s;
    __ty_rt__Listener__accept(task, l, &s);
    if (s.tag != 0) { add(&refused); return; }
    __ty_rt__Socket__close(task, s.value);
    add(&served);
}

static void close_it(void* task, void* arg) { (void)arg; __ty_rt__Listener__close(task, listener); }
static void run(void* task, void* arg) { (void)task; (void)arg; add(&ran); }

int main(void) {
    ty_sched_init();
    ty_net_init();
    if (ty_sched_current_worker()->io_backend == NULL) { printf("skipped: no I/O backend\n"); return 0; }

    for (int round = 1; round <= 20; round++) {
        open_listener();
        for (int i = 0; i < TASKS; i++) ty_spawn(NULL, accept_one, NULL);
        reach(&started, (2 * round - 1) * TASKS, "accepting tasks");
        for (int i = 0; i < TASKS; i++) {
            test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
            CHECK(connect(c, (struct sockaddr*)&at, sizeof(at)) == 0);
            close_test_sock(c);
        }
        reach(&served, round * TASKS, "connections served by tasks that share a listener");

        for (int i = 0; i < TASKS; i++) ty_spawn(NULL, accept_one, NULL);
        reach(&started, 2 * round * TASKS, "accepting tasks");
        ty_spawn(NULL, close_it, NULL);
        reach(&refused, round * TASKS, "accepts ended by closing the listener");
    }
    printf("ok: shared listener\n");

    /* The main thread comes and goes; the other workers must manage without it. */
    for (int i = 1; i <= ROUNDS && ty_cpu_count() > 1; i++) {
        ty_spawn(NULL, run, NULL);
        ty_sched_run();
        ty_spawn(NULL, run, NULL);
        reach(&ran, 2 * i, "tasks started after ty_sched_run()");
    }
    printf("ok: tasks after ty_sched_run()\n");
    ty_sched_shutdown();
    ty_net_shutdown();
    return 0;
}
