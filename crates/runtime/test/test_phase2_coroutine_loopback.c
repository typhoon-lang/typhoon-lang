/* A server task and a client task on loopback: neither blocks the thread. */

#include "ty_net.h"
#include "ty_mem.h"
#include "scheduler.h"
#include <assert.h>
#include <stdint.h>
#include <string.h>
#include <stdio.h>

#if defined(_WIN32)
# include <winsock2.h>
# include <ws2tcpip.h>
# pragma comment(lib, "Ws2_32.lib")
typedef SOCKET test_sock_t;
#else
# include <unistd.h>
# include <sys/types.h>
# include <sys/socket.h>
# include <arpa/inet.h>
typedef int test_sock_t;
#endif

#define TEST_PORT 30382

static void close_test_sock(test_sock_t s) {
#if defined(_WIN32)
  closesocket(s);
#else
  close(s);
#endif
}

static TyStr make_str(const char* s) {
  TyStr str;
  str.ptr = (char*)s;
  str.len = (int32_t)strlen(s);
  return str;
}

typedef struct {
  TyNetwork* net;
  struct TyChan* ready_chan; /* server -> client: "I'm listening now" */
  struct TyChan* done_chan;  /* server -> client: "I've fully finished
                                 reading, safe to close your socket now" —
                                 added after a real bug was found: the
                                 client was closing its socket immediately
                                 after send() returned, with zero
                                 confirmation the server had actually
                                 finished reading. send() succeeding only
                                 means the OS accepted the bytes into its
                                 own send buffer, not that the peer's read
                                 loop caught up. */
  int32_t read_tag;
  int32_t read_len;
  char read_buf[256];
  int32_t client_sent_len;
  volatile int server_finished;
  volatile int client_finished;
} RoundtripCtx;

static const char LOOPBACK_MSG[] = "coroutine loopback payload";

/* ── server coroutine: real async path — this is what's actually under
 * test. task/coro are non-NULL here (we're inside a coroutine), so
 * Socket__read takes the TyIoOp submit/park/resume path, not the sync
 * fallback every existing Phase 2 test file uses. ──────────────────── */
static void server_coro(void* task, void* arg) {
  RoundtripCtx* ctx = (RoundtripCtx*)arg;
  SlabArena* arena = (SlabArena*)task;

  TyStr addr = make_str("127.0.0.1:30382");
  TyResult_Listener_i32 l;
  __ty_rt__Network__listen(task, ctx->net, &addr, &l);
  assert(l.tag == 0 && l.value != NULL);

  int32_t ready = 1;
  ty_chan_send(arena, ctx->ready_chan, &ready);

  TyResult_Socket_i32 accepted;
  __ty_rt__Listener__accept(task, l.value, &accepted);
  assert(accepted.tag == 0 && accepted.value != NULL);

  TyResult_i32_i32 rd;
  __ty_rt__Socket__read(task, accepted.value, ctx->read_buf,
      (int32_t)sizeof(ctx->read_buf), &rd);
  ctx->read_tag = rd.tag;
  ctx->read_len = rd.value;
  printf("[phase2] server: read tag=%d len=%d\n", rd.tag, rd.value);

  __ty_rt__Socket__close(task, accepted.value);
  __ty_rt__Listener__close(task, l.value);
  ctx->server_finished = 1;

  int32_t done = 1;
  ty_chan_send(arena, ctx->done_chan, &done);
}

/* ── client coroutine: raw OS socket, since ty_net.h has no outbound
 * connect() to call instead. Still a real second coroutine competing
 * for scheduler time with the server. ─────────────────────────────── */
static void client_coro(void* task, void* arg) {
  RoundtripCtx* ctx = (RoundtripCtx*)arg;
  SlabArena* arena = (SlabArena*)task;

  int32_t signal = 0;
  int got = ty_chan_recv(arena, ctx->ready_chan, &signal);
  assert(got == 1 && "should receive the server's ready signal, not see the channel closed/empty");

  test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
  assert((int)c >= 0);

  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons(TEST_PORT);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

  int rc = connect(c, (struct sockaddr*)&sa, sizeof(sa));
  assert(rc == 0);

  int sent = send(c, LOOPBACK_MSG, (int)strlen(LOOPBACK_MSG), 0);
  assert(sent == (int)strlen(LOOPBACK_MSG));
  ctx->client_sent_len = sent;

  /* Wait for the server to confirm it's fully done reading before
   * closing — see the RoundtripCtx.done_chan comment for why this
   * matters. */
  int32_t done_signal = 0;
  int done_got = ty_chan_recv(arena, ctx->done_chan, &done_signal);
  assert(done_got == 1);

  close_test_sock(c);
  ctx->client_finished = 1;
}

static void test_two_coroutines_loopback(void) {
  ty_net_init();
  ty_sched_init();

  TyNetwork* net = ty_net_global();
  assert(net != NULL);

  RoundtripCtx ctx;
  memset(&ctx, 0, sizeof(ctx));
  ctx.net = net;
  ctx.ready_chan = ty_chan_new(sizeof(int32_t), 1);
  assert(ctx.ready_chan != NULL);
  ctx.done_chan = ty_chan_new(sizeof(int32_t), 1);
  assert(ctx.done_chan != NULL);

  ty_spawn(NULL, server_coro, &ctx);
  ty_spawn(NULL, client_coro, &ctx);

  /* Blocks until BOTH coroutines finish, per ty_sched_run()'s doc
   * comment — no manual ty_await() needed here since we're not waiting
   * from within another coroutine, just from bare main(). */
  ty_sched_run();

  printf("[phase2] post-run: server_finished=%d client_finished=%d "
      "read_tag=%d read_len=%d client_sent_len=%d\n",
      ctx.server_finished, ctx.client_finished,
      ctx.read_tag, ctx.read_len, ctx.client_sent_len);

  assert(ctx.server_finished && ctx.client_finished &&
      "both coroutines should have run to completion, not deadlocked "
      "or been silently dropped");
  assert(ctx.read_tag == 0 &&
      "server's async Socket__read should succeed, not just the sync fallback path");
  assert(ctx.read_len == ctx.client_sent_len &&
      "server should read exactly what the client coroutine sent");
  assert(memcmp(ctx.read_buf, LOOPBACK_MSG, (size_t)ctx.read_len) == 0 &&
      "received bytes should match exactly");

  ty_chan_close(ctx.ready_chan);
  ty_chan_close(ctx.done_chan);
  ty_sched_shutdown();
  printf("[phase2] two-coroutine async loopback read/write — PASS\n");
}

int main(void) {
  test_two_coroutines_loopback();
  printf("[phase2] coroutine loopback test PASSED\n");
  return 0;
}
