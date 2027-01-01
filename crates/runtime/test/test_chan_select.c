// ty_chan_select: several tasks wait on the same channels, with and without a buffer.
// Every value must arrive once, and every task must see the close. A lost wake-up is a hang.
#include "scheduler.h"
#include "ty_mem.h"
#include <stdio.h>
#include <stdlib.h>

#define CHECK(c) do { if (!(c)) { \
    fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define CHANS 3
#define READERS 4
#define VALUES 2000
#define ROUNDS 20

static struct TyChan* chans[CHANS];
static _Atomic(long) sum;
static _Atomic(int) got, ended;

static void send_all(void* task, void* arg) {
    struct TyChan* ch = (struct TyChan*)arg;
    for (int i = 1; i <= VALUES; i++) CHECK(ty_chan_send(task, ch, &i) == 1);
    ty_chan_close(ch);
}

static void receive_all(void* task, void* arg) {
    (void)arg;
    struct TyChan* open[CHANS];
    int left = CHANS, value;
    for (int i = 0; i < CHANS; i++) open[i] = chans[i];
    while (left > 0) {
        int at = ty_chan_select(task, open, left, 1);
        CHECK(at >= 0 && at < left);
        int status = ty_chan_try_recv(task, open[at], &value);
        if (status == 1) { atomic_fetch_add_explicit(&sum, value, memory_order_seq_cst); atomic_fetch_add_explicit(&got, 1, memory_order_seq_cst); }
        if (status == -1) open[at] = open[--left];
    }
    atomic_fetch_add_explicit(&ended, 1, memory_order_seq_cst);
}

static void without_waiting(void* task, void* arg) {
    (void)arg;
    int v = 7;
    struct TyChan* two[2] = { ty_chan_new(sizeof(int), 1), ty_chan_new(sizeof(int), 1) };
    CHECK(ty_chan_select(task, two, 2, 0) == -1);
    ty_chan_send(task, two[1], &v);
    CHECK(ty_chan_select(task, two, 2, 0) == 1);
    CHECK(ty_chan_select(task, two, 2, 1) == 1);
    CHECK(ty_chan_try_recv(task, two[1], &v) == 1);
    ty_chan_close(two[0]);
    CHECK(ty_chan_select(task, two, 2, 1) == 0);
    for (int i = 0; i < 2; i++) ty_chan_release(two[i]);
}

int main(void) {
    ty_sched_init();
    ty_spawn(NULL, without_waiting, NULL);
    ty_sched_run();
    for (int round = 0; round < ROUNDS; round++) {
        atomic_store_explicit(&sum, 0, memory_order_seq_cst);
        atomic_store_explicit(&got, 0, memory_order_seq_cst);
        atomic_store_explicit(&ended, 0, memory_order_seq_cst);
        for (int i = 0; i < CHANS; i++) chans[i] = ty_chan_new(sizeof(int), (size_t)i * 2);
        for (int i = 0; i < READERS; i++) ty_spawn(NULL, receive_all, NULL);
        for (int i = 0; i < CHANS; i++) ty_spawn(NULL, send_all, chans[i]);
        ty_sched_run();
        CHECK(atomic_load_explicit(&ended, memory_order_seq_cst) == READERS);
        CHECK(atomic_load_explicit(&got, memory_order_seq_cst) == CHANS * VALUES);
        CHECK(atomic_load_explicit(&sum, memory_order_seq_cst) == (long)CHANS * VALUES * (VALUES + 1) / 2);
        for (int i = 0; i < CHANS; i++) ty_chan_release(chans[i]);
    }
    ty_sched_shutdown();
    puts("PASS");
    return 0;
}
