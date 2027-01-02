// Looking up a host name can take seconds, and must not keep a worker: here more lookups
// than there are workers each wait until all of them have begun.
#include "scheduler.h"
#include "ty_net.h"
#include <netdb.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static _Atomic(int) begun, ended;
static int lookups;

/* Instead of the one in the C library. */
int getaddrinfo(const char* host, const char* port, const struct addrinfo* hints, struct addrinfo** out) {
    (void)port; (void)out;
    if (strcmp(host, "slow.test") != 0) abort();
    if (hints->ai_flags & AI_NUMERICHOST) return EAI_NONAME;
    atomic_fetch_add(&begun, 1);
    for (int ms = 0; atomic_load(&begun) < lookups; ms++) {
        if (ms > 10000) { fprintf(stderr, "FAIL only %d of %d lookups at a time\n", atomic_load(&begun), lookups); exit(1); }
        ty_sleep_ns(1000000);
    }
    return EAI_FAIL;
}

static void dial(void* task, void* arg) {
    (void)arg;
    TyStr at = { "slow.test:1", 11 };
    TyResult_Socket_i32 s;
    __ty_rt__Network__dial(task, ty_net_global(), &at, &s);
    if (s.tag != 1 || s.err != EAI_FAIL) { fprintf(stderr, "FAIL dial: %d, error %d\n", s.tag, s.err); exit(1); }
    atomic_fetch_add(&ended, 1);
}

int main(void) {
    ty_sched_init();
    ty_net_init();
    lookups = 2 * ty_cpu_count() + 2;
    for (int i = 0; i < lookups; i++) ty_spawn(NULL, dial, NULL);
    ty_sched_run();
    if (atomic_load(&ended) != lookups) { fprintf(stderr, "FAIL %d of %d ended\n", atomic_load(&ended), lookups); return 1; }
    printf("ok: %d lookups at a time\n", lookups);
    ty_sched_shutdown();
    return 0;
}
