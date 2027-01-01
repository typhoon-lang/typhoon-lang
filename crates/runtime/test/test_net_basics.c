/* Opening, accepting, writing and closing, one thing at a time in one task. */

#include "ty_net.h"
#include "ty_mem.h"
#include "scheduler.h"
#include "platform.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#if defined(_WIN32)
# include <winsock2.h>
# include <ws2tcpip.h>
#else
# include <unistd.h>
# include <sys/types.h>
# include <sys/socket.h>
# include <arpa/inet.h>
# include <errno.h>
#endif

/* Build a TyStr fat pointer over a C string. */
static TyStr make_str(const char* s) {
  TyStr str;
  str.ptr = (char*)s;
  str.len = (int32_t)strlen(s);
  return str;
}

/* Thin wrappers matching the real out-pointer ABI, kept local to this
 * test file so the individual test bodies below read the same as the
 * original (pre-fix) version as closely as possible. */
static TyResult_Listener_i32 net_listen(TyNetwork* net, const char* addr) {
  TyStr a = make_str(addr);
  TyResult_Listener_i32 out;
  __ty_rt__Network__listen(NULL, net, &a, &out);
  return out;
}

static TyResult_Socket_i32 net_accept(TyListener* l) {
  TyResult_Socket_i32 out;
  __ty_rt__Listener__accept(NULL, l, &out);
  return out;
}

static TyResult_i32_i32 net_write(TySocket* s, char* buf, int32_t len) {
  TyResult_i32_i32 out;
  __ty_rt__Socket__write(NULL, s, buf, len, &out);
  return out;
}

/* Helper: create listener on ephemeral port, return actual port.
 * Uses raw OS socket to find the assigned port after listen on port 0. */
static int listen_ephemeral(TyNetwork* net, TyResult_Listener_i32* _out) {
  /* Use a known port range for testing — 31000+ to avoid conflicts */
  static int next_port = 31000;
  int port = next_port++;
  TyResult_Listener_i32 out;

  out = net_listen(net, "127.0.0.1:0");
  if (out.tag) return -1;

  /* To get the ephemeral port, we'd need to access the listener's fd,
   * but TyListener is opaque. Instead, just use port 0 and connect
   * to port 0 which the OS assigns. We use a helper: bind a raw socket
   * on port 0 to find an available port, then close it and use that port.
   * This is a simple workaround. */

  /* Actually, just close the port-0 listener and re-listen on a known port. */
  __ty_rt__Listener__close(NULL, out.value);

  char addr[64];
  snprintf(addr, sizeof(addr), "127.0.0.1:%d", port);
  out = net_listen(net, addr);
  if (out.tag) {
    /* Port in use — try next */
    port = next_port++;
    snprintf(addr, sizeof(addr), "127.0.0.1:%d", port);
    out = net_listen(net, addr);
  }
  *_out = out;
  return out.tag ? -1 : port;
}

/* ── Test 1: listen creates listener and close frees it ─────────────────── */

static void test_listen_close(void) {
  ty_net_init();

  TyNetwork* net = ty_net_global();
  assert(net != NULL);

  TyResult_Listener_i32 l = net_listen(net, "127.0.0.1:0");
  assert(l.tag == 0);
  assert(l.value != NULL);

  /* Close listener — should not crash, no global registry to walk */
  __ty_rt__Listener__close(NULL, l.value);

  printf("[phase4] net listen/close — PASS\n");
}

/* ── Test 2: accept creates socket and close frees it ──────────────────── */

static void test_accept_close(void) {
  ty_net_init();

  TyNetwork* net = ty_net_global();

  TyResult_Listener_i32 l = {0};
  int port = listen_ephemeral(net, &l);
  assert(port > 0);
  assert(l.tag == 0);

  /* Connect a client */
#if defined(_WIN32)
  SOCKET c = socket(AF_INET, SOCK_STREAM, 0);
  assert(c != INVALID_SOCKET);
#else
  int c = socket(AF_INET, SOCK_STREAM, 0);
  assert(c >= 0);
#endif

  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons((uint16_t)port);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  int rc = connect(c, (struct sockaddr*)&sa, sizeof(sa));
  assert(rc == 0);

  /* Accept */
  TyResult_Socket_i32 accepted = net_accept(l.value);
  assert(accepted.tag == 0);
  assert(accepted.value != NULL);

  /* Close socket — should not crash */
  __ty_rt__Socket__close(NULL, accepted.value);

  /* Close listener */
  __ty_rt__Listener__close(NULL, l.value);

  /* Close client socket */
#if defined(_WIN32)
  closesocket(c);
#else
  close(c);
#endif

  printf("[phase4] net accept/close — PASS\n");
}

