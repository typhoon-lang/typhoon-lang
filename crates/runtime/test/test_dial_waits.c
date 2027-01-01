/* A task that connects lets the others run, even with one worker. */
#include "scheduler.h"
#include "ty_net.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifndef _WIN32
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)

static TyResult_Socket_i32 dial(const char* to) {
    TyStr at = { (char*)to, (int32_t)strlen(to) };
    TyResult_Socket_i32 s;
    __ty_rt__Network__dial(NULL, ty_net_global(), &at, &s);
    return s;
}

static TyListener* listener;
static int answered;

static void answer(void* task, void* arg) {
    (void)arg;
    TyResult_Socket_i32 s;
    __ty_rt__Listener__accept(task, listener, &s);
    CHECK(s.tag == 0);
    TyResult_i32_i32 sent;
    __ty_rt__Socket__write(task, s.value, "hi", 2, &sent);
    CHECK(sent.tag == 0 && sent.value == 2);
    __ty_rt__Socket__close(task, s.value);
}

static void connects(void* task, void* arg) {
    (void)arg;
    TyResult_Socket_i32 s = dial("127.0.0.1:30398");
    CHECK(s.tag == 0);
    TyResult_Buf_i32 got;
    __ty_rt__Socket__read_buf(task, s.value, 100, &got);
    CHECK(got.tag == 0 && got.value->len == 2 && memcmp(got.value->data, "hi", 2) == 0);
    __ty_rt__Socket__close(task, s.value);
    answered = 1;

#ifdef _WIN32
    int times = 3; /* Windows tries again for 2 seconds before it says so */
#else
    int times = 200;
#endif
    for (int i = 0; i < times; i++) {
        s = dial("127.0.0.1:30399"); /* nobody listens */
#ifdef _WIN32
        CHECK(s.tag == 1 && s.err == WSAECONNREFUSED);
#else
        CHECK(s.tag == 1 && s.err == ECONNREFUSED);
#endif
    }
    printf("dial: connected, refused PASS\n");
}

#ifndef _WIN32 /* Windows refuses a connection when the queue is full */
static void hangs(void* task, void* arg) {
    (void)task; (void)arg;
    dial("127.0.0.1:30400");
}

static void other(void* task, void* arg) {
    (void)task; (void)arg;
    printf("dial: others run meanwhile PASS\n");
    fflush(stdout);
    _exit(0); /* `hangs` would take more than a minute to give up */
}

/* A server that never accepts, with a full queue: the system drops what comes next. */
static void fill_queue(void) {
    struct sockaddr_in at;
    memset(&at, 0, sizeof(at));
    at.sin_family = AF_INET;
    at.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    at.sin_port = htons(30400);
    int l = socket(AF_INET, SOCK_STREAM, 0), yes = 1;
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));
    CHECK(bind(l, (struct sockaddr*)&at, sizeof(at)) == 0 && listen(l, 1) == 0);
    for (int i = 0; i < 8; i++) {
        int c = socket(AF_INET, SOCK_STREAM, 0);
        fcntl(c, F_SETFL, O_NONBLOCK);
        connect(c, (struct sockaddr*)&at, sizeof(at));
    }
    usleep(200000);
}
#endif

int main(void) {
#ifdef _WIN32
    _putenv("TY_WORKERS=1");
#else
    setenv("TY_WORKERS", "1", 1);
    alarm(20); /* instead of hanging */
#endif
    ty_sched_init();
    ty_net_init();
    TyStr at = { "127.0.0.1:30398", 15 };
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(NULL, ty_net_global(), &at, &l);
    CHECK(l.tag == 0);
    listener = l.value;
    ty_spawn(NULL, answer, NULL);
    ty_spawn(NULL, connects, NULL);
    ty_sched_run();
    CHECK(answered);
    __ty_rt__Listener__close(NULL, listener);
#ifndef _WIN32
    fill_queue();
    ty_spawn(NULL, other, NULL);
    ty_spawn(NULL, hangs, NULL); /* the last one starts first */
    ty_sched_run();
    CHECK(!"reached");
#endif
    ty_sched_shutdown();
    return 0;
}
