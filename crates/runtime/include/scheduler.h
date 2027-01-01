#ifndef TY_SCHEDULER_H
#define TY_SCHEDULER_H

/*
 * scheduler.h — Typhoon M:N scheduler public API
 *
 * Exposed to the language runtime and to emitted LLVM IR via declares.
 *
 * Threading model
 * ───────────────
 * - One OS thread per logical CPU core (worker threads).
 * - Each worker runs a work-stealing loop over its own deque and
 *   randomly steals from peers when idle.
 * - Each coroutine owns one SlabArena (task-local); cross-thread
 *   allocation never occurs.
 * - Cooperative yield at I/O / channel blocks.
 * - Preemptive yield via SIGPROF delivered to all workers.
 */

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

/* ── opaque handle types ────────────────────────────────────────────────── */

/* ══════════════════════════════════════════════════════════════════════════
 * Coroutine
 * ══════════════════════════════════════════════════════════════════════════ */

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
	_Atomic(int) ref;
	_Atomic(struct TyCoro*) waiters;
	_Atomic(int) waiters_lock;
	struct TyCoro* waiter_next;
	struct TyCoro* sched_next;
	_Atomic(int64_t) io_result;
} TyCoro;

/* ══════════════════════════════════════════════════════════════════════════
 * Chase-Lev Work-Stealing Deque
 * ══════════════════════════════════════════════════════════════════════════ */

typedef struct {
	_Atomic(size_t) cap;
	_Atomic(void**) buf;
} DequeArray;

typedef struct WSDeque {
	_Atomic(long) top;
	_Atomic(long) bottom;
	_Atomic(DequeArray*) array;
} WSDeque;

/* ══════════════════════════════════════════════════════════════════════════
 * Per-worker fd set — tracks open sockets/listeners for clean shutdown.
 * ══════════════════════════════════════════════════════════════════════════ */

#define TY_FDSET_INIT_CAP 256

typedef struct TyFdSet {
	ty_fd_t* fds;
	size_t len;
	size_t cap;
	TyMutex lock;
} TyFdSet;

/* Add fd to the set. Thread-safe (uses lock). */
void ty_fdset_add(TyFdSet* set, ty_fd_t fd);

/* Remove fd from the set. Returns 1 if found, 0 if not. Thread-safe. */
int ty_fdset_remove(TyFdSet* set, ty_fd_t fd);

/* Close all fds in the set. Used at worker shutdown. */
void ty_fdset_close_all(TyFdSet* set);

/* Initialize an fd set. */
void ty_fdset_init(TyFdSet* set);

/* Destroy fd set resources. */
void ty_fdset_destroy(TyFdSet* set);

/* ══════════════════════════════════════════════════════════════════════════
 * Worker
 * ══════════════════════════════════════════════════════════════════════════ */

typedef struct Worker {
	TyThread thread;
	int id;
	WSDeque deque;
	TyCoro* current;
	TyCtx sched_ctx; /* scheduler's saved context */
	uint32_t sched_tick; /* picks made by this worker, see sched_next_coro */
	int searching; /* woken to look for work, see "idle workers" in scheduler.c */
	_Atomic(int) preempt_flag;
	_Atomic(int) running;
	_Atomic(int) last_phase; /* debug-only observability */
	_Atomic(int) in_coro; /* debug-only observability */
	_Atomic(long) local_deque_size_snapshot; /* debug-only observability */
	/* Per-worker IO backend pointer. */
	struct TyIoBackend* io_backend;
	/* Per-worker fd tracking for shutdown. */
	TyFdSet fd_set;/* Deferred IO submit, armed by ty_io_park_coro_deferred() and fired
     * by worker_resume_coro() immediately after this worker's own
     * ty_ctx_swap() has returned — i.e. only once the parked
     * coroutine's ctx is guaranteed to hold a fully-captured,
     * safe-to-resume snapshot. See scheduler.c: worker_resume_coro. */
    TyIoBackend* pending_submit_be;
    TyIoOp*      pending_submit_op;
} Worker;

/* ══════════════════════════════════════════════════════════════════════════
 * Channel
 * ══════════════════════════════════════════════════════════════════════════ */

typedef struct WaitNode {
	TyCoro* coro;
	void* elem;
	struct WaitNode* next;
	int ok; /* 1 = the element was transferred, 0 = woken by close */
} WaitNode;

struct TyChan {
	TyMutex lock;
	size_t elem_size;
	size_t cap;
	size_t len;
	size_t head;
	size_t tail;
	char* buf;
	WaitNode* send_q;
	WaitNode* recv_q;
	WaitNode* send_tail; /* valid only while send_q is non-NULL */
	WaitNode* recv_tail; /* valid only while recv_q is non-NULL */
	int closed;
	_Atomic(int) refs;  /* tasks, messages and sockets that use it */
	_Atomic(int) holds; /* TyChanHolds: what unread elements own */
	/* Global registry so scheduler shutdown can close all channels and wake
	 * parked coroutines (avoid shutdown drain hang on chan recv/send).
	 * all_next also links the channels that chan_release() is freeing. */
	struct TyChan* all_next;
	struct TyChan** all_link; /* what points at this one */
};

typedef enum { CHAN_HOLDS_NOTHING, CHAN_HOLDS_BUFS, CHAN_HOLDS_ARENAS } TyChanHolds;

/* ── scheduler lifecycle ─────────────────────────────────────────────────── */

