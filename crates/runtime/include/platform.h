/* platform.h — what differs between POSIX and Windows: memory, threads, stacks,
 * timers and crash messages. Each part below exists once for each. */

#ifndef TY_PLATFORM_H
#define TY_PLATFORM_H

#include <stddef.h>
#include <stdint.h>
#include <string.h> /* memset, memcpy */

/* ── platform detection ─────────────────────────────────────────────────── */

#if defined(_WIN32) || defined(_WIN64)
# define TY_WINDOWS 1
#else
# define TY_POSIX 1
#endif

/* ── hard trap ──────────────────────────────────────────────────────────── */
#ifdef TY_WINDOWS
# define TY_TRAP() __debugbreak()
#else
# define TY_TRAP() __builtin_trap()
#endif

/* Set TY_DEBUG_ENABLED=1 at compile time to enable verbose logging. */
#ifndef TY_DEBUG
# if defined(TY_DEBUG_ENABLED) && TY_DEBUG_ENABLED
# define TY_DEBUG(fmt, ...) fprintf(stderr, fmt, ##__VA_ARGS__)
# else
# define TY_DEBUG(fmt, ...) ((void)0)
# endif
#endif

/* Sanitizer builds need to be told about every stack switch (scheduler.c:
 * ctx_switch). The fields sit after regs[], so ty_ctx.S is unaffected. */
#if defined(__has_feature)
# if __has_feature(address_sanitizer)
#  define TY_ASAN 1
# endif
# if __has_feature(thread_sanitizer)
#  define TY_TSAN 1
# endif
#endif
#if defined(__SANITIZE_ADDRESS__)
# define TY_ASAN 1
#endif
#if defined(__SANITIZE_THREAD__)
# define TY_TSAN 1
#endif
#if defined(TY_ASAN) || defined(TY_TSAN)
# define TY_CTX_SAN_FIELDS const void* san_bottom; size_t san_size; void* tsan_fiber;
#else
# define TY_CTX_SAN_FIELDS
#endif

