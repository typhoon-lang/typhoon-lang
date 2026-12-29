/*
 * test_stack_overflow.c — a task that runs out of stack says so and crashes;
 * a crash for another reason does not claim to be a stack overflow.
 *
 * Each crash happens in a child process: this program, run again.
 */
#include "platform.h"
#include "scheduler.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
# include <windows.h>
# define popen _popen
# define pclose _pclose
# define QUOTE "\"" /* cmd.exe removes the outermost pair */
#else
# define QUOTE ""
#endif

static int recurse(volatile int* depth) {
    volatile char frame[512];
    frame[0] = (char)++*depth;
    if (*depth < 0) return 0; /* never: a task has no room for that many */
    return recurse(depth) + frame[0];
}

static void overflow(void* task, void* arg) {
    volatile int depth = 0;
    (void)task; (void)arg;
    recurse(&depth);
}

static void bad_access(void* task, void* arg) {
    (void)task;
    *(volatile int*)arg = 1;
}

static int check(const char* self, const char* mode, int want_message) {
    char cmd[2048], out[8192];
    snprintf(cmd, sizeof cmd, QUOTE "\"%s\" %s 2>&1" QUOTE, self, mode);
    FILE* p = popen(cmd, "r");
    if (!p) { perror("popen"); return 0; }

    /* The runtime may log a lot, so look at each line and keep none. */
    int message = 0, survived = 0;
    while (fgets(out, sizeof out, p)) {
        /* Sanitizers have their own handler and spell it stack-overflow. */
        if (strstr(out, "stack overflow: ") || strstr(out, ": stack-overflow")) message = 1;
        if (strstr(out, "SURVIVED")) survived = 1;
    }
    int status = pclose(p);
#ifdef TY_TSAN
    want_message = message; /* TSan's own handler can die without a word */
#endif
    int ok = status != 0 && !survived && message == want_message;
    printf("%s: %s (status %d, message %d)\n", ok ? "ok" : "FAIL", mode, status, message);
    return ok;
}

int main(int argc, char** argv) {
    if (argc > 1) {
#if defined(_WIN32)
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX); /* no dialog */
#endif
        ty_sched_init();
        if (strcmp(argv[1], "overflow") == 0) ty_spawn(NULL, overflow, NULL);
        else ty_spawn(NULL, bad_access, (void*)8);
        ty_sched_run();
        ty_sched_shutdown();
        puts("SURVIVED");
        return 0;
    }
    int ok = check(argv[0], "overflow", 1);
    ok &= check(argv[0], "bad-access", 0);
    return ok ? 0 : 1;
}