/* Call once from main() before any spawn.
 * Launches (nproc - 1) background worker threads. */
void ty_sched_init(void);

/* Drive the scheduler on worker 0 until all coroutines finish.
 * Does not initiate shutdown; intended for normal "run main to completion"
 * execution. Call ty_sched_shutdown() afterwards to stop workers. */
void ty_sched_run(void);

/* Call at end of main() to drain all coroutines and shut down workers. */
void ty_sched_shutdown(void);

/* Return the Worker struct for the calling thread, or NULL if not a worker. */
Worker* ty_sched_current_worker(void);

/* ── coroutine API ───────────────────────────────────────────────────────── */

/* Spawn a new coroutine running fn(task, arg). Returns immediately.
 * The new coroutine is pushed onto the current worker's deque. */
TyCoro* ty_spawn(SlabArena* arena, void (*fn)(void* task, void* arg), void* arg);

TyCoro* ty_spawn_closure(SlabArena* arena,
		void (*fn)(void*, void*),
		void* closure, size_t closure_size, TyCopyFn copy);

/* Yield the current coroutine voluntarily.
 * The scheduler may resume another runnable coroutine. */
void ty_yield(void);

/* Check for pending preemption and yield if necessary.
 * Inserted by the compiler at loop backedges and function prologues. */
void ty_safepoint(void);

/* Suspend current coroutine until `coro` has finished.
 * Behaves like cooperative await — the caller is re-queued when `coro` exits.
 * `coro` must still be alive: it is unmapped as soon as it exits. */
void ty_await(SlabArena* arena, TyCoro* coro);

void ty_coro_set_blocked(void);
void ty_io_waits_add(int n); /* of tasks that wait for I/O */
void ty_coro_set_running(void);

/* Exit the current coroutine. Called automatically at function return. */
void ty_coro_exit(void);

void ty_io_park_coro_deferred(SlabArena* arena, struct TyIoBackend* be, TyIoOp* op);

// Block current coroutine; swap back to scheduler.
void ty_coro_block_and_yield(void);

// Wake a parking or blocked coroutine. Callable from any thread.
void sched_enqueue_wake(TyCoro* co);

// Expose current coro pointer as void* (ABI boundary).
void* ty_current_coro_raw(void);

/* Return the SlabArena owned by the currently running coroutine.
 * Used by emitted IR to get the task pointer without a parameter. */
SlabArena* ty_current_arena(void);

/* ── channel API ─────────────────────────────────────────────────────────── */

/* Create a channel with capacity `cap` slots of `elem_size` bytes each.
 * cap == 0 → synchronous (rendezvous) channel.
 * It is freed after ty_chan_release() by the caller and everyone who retained
 * it since; without that it lives until the program ends. */
struct TyChan* ty_chan_new(size_t elem_size, size_t cap);
void ty_chan_retain(struct TyChan* chan);
void ty_chan_release(struct TyChan* chan);

/* The same, released when `owner` is freed: how a task owns a channel. */
struct TyChan* ty_chan_new_in(SlabArena* owner, size_t elem_size, size_t cap);
/* A TyCopyFn: `arena` shares the channel in `slot` until it is freed. */
void ty_copy_chan(SlabArena* arena, void* slot);
/* Ends one such use early. */
void ty_chan_drop(SlabArena* arena, struct TyChan* chan);

/* Send `elem` (pointer to elem_size bytes) into chan.
 * Blocks (cooperative) if the channel is full.
 * Returns 1 if the element was taken, 0 if the channel is closed. */
int ty_chan_send(SlabArena* arena, struct TyChan* chan, void* elem);

/* The same for a sender that must cope with a closed channel: returns 1 if the
 * element was taken, 0 if the channel was closed, -1 if it closed while waiting. */
int ty_chan_send_open(SlabArena* arena, struct TyChan* chan, void* elem);

/* The same without waiting: returns 1 if the element was taken, 0 if the channel
 * is full, -1 if it is closed. */
int ty_chan_try_send(SlabArena* arena, struct TyChan* chan, void* elem);

/* Receive into `out` (pointer to elem_size bytes) from chan.
 * Returns 1 if received, 0 if currently empty, -1 if closed and drained.
 * Blocks (cooperative) if the channel is empty. */
int ty_chan_recv(SlabArena* arena, struct TyChan* chan, void* out);

/* Try receive into `out`.
 * Returns 1 if received, 0 if currently empty, -1 if closed and drained.
 * Never waits. */
int ty_chan_try_recv(SlabArena* arena, struct TyChan* chan, void* out);

/* The same, for elements that point into task memory. The channel must have
 * room for a SlabArena* after each element, except when copy is ty_copy_buf. */
int  ty_chan_send_copy(SlabArena* arena, struct TyChan* chan, void* elem, TyCopyFn copy);
int  ty_chan_try_send_copy(SlabArena* arena, struct TyChan* chan, void* elem, TyCopyFn copy);
int  ty_chan_recv_copy(SlabArena* arena, struct TyChan* chan, void* out, TyCopyFn copy);
int  ty_chan_try_recv_copy(SlabArena* arena, struct TyChan* chan, void* out, TyCopyFn copy);

/* Close a channel: receivers get what is left, senders are refused. Closing it
 * again does nothing. */
void ty_chan_close(struct TyChan* chan);

#ifdef __cplusplus
}
#endif
#endif /* TY_SCHEDULER_H */
