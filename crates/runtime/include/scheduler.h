#ifndef TY_SCHEDULER_H
#define TY_SCHEDULER_H

/* scheduler.h — tasks and channels: what compiled programs and the rest of the
 * runtime call. The structs are here for the C tests. */

#include "platform.h"
#include "atomic.h"
#include "ty_mem.h"
#include "ty_io_backend.h"
#include <stdio.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef enum {
	CORO_RUNNABLE = 0,
	CORO_RUNNING,
	CORO_BLOCKED,
	CORO_DONE,
	CORO_PARKING /* wants to block, but its context is not saved yet */
} CoroState;

typedef struct TyCoro {
	TyCtx ctx;
	void (*fn)(void*, void*);
	void* arg;
	struct SlotBlock* block; /* where its memory comes from */
	char* stack_base; /* its slot there, starting with the guard page */
	SlabArena* arena;
	_Atomic(CoroState) state;
	struct TyCoro* sched_next;
	_Atomic(int64_t) io_result;
} TyCoro;

typedef struct {
	size_t cap; /* a power of 2 */
	_Atomic(void*) slots[];
} DequeArray;

typedef struct WSDeque {
	_Atomic(long) top;
	_Atomic(long) bottom;
	_Atomic(DequeArray*) array;
} WSDeque;

typedef struct TY_OWN_LINE Worker {
	TyThread thread;
	int id;
	WSDeque deque;
	TyCoro* current;
	TyCtx sched_ctx; /* its loop runs on a stack of its own */
	TyCtx host_ctx; /* the thread it came from */
	uint32_t sched_tick; /* picks made by this worker, see sched_next_coro */
	uint32_t tick_seen, ticks_used; /* of ty_preempt_tick, by the current task */
	int polling; /* blocked in the I/O backend */
	int io_done; /* by the current task without waiting, see ty_io_turn() */
	int searching; /* looks for work on behalf of all, see "idle workers" in scheduler.c */
	TyIoOp* pending_op; /* see ty_io_park */
} Worker;

typedef struct WaitNode {
	TyCoro* coro;
	void* elem;
	struct WaitNode* next;
	int ok; /* 1 = the element was transferred, 0 = woken by close */
} WaitNode;

/* A task in ty_chan_select(): woken to look again, not handed anything. */
typedef struct Watcher {
	struct Select* select;
	struct Watcher* next;
	struct Watcher** link; /* what points at this one */
} Watcher;

struct TyChan {
	TyMutex lock;
	size_t elem_size;
	size_t cap;
	size_t room; /* of buf, which grows up to cap */
	size_t len;
	size_t head;
	size_t tail;
	char* buf;
	WaitNode* send_q;
	WaitNode* recv_q;
	WaitNode* send_tail; /* valid only while send_q is non-NULL */
	WaitNode* recv_tail; /* valid only while recv_q is non-NULL */
	Watcher* watchers;
	int closed;
	_Atomic(int) refs;  /* tasks, messages and sockets that use it */
	_Atomic(int) holds; /* TyChanHolds: what unread elements own */
	/* All channels, for ty_sched_shutdown() and the deadlock report.
	 * all_next also links the channels that ty_chan_release() is freeing. */
	struct TyChan* all_next;
	struct TyChan** all_link; /* what points at this one */
};

typedef enum { CHAN_HOLDS_NOTHING, CHAN_HOLDS_BUFS, CHAN_HOLDS_ARENAS } TyChanHolds;

/* ── scheduler ───────────────────────────────────────────────────────────── */

/* Call once before any spawn: starts the worker threads. */
void ty_sched_init(void);

/* Run tasks on this thread too, until all have finished. */
void ty_sched_run(void);

/* Stop the worker threads. Only the C tests do this: a program just ends. */
void ty_sched_shutdown(void);

/* ── tasks ───────────────────────────────────────────────────────────────── */

/* Start fn(task, arg), where `task` is the memory of the new task. */
TyCoro* ty_spawn(SlabArena* arena, void (*fn)(void* task, void* arg), void* arg);

/* The same with a copy of `closure` as its argument. */
TyCoro* ty_spawn_closure(SlabArena* arena,
		void (*fn)(void*, void*),
		void* closure, size_t closure_size, TyCopyFn copy);

/* Let other tasks run. */
void ty_yield(void);

/* The same if the current task has run for long. Compiled loops call this. */
void ty_safepoint(void);

/* NULL outside a task. */
void* ty_current_coro_raw(void);

/* Submit `op` and block the current task until ty_io_wake_coro() is called for
 * it, from any thread. Returns its `result`. For ty_io_run(). */
int64_t ty_io_park(TyIoOp* op);
void ty_io_turn(void);
void ty_io_wake_coro(void* coro, int64_t result);

/* ── channels ────────────────────────────────────────────────────────────── */

/* A channel with room for `cap` elements; with 0 a sender waits for a receiver.
 * It takes memory only for as many as have waited in it at one time.
 * It is freed by the last ty_chan_release(). */
struct TyChan* ty_chan_new(size_t elem_size, size_t cap);
void ty_chan_release(struct TyChan* chan);

/* The same, released when `owner` is freed: how a task owns a channel. */
struct TyChan* ty_chan_new_in(SlabArena* owner, size_t elem_size, size_t cap);
/* A TyCopyFn: `arena` shares the channel in `slot` until it is freed. */
void ty_copy_chan(SlabArena* arena, void* slot);
/* Ends one such use early. */
void ty_chan_drop(SlabArena* arena, struct TyChan* chan);

/* Waits while the channel is full. Returns 1 if the element was taken, 0 if the
 * channel is closed. */
int ty_chan_send(SlabArena* arena, struct TyChan* chan, void* elem);

/* The same without waiting: returns 1 if the element was taken, 0 if the channel
 * is full, -1 if it is closed. */
int ty_chan_try_send(SlabArena* arena, struct TyChan* chan, void* elem);

/* Waits while the channel is empty. Returns 1 if received, -1 if closed and drained. */
int ty_chan_recv(SlabArena* arena, struct TyChan* chan, void* out);

/* The same without waiting: returns 0 if the channel is empty. */
int ty_chan_try_recv(SlabArena* arena, struct TyChan* chan, void* out);

/* The same, for elements that point into task memory. The channel must have
 * room for a SlabArena* after each element, except when copy is ty_copy_buf. */
int  ty_chan_send_copy(SlabArena* arena, struct TyChan* chan, void* elem, TyCopyFn copy);
int  ty_chan_try_send_copy(SlabArena* arena, struct TyChan* chan, void* elem, TyCopyFn copy);
int  ty_chan_recv_copy(SlabArena* arena, struct TyChan* chan, void* out, TyCopyFn copy);
int  ty_chan_try_recv_copy(SlabArena* arena, struct TyChan* chan, void* out, TyCopyFn copy);

/* The number of a channel that has something to receive or is closed. If there is
 * none, waits for one, or returns -1 if not `wait`. Another task can be faster, so
 * go on with ty_chan_try_recv, and start again if that finds the channel empty. */
int ty_chan_select(SlabArena* arena, struct TyChan** chans, int count, int wait);

/* Close a channel: receivers get what is left, senders are refused. Closing it
 * again does nothing. */
void ty_chan_close(struct TyChan* chan);

#ifdef __cplusplus
}
#endif
#endif /* TY_SCHEDULER_H */
