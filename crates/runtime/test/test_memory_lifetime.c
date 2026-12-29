/*
 * test_memory_lifetime.c — channels are freed with their last user, and a
 * pointer into a finished task's memory is told apart from a new task's.
 *
 * The test keeps one use of every channel it checks, so the count must come
 * back to 1 once every task, message and socket that shared it is gone.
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

typedef struct TyChan Chan;

static int refs(Chan* ch) { return atomic_load_explicit(&ch->refs, memory_order_acquire); }
/* A task gives up its memory shortly after its last statement. */
static void wait_last_use(Chan* ch) { while (refs(ch) != 1) ty_yield(); }

/* ── a finished task's memory, used again ── */
static void test_arena_ids(void) {
    static union { uint64_t align; char bytes[4096]; } mem;
    SlabArena* a = slab_arena_init(&mem, sizeof(mem));
    SlabArena* other = slab_arena_new();
    void* p = slab_alloc(a, 3);
    CHECK(slab_verify_generation(a, p));
    CHECK(!slab_verify_generation(other, p));
    slab_arena_free(a);
    CHECK(!slab_verify_generation(a, p));
    CHECK(slab_arena_init(&mem, sizeof(mem)) == a);
    CHECK(!slab_verify_generation(a, p));
    for (int i = 0; i < 200; i++) memset(slab_alloc(a, 5), 1, 256); /* past the first page */
    slab_arena_free(a);
    slab_arena_free(other);
    puts("arena IDs PASS");
}

/* ── tasks share a channel, as `conc` captures do ── */
typedef struct { Chan* ch; int n; } Shared;
static void copy_shared(SlabArena* arena, void* slot) { ty_copy_chan(arena, &((Shared*)slot)->ch); }

static void send_shared(void* t, void* arg) {
    Shared* s = (Shared*)arg;
    for (int i = 0; i < s->n; i++) ty_chan_send(t, s->ch, &i);
}

static void test_tasks(void* t) {
    Chan* ch = ty_chan_new(sizeof(int), 4);
    Shared s = { ch, 100 };
    int v;
    for (int i = 0; i < 50; i++) ty_spawn_closure(t, send_shared, &s, sizeof(s), copy_shared);
    for (int i = 0; i < 50 * 100; i++) CHECK(ty_chan_recv(t, ch, &v) == 1);
    wait_last_use(ch);
    ty_chan_release(ch);
    puts("tasks PASS");
}

/* ── the scope that made a channel ends while a task still sends to it ── */
static void test_scopes(void* t) {
    for (int i = 0; i < 2000; i++) {
        Chan* ch = ty_chan_new_in(t, sizeof(int), 64);
        Shared s = { ch, 10 };
        ty_spawn_closure(t, send_shared, &s, sizeof(s), copy_shared);
        ty_chan_drop(t, ch);
        if (i % 8 == 0) ty_yield();
    }
    puts("scopes PASS");
}

/* ── messages hold channels, read or not ── */
typedef struct { TyStr* text; Chan* back; SlabArena* mem; } Ask; /* mem: the runtime's */
static void copy_ask(SlabArena* arena, void* slot) {
    ty_copy_str(arena, &((Ask*)slot)->text);
    ty_copy_chan(arena, &((Ask*)slot)->back);
}

static void read_one(void* t, void* arg) {
    Ask got;
    CHECK(ty_chan_recv_copy(t, ((Shared*)arg)->ch, &got, copy_ask) == 1);
    CHECK(got.text->len == 5 && memcmp(got.text->ptr, "hello", 5) == 0);
    CHECK(refs(got.back) > 1);
}

static void test_messages(void* t) {
    Chan* asks = ty_chan_new(sizeof(Ask), 8);
    Chan* back = ty_chan_new(sizeof(int), 1);
    TyStr hello = { (char*)"hello", 5 };
    Ask ask = { &hello, back, NULL };
    Shared s = { asks, 0 };
    for (int i = 0; i < 5; i++) ty_chan_send_copy(t, asks, &ask, copy_ask);
    CHECK(refs(back) == 6);
    ty_spawn_closure(t, read_one, &s, sizeof(s), copy_shared);
    wait_last_use(asks);
    CHECK(refs(back) == 5);
    ty_chan_release(asks); /* with 4 messages in it */
    CHECK(refs(back) == 1);
    ty_chan_release(back);

    /* Each holds the only use of the one before: freed without recursion. */
    Chan* outer = ty_chan_new(sizeof(Ask), 1);
    for (int i = 0; i < 5000; i++) {
        Chan* next = ty_chan_new(sizeof(Ask), 1);
        ask.back = outer;
        ty_chan_send_copy(t, next, &ask, copy_ask);
        ty_chan_release(outer);
        outer = next;
    }
    ty_chan_release(outer);
    puts("messages PASS");
}