#ifndef TY_ASSERT
# if (defined(TY_DEBUG_ENABLED) && TY_DEBUG_ENABLED) || defined(TY_ASSERT_ENABLED)
// Prints the assertion failure, file, line number, and custom message, then aborts
# define TY_ASSERT(cond, fmt, ...) \
do { \
	if (!(cond)) { \
		fprintf(stderr, "Assertion failed: (%s), file %s, line %d\n", #cond, __FILE__, __LINE__); \
		fprintf(stderr, "Message: " fmt "\n", ##__VA_ARGS__); \
		abort(); \
	} \
} while (0)
# else
// Completely compiled out when disabled
# define TY_ASSERT(cond, fmt, ...) ((void)0)
# endif
#endif


/* Windows has no SIGPIPE; macOS turns it off per socket: see ty_sock_prepare() in ty_net.c. */
#ifdef __linux__
# define TY_MSG_NOSIGNAL 0x4000 /* MSG_NOSIGNAL */
#else
# define TY_MSG_NOSIGNAL 0
#endif

/* ══════════════════════════════════════════════════════════════════════════
 * POSIX path
 * ══════════════════════════════════════════════════════════════════════════ */
#ifdef TY_POSIX

#include <pthread.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <unistd.h>

/* ── virtual memory ──────────────────────────────────────────────────────── */
static inline void* ty_vm_alloc(size_t size) {
	void* p = mmap(NULL, size, PROT_READ|PROT_WRITE,
		MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
	return (p == MAP_FAILED) ? NULL : p;
}
static inline void ty_vm_free(void* p, size_t size) { munmap(p, size); }
/* Gives the memory back but keeps the addresses; the contents are lost. */
static inline void ty_vm_discard(void* p, size_t size) {
#ifdef __linux__
	madvise(p, size, MADV_DONTNEED);
#else
	madvise(p, size, MADV_FREE); /* MADV_DONTNEED keeps the memory here */
#endif
}
/* Linux may back a big area with 2 MB pages; tell it before the first write. */
static inline void ty_vm_small_pages(void* p, size_t size) {
#ifdef MADV_NOHUGEPAGE
	madvise(p, size, MADV_NOHUGEPAGE);
#else
	(void)p; (void)size;
#endif
}
static inline int ty_vm_guard(void* p, size_t size) {
	return mprotect(p, size, PROT_NONE) == 0 ? 1 : 0;
}
/* Not always 4096: 16 KB on Apple Silicon. mprotect() wants multiples of it. */
static inline size_t ty_vm_page_size(void) {
	static size_t sz = 0;
	if (sz == 0) {
		long p = sysconf(_SC_PAGESIZE);
		sz = (p > 0) ? (size_t)p : 4096;
	}
	return sz;
}

/* ── sockets ─────────────────────────────────────────────────────────────── */
typedef int ty_fd_t;
#define TY_FD_INVALID (-1)
static inline int ty_fd_close(ty_fd_t fd) { return close(fd); }

/* ── thread-local ────────────────────────────────────────────────────────── */
#define TY_THREAD_LOCAL __thread
#define TY_NOINLINE __attribute__((noinline))
/* What one worker writes all the time must not share a cache line with what others use:
 * 128 bytes on Apple chips, and Intel fetches two lines of 64 at once. */
#define TY_OWN_LINE __attribute__((aligned(128)))

/* ── threads ─────────────────────────────────────────────────────────────── */
typedef pthread_t TyThread;
static inline int ty_thread_create(TyThread* t, void*(*fn)(void*), void* arg) {
	return pthread_create(t, NULL, fn, arg) == 0 ? 1 : 0;
}
static inline void ty_thread_join(TyThread t) { pthread_join(t, NULL); }
static inline void ty_thread_detach(TyThread t) { pthread_detach(t); }

/* ── mutex ───────────────────────────────────────────────────────────────── */
static inline void ty_cpu_relax(void) {
#if defined(__aarch64__)
	__asm__ volatile("isb"); /* `yield` does nothing on most of these */
#else
	__builtin_ia32_pause();
#endif
}

#ifdef __APPLE__
#include <os/lock.h>
typedef os_unfair_lock TyMutex;
#define TY_MUTEX_INIT OS_UNFAIR_LOCK_INIT
static inline void ty_mutex_init(TyMutex* m) { *m = OS_UNFAIR_LOCK_INIT; }
static inline int ty__mutex_try(TyMutex* m) { return os_unfair_lock_trylock(m); }
static inline void ty__mutex_wait(TyMutex* m) { os_unfair_lock_lock(m); }
static inline void ty_mutex_unlock(TyMutex* m) { os_unfair_lock_unlock(m); }
static inline void ty_mutex_destroy(TyMutex* m) { (void)m; }
#else
typedef pthread_mutex_t TyMutex;
#define TY_MUTEX_INIT PTHREAD_MUTEX_INITIALIZER
static inline void ty_mutex_init(TyMutex* m) { pthread_mutex_init(m, NULL); }
static inline int ty__mutex_try(TyMutex* m) { return pthread_mutex_trylock(m) == 0; }
static inline void ty__mutex_wait(TyMutex* m) { pthread_mutex_lock(m); }
static inline void ty_mutex_unlock(TyMutex* m) { pthread_mutex_unlock(m); }
static inline void ty_mutex_destroy(TyMutex* m) { pthread_mutex_destroy(m); }
#endif
/* These locks are held for some 50 ns, and to sleep and be woken takes 100 times that. */
static inline void ty_mutex_lock(TyMutex* m) {
	for (int i = 0; i < 40; i++) {
		if (ty__mutex_try(m)) return;
		for (int k = i < 5 ? 1 << i : 32; k > 0; k--) ty_cpu_relax();
	}
	ty__mutex_wait(m);
}

/* The only kind of mutex to use with a TyCond. */
typedef pthread_mutex_t TyCondMutex;
static inline void ty_cond_mutex_init(TyCondMutex* m) { pthread_mutex_init(m, NULL); }
static inline void ty_cond_mutex_lock(TyCondMutex* m) { pthread_mutex_lock(m); }
static inline void ty_cond_mutex_unlock(TyCondMutex* m) { pthread_mutex_unlock(m); }
typedef pthread_cond_t TyCond;
static inline void ty_cond_init(TyCond* c) { pthread_cond_init(c, NULL); }
static inline void ty_cond_wait(TyCond* c, TyCondMutex* m) { pthread_cond_wait(c, m); }
static inline void ty_cond_signal(TyCond* c) { pthread_cond_signal(c); }
static inline void ty_cond_broadcast(TyCond* c) { pthread_cond_broadcast(c); }

/* ── stack switching, in ty_ctx.S ────────────────────────────────────────────
 *
 * ty_ctx_swap(from, to) saves the registers that a call must preserve, then loads
 * those of `to`. ty_ctx_init() prepares a new stack so that the first switch to it
 * calls tramp(hi, lo), through ty__coro_entry. */

#if defined(__x86_64__) || defined(_M_X64)

/* rsp r15 r14 r13 r12 rbx rbp rip */
typedef struct {
	uint64_t regs[8];
	TY_CTX_SAN_FIELDS
} __attribute__((aligned(16))) TyCtx;

/* Implemented in ty_ctx.S — one translation unit only. */
__attribute__((no_sanitize("address")))
extern void ty_ctx_swap(TyCtx* from, TyCtx* to);
extern void ty__coro_entry(void);

static inline void ty_ctx_init(TyCtx* ctx, void* stack_bottom, size_t stack_size,
		void (*tramp)(uint32_t, uint32_t),
		uint32_t hi, uint32_t lo) {
	// Stacks grow down; start at the top
	uint64_t* stack_top = (uint64_t*)((char*)stack_bottom + stack_size);

	// Push arguments in the order ty__coro_entry will pop them
	*(--stack_top) = 0; // alignment padding (pushed first = highest addr)
	// makes rsp 16-byte aligned at the jmpq into ty__coro_entry
	*(--stack_top) = (uint64_t)lo; // [rsp+16]
	*(--stack_top) = (uint64_t)hi; // [rsp+8]
	*(--stack_top) = (uint64_t)tramp; // [rsp+0]

	memset(ctx, 0, sizeof(*ctx));
	ctx->regs[0] = (uint64_t)stack_top; // Saved RSP
	ctx->regs[7] = (uint64_t)ty__coro_entry; // Saved RIP
}

#elif defined(__aarch64__)

typedef struct {
	uint64_t regs[22];
	/* x19,x20,x21,x22,x23,x24,x25,x26,x27,x28,x29,x30(lr),sp,pad,d8-d15 */
	TY_CTX_SAN_FIELDS
} __attribute__((aligned(16))) TyCtx;

/* Implemented in ty_ctx.S — one translation unit only. */
__attribute__((no_sanitize("address")))
extern void ty_ctx_swap(TyCtx* from, TyCtx* to);
extern void ty__coro_entry(void);

static inline void ty_ctx_init(TyCtx* ctx, void* stack_bottom, size_t stack_size,
		void (*tramp)(uint32_t, uint32_t),
		uint32_t hi, uint32_t lo) {
	// Force 16-byte alignment downward
	uintptr_t stack_top = (uintptr_t)stack_bottom + stack_size;
	stack_top &= ~0xFULL;

	memset(ctx, 0, sizeof(*ctx));
	ctx->regs[0] = (uint64_t)tramp;
	ctx->regs[1] = (uint64_t)hi;
	ctx->regs[2] = (uint64_t)lo;
	ctx->regs[11] = (uint64_t)ty__coro_entry;
	ctx->regs[12] = (uint64_t)stack_top; // sp
}

#endif

static inline void ty_ctx_free(TyCtx* ctx) { (void)ctx; } /* the stack is the caller's */

/* ── sleep ───────────────────────────────────────────────────────────────── */
static inline void ty_sleep_ns(long ns) {
	struct timespec ts = { .tv_sec = 0, .tv_nsec = ns };
	nanosleep(&ts, NULL);
}

/* ── CPU count ───────────────────────────────────────────────────────────── */
static inline int ty_cpu_count(void) {
	int n = (int)sysconf(_SC_NPROCESSORS_ONLN);
	return n < 1 ? 1 : n;
}

/* ── preemption (SIGPROF) ────────────────────────────────────────────────── */
typedef void(*TyPreemptHandler)(void);
static TyPreemptHandler ty__preempt_cb = NULL;
static void ty__sigprof(int sig) { (void)sig; if (ty__preempt_cb) ty__preempt_cb(); }

static inline void ty_preempt_install(TyPreemptHandler cb, int hz) {
	ty__preempt_cb = cb;
	struct sigaction sa;
	memset(&sa, 0, sizeof(sa));
	sa.sa_handler = ty__sigprof;
	sigemptyset(&sa.sa_mask);
	sa.sa_flags = SA_RESTART | SA_ONSTACK; /* a task's stack may be nearly full */
	sigaction(SIGPROF, &sa, NULL);
	struct itimerval itv;
	itv.it_interval.tv_sec = 0;
	itv.it_interval.tv_usec = 1000000 / hz;
	itv.it_value = itv.it_interval;
	setitimer(ITIMER_PROF, &itv, NULL);
}
static inline void ty_preempt_stop(void) {
	struct itimerval zero = {0};
	setitimer(ITIMER_PROF, &zero, NULL);
}

/* ── stderr write (signal-safe) ──────────────────────────────────────────── */
static inline void ty_stderr_write(const char* msg) {
	size_t n = strlen(msg);
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-result"
	write(STDERR_FILENO, msg, n);
	write(STDERR_FILENO, "\n", 1);
#pragma GCC diagnostic pop
}

/* ── crash message ───────────────────────────────────────────────────────── */
/* Calls `cb` with the address of a bad memory access, then lets the program
 * crash as usual. The handler needs its own stack: the task's may be full. */
typedef void(*TyCrashHandler)(const void* addr);
static TyCrashHandler ty__crash_cb = NULL;
static void ty__sigcrash(int sig, siginfo_t* info, void* uc) {
	(void)uc;
	ty__crash_cb(info->si_addr);
	signal(sig, SIG_DFL);
	raise(sig);
}

static inline void ty_crash_install(TyCrashHandler cb) {
	struct sigaction sa;
	/* Leave a sanitizer's or the host program's own handler alone. */
	if (sigaction(SIGSEGV, NULL, &sa) != 0 || sa.sa_handler != SIG_DFL) return;
	ty__crash_cb = cb;
	memset(&sa, 0, sizeof(sa));
	sa.sa_sigaction = ty__sigcrash;
	sigemptyset(&sa.sa_mask);
	sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
	sigaction(SIGSEGV, &sa, NULL);
	sigaction(SIGBUS, &sa, NULL); /* what macOS sends for a guard page */
}

#define TY_CRASH_STACK_SIZE (64 * 1024) /* macOS needs at least 32 KB */
/* The calling thread's handler stack; NULL when there is no handler. */
static inline void* ty_crash_stack_new(void) {
	void* p = ty__crash_cb ? ty_vm_alloc(TY_CRASH_STACK_SIZE) : NULL;
	if (p) {
		stack_t ss = { .ss_sp = p, .ss_size = TY_CRASH_STACK_SIZE };
		sigaltstack(&ss, NULL);
	}
	return p;
}
static inline void ty_crash_stack_free(void* p) {
	if (!p) return;
	stack_t ss = { .ss_size = TY_CRASH_STACK_SIZE, .ss_flags = SS_DISABLE };
	sigaltstack(&ss, NULL);
	ty_vm_free(p, TY_CRASH_STACK_SIZE);
}
static inline void ty_crash_reserve(void) {}

#endif /* TY_POSIX */

/* ══════════════════════════════════════════════════════════════════════════
 * Windows path
 * ══════════════════════════════════════════════════════════════════════════ */
#ifdef TY_WINDOWS

#ifndef WIN32_LEAN_AND_MEAN
# define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#include <winsock2.h>
#include <ws2tcpip.h>

/* ── virtual memory ──────────────────────────────────────────────────────── */
static inline void* ty_vm_alloc(size_t size) {
	return VirtualAlloc(NULL, size, MEM_COMMIT|MEM_RESERVE, PAGE_READWRITE);
}
static inline void ty_vm_free(void* p, size_t size) {
	(void)size; VirtualFree(p, 0, MEM_RELEASE);
}
static inline void ty_vm_discard(void* p, size_t size) {
	VirtualAlloc(p, size, MEM_RESET, PAGE_READWRITE);
}
static inline void ty_vm_small_pages(void* p, size_t size) { (void)p; (void)size; }
static inline int ty_vm_guard(void* p, size_t size) {
	DWORD old;
	return VirtualProtect(p, size, PAGE_NOACCESS, &old) ? 1 : 0;
}
static inline size_t ty_vm_page_size(void) {
	static size_t sz = 0;
	if (sz == 0) {
		SYSTEM_INFO si;
		GetSystemInfo(&si);
		sz = si.dwPageSize ? (size_t)si.dwPageSize : 4096;
	}
	return sz;
}

/* ── sockets ─────────────────────────────────────────────────────────────── */
/* A SOCKET, or the small number that _open_osfhandle() gives for a file. */
typedef intptr_t ty_fd_t;
#define TY_FD_INVALID ((ty_fd_t)INVALID_SOCKET)
static inline int ty_fd_close(ty_fd_t fd) {
	return fd == TY_FD_INVALID ? -1 : closesocket((SOCKET)fd);
}

/* ── thread-local ────────────────────────────────────────────────────────── */
#define TY_THREAD_LOCAL __declspec(thread)
#define TY_NOINLINE __declspec(noinline)
#define TY_OWN_LINE __declspec(align(128))

/* ── threads ─────────────────────────────────────────────────────────────── */
typedef HANDLE TyThread;
typedef struct { void*(*fn)(void*); void* arg; } TyThreadArgs;
static DWORD WINAPI ty__thread_tramp(LPVOID p) {
	TyThreadArgs* a = (TyThreadArgs*)p;
	a->fn(a->arg);
	HeapFree(GetProcessHeap(), 0, a);
	return 0;
}
static inline int ty_thread_create(TyThread* t, void*(*fn)(void*), void* arg) {
	TyThreadArgs* a = (TyThreadArgs*)HeapAlloc(GetProcessHeap(), 0, sizeof(*a));
	if (!a) return 0;
	a->fn = fn; a->arg = arg;
	*t = CreateThread(NULL, 0, ty__thread_tramp, a, 0, NULL);
	return *t != NULL ? 1 : 0;
}
static inline void ty_thread_join(TyThread t) {
	WaitForSingleObject(t, INFINITE);
	CloseHandle(t);
}
static inline void ty_thread_detach(TyThread t) { CloseHandle(t); }

/* ── mutex ───────────────────────────────────────────────────────────────── */
static inline void ty_cpu_relax(void) { YieldProcessor(); }

typedef SRWLOCK TyMutex; /* not CRITICAL_SECTION: that one has no static initialiser */
typedef SRWLOCK TyCondMutex;
typedef CONDITION_VARIABLE TyCond;
static inline void ty_cond_init(TyCond* c) { InitializeConditionVariable(c); }
static inline void ty_cond_wait(TyCond* c, TyCondMutex* m) { SleepConditionVariableSRW(c, m, INFINITE, 0); }
static inline void ty_cond_signal(TyCond* c) { WakeConditionVariable(c); }
static inline void ty_cond_broadcast(TyCond* c) { WakeAllConditionVariable(c); }
#define TY_MUTEX_INIT SRWLOCK_INIT
static inline void ty_mutex_init(TyMutex* m) { InitializeSRWLock(m); }
static inline void ty_mutex_lock(TyMutex* m) { AcquireSRWLockExclusive(m); }
static inline void ty_mutex_unlock(TyMutex* m) { ReleaseSRWLockExclusive(m); }
static inline void ty_mutex_destroy(TyMutex* m) { (void)m; }
static inline void ty_cond_mutex_init(TyCondMutex* m) { ty_mutex_init(m); }
static inline void ty_cond_mutex_lock(TyCondMutex* m) { ty_mutex_lock(m); }
static inline void ty_cond_mutex_unlock(TyCondMutex* m) { ty_mutex_unlock(m); }

/* ── coroutine context (Windows Fibers) ──────────────────────────────────── */
/* `fiber` is NULL or what an earlier task in the same place has left.
 * A fiber has its own stack and saves its registers itself. The thread a worker
 * starts on must become one too, before it can switch: ty_ctx_init_sched(). */
typedef struct {
	LPVOID fiber;
	/* startup data — only used before first resume */
	void (*tramp_fn)(uint32_t, uint32_t);
	uint32_t hi, lo;
} TyCtx;

static VOID CALLBACK ty__fiber_entry(LPVOID param) {
	TyCtx* ctx = (TyCtx*)param;
	/* Each time it returns a task has ended, and the fiber was started again for the next. */
	for (;;) ctx->tramp_fn(ctx->hi, ctx->lo);
}

static inline void ty_ctx_init(TyCtx* ctx, void* stack, size_t stack_size,
		void(*tramp)(uint32_t, uint32_t),
		uint32_t hi, uint32_t lo) {
	(void)stack; /* Fiber allocates its own stack */
	ctx->tramp_fn = tramp;
	ctx->hi = hi;
	ctx->lo = lo;
	if (!ctx->fiber) /* making one takes some 15 us */
		ctx->fiber = CreateFiberEx(stack_size, stack_size, 0,
			ty__fiber_entry, ctx);
}

static inline void ty_ctx_free(TyCtx* ctx) {
	if (ctx->fiber) DeleteFiber(ctx->fiber);
	ctx->fiber = NULL;
}

static inline void ty_ctx_swap(TyCtx* from, TyCtx* to) {
	(void)from; /* SwitchToFiber() knows who calls it */
	SwitchToFiber(to->fiber);
}

/* The main thread already is one when the scheduler starts a second time. */
static inline void ty_ctx_init_sched(TyCtx* ctx) {
	if (IsThreadAFiber()) {
		ctx->fiber = GetCurrentFiber();
	} else {
		ctx->fiber = ConvertThreadToFiber(NULL);
	}
}

/* ── sleep ───────────────────────────────────────────────────────────────── */
static inline void ty_sleep_ns(long ns) {
	/* Windows Sleep is millisecond resolution; round up */
	DWORD ms = (DWORD)((ns + 999999) / 1000000);
	if (ms == 0) ms = 1;
	Sleep(ms);
}

/* ── CPU count ───────────────────────────────────────────────────────────── */
static inline int ty_cpu_count(void) {
	SYSTEM_INFO si;
	GetSystemInfo(&si);
	return (int)si.dwNumberOfProcessors;
}

/* ── preemption: a timer on another thread ───────────────────────────────── */
typedef void(*TyPreemptHandler)(void);
static TyPreemptHandler ty__preempt_cb = NULL;
static HANDLE ty__preempt_timer = NULL;

static VOID CALLBACK ty__timer_cb(PVOID param, BOOLEAN fired) {
	(void)param; (void)fired;
	if (ty__preempt_cb) ty__preempt_cb();
}

static inline void ty_preempt_install(TyPreemptHandler cb, int hz) {
	ty__preempt_cb = cb;
	DWORD period_ms = (DWORD)(1000 / hz);
	CreateTimerQueueTimer(&ty__preempt_timer, NULL,
		ty__timer_cb, NULL,
		period_ms, period_ms,
		WT_EXECUTEDEFAULT);
}
static inline void ty_preempt_stop(void) {
	if (ty__preempt_timer) {
		DeleteTimerQueueTimer(NULL, ty__preempt_timer, INVALID_HANDLE_VALUE);
		ty__preempt_timer = NULL;
	}
}

/* ── stderr write ────────────────────────────────────────────────────────── */
static inline void ty_stderr_write(const char* msg) {
	HANDLE h = GetStdHandle(STD_ERROR_HANDLE);
	DWORD n = (DWORD)strlen(msg);
	WriteFile(h, msg, n, &n, NULL);
	WriteFile(h, "\n", 1, &n, NULL);
}

/* ── crash message ───────────────────────────────────────────────────────── */
/* Calls `cb` with NULL when a stack is full, then lets the program crash. */
typedef void(*TyCrashHandler)(const void* addr);
static TyCrashHandler ty__crash_cb = NULL;
static LONG CALLBACK ty__on_exception(EXCEPTION_POINTERS* e) {
	if (e->ExceptionRecord->ExceptionCode == EXCEPTION_STACK_OVERFLOW) ty__crash_cb(NULL);
	return EXCEPTION_CONTINUE_SEARCH;
}
static inline void ty_crash_install(TyCrashHandler cb) {
	if (!ty__crash_cb) AddVectoredExceptionHandler(0, ty__on_exception);
	ty__crash_cb = cb;
}
static inline void* ty_crash_stack_new(void) { return NULL; }
static inline void ty_crash_stack_free(void* p) { (void)p; }
/* The handler runs on the full stack, so each fiber keeps some room for it. */
static inline void ty_crash_reserve(void) {
	ULONG size = 20 * 1024;
	SetThreadStackGuarantee(&size);
}

#endif /* TY_WINDOWS */

/* ── fast PRNG (no CRT dependency) ─────────────────────────────────────── */
/* xorshift64 — one state word per thread, seeded from thread id / address */
static TY_THREAD_LOCAL uint64_t ty__rand_state = 0;

static inline void ty_rand_seed(uint64_t seed) {
	ty__rand_state = seed ? seed : 0x853c49e6748fea9bULL;
}

static inline uint32_t ty_rand(void) {
	/* xorshift64* — passes BigCrush, period 2^64-1 */
	uint64_t x = ty__rand_state;
	if (!x) x = (uint64_t)(uintptr_t)&x ^ 0xdeadbeefcafeULL;
	x ^= x >> 12;
	x ^= x << 25;
	x ^= x >> 27;
	ty__rand_state = x;
	return (uint32_t)((x * 0x2545f4914f6cdd1dULL) >> 32);
}

#endif /* TY_PLATFORM_H */
