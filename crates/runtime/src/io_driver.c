/* io_driver.c — see io_driver.h */

#include "platform.h"
#include "atomic.h"
#include "scheduler.h"
#include "io_driver.h"

int64_t ty_io_take_result(void* coro) {
  if (!coro) return 0;
  return atomic_load_explicit(&((TyCoro*)coro)->io_result, memory_order_acquire);
}

void ty_coro_set_io_result(void* coro, int64_t res) {
  if (!coro) return;
  atomic_store_explicit(&((TyCoro*)coro)->io_result, res, memory_order_release);
}

void ty_io_wake_coro(void* coro, int64_t result) {
  if (!coro) return;
  TY_DEBUG("[io] wake coro=%p result=%lld\n", coro, (long long)result);
  ty_coro_set_io_result(coro, result);
  sched_enqueue_wake(coro); /* defined in scheduler.c */
}