/* ── Test 3: listen on invalid address returns error ───────────────────── */

/* ── Test: a listener for IPv6 ── */
static void test_ipv6(void) {
  TyResult_Listener_i32 l = net_listen(ty_net_global(), "::1:30397");
  if (l.tag != 0) { printf("net IPv6 — SKIP (this system has none)\n"); return; }
  TyStr at = make_str("::1:30397");
  TyResult_Socket_i32 c;
  __ty_rt__Network__dial(NULL, ty_net_global(), &at, &c);
  TY_ASSERT(c.tag == 0, "dial over IPv6");
  TyResult_Socket_i32 s = net_accept(l.value);
  TY_ASSERT(s.tag == 0, "accept over IPv6");
  __ty_rt__Socket__close(NULL, c.value);
  __ty_rt__Socket__close(NULL, s.value);
  __ty_rt__Listener__close(NULL, l.value);
  printf("net IPv6 — PASS\n");
}

static void test_listen_invalid_addr(void) {
  ty_net_init();
  TyNetwork* net = ty_net_global();

  TyResult_Listener_i32 l = net_listen(net, "not_a_valid_addr");
  assert(l.tag == 1);

  TyResult_Listener_i32 l2 = net_listen(net, ":");
  assert(l2.tag == 1);

  printf("[phase4] net listen invalid addr — PASS\n");
}

/* ── Test 4: multiple sequential listen/close cycles ────────────────────── */

static void test_sequential_listen_close(void) {
  ty_net_init();
  TyNetwork* net = ty_net_global();

  TyResult_Listener_i32 l;
  for (int i = 0; i < 10; i++) {
    l = net_listen(net, "127.0.0.1:0");
    assert(l.tag == 0);
    __ty_rt__Listener__close(NULL, l.value);
  }

  printf("[phase4] net sequential listen/close (10 cycles) — PASS\n");
}

/* ── Test 5: socket write and close ─────────────────────────────────────── */

static void test_socket_write_close(void) {
  ty_net_init();
  TyNetwork* net = ty_net_global();

  TyResult_Listener_i32 l = {0};
  int port = listen_ephemeral(net, &l);
  assert(port > 0);

#if defined(_WIN32)
  SOCKET c = socket(AF_INET, SOCK_STREAM, 0);
  assert(c != INVALID_SOCKET);
#else
  int c = socket(AF_INET, SOCK_STREAM, 0);
  assert(c >= 0);
#endif

  struct sockaddr_in sa;
  memset(&sa, 0, sizeof(sa));
  sa.sin_family = AF_INET;
  sa.sin_port = htons((uint16_t)port);
  sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  connect(c, (struct sockaddr*)&sa, sizeof(sa));

  TyResult_Socket_i32 accepted = net_accept(l.value);
  assert(accepted.tag == 0);

  /* Write data through the socket */
  char msg[] = "hello phase4";
  TyResult_i32_i32 wr = net_write(accepted.value, msg, (int32_t)strlen(msg));
  assert(wr.tag == 0);
  assert(wr.value == (int32_t)strlen(msg));

  /* Close everything */
  __ty_rt__Socket__close(NULL, accepted.value);
  __ty_rt__Listener__close(NULL, l.value);

#if defined(_WIN32)
  closesocket(c);
#else
  close(c);
#endif

  printf("[phase4] net socket write/close — PASS\n");
}

/* ── main ─────────────────────────────────────────────────────────────────── */

static void run(void* task, void* arg) {
    (void)task; (void)arg;
  test_listen_close();
  test_accept_close();
  test_ipv6();
  test_listen_invalid_addr();
  test_sequential_listen_close();
  test_socket_write_close();
  printf("All basic net tests PASSED\n");
}

int main(void) {
    ty_sched_init();
    ty_net_init();
    ty_spawn(NULL, run, NULL);
    ty_sched_run();
    ty_sched_shutdown();
    return 0;
}
