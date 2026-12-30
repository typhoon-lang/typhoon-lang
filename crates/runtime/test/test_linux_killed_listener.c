// A killed server must give up its port at once. An io_uring request keeps its
// socket open until the kernel has torn the ring down, some time after the process
// is gone: clients then reach a dead server, and a new one cannot start.
#include <arpa/inet.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
#include "scheduler.h"
#include "ty_net.h"

#define CHECK(c) do { if (!(c)) { \
    perror("errno"); fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define ROUNDS 30
#define CLIENTS 8

/* Two of these share the listener, so both must be woken, each by its own client. */
static void acceptor(void* task, void* listener) {
    for (;;) {
        TyResult_Socket_i32 s;
        __ty_rt__Listener__accept(task, (TyListener*)listener, &s);
        CHECK(s.tag == 0);
        TyResult_i32_i32 sent;
        __ty_rt__Socket__write(task, s.value, "x", 1, &sent);
        CHECK(sent.tag == 0);
        __ty_rt__Socket__close(task, s.value);
    }
}

static void serve(int port, int ready) {
    char text[32];
    snprintf(text, sizeof(text), "127.0.0.1:%d", port);
    TyStr addr;
    addr.ptr = text;
    addr.len = (int32_t)strlen(text);
    ty_sched_init();
    ty_net_init();
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(NULL, ty_net_global(), &addr, &l);
    CHECK(l.tag == 0);
    ty_spawn(NULL, acceptor, l.value);
    ty_spawn(NULL, acceptor, l.value);
    CHECK(write(ready, "r", 1) == 1);
    ty_sched_run();
}

/* A socket on `port`; 0 picks a free one. -1 if somebody still has it. */
static int bind_to(int port, struct sockaddr_in* at) {
    int s = socket(AF_INET, SOCK_STREAM, 0), yes = 1;
    CHECK(s >= 0 && setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes)) == 0);
    memset(at, 0, sizeof(*at));
    at->sin_family = AF_INET;
    at->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    at->sin_port = htons((uint16_t)port);
    if (bind(s, (struct sockaddr*)at, sizeof(*at)) != 0) { close(s); return -1; }
    socklen_t len = sizeof(*at);
    CHECK(getsockname(s, (struct sockaddr*)at, &len) == 0);
    return s;
}

int main(void) {
    alarm(60);
    int held = 0;
    for (int i = 0; i < ROUNDS; i++) {
        struct sockaddr_in at;
        int s = bind_to(0, &at), port = ntohs(at.sin_port), ready[2];
        close(s);
        CHECK(pipe(ready) == 0);
        pid_t server = fork();
        CHECK(server >= 0);
        if (server == 0) { serve(port, ready[1]); _exit(1); }
        char c;
        CHECK(read(ready[0], &c, 1) == 1);
        for (int k = 0; k < CLIENTS; k++) {
            int client = socket(AF_INET, SOCK_STREAM, 0);
            CHECK(connect(client, (struct sockaddr*)&at, sizeof(at)) == 0);
            CHECK(read(client, &c, 1) == 1 && c == 'x');
            close(client);
        }
        CHECK(kill(server, SIGKILL) == 0 && waitpid(server, NULL, 0) == server);
        s = bind_to(port, &at);
        if (s < 0) held++; else close(s);
        close(ready[0]);
        close(ready[1]);
    }
    if (held) { fprintf(stderr, "FAIL: %d of %d killed servers still had their port\n", held, ROUNDS); return 1; }
    printf("killed listener PASS\n");
    return 0;
}
