/* What Socket__write sends arrives: read by a plain client. */

#include "ty_net.h"
#include "scheduler.h"
#include "ty_mem.h"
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

/* ── Test 1: single write, verify exact bytes and length on the client ──── */

static void test_write_verified_by_client_recv(void) {
  ty_net_init();
  TyNetwork* net = ty_net_global();
  assert(net != NULL);

  TyStr addr = make_str("127.0.0.1:30380");
  TyResult_Listener_i32 l;
  __ty_rt__Network__listen(NULL, net, &addr, &l);
  assert(l.tag == 0 && l.value != NULL);

  test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
  assert((int)c >= 0);

  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons(30380);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  assert(connect(c, (struct sockaddr*)&sa, sizeof(sa)) == 0);

  TyResult_Socket_i32 accepted;
  __ty_rt__Listener__accept(NULL, l.value, &accepted);
  assert(accepted.tag == 0 && accepted.value != NULL);

  const char msg[] = "roundtrip verification payload";
  int32_t msg_len = (int32_t)strlen(msg);
  TyResult_i32_i32 wr;
  __ty_rt__Socket__write(NULL, accepted.value, (char*)msg, msg_len, &wr);
  assert(wr.tag == 0);
  assert(wr.value == msg_len && "write should report the full length written");

  /* Client-side verification: plain OS recv(), no Typhoon runtime
   * involved on this end at all. */
  char buf[256] = {0};
  int received = recv(c, buf, (int)sizeof(buf), 0);
  assert(received == msg_len &&
    "the client receives exactly what the server wrote");
  assert(memcmp(buf, msg, (size_t)msg_len) == 0 &&
    "received bytes should exactly match what Socket__write sent");

  __ty_rt__Socket__close(NULL, accepted.value);
  __ty_rt__Listener__close(NULL, l.value);
  close_test_sock(c);
  printf("[phase2] write/read roundtrip byte verification — PASS\n");
}

/* ── Test 2: multiple sequential writes arrive in order, undivided ──────── */

static void test_multiple_writes_arrive_in_order(void) {
  ty_net_init();
  TyNetwork* net = ty_net_global();
  assert(net != NULL);

  TyStr addr = make_str("127.0.0.1:30381");
  TyResult_Listener_i32 l;
  __ty_rt__Network__listen(NULL, net, &addr, &l);
  assert(l.tag == 0 && l.value != NULL);

  test_sock_t c = socket(AF_INET, SOCK_STREAM, 0);
  assert((int)c >= 0);

  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons(30381);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  assert(connect(c, (struct sockaddr*)&sa, sizeof(sa)) == 0);

  TyResult_Socket_i32 accepted;
  __ty_rt__Listener__accept(NULL, l.value, &accepted);
  assert(accepted.tag == 0 && accepted.value != NULL);

  /* Three separate Socket__write calls. TCP is a byte stream, not
   * message-based, so this also implicitly checks that nothing in
   * Socket__write's implementation is accidentally inserting framing,
   * padding, or truncating between calls. */
  const char* parts[3] = { "first-", "second-", "third" };
  for (int i = 0; i < 3; i++) {
    int32_t part_len = (int32_t)strlen(parts[i]);
    TyResult_i32_i32 wr;
    __ty_rt__Socket__write(NULL, accepted.value, (char*)parts[i], part_len, &wr);
    assert(wr.tag == 0);
    assert(wr.value == part_len);
  }

  char buf[256] = {0};
  int total_received = 0;
  /* Loop rather than a single recv(): TCP doesn't guarantee three
   * writes arrive as one recv() — only that bytes arrive in order.
   * Small payloads on loopback usually coalesce, but looping is the
   * correct way to assert this regardless of that OS-dependent detail. */
  const char* expected = "first-second-third";
  int expected_len = (int)strlen(expected);
  while (total_received < expected_len) {
    int n = recv(c, buf + total_received, (int)sizeof(buf) - total_received, 0);
    assert(n > 0 && "connection closed before all expected bytes arrived");
    total_received += n;
  }
  assert(total_received == expected_len);
  assert(memcmp(buf, expected, (size_t)expected_len) == 0 &&
    "three sequential writes should arrive concatenated, in order, undivided");

  __ty_rt__Socket__close(NULL, accepted.value);
  __ty_rt__Listener__close(NULL, l.value);
  close_test_sock(c);
  printf("[phase2] multiple writes arrive in order — PASS\n");
}

/* ── main ─────────────────────────────────────────────────────────────── */

static void run(void* task, void* arg) {
    (void)task; (void)arg;
  test_write_verified_by_client_recv();
  test_multiple_writes_arrive_in_order();
  printf("[phase2] All write/read roundtrip tests PASSED\n");
}

int main(void) {
    ty_sched_init();
    ty_net_init();
    ty_spawn(NULL, run, NULL);
    ty_sched_run();
    ty_sched_shutdown();
    return 0;
}
