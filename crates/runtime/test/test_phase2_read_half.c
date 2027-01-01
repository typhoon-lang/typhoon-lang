/*
 * test_phase2_read_half.c — the read half of a socket gives every byte once and
 * in order, in small pieces, and also when the other side sends faster than we
 * read. Closing the write half alone already tells the other side.
 */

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
# include <sys/time.h>
typedef int test_sock_t;
#endif

#define TEST_PORT 30383
#define CHUNK_SIZE 16 /* small on purpose: many reads for a short payload */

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

/* ── Test 1: the same bytes, in order ───────────────────────────────────── */

typedef struct {
  TyNetwork* net;
  struct TyChan* ready_chan;
  char reassembled[4096];
  int64_t reassembled_len;
  int chunk_count;
  int client_total_sent;
  volatile int server_finished;
} ChanOrderCtx;

static const char ORDER_MSG[] =
    "the quick brown fox jumps over the lazy dog, twice: "
    "the quick brown fox jumps over the lazy dog";

static void order_server_coro(void* task, void* arg) {
  ChanOrderCtx* ctx = (ChanOrderCtx*)arg;
  SlabArena* arena = (SlabArena*)task;

  TyStr addr = make_str("127.0.0.1:30383");
  TyResult_Listener_i32 l;
  __ty_rt__Network__listen(task, ctx->net, &addr, &l);
  assert(l.tag == 0 && l.value != NULL);

  int32_t ready = 1;
  ty_chan_send(arena, ctx->ready_chan, &ready);

  TyResult_Socket_i32 accepted;
  __ty_rt__Listener__accept(task, l.value, &accepted);
  assert(accepted.tag == 0 && accepted.value != NULL);

  TySplitResult halves;
  __ty_rt__Socket__split(task, accepted.value, &halves);
  assert(halves.read != NULL && halves.write != NULL);

  ready = 2;
  ty_chan_send(arena, ctx->ready_chan, &ready);

  for (;;) {
    TyResult_Buf_i32 got;
    __ty_rt__ReadSocket__read_buf(task, halves.read, CHUNK_SIZE, &got);
    if (got.tag) {
      assert(got.err == 0 && "the other side closed, nothing went wrong");
      break;
    }
    assert(got.value->len > 0 && got.value->len <= CHUNK_SIZE);

    TyStr* piece = ty_buf_into_str(arena, got.value);
    assert(piece != NULL);
    int64_t piece_len = ty_str_len(piece);
    assert(ctx->reassembled_len + piece_len <= (int64_t)sizeof(ctx->reassembled));
    for (int64_t i = 0; i < piece_len; i++) {
      ctx->reassembled[ctx->reassembled_len + i] = ty_str_byte(piece, i);
    }
    ctx->reassembled_len += piece_len;
    ctx->chunk_count++;
  }

  /* Closing only the write half must already give the peer EOF. */
  __ty_rt__WriteSocket__close(task, halves.write);
  int32_t peer_saw_eof = 0;
  assert(ty_chan_recv(arena, ctx->ready_chan, &peer_saw_eof) == 1);
  assert(peer_saw_eof == 1 && "write-half close did not send FIN");
  __ty_rt__ReadSocket__close(task, halves.read);
  __ty_rt__Listener__close(task, l.value);
  ctx->server_finished = 1;
}

static void order_client_coro(void* task, void* arg) {
  (void)task;
  ChanOrderCtx* ctx = (ChanOrderCtx*)arg;

  int32_t signal = 0;
  int got = ty_chan_recv((SlabArena*)task, ctx->ready_chan, &signal);
  assert(got == 1 && signal == 1);

  fprintf(stderr, "[phase2] client: ready received\n");

  test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
  assert((int)c >= 0);
  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons(TEST_PORT);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  fprintf(stderr, "[phase2] client: connect start\n");
  assert(connect(c, (struct sockaddr*)&sa, sizeof(sa)) == 0);
  fprintf(stderr, "[phase2] client: connect done\n");

  got = ty_chan_recv((SlabArena*)task, ctx->ready_chan, &signal);
  assert(got == 1 && signal == 2);

  fprintf(stderr, "[phase2] client: server armed\n");

  /* Send in small, deliberately awkward pieces rather than one write —
   * exercises reassembly across multiple underlying TCP reads, not
   * just across the sizes that the server asks for. */
  size_t total = strlen(ORDER_MSG);
  size_t sent = 0;
  while (sent < total) {
    size_t piece = 7; /* awkward, doesn't align with CHUNK_SIZE=16 */
    if (piece > total - sent) piece = total - sent;
    fprintf(stderr, "[phase2] client: send offset=%zu piece=%zu\n", sent, piece);
    int n = send(c, ORDER_MSG + sent, (int)piece, 0);
    assert(n > 0);
    sent += (size_t)n;
  }
  ctx->client_total_sent = (int)sent;
  fprintf(stderr, "[phase2] client: sent total=%zu\n", sent);

  /* FIN first, then wait for the server's own FIN before close(): the server
   * only sends it after draining everything, so no sleep is needed. The
   * timeout is not a delay, it only turns a missing FIN into a failure. */
#if defined(_WIN32)
  shutdown(c, SD_SEND);
#else
  shutdown(c, SHUT_WR);
#endif
#if defined(_WIN32)
  DWORD timeout = 5000;
#else
  struct timeval timeout = {5, 0};
#endif
  setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, (const char*)&timeout, sizeof(timeout));
  char byte;
  int32_t saw_eof = recv(c, &byte, 1, 0) == 0;
  ty_chan_send((SlabArena*)task, ctx->ready_chan, &saw_eof);

  fprintf(stderr, "[phase2] client: close\n");
  close_test_sock(c); /* triggers EOF on the server's read side */
}