/* ── a sender that is still waiting when the channel closes keeps nothing ── */
typedef struct { Chan* full; Chan* back; } Stuck;
static void send_ask(void* t, void* arg) {
    TyStr hello = { (char*)"hello", 5 };
    Ask ask = { &hello, ((Stuck*)arg)->back, NULL };
    ty_chan_send_copy(t, ((Stuck*)arg)->full, &ask, copy_ask);
}

static int has_sender(Chan* ch) {
    ty_mutex_lock(&ch->lock);
    int yes = ch->send_q != NULL;
    ty_mutex_unlock(&ch->lock);
    return yes;
}

static void test_close(void* t) {
    Chan* full = ty_chan_new(sizeof(Ask), 0);
    Chan* back = ty_chan_new(sizeof(int), 1);
    Stuck s = { full, back };
    ty_spawn(t, send_ask, &s);
    while (!has_sender(full)) ty_yield();
    CHECK(refs(back) == 2);
    ty_chan_close(full);
    wait_last_use(back);
    ty_chan_release(back);
    ty_chan_release(full);
    puts("close PASS");
}

/* ── sockets and their readers ── */
#define PORT 30397
typedef struct { TyResult_Socket_i32 s; _Atomic(Chan*) chunks; } Conn;
static void serve_one(void* t, void* arg) {
    Conn* conn = (Conn*)arg;
    TySplitResult h;
    __ty_rt__Socket__split(t, conn->s.value, &h);
    Chan* chunks = __ty_rt__ReadSocket__into_chan(t, h.read, 4, 2);
    ty_chan_retain(chunks);
    atomic_store_explicit(&conn->chunks, chunks, memory_order_release);
    Buf* b;
    CHECK(ty_chan_recv(t, chunks, &b) == 1); /* and leave the rest unread */
    ty_str_free_heap(ty_buf_into_str(t, b));
    __ty_rt__ReadSocket__close(t, h.read);
    __ty_rt__WriteSocket__close(t, h.write);
}

static void test_sockets(void* t) {
    char text[] = "127.0.0.1:30397";
    TyStr addr = { text, (int32_t)strlen(text) };
    TyResult_Listener_i32 l;
    __ty_rt__Network__listen(t, ty_net_global(), &addr, &l);
    CHECK(l.tag == 0);
    for (int i = 0; i < 20; i++) {
        struct sockaddr_in sa;
        memset(&sa, 0, sizeof(sa));
        sa.sin_family = AF_INET;
        sa.sin_port = htons(PORT);
        sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(connect(c, (struct sockaddr*)&sa, sizeof(sa)) == 0);
        CHECK(send(c, "hello typhoon, and more", 23, 0) == 23);
        Conn conn;
        Chan* chunks;
        atomic_init(&conn.chunks, NULL);
        __ty_rt__Listener__accept(t, l.value, &conn.s);
        CHECK(conn.s.tag == 0);
        ty_spawn(t, serve_one, &conn);
        while (!(chunks = atomic_load_explicit(&conn.chunks, memory_order_acquire))) ty_yield();
        wait_last_use(chunks);
        ty_chan_release(chunks);
        close_test_sock(c);
    }
    __ty_rt__Listener__close(t, l.value);
    puts("sockets PASS");
}

static void root(void* t, void* arg) {
    (void)arg;
    test_tasks(t);
    test_scopes(t);
    test_messages(t);
    test_close(t);
    test_sockets(t);
}

int main(void) {
    setbuf(stdout, NULL);
    test_arena_ids();
    ty_net_init();
    ty_sched_init();
    ty_spawn(NULL, root, NULL);
    ty_sched_run();
    ty_sched_shutdown();
    ty_net_shutdown();
    return 0;
}
