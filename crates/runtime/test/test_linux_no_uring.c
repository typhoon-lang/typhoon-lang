/* Where io_uring is forbidden, as in many containers, epoll takes over: everything
 * works, and a server without clients uses no processor time. */
#include "scheduler.h"
#include "ty_net.h"
#include <errno.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define CLIENTS 8

static TyStr at = { "127.0.0.1:30396", 15 };
static TyListener* listener;
static _Atomic(int) done;

static void forbid_io_uring(void) {
    struct sock_filter code[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_io_uring_setup, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog filter = { 4, code };
    CHECK(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
    CHECK(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &filter) == 0);
    CHECK(syscall(SYS_io_uring_setup, 1, NULL) == -1 && errno == EPERM);
}

static int64_t cpu_ms(void) {
    struct rusage u;
    getrusage(RUSAGE_SELF, &u);
    return (u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1000LL + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1000;
}

/* Sends back what it reads. More than a socket holds, so that writing waits too. */
static void serve(void* task, void* socket) {
    for (;;) {
        TyResult_Buf_i32 got;
        __ty_rt__Socket__read_buf(task, (TySocket*)socket, 1 << 20, &got);
        if (got.tag) break;
        TyResult_i32_i32 sent;
        __ty_rt__Socket__write(task, (TySocket*)socket, got.value->data, (int32_t)got.value->len, &sent);
        CHECK(sent.tag == 0);
    }
    __ty_rt__Socket__close(task, (TySocket*)socket);
}

static void server(void* task, void* arg) {
    (void)task; (void)arg;
    for (int i = 0; i < CLIENTS; i++) {
        TyResult_Socket_i32 s;
        __ty_rt__Listener__accept(NULL, listener, &s);
        CHECK(s.tag == 0);
        ty_spawn(NULL, serve, s.value);
    }
}

static void send_all(void* task, void* half) {
    char* data = calloc(1, 4 << 20);
    for (int i = 0; i < 4 << 20; i++) data[i] = (char)(i % 251);
    TyResult_i32_i32 sent;
    __ty_rt__Socket__write(task, ((TyWriteSocket*)half)->sock, data, 4 << 20, &sent);
    CHECK(sent.tag == 0);
    free(data);
    __ty_rt__WriteSocket__close(task, (TyWriteSocket*)half);
}

static void client(void* task, void* arg) {
    (void)arg;
    TyResult_Socket_i32 s;
    __ty_rt__Network__dial(NULL, ty_net_global(), &at, &s);
    CHECK(s.tag == 0);
    TySplitResult halves;
    __ty_rt__Socket__split(NULL, s.value, &halves);
    ty_spawn(NULL, send_all, halves.write);
    int64_t total = 0;
    for (;;) {
        TyResult_Buf_i32 got;
        __ty_rt__ReadSocket__read_buf(task, halves.read, 1 << 20, &got);
        if (got.tag) { CHECK(got.err == 0); break; }
        for (int64_t i = 0; i < got.value->len; i++) CHECK(got.value->data[i] == (char)((total + i) % 251));
        total += got.value->len;
    }
    CHECK(total == 4 << 20);
    __ty_rt__ReadSocket__close(task, halves.read);
    atomic_fetch_add_explicit(&done, 1, memory_order_relaxed);
}

int main(void) {
    forbid_io_uring();
    ty_sched_init();
    ty_net_init();
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(NULL, ty_net_global(), &at, &l);
    CHECK(l.tag == 0);
    listener = l.value;
    ty_spawn(NULL, server, NULL);
    usleep(200000); /* now it waits */
    int64_t before = cpu_ms();
    usleep(500000);
    int64_t used = cpu_ms() - before;
    if (used > 100) { fprintf(stderr, "FAIL: %lld ms of processor time while idle\n", (long long)used); return 1; }
    for (int i = 0; i < CLIENTS; i++) ty_spawn(NULL, client, NULL);
    ty_sched_run();
    CHECK(done == CLIENTS);
    __ty_rt__Listener__close(NULL, listener);
    ty_sched_shutdown();
    printf("without io_uring PASS\n");
    return 0;
}