static void test_read_half_order(void) {
  ty_net_init();
  ty_sched_init();

  ChanOrderCtx ctx;
  memset(&ctx, 0, sizeof(ctx));
  ctx.net = ty_net_global();
  assert(ctx.net != NULL);
  ctx.ready_chan = ty_chan_new(sizeof(int32_t), 1);
  assert(ctx.ready_chan != NULL);

  ty_spawn(NULL, order_server_coro, &ctx);
  ty_spawn(NULL, order_client_coro, &ctx);
  ty_sched_run();

  assert(ctx.server_finished);
  assert(ctx.chunk_count > 1);
  assert((size_t)ctx.reassembled_len == strlen(ORDER_MSG) &&
      "reassembled length across all chunks should match the original message");
  assert(memcmp(ctx.reassembled, ORDER_MSG, (size_t)ctx.reassembled_len) == 0);

  ty_chan_close(ctx.ready_chan);
  ty_sched_shutdown();
  ty_net_shutdown();
  printf("[phase2] read half byte-order reassembly — PASS\n");
}

/* ── Test 2: a sender that is faster than the reader ────────────────────── */

typedef struct {
  TyNetwork* net;
  struct TyChan* ready_chan;
  int64_t total_bytes_received;
  int chunks_received;
  volatile int server_finished;
} BackpressureCtx;

#define BP_TOTAL_BYTES (CHUNK_SIZE * 40)

static void bp_server_coro(void* task, void* arg) {
  BackpressureCtx* ctx = (BackpressureCtx*)arg;
  SlabArena* arena = (SlabArena*)task;

  TyStr addr = make_str("127.0.0.1:30384");
  TyResult_Listener_i32 l;
  __ty_rt__Network__listen(task, ctx->net, &addr, &l);
  assert(l.tag == 0 && l.value != NULL);

  int32_t ready = 1;
  ty_chan_send(arena, ctx->ready_chan, &ready);

  TyResult_Socket_i32 accepted;
  __ty_rt__Listener__accept(task, l.value, &accepted);
  assert(accepted.tag == 0 && accepted.value != NULL);

  TySplitResult halves;
  __ty_rt__Socket__split(task, accepted.value, &halves);
  for (;;) {
    TyResult_Buf_i32 got;
    __ty_rt__ReadSocket__read_buf(task, halves.read, CHUNK_SIZE, &got);
    if (got.tag) {
      assert(got.err == 0 && "the other side closed, nothing went wrong");
      break;
    }
    assert(got.value->len > 0 && got.value->len <= CHUNK_SIZE);

    TyStr* piece = ty_buf_into_str(arena, got.value);
    ctx->total_bytes_received += ty_str_len(piece);
    ctx->chunks_received++;
  }

  __ty_rt__ReadSocket__close(task, halves.read);
  __ty_rt__WriteSocket__close(task, halves.write);
  __ty_rt__Listener__close(task, l.value);
  ctx->server_finished = 1;
}

static void bp_client_coro(void* task, void* arg) {
  BackpressureCtx* ctx = (BackpressureCtx*)arg;

  int32_t signal = 0;
  int got = ty_chan_recv((SlabArena*)task, ctx->ready_chan, &signal);
  assert(got == 1);

  test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
  assert((int)c >= 0);
  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons(30384);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  assert(connect(c, (struct sockaddr*)&sa, sizeof(sa)) == 0);

  char payload[BP_TOTAL_BYTES];
  memset(payload, 'x', sizeof(payload));

  size_t sent = 0;
  while (sent < sizeof(payload)) {
    int n = send(c, payload + sent, (int)(sizeof(payload) - sent), 0);
    assert(n > 0 && "send() failing here (rather than just blocking/"
        "partially completing) would indicate something other than "
        "ordinary backpressure went wrong");
    sent += (size_t)n;
  }

#if defined(_WIN32)
  shutdown(c, SD_SEND);
  Sleep(50);
#else
  shutdown(c, SHUT_WR);
  usleep(50000);
#endif
  close_test_sock(c);
}

static void test_read_half_backpressure(void) {
  ty_net_init();
  ty_sched_init();

  BackpressureCtx ctx;
  memset(&ctx, 0, sizeof(ctx));
  ctx.net = ty_net_global();
  ctx.ready_chan = ty_chan_new(sizeof(int32_t), 1);
  assert(ctx.ready_chan != NULL);

  ty_spawn(NULL, bp_server_coro, &ctx);
  ty_spawn(NULL, bp_client_coro, &ctx);
  ty_sched_run();

  printf("[phase2] backpressure test: expected %d bytes, received %lld bytes "
      "across %d chunks\n",
      BP_TOTAL_BYTES, (long long)ctx.total_bytes_received, ctx.chunks_received);

  assert(ctx.server_finished &&
      "should complete without deadlock, OOM, or crash");
  assert(ctx.total_bytes_received == BP_TOTAL_BYTES &&
      "no bytes should be lost or duplicated");

  ty_chan_close(ctx.ready_chan);
  ty_sched_shutdown();
  ty_net_shutdown();
  printf("[phase2] read half backpressure, no data loss (%d chunks, %lld bytes) — PASS\n",
      ctx.chunks_received, (long long)ctx.total_bytes_received);
}

/* ── main ─────────────────────────────────────────────────────────────── */

int main(void) {
  setbuf(stdout, NULL);
  test_read_half_order();
  test_read_half_backpressure();
  printf("[phase2] All read half tests PASSED\n");
  return 0;
}
