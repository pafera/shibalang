// The shibalang runtime: threads, locks and atomics for `std::thread` and
// `std::sync`.
//
// A panic in a spawned thread does not abort, whatever the profile:
// `shiba_rt_panic_at` prints its record, drops the values the thread's frames
// still hold and calls `shiba_rt_thread_unwind`, which releases (and poisons)
// every lock the thread held and jumps back to the thread's start, recording
// the panic for `join`. LLVM frames drop through their landing pads under a
// forced unwind; Cranelift frames through their static unwind tables,
// found by walking the frame-pointer chain.

#include <errno.h>
#if defined(__linux__)
#include <sys/prctl.h>
#endif
#include <pthread.h>
#include <sched.h>
#ifdef _WIN32
// `setjmp` on Windows records the frame for an SEH unwind, which `longjmp`
// then runs: it needs .pdata for every frame, and Cranelift frames have none.
// UCRT's `_setjmp(env, NULL)` records no frame, so `longjmp` only restores
// the registers, every nonvolatile one included. (Clang's `__builtin_longjmp`
// restores rsp/rbp/rip only: the catching function then reads clobbered
// rbx/rsi/rdi/r12-r15.)
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <setjmp.h>
#undef setjmp
int shiba_win_setjmp(jmp_buf env, void *frame) __asm__("_setjmp")
    __attribute__((returns_twice));
#define setjmp(env) shiba_win_setjmp((env), NULL)
#elif !defined(__wasi__)
#include <setjmp.h>
#include <unwind.h>
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifndef _WIN32
#include <unistd.h>
#endif
#if !defined(__wasi__) && !defined(_WIN32)
#include <sys/wait.h>
#endif

// 1 while `std::time::testing::pause` holds the clock (see "virtual
// clock" below). Unpaused, each entry point costs this one relaxed load.
int shiba_rt_vc_mode = 0;
#define VC_ON() (__atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED) == 1)
uint64_t shiba_rt_io_begin(void);
void shiba_rt_io_end(uint64_t token);

static __thread void *thread_locals = NULL;

/// This thread's word for `std::thread`'s `LocalKey` values, NULL at first.
void **shiba_rt_thread_locals(void) { return &thread_locals; }

// ---- held locks -----------------------------------------------------------

enum { HELD_MUTEX, HELD_READ, HELD_WRITE, HELD_ONCE };

typedef struct {
  void *lock;
  int kind;
} shiba_held;

static __thread shiba_held *held = NULL;
static __thread size_t held_len = 0;
static __thread size_t held_cap = 0;

/// Set while a panic drops its frames' values: a lock guard dropped then
/// poisons its lock, because the value it guarded may be half-written.
static __thread int cleanup_running = 0;
/// Whether the unwind that runs cancels a call and is no panic: it poisons
/// no lock and `shiba_rt_panicking` does not report it.
static __thread int cancelling = 0;
/// `cancelling` of the last unwind a catch ended.
static __thread int caught_cancel = 0;
/// How many locks were held when the cleanup started: a drop that
/// locks and unlocks during it (a `Sender` waking its receiver) poisons
/// nothing.
static __thread size_t cleanup_held = 0;
// Where a panic stops: the locks older than a
// `shiba_rt_thread_contain` in progress are not its to release.
static __thread size_t held_floor = 0;

static void hold(void *lock, int kind) {
  if (held_len == held_cap) {
    size_t cap = held_cap == 0 ? 8 : held_cap * 2;
    shiba_held *grown = realloc(held, cap * sizeof *grown);
    if (grown == NULL) {
      abort();
    }
    held = grown;
    held_cap = cap;
  }
  held[held_len].lock = lock;
  held[held_len].kind = kind;
  held_len++;
}

/// Forget `lock`; whether a panic's cleanup is releasing a lock the
/// panicking frames held (not one a drop took and gives back): that one is
/// poisoned.
static int release(void *lock, int kind) {
  for (size_t i = held_len; i > 0; i--) {
    if (held[i - 1].lock == lock && held[i - 1].kind == kind) {
      memmove(&held[i - 1], &held[i], (held_len - i) * sizeof *held);
      held_len--;
      if (cleanup_running && i - 1 < cleanup_held) {
        cleanup_held--;
        return !cancelling;
      }
      return 0;
    }
  }
  return cleanup_running && !cancelling;
}

/// Whether this thread holds `lock` in one of `kinds` (a bit per kind), so a
/// second lock would wait on the guard this thread itself must drop.
static int holds(void *lock, unsigned kinds) {
  for (size_t i = 0; i < held_len; i++) {
    if (held[i].lock == lock && (kinds & (1u << held[i].kind)) != 0) {
      return 1;
    }
  }
  return 0;
}

// ---- lazy locks -----------------------------------------------------------

// A std lock is a word that holds 0 until its first use makes the native
// lock here, so a `static` lock needs no initialization call. `make` returns
// NULL when out of memory; a racing maker's spare is dropped.
static void *lazy(void **slot, void *(*make)(void), void (*drop)(void *)) {
  void *have = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
  if (have != NULL) {
    return have;
  }
  void *fresh = make();
  if (fresh == NULL) {
    abort();
  }
  if (__atomic_compare_exchange_n(slot, &have, fresh, 0, __ATOMIC_ACQ_REL,
                                  __ATOMIC_ACQUIRE)) {
    return fresh;
  }
  drop(fresh);
  return have;
}

/// The native lock in `slot`, which a held lock has already made.
static void *made(void *slot) {
  return __atomic_load_n((void **)slot, __ATOMIC_ACQUIRE);
}

// ---- mutexes --------------------------------------------------------------

typedef struct {
  pthread_mutex_t mutex;
  int poisoned;
} shiba_mutex;

/// Paused, a contended lock counts as blocked outside the clock.
static void lock_mutex(pthread_mutex_t *mutex) {
  if (VC_ON()) {
    if (pthread_mutex_trylock(mutex) == 0) {
      return;
    }
    uint64_t io = shiba_rt_io_begin();
    pthread_mutex_lock(mutex);
    shiba_rt_io_end(io);
    return;
  }
  pthread_mutex_lock(mutex);
}

/// A fresh unlocked mutex, or NULL when out of memory.
void *shiba_rt_mutex_new(void) {
  shiba_mutex *m = malloc(sizeof *m);
  if (m == NULL) {
    return NULL;
  }
  pthread_mutex_init(&m->mutex, NULL);
  m->poisoned = 0;
  return m;
}

/// How many threads are in `shiba_rt_locks_release`.
static int releasing;

/// A release still works on its lock when another thread can take it already. Mostly the guard's
/// borrow keeps the lock alive until the end. A leaked guard has none, and a panic that releases
/// one may run just when the lock is dropped: whoever frees a lock waits for that first.
static void wait_releases(void) {
  while (__atomic_load_n(&releasing, __ATOMIC_SEQ_CST) != 0) {
    sched_yield();
  }
}

void shiba_rt_mutex_free(void *raw) {
  shiba_mutex *m = raw;
  if (m == NULL) {
    return;
  }
  // Held, so its guard was leaked: some thread's `held` still names it, and a
  // panic there writes to it. The lock is leaked too, as in Rust.
  if (pthread_mutex_trylock(&m->mutex) != 0) {
    return;
  }
  pthread_mutex_unlock(&m->mutex);
  wait_releases();
  pthread_mutex_destroy(&m->mutex);
  free(m);
}

/// Lock. Returns 1, unlocked again, when a panicking holder poisoned it, and
/// 2 when this thread already holds it.
int shiba_rt_mutex_lock(void *slot) {
  shiba_mutex *m = lazy(slot, shiba_rt_mutex_new, shiba_rt_mutex_free);
  if (holds(m, 1u << HELD_MUTEX)) {
    return 2;
  }
  lock_mutex(&m->mutex);
  if (__atomic_load_n(&m->poisoned, __ATOMIC_SEQ_CST)) {
    pthread_mutex_unlock(&m->mutex);
    return 1;
  }
  hold(m, HELD_MUTEX);
  return 0;
}

/// Lock, taking a poisoned lock anyway: 0 locked, 2 this thread already
/// holds it (a `Drop` must not panic on a poisoned channel hub).
int shiba_rt_mutex_lock_unpoisoned(void *slot) {
  shiba_mutex *m = lazy(slot, shiba_rt_mutex_new, shiba_rt_mutex_free);
  if (holds(m, 1u << HELD_MUTEX)) {
    return 2;
  }
  lock_mutex(&m->mutex);
  hold(m, HELD_MUTEX);
  return 0;
}

/// Mark the lock poisoned without panicking; `std`'s test hook.
void shiba_rt_mutex_poison(void *slot) {
  shiba_mutex *m = lazy(slot, shiba_rt_mutex_new, shiba_rt_mutex_free);
  __atomic_store_n(&m->poisoned, 1, __ATOMIC_SEQ_CST);
}

/// Lock if free: 0 locked, 1 poisoned (not locked), -1 busy.
int shiba_rt_mutex_try_lock(void *slot) {
  shiba_mutex *m = lazy(slot, shiba_rt_mutex_new, shiba_rt_mutex_free);
  if (pthread_mutex_trylock(&m->mutex) != 0) {
    return -1;
  }
  if (__atomic_load_n(&m->poisoned, __ATOMIC_SEQ_CST)) {
    pthread_mutex_unlock(&m->mutex);
    return 1;
  }
  hold(m, HELD_MUTEX);
  return 0;
}

/// As `shiba_rt_mutex_try_lock`, but a poisoned lock is locked too.
int shiba_rt_mutex_try_lock_unpoisoned(void *slot) {
  shiba_mutex *m = lazy(slot, shiba_rt_mutex_new, shiba_rt_mutex_free);
  if (pthread_mutex_trylock(&m->mutex) != 0) {
    return -1;
  }
  hold(m, HELD_MUTEX);
  return 0;
}

void shiba_rt_mutex_unlock(void *slot) {
  shiba_mutex *m = made(slot);
  if (release(m, HELD_MUTEX)) {
    __atomic_store_n(&m->poisoned, 1, __ATOMIC_SEQ_CST);
  }
  pthread_mutex_unlock(&m->mutex);
}

int shiba_rt_mutex_poisoned(void *slot) {
  shiba_mutex *m = made(slot);
  if (m == NULL) {
    return 0;
  }
  return __atomic_load_n(&m->poisoned, __ATOMIC_SEQ_CST);
}

// ---- reader-writer locks --------------------------------------------------

#if defined(__APPLE__) || defined(_WIN32)
/// Apple's lock and Windows' refuse reads while a write waits, also to a thread that
/// already reads: the write waits for that thread, and it for the write. So
/// this one lets every read in unless one writes; `wait_rwlock` holds back the
/// reads that a waiting write should come before.
typedef struct {
  /// How many read, or -1 while one writes.
  int state;
  /// How many threads wait in `native_lock`.
  int waiting;
  pthread_mutex_t mutex;
  pthread_cond_t freed;
  /// How many of the waiting threads want to read. Under `mutex`.
  int readers;
  /// Changes when those have been let in. Under `mutex`.
  unsigned turn;
} native_rwlock;

static void native_init(native_rwlock *n) {
  n->state = 0;
  n->waiting = 0;
  n->readers = 0;
  n->turn = 0;
  pthread_mutex_init(&n->mutex, NULL);
  pthread_cond_init(&n->freed, NULL);
}

static void native_destroy(native_rwlock *n) {
  pthread_mutex_destroy(&n->mutex);
  pthread_cond_destroy(&n->freed);
}

static int native_try(native_rwlock *n, int write) {
  int have = __atomic_load_n(&n->state, __ATOMIC_SEQ_CST);
  while (write ? have == 0 : have >= 0) {
    if (__atomic_compare_exchange_n(&n->state, &have, write ? -1 : have + 1, 1,
                                    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) {
      return 0;
    }
  }
  return EBUSY;
}

static int native_lock(native_rwlock *n, int write) {
  if (native_try(n, write) == 0) {
    return 0;
  }
  pthread_mutex_lock(&n->mutex);
  // Counted before the next look at `state`: an unlock after that look sees it.
  __atomic_fetch_add(&n->waiting, 1, __ATOMIC_SEQ_CST);
  if (write) {
    while (native_try(n, 1) != 0) {
      pthread_cond_wait(&n->freed, &n->mutex);
    }
  } else if (native_try(n, 0) != 0) {
    unsigned turn = n->turn;
    n->readers++;
    while (n->turn == turn) {
      pthread_cond_wait(&n->freed, &n->mutex);
    }
  }
  __atomic_fetch_sub(&n->waiting, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_unlock(&n->mutex);
  return 0;
}

/// The end of a write counts the waiting reads in `state` itself. Woken only
/// to try again, they would lose to a thread that writes in a loop.
static void native_unlock(native_rwlock *n) {
  int writes = __atomic_load_n(&n->state, __ATOMIC_RELAXED) < 0;
  if (writes && __atomic_load_n(&n->waiting, __ATOMIC_SEQ_CST) == 0) {
    __atomic_store_n(&n->state, 0, __ATOMIC_SEQ_CST);
    writes = 0;
  } else if (!writes &&
             __atomic_sub_fetch(&n->state, 1, __ATOMIC_SEQ_CST) != 0) {
    return;
  }
  // From here on another thread may take `n`; see `wait_releases`.
  if (!writes && __atomic_load_n(&n->waiting, __ATOMIC_SEQ_CST) == 0) {
    return;
  }
  pthread_mutex_lock(&n->mutex);
  int let_in = 1;
  if (writes) {
    __atomic_store_n(&n->state, n->readers, __ATOMIC_SEQ_CST);
  } else {
    int have = __atomic_load_n(&n->state, __ATOMIC_SEQ_CST);
    do {
      // Another writes already, and lets them in when it is done.
      let_in = have >= 0;
    } while (let_in && !__atomic_compare_exchange_n(
                           &n->state, &have, have + n->readers, 1,
                           __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST));
  }
  if (let_in && n->readers != 0) {
    n->readers = 0;
    n->turn++;
  }
  pthread_cond_broadcast(&n->freed);
  pthread_mutex_unlock(&n->mutex);
}
#else
typedef pthread_rwlock_t native_rwlock;

static void native_init(native_rwlock *n) { pthread_rwlock_init(n, NULL); }

static void native_destroy(native_rwlock *n) { pthread_rwlock_destroy(n); }

static int native_try(native_rwlock *n, int write) {
  return write ? pthread_rwlock_trywrlock(n) : pthread_rwlock_tryrdlock(n);
}

static int native_lock(native_rwlock *n, int write) {
  return write ? pthread_rwlock_wrlock(n) : pthread_rwlock_rdlock(n);
}

static void native_unlock(native_rwlock *n) { pthread_rwlock_unlock(n); }
#endif

typedef struct {
  native_rwlock lock;
  /// Held by a writer until it has `lock`.
  pthread_mutex_t gate;
  /// How many writers wait.
  int writers;
  int poisoned;
} shiba_rwlock;

void *shiba_rt_rwlock_new(void) {
  shiba_rwlock *l = malloc(sizeof *l);
  if (l == NULL) {
    return NULL;
  }
  native_init(&l->lock);
  pthread_mutex_init(&l->gate, NULL);
  l->writers = 0;
  l->poisoned = 0;
  return l;
}

void shiba_rt_rwlock_free(void *raw) {
  shiba_rwlock *l = raw;
  if (l == NULL) {
    return;
  }
  // As in `shiba_rt_mutex_free`.
  if (native_try(&l->lock, 1) != 0) {
    return;
  }
  native_unlock(&l->lock);
  wait_releases();
  native_destroy(&l->lock);
  pthread_mutex_destroy(&l->gate);
  free(l);
}

/// Whether a read by this thread has to let a waiting writer go first. glibc's
/// lock and the one for macOS let readers in while a writer waits, so it could
/// wait forever. A thread that already reads goes on: the writer waits for it.
static int yields_to_writer(shiba_rwlock *l) {
  return __atomic_load_n(&l->writers, __ATOMIC_SEQ_CST) != 0 &&
         !holds(l, 1u << HELD_READ);
}

/// Block until `l` is locked; an error number if it cannot be.
static int wait_rwlock(shiba_rwlock *l, int write) {
  if (!write) {
    if (yields_to_writer(l)) {
      pthread_mutex_lock(&l->gate);
      pthread_mutex_unlock(&l->gate);
    }
    return native_lock(&l->lock, 0);
  }
  __atomic_fetch_add(&l->writers, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_lock(&l->gate);
  int failed = native_lock(&l->lock, 1);
  __atomic_fetch_sub(&l->writers, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_unlock(&l->gate);
  return failed;
}

/// Lock `l` if that takes no wait; an error number if not.
static int try_rwlock(shiba_rwlock *l, int write) {
  if (write) {
    return native_try(&l->lock, 1);
  }
  return yields_to_writer(l) ? EBUSY : native_try(&l->lock, 0);
}

/// Lock for reading (`write` 0) or writing (1). Returns 1, unlocked again,
/// when a panicking writer poisoned it, and 2 when this thread already holds
/// it in a way this lock would wait on. With `try` set, -1 when busy.
int shiba_rt_rwlock_lock(void *slot, int write, int try) {
  shiba_rwlock *l = lazy(slot, shiba_rt_rwlock_new, shiba_rt_rwlock_free);
  // A write waits for this thread's own read or write, and a read for its own
  // write: neither is recursive, so both would wait for a guard that cannot
  // drop until they return.
  unsigned here = write ? (1u << HELD_READ) | (1u << HELD_WRITE)
                        : (1u << HELD_WRITE);
  if (!try && holds(l, here)) {
    return 2;
  }
  int failed;
  if (try) {
    failed = try_rwlock(l, write);
  } else if (VC_ON() && try_rwlock(l, write) == 0) {
    failed = 0;
  } else {
    uint64_t io = shiba_rt_io_begin();
    failed = wait_rwlock(l, write);
    shiba_rt_io_end(io);
  }
  if (failed != 0) {
    if (!try && failed == EDEADLK) {
      return 2;
    }
    return -1;
  }
  if (__atomic_load_n(&l->poisoned, __ATOMIC_SEQ_CST)) {
    native_unlock(&l->lock);
    return 1;
  }
  hold(l, write ? HELD_WRITE : HELD_READ);
  return 0;
}

/// Lock for reading (`write` 0) or writing (1), taking a poisoned lock
/// anyway: 0 locked, 2 this thread already holds it.
int shiba_rt_rwlock_lock_unpoisoned(void *slot, int write) {
  shiba_rwlock *l = lazy(slot, shiba_rt_rwlock_new, shiba_rt_rwlock_free);
  unsigned here = write ? (1u << HELD_READ) | (1u << HELD_WRITE)
                        : (1u << HELD_WRITE);
  if (holds(l, here)) {
    return 2;
  }
  uint64_t io = shiba_rt_io_begin();
  wait_rwlock(l, write);
  shiba_rt_io_end(io);
  hold(l, write ? HELD_WRITE : HELD_READ);
  return 0;
}

/// The same without blocking: 0 locked, -1 busy.
int shiba_rt_rwlock_try_lock_unpoisoned(void *slot, int write) {
  shiba_rwlock *l = lazy(slot, shiba_rt_rwlock_new, shiba_rt_rwlock_free);
  if (try_rwlock(l, write) != 0) {
    return -1;
  }
  hold(l, write ? HELD_WRITE : HELD_READ);
  return 0;
}

/// Whether a panicking writer poisoned the lock.
int shiba_rt_rwlock_poisoned(void *slot) {
  shiba_rwlock *l = made(slot);
  if (l == NULL) {
    return 0;
  }
  return __atomic_load_n(&l->poisoned, __ATOMIC_SEQ_CST);
}

void shiba_rt_rwlock_unlock(void *slot, int write) {
  shiba_rwlock *l = made(slot);
  if (release(l, write ? HELD_WRITE : HELD_READ) && write) {
    __atomic_store_n(&l->poisoned, 1, __ATOMIC_SEQ_CST);
  }
  native_unlock(&l->lock);
}

// ---- condition variables --------------------------------------------------

static void cond_init(pthread_cond_t *c) {
#ifdef __APPLE__
  pthread_cond_init(c, NULL);
#else
  pthread_condattr_t attr;
  pthread_condattr_init(&attr);
  pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
  pthread_cond_init(c, &attr);
  pthread_condattr_destroy(&attr);
#endif
}

void *shiba_rt_condvar_new(void) {
  pthread_cond_t *c = malloc(sizeof *c);
  if (c == NULL) {
    return NULL;
  }
  cond_init(c);
  return c;
}

void shiba_rt_condvar_free(void *raw) {
  if (raw == NULL) {
    return;
  }
  pthread_cond_destroy(raw);
  free(raw);
}

/// Wait on `cv` for at most `nanos` by the OS clock; 1 on a timeout.
static int os_timed_wait(pthread_cond_t *cv, pthread_mutex_t *mutex,
                         uint64_t nanos) {
  struct timespec span;
#if defined(__wasi__)
  // wasi-libc's `pthread_cond_timedwait` traps, and with one thread nothing
  // can notify: sleep out the span and time out.
  (void)cv;
  (void)mutex;
  span.tv_sec = (time_t)(nanos / 1000000000u);
  span.tv_nsec = (long)(nanos % 1000000000u);
  while (nanosleep(&span, &span) != 0 && errno == EINTR) {
  }
  return 1;
#elif defined(__APPLE__)
  span.tv_sec = (time_t)(nanos / 1000000000u);
  span.tv_nsec = (long)(nanos % 1000000000u);
  return pthread_cond_timedwait_relative_np(cv, mutex, &span) == ETIMEDOUT;
#else
  clock_gettime(CLOCK_MONOTONIC, &span);
  uint64_t total = (uint64_t)span.tv_nsec + nanos % 1000000000u;
  span.tv_sec += (time_t)(nanos / 1000000000u + total / 1000000000u);
  span.tv_nsec = (long)(total % 1000000000u);
  return pthread_cond_timedwait(cv, mutex, &span) == ETIMEDOUT;
#endif
}

static int vc_condvar_wait(void *slot, shiba_mutex *m, uint64_t nanos);
static void vc_notify(void *slot, int all);

/// Wait on the condvar in `slot`, releasing the held mutex in `held`
/// meanwhile. With `nanos` not UINT64_MAX, give up after that long; returns
/// 1 on a timeout.
int shiba_rt_condvar_wait(void *slot, void *held, uint64_t nanos) {
  pthread_cond_t *cv =
      lazy(slot, shiba_rt_condvar_new, shiba_rt_condvar_free);
  shiba_mutex *m = made(held);
  if (VC_ON()) {
    int timed_out = vc_condvar_wait(slot, m, nanos);
    if (timed_out >= 0) {
      return timed_out;
    }
  }
  if (nanos == UINT64_MAX) {
    pthread_cond_wait(cv, &m->mutex);
    return 0;
  }
  return os_timed_wait(cv, &m->mutex, nanos);
}

void shiba_rt_condvar_notify(void *slot, int all) {
  if (VC_ON()) {
    vc_notify(slot, all);
  }
  // Not made yet: nothing has waited on it.
  pthread_cond_t *cv = made(slot);
  if (cv == NULL) {
    return;
  }
  if (all) {
    pthread_cond_broadcast(cv);
  } else {
    pthread_cond_signal(cv);
  }
}

// ---- once -----------------------------------------------------------------

enum { ONCE_NEW, ONCE_RUNNING, ONCE_DONE, ONCE_POISONED };

/// Claim the `Once` at `state`: 1 when the caller must run the initializer
/// (then `shiba_rt_once_end`), 0 when it already ran, 2 when it panicked.
int shiba_rt_once_begin(uint32_t *state) {
  // A spin on another thread's initializer is blocked, not running.
  uint64_t io = 0;
  for (;;) {
    uint32_t seen = ONCE_NEW;
    if (__atomic_compare_exchange_n(state, &seen, ONCE_RUNNING, 0,
                                    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) {
      shiba_rt_io_end(io);
      hold(state, HELD_ONCE);
      return 1;
    }
    if (seen == ONCE_DONE || seen == ONCE_POISONED) {
      shiba_rt_io_end(io);
      return seen == ONCE_DONE ? 0 : 2;
    }
    if (io == 0) {
      io = shiba_rt_io_begin();
    }
    sched_yield();
  }
}

/// The initializer is over: `ends` is `ONCE_DONE`, or `ONCE_POISONED` where a panic left it.
void shiba_rt_once_end(uint32_t *state, uint32_t ends) {
  release(state, HELD_ONCE);
  __atomic_store_n(state, ends, __ATOMIC_SEQ_CST);
}

// ---- atomics --------------------------------------------------------------

#define SHIBA_ATOMICS(bits, type)                                              \
  type shiba_rt_atomic_load_##bits(type *p) {                                  \
    return __atomic_load_n(p, __ATOMIC_SEQ_CST);                               \
  }                                                                            \
  void shiba_rt_atomic_store_##bits(type *p, type v) {                         \
    __atomic_store_n(p, v, __ATOMIC_SEQ_CST);                                  \
  }                                                                            \
  type shiba_rt_atomic_swap_##bits(type *p, type v) {                          \
    return __atomic_exchange_n(p, v, __ATOMIC_SEQ_CST);                        \
  }                                                                            \
  /* The value before; it equals `expected` exactly when `desired` was      \
     stored. */                                                                \
  type shiba_rt_atomic_cas_##bits(type *p, type expected, type desired) {      \
    __atomic_compare_exchange_n(p, &expected, desired, 0, __ATOMIC_SEQ_CST,    \
                                __ATOMIC_SEQ_CST);                             \
    return expected;                                                           \
  }                                                                            \
  type shiba_rt_atomic_rmw_##bits(type *p, int op, type v) {                   \
    switch (op) {                                                              \
    case 0:                                                                    \
      return __atomic_fetch_add(p, v, __ATOMIC_SEQ_CST);                       \
    case 1:                                                                    \
      return __atomic_fetch_sub(p, v, __ATOMIC_SEQ_CST);                       \
    case 2:                                                                    \
      return __atomic_fetch_and(p, v, __ATOMIC_SEQ_CST);                       \
    case 3:                                                                    \
      return __atomic_fetch_or(p, v, __ATOMIC_SEQ_CST);                        \
    default:                                                                   \
      return __atomic_fetch_xor(p, v, __ATOMIC_SEQ_CST);                       \
    }                                                                          \
  }

SHIBA_ATOMICS(8, uint8_t)
SHIBA_ATOMICS(16, uint16_t)
SHIBA_ATOMICS(32, uint32_t)
SHIBA_ATOMICS(64, uint64_t)

// ---- threads --------------------------------------------------------------

typedef struct {
  pthread_t tid;
  void (*start)(void *);
  void *arg;
  int refs;
  int finished;
  int joined;
  int panicked;
  char *code;
  char *message;
  size_t message_len;
  // A paused `join` is waiting on it; the clock epoch it started in.
  int vc_joining;
  uint64_t vc_epoch;
} shiba_thread;

// Unused on wasm32-wasip1, which has no threads.
static __attribute__((unused)) void vc_start(shiba_thread *t);
static __attribute__((unused)) void vc_exit(shiba_thread *t);
static __attribute__((unused)) void vc_spawned(shiba_thread *t, int delta);
static void vc_join(shiba_thread *t);
static int vc_sleep(uint64_t nanos);

#ifndef __wasi__
static __thread shiba_thread *current = NULL;
static __thread jmp_buf *unwind = NULL;
/// An address inside the frame of the catch point `unwind` jumps to:
/// a forced unwind stops at the first frame whose CFA lies above it.
static __thread uintptr_t unwind_bound = 0;
/// Whether `unwind` is a `shiba_rt_catch`, whose panic text goes to
/// `caught_*` instead of the thread's slot.
static __thread int unwind_catches = 0;
static __thread char *caught_code = NULL;
static __thread char *caught_message = NULL;
static __thread size_t caught_len = 0;
/// The same of the panic that is unwinding to this thread's catch point. A
/// catch inside one of its drops has its own.
static __thread char *raised_code = NULL;
static __thread char *raised_message = NULL;
static __thread size_t raised_len = 0;
#endif
static __thread uint64_t thread_id = 0;
static uint64_t next_id = 1;
static __thread uintptr_t caller = 0;

/// This thread's `std::panic::CALLER` word.
uintptr_t *shiba_rt_caller(void) { return &caller; }

/// The calling thread's id: 1 for the first thread to ask (normally `main`),
/// then counting up.
uint64_t shiba_rt_thread_id(void) {
  if (thread_id == 0) {
    thread_id = __atomic_fetch_add(&next_id, 1, __ATOMIC_SEQ_CST);
  }
  return thread_id;
}

static void drop_ref(shiba_thread *t) {
  if (__atomic_sub_fetch(&t->refs, 1, __ATOMIC_SEQ_CST) == 0) {
    free(t->code);
    free(t->message);
    free(t);
  }
}

/// The unwind about to start cancels a call (1) or is a panic (0).
void shiba_rt_thread_cancelling(int on) { cancelling = on; }

/// Whether a panic on this thread ends at a catch point, not the process.
int shiba_rt_thread_catches(void) {
#ifdef __wasi__
  return 0;
#else
  return unwind != NULL;
#endif
}

/// Called by `shiba_rt_panic_coded` before the frames are unwound. In a
/// spawned thread, copy the panic text into the thread's slot (the joiner
/// frees it); the caller's strings may be freed by the cleanup.
void shiba_rt_thread_record(const char *code, size_t code_len,
                            const char *message, size_t message_len) {
#ifdef __wasi__
  (void)code;
  (void)code_len;
  (void)message;
  (void)message_len;
#else
  if (unwind == NULL) {
    return;
  }
  char **code_slot = &raised_code;
  char **message_slot = &raised_message;
  size_t *len_slot = &raised_len;
  if (!unwind_catches) {
    if (current == NULL) {
      return;
    }
    code_slot = &current->code;
    message_slot = &current->message;
    len_slot = &current->message_len;
  }
  // A contained panic left its text here.
  free(*code_slot);
  free(*message_slot);
  *code_slot = NULL;
  *message_slot = NULL;
  if (code != NULL) {
    *code_slot = malloc(code_len + 1);
    if (*code_slot != NULL) {
      memcpy(*code_slot, code, code_len);
      (*code_slot)[code_len] = 0;
    }
  }
  *message_slot = malloc(message_len + 1);
  if (*message_slot != NULL) {
    memcpy(*message_slot, message, message_len);
    (*message_slot)[message_len] = 0;
    *len_slot = message_len;
  }
#endif
}

#ifndef __wasi__
/// Release what this thread still holds after a panic, for threads and exit
/// handlers that wait for it.
void shiba_rt_locks_release(void) {
  __atomic_fetch_add(&releasing, 1, __ATOMIC_SEQ_CST);
  while (held_len > held_floor) {
    shiba_held entry = held[--held_len];
    switch (entry.kind) {
    case HELD_MUTEX: {
      shiba_mutex *m = entry.lock;
      if (!cancelling) {
        __atomic_store_n(&m->poisoned, 1, __ATOMIC_SEQ_CST);
      }
      pthread_mutex_unlock(&m->mutex);
      break;
    }
    case HELD_WRITE: {
      shiba_rwlock *l = entry.lock;
      if (!cancelling) {
        __atomic_store_n(&l->poisoned, 1, __ATOMIC_SEQ_CST);
      }
      native_unlock(&l->lock);
      break;
    }
    case HELD_READ:
      native_unlock(&((shiba_rwlock *)entry.lock)->lock);
      break;
    default:
      __atomic_store_n((uint32_t *)entry.lock, ONCE_POISONED,
                       __ATOMIC_SEQ_CST);
      break;
    }
  }
  __atomic_fetch_sub(&releasing, 1, __ATOMIC_SEQ_CST);
}
#endif

/// Called by `shiba_rt_panic_coded` after the cleanup. In a spawned thread,
/// release the thread's locks and jump back to its start; on the main thread,
/// return so the process ends.
void shiba_rt_thread_unwind(void) {
#ifndef __wasi__
  // On the main thread `unwind` is set only inside a `shiba_rt_catch`.
  if (unwind == NULL) {
    return;
  }
  shiba_rt_locks_release();
  longjmp(*unwind, 1);
#endif
}

// ---- unwinding: the frames' tables --------------------------------

// Cranelift code: each function whose frame holds values a panic must drop
// has a record in the `shiba_unw` section, written by the backend: its code
// range and, per value, the frame-pointer offsets of the value and of the
// flags saying it is live, and its drop glue. A panic walks the frame-pointer
// chain from its own frame to the catch point, finds each caller's record by
// its return address and drops what the flags say is live. Nothing runs on
// the normal path. LLVM code drops through landing pads instead.

/// A record's entry, as the backend writes it.
typedef struct {
  int32_t place;
  int32_t flag;
  /// `INT32_MIN`: none. When set, the value is not live (its whole is
  /// dropped instead).
  int32_t unless;
  /// Bit 0: the slot holds a pointer to the value. Bits 8..16: the
  /// count of link entries after this one; each loads the pointer at the
  /// place so far (a box's) and adds its own `place`. Bit 1, `unless`
  /// must be set instead; bit 2, a fill: copy `size` bytes from `unless` to
  /// the place, then write each of the bits 16..24 set entries after the
  /// links: the flag at its `place` gets its `flag`. Bit 3, an array
  /// loop: drop the elements at the place from the index on, through the
  /// bits 24..32 extra entries (the element size, the length, the index's
  /// slot).
  uint32_t kind;
  union {
    void (*drop)(void *);
    uintptr_t size;
  };
} shiba_unw_entry;

#define SHIBA_UNW_NEED 2u
#define SHIBA_UNW_MOVE 4u
#define SHIBA_UNW_REST 8u

/// A function's record: `count` entries follow.
typedef struct {
  uintptr_t start;
  uint32_t len;
  /// Bit 31: a user `extern "c"` function, which a panic must not leave.
  uint32_t count;
} shiba_unw_record;

#define SHIBA_UNW_MAGIC 0x53484241554e5700ull
#define SHIBA_UNW_BARRIER (1u << 31)

#ifdef __APPLE__
extern const uint64_t shiba_unw_start __asm(
    "section$start$__DATA$__shiba_unw");
extern const uint64_t shiba_unw_end __asm("section$end$__DATA$__shiba_unw");
#define UNW_START (&shiba_unw_start)
#define UNW_END (&shiba_unw_end)
#elif defined(_WIN32)
// COFF has no start/stop symbols: the backend puts records in
// `.shiba_unw$m`, and the linker sorts the `$a` and `$z` markers around them.
// All three are read+write data so the section flags agree. A marker is a zero
// word, which `unw_build` skips (it looks for the magic word).
// `read`/`write` are section attributes here, not the POSIX names
// `shiba_posix_names.h` renames.
#pragma push_macro("read")
#pragma push_macro("write")
#undef read
#undef write
#pragma section(".shiba_unw$a", read, write)
#pragma section(".shiba_unw$z", read, write)
#pragma pop_macro("write")
#pragma pop_macro("read")
__declspec(allocate(".shiba_unw$a")) uint64_t shiba_unw_begin_marker = 0;
__declspec(allocate(".shiba_unw$z")) uint64_t shiba_unw_end_marker = 0;
#define UNW_START (&shiba_unw_begin_marker + 1)
#define UNW_END (&shiba_unw_end_marker)
#elif !defined(__wasi__)
extern const uint64_t __start_shiba_unw[] __attribute__((weak));
extern const uint64_t __stop_shiba_unw[] __attribute__((weak));
#define UNW_START (__start_shiba_unw)
#define UNW_END (__stop_shiba_unw)
#endif

_Noreturn void shiba_rt_panic_cannot_unwind(void);
_Noreturn void shiba_rt_panic_ends(void); // rt.c

#ifndef __wasi__
/// Every record, sorted by `start`, built on the first panic.
static const shiba_unw_record **unw_index = NULL;
static size_t unw_count = 0;
static pthread_once_t unw_once = PTHREAD_ONCE_INIT;

static size_t record_size(const shiba_unw_record *record) {
  return sizeof *record +
         (record->count & ~SHIBA_UNW_BARRIER) * sizeof(shiba_unw_entry);
}

static int by_start(const void *a, const void *b) {
  uintptr_t x = (*(const shiba_unw_record *const *)a)->start;
  uintptr_t y = (*(const shiba_unw_record *const *)b)->start;
  return x < y ? -1 : x > y;
}

/// Each unit's table is a magic word, the record count, then the records;
/// the linker may pad between tables with zeros.
static void unw_build(void) {
  const uint64_t *at = UNW_START;
  const uint64_t *end = UNW_END;
  size_t total = 0;
  for (int pass = 0; pass < 2; pass++) {
    size_t n = 0;
    at = UNW_START;
    while (at != NULL && at < end) {
      if (*at != SHIBA_UNW_MAGIC || at + 1 >= end) {
        at++;
        continue;
      }
      size_t records = (size_t)at[1];
      const char *cursor = (const char *)(at + 2);
      for (size_t i = 0; i < records; i++) {
        const shiba_unw_record *record = (const shiba_unw_record *)cursor;
        if (pass == 1) {
          unw_index[n] = record;
        }
        n++;
        cursor += record_size(record);
      }
      at = (const uint64_t *)cursor;
    }
    if (pass == 0) {
      total = n;
      unw_index = calloc(total == 0 ? 1 : total, sizeof *unw_index);
      if (unw_index == NULL) {
        abort();
      }
    }
  }
  unw_count = total;
  qsort(unw_index, unw_count, sizeof *unw_index, by_start);
}

/// The record of the function `pc` returns into, or NULL.
static const shiba_unw_record *unw_find(uintptr_t pc) {
  size_t low = 0;
  size_t high = unw_count;
  while (low < high) {
    size_t mid = low + (high - low) / 2;
    const shiba_unw_record *record = unw_index[mid];
    if (pc <= record->start) {
      high = mid;
    } else if (pc > record->start + record->len) {
      low = mid + 1;
    } else {
      return record;
    }
  }
  return NULL;
}

/// The catch point's frame pointer: the walk stops at that frame.
static __thread uintptr_t unwind_fp = 0;

/// Drop what each Cranelift frame between here and the catch point still
/// holds, newest first.
#ifdef _WIN32
// Win64 frames do not chain through `rbp`: clang's prologue sets it to
// `rsp + offset`, not to where the caller's `rbp` was saved. The runtime's C
// frames have `.pdata` and Cranelift's have none, so the OS unwinder steps
// over the C frames up to the first shiba frame, and the frame-pointer walk
// takes over there (Cranelift's own frames do chain).

/// Whether `pc` is in code with unwind tables: the runtime's C, not shiba.
static int win_is_c(uintptr_t pc) {
  DWORD64 base;
  return RtlLookupFunctionEntry((DWORD64)pc, &base, NULL) != NULL;
}

/// A frame record `{rbp, rip}` for the innermost shiba frame on this stack,
/// written to `out`, or 0 when there is none.
static __attribute__((noinline)) uintptr_t win_first_frame(uintptr_t out[2]) {
  CONTEXT context;
  RtlCaptureContext(&context);
  for (int depth = 0; depth < 256; depth++) {
    DWORD64 base;
    PRUNTIME_FUNCTION function = RtlLookupFunctionEntry(context.Rip, &base, NULL);
    if (function == NULL) {
      out[0] = (uintptr_t)context.Rbp;
      out[1] = (uintptr_t)context.Rip;
      return (uintptr_t)out;
    }
    void *handler;
    DWORD64 establisher;
    RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, context.Rip, function, &context, &handler,
                     &establisher, NULL);
    if (context.Rip == 0) {
      return 0;
    }
  }
  return 0;
}
#endif

static __attribute__((noinline)) void walk_frames(void) {
  pthread_once(&unw_once, unw_build);
#ifdef _WIN32
  uintptr_t first[2];
  uintptr_t fp = unw_count == 0 ? 0 : win_first_frame(first);
  if (fp == 0) {
    // `std` has records in each Cranelift program with a catch point. So the frame that has no
    // unwind tables is a foreign one, below frames of LLVM code that would not drop.
    if (unwind != NULL) {
      shiba_rt_panic_cannot_unwind();
    }
    return;
  }
#else
  if (unw_count == 0) {
    return;
  }
  uintptr_t fp = (uintptr_t)__builtin_frame_address(0);
#endif
  for (;;) {
    const uintptr_t *frame = (const uintptr_t *)fp;
    uintptr_t caller = frame[0];
    uintptr_t pc = frame[1];
#if defined(__aarch64__)
    pc &= 0x0000ffffffffffffull;
#endif
    if (unwind != NULL && caller >= unwind_fp) {
      return;
    }
#ifdef _WIN32
    // Back in the runtime's C (the frame below the catch point, or `main`):
    // its `rbp` does not chain, so the shiba frames end here.
    if (fp != (uintptr_t)first && win_is_c(pc)) {
      if (unwind != NULL) {
        shiba_rt_panic_cannot_unwind();
      }
      return;
    }
#endif
    if (caller <= fp || (caller & (sizeof(uintptr_t) - 1)) != 0) {
      if (unwind != NULL) {
        // The catch point's frame was not on the chain.
        shiba_rt_panic_cannot_unwind();
      }
      return;
    }
    const shiba_unw_record *record = unw_find(pc);
    if (record != NULL) {
      const shiba_unw_entry *entries = (const shiba_unw_entry *)(record + 1);
      uint32_t count = record->count & ~SHIBA_UNW_BARRIER;
      for (uint32_t i = 0; i < count; i++) {
        const shiba_unw_entry *entry = &entries[i];
        uint32_t links = (entry->kind >> 8) & 0xff;
        uint32_t sets = (entry->kind >> 16) & 0xff;
        uint32_t extra = (entry->kind >> 24) & 0xff;
        i += links + sets + extra;
        if (*(const unsigned char *)(caller + entry->flag) == 0) {
          continue;
        }
        if (entry->kind & SHIBA_UNW_NEED) {
          if (*(const unsigned char *)(caller + entry->unless) == 0) {
            continue;
          }
        } else if (!(entry->kind & SHIBA_UNW_MOVE) && entry->unless != INT32_MIN &&
                   *(const unsigned char *)(caller + entry->unless) != 0) {
          continue;
        }
        void *place = (void *)(caller + entry->place);
        if (entry->kind & 1) {
          place = *(void **)place;
        }
        for (uint32_t link = 1; link <= links; link++) {
          place = *(char **)place + entry[link].place;
        }
        if (entry->kind & SHIBA_UNW_REST) {
          // The loop was dropping element `index`; the rest follow.
          // The length is a constant for an array, or the slot a
          // slice's length lives in, which `place` names.
          const shiba_unw_entry *size = &entry[links + sets + 1];
          const shiba_unw_entry *len = &entry[links + sets + 2];
          const shiba_unw_entry *from = &entry[links + sets + 3];
          uintptr_t length = len->place != INT32_MIN
                                 ? *(const uintptr_t *)(caller + len->place)
                                 : (uintptr_t)len->size;
          uintptr_t index = *(const uintptr_t *)(caller + from->place);
          char *element = (char *)place + index * size->size;
          for (; index < length; index++, element += size->size) {
            entry->drop(element);
          }
          continue;
        }
        if (entry->kind & SHIBA_UNW_MOVE) {
          memmove(place, (const void *)(caller + entry->unless), entry->size);
          for (uint32_t set = 1; set <= sets; set++) {
            const shiba_unw_entry *write = &entry[links + set];
            *(unsigned char *)(caller + write->place) = (unsigned char)write->flag;
          }
          continue;
        }
        entry->drop(place);
      }
      // After its own values, as in LLVM code and in Rust.
      if (record->count & SHIBA_UNW_BARRIER) {
        shiba_rt_panic_cannot_unwind();
      }
    }
    fp = caller;
  }
}
#endif

/// The program's panic unit defines it as 1 under `panic = "unwind"`: a
/// panic with no catch point (on the main thread) then drops its frames'
/// values before the program ends. Under `abort` it does not, as Rust's does.
__attribute__((weak)) const uint64_t shiba_rt_panic_unwinds = 0;
/// The panic unit defines it as 1 when LLVM emitted native code: frames then
/// drop through landing pads, under a forced unwind.
__attribute__((weak)) const uint64_t shiba_rt_dwarf_frames = 0;

static int profile_unwinds(void) {
  return *(const volatile uint64_t *)&shiba_rt_panic_unwinds != 0;
}

static int dwarf_frames(void) {
  return *(const volatile uint64_t *)&shiba_rt_dwarf_frames != 0;
}

/// A panic tried to unwind out of a user `extern "c"` function, into the
/// foreign frames that called it: abort, as Rust does.
_Noreturn void shiba_rt_panic_cannot_unwind(void) {
  fputs("panic in an `extern \"c\"` function cannot unwind into its foreign "
        "caller; aborting\n",
        stderr);
  fflush(stderr);
  abort();
}

#ifndef __wasi__
static void forced_unwind(void);
#endif

/// Drop what the panicking frames still hold. Returns 1 when that is done
/// (or, with no catch point under `panic = "abort"`, skipped: the process
/// aborts as Rust's does), 0 when a drop that was already running panicked:
/// the caller aborts rather than unwinding twice. Under LLVM frames with a
/// catch point it does not return: the unwind ends at the catch.
int shiba_rt_cleanup_run(void) {
  if (cleanup_running) {
    return 0;
  }
#ifndef __wasi__
  if (unwind == NULL && !profile_unwinds()) {
    return 1;
  }
#else
  if (!profile_unwinds()) {
    return 1;
  }
#endif
  cleanup_running = 1;
  cleanup_held = held_len;
#ifndef __wasi__
#ifdef _WIN32
  // The frames themselves say which backend made them.
  forced_unwind();
#else
  if (dwarf_frames()) {
    forced_unwind();
  } else {
    walk_frames();
  }
#endif
#endif
  cleanup_running = 0;
  return 1;
}

#ifdef __wasi__
_Noreturn void shiba_rt_panic(const char *code, const char *message,
                              size_t message_len, const char *file,
                              size_t file_len, uint32_t line);

/// No threads, so nothing to contain: a panic ends the process.
int shiba_rt_thread_contain(void (*call)(void *), void *arg) {
  call(arg);
  return 0;
}

/// No `setjmp`: a panic ends the process.
int shiba_rt_catch(void (*call)(void *), void *arg) {
  call(arg);
  return 0;
}

const char *shiba_rt_caught(size_t *code_len, size_t *message_len) {
  *code_len = 0;
  *message_len = 0;
  return "";
}

const char *shiba_rt_caught_message(void) { return ""; }

int32_t shiba_rt_caught_cancel(void) { return 0; }

/// WASI preview 1 has no threads: spawning panics.
int shiba_rt_thread_spawn(void (*start)(void *), void *arg, void **out) {
  (void)start;
  (void)arg;
  (void)out;
  static const char unsupported[] =
      "threads are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
}

int shiba_rt_thread_spawn_sized(void (*start)(void *), void *arg, size_t stack,
                                void **out) {
  (void)stack;
  return shiba_rt_thread_spawn(start, arg, out);
}
#else
void shiba_rt_small_release(void);
extern int shiba_rt_threaded;

#ifdef _WIN32
// The MSVC target has no Itanium unwinder, but LLVM writes the Itanium tables for it: a
// function with landing pads names `__gcc_personality_v0` as its handler, with the call-site
// table as the handler's data. Its pads are all cleanups. So a panic walks the frames with
// the OS unwinder and jumps to each pad, which comes back through `_Unwind_Resume`. Windows'
// own exception dispatch has no part in it.

/// Marks the frames that have pads. Windows calls it when an exception of its own, as an
/// access violation, passes such a frame: it goes on to the next one.
EXCEPTION_DISPOSITION __gcc_personality_v0(PEXCEPTION_RECORD record, void *frame,
                                           PCONTEXT context, void *dispatcher) {
  (void)record, (void)frame, (void)context, (void)dispatcher;
  return ExceptionContinueSearch;
}

/// A table this walk cannot read: going on would skip drops.
static _Noreturn void bad_unwind_table(void) {
  fputs("panic: this program has an unwind table the runtime cannot read; aborting\n", stderr);
  fflush(stderr);
  abort();
}

static uint64_t read_uleb(const uint8_t **at) {
  uint64_t value = 0;
  int shift = 0;
  uint8_t byte;
  do {
    byte = *(*at)++;
    value |= (uint64_t)(byte & 0x7f) << shift;
    shift += 7;
  } while ((byte & 0x80) != 0 && shift < 64);
  return value;
}

/// An offset in the call-site table: `DW_EH_PE_uleb128` or `DW_EH_PE_udata4`.
static uint64_t read_offset(const uint8_t **at, uint8_t encoding) {
  if (encoding == 0x01) {
    return read_uleb(at);
  }
  if (encoding != 0x03) {
    bad_unwind_table();
  }
  uint32_t value;
  memcpy(&value, *at, sizeof value);
  *at += sizeof value;
  return value;
}

/// The landing pad for the call that ends at `offset` in its function, as an offset; 0: none.
static uint64_t find_pad(const uint8_t *table, uint64_t offset) {
  const uint8_t omitted = 0xff;
  if (*table++ != omitted) { // where the pads' offsets start: the function
    bad_unwind_table();
  }
  if (*table++ != omitted) { // the types a pad catches: none here
    read_uleb(&table);
  }
  uint8_t encoding = *table++;
  uint64_t length = read_uleb(&table);
  const uint8_t *end = table + length;
  while (table < end) {
    uint64_t start = read_offset(&table, encoding);
    uint64_t size = read_offset(&table, encoding);
    uint64_t pad = read_offset(&table, encoding);
    read_uleb(&table); // the action: a cleanup
    // The return address is the byte after the call.
    if (offset > start && offset <= start + size) {
      return pad;
    }
  }
  return 0;
}

/// The start of the function `entry` is a part of.
static DWORD function_start(DWORD64 base, PRUNTIME_FUNCTION entry) {
  for (;;) {
    // `UNWIND_INFO`: version and flags, prologue size, code count, frame register, codes.
    const uint8_t *info = (const uint8_t *)(base + entry->UnwindData);
    if (((info[0] >> 3) & UNW_FLAG_CHAININFO) == 0) {
      return entry->BeginAddress;
    }
    entry = (PRUNTIME_FUNCTION)(info + 4 + 2 * ((info[2] + 1) & ~1));
  }
}

/// Run the next landing pad above `context`'s frame; at the catch point's frame, release the
/// locks and `longjmp` there. With no catch point (the main thread under `panic = "unwind"`)
/// the last frame ends the program. Cranelift's frames have no OS unwind tables: from the first of them
/// `walk_frames` does the rest, and this returns. `shiba_rt_dwarf_frames` alone would not tell:
/// a C program linked with a static library leaves out the object that sets it.
static void unwind_from(CONTEXT *context) {
  for (;;) {
    DWORD64 base;
    PRUNTIME_FUNCTION entry = RtlLookupFunctionEntry(context->Rip, &base, NULL);
    if (entry == NULL) {
      if (context->Rip == 0 && unwind == NULL) {
        shiba_rt_panic_ends();
      }
      if (context->Rip != 0 && !dwarf_frames()) {
        walk_frames();
        return;
      }
      // The catch point was never reached: a frame without unwind tables lies between.
      shiba_rt_panic_cannot_unwind();
    }
    CONTEXT here = *context;
    void *data = NULL;
    DWORD64 establisher;
    PEXCEPTION_ROUTINE handler =
        RtlVirtualUnwind(UNW_FLAG_EHANDLER | UNW_FLAG_UHANDLER, base, here.Rip, entry, context,
                         &data, &establisher, NULL);
    // Now its caller's: the stack pointer there is above the whole frame.
    if (unwind != NULL && context->Rsp > unwind_bound) {
      cleanup_running = 0;
      shiba_rt_thread_unwind();
    }
    if ((void *)handler != (void *)__gcc_personality_v0) {
      continue;
    }
    DWORD64 start = base + function_start(base, entry);
    uint64_t pad = find_pad(data, here.Rip - start);
    if (pad != 0) {
      // The pad takes the exception in `rax` and a selector in `rdx`, and only hands them
      // to `_Unwind_Resume`.
      here.Rip = start + pad;
      here.Rax = 0;
      here.Rdx = 0;
      RtlRestoreContext(&here, NULL);
    }
  }
}

/// A landing pad is done: on to the next.
_Noreturn void _Unwind_Resume(void *exception) {
  (void)exception;
  CONTEXT context;
  RtlCaptureContext(&context);
  unwind_from(&context);
  // Cranelift frames were above, and are done.
  if (unwind == NULL) {
    shiba_rt_panic_ends();
  }
  cleanup_running = 0;
  shiba_rt_thread_unwind();
  abort();
}

/// Unwind the frames from the panic up to the catch point. Returns after Cranelift's.
static void forced_unwind(void) {
  CONTEXT context;
  RtlCaptureContext(&context);
  unwind_from(&context);
}
#else

/// "SHBAPANC": the forced unwind's exception class.
#define SHIBA_EXCEPTION_CLASS 0x5348424150414e43ull

static void exception_free(_Unwind_Reason_Code reason,
                           struct _Unwind_Exception *exception) {
  (void)reason;
  free(exception);
}

/// Called before each frame's landing pads run: at the catch point's frame,
/// end the unwind there (release the locks, `longjmp`); past the last frame
/// with no catch point (the main thread under `panic = "unwind"`), end the
/// program.
static _Unwind_Reason_Code unwind_stop(int version, _Unwind_Action actions,
                                       _Unwind_Exception_Class kind,
                                       struct _Unwind_Exception *exception,
                                       struct _Unwind_Context *context,
                                       void *parameter) {
  (void)version;
  (void)kind;
  (void)parameter;
  if (unwind != NULL && (actions & _UA_END_OF_STACK) == 0 &&
      _Unwind_GetCFA(context) > unwind_bound) {
    free(exception);
    cleanup_running = 0;
    shiba_rt_thread_unwind();
  }
  if (actions & _UA_END_OF_STACK) {
    if (unwind != NULL) {
      // The catch point was never reached: a frame without unwind tables
      // (foreign code) lies between.
      shiba_rt_panic_cannot_unwind();
    }
    shiba_rt_panic_ends();
  }
  return _URC_NO_REASON;
}

/// Unwind the LLVM frames from the panic up to the catch point, running
/// their landing pads. Returns only when the unwinder could not start.
static void forced_unwind(void) {
  struct _Unwind_Exception *exception = calloc(1, sizeof *exception);
  if (exception == NULL) {
    abort();
  }
  exception->exception_class = SHIBA_EXCEPTION_CLASS;
  exception->exception_cleanup = exception_free;
  _Unwind_ForcedUnwind(exception, unwind_stop, NULL);
  // Not reached when the unwind ran: it ends at the catch point or the program.
  free(exception);
  shiba_rt_panic_cannot_unwind();
}
#endif

// The guard range and signal stack (rt.c).
extern void shiba_rt_overflow_thread_start(void);
extern void shiba_rt_overflow_thread_end(void);

static void *trampoline(void *raw) {
  shiba_thread *t = raw;
  jmp_buf env;
  volatile char here = 0;
  current = t;
  vc_start(t);
  shiba_rt_overflow_thread_start();
  if (setjmp(env) == 0) {
    unwind = &env;
    unwind_bound = (uintptr_t)&here;
    unwind_fp = (uintptr_t)__builtin_frame_address(0);
    t->start(t->arg);
  } else {
    t->panicked = 1;
  }
  unwind = NULL;
  current = NULL;
  // The text of the last panic a `catch` took.
  free(caught_code);
  free(caught_message);
  caught_code = NULL;
  caught_message = NULL;
  free(held);
  held = NULL;
  held_len = held_cap = 0;
  shiba_rt_small_release();
  shiba_rt_overflow_thread_end();
  vc_exit(t);
  __atomic_store_n(&t->finished, 1, __ATOMIC_SEQ_CST);
  drop_ref(t);
  return NULL;
}

/// Run `call(arg)` under a catch point; 1 when it panicked. Each catch saves
/// and clears `cleanup_running`, so a `catch_unwind` inside a drop
/// that runs during an unwind catches a new panic, as Rust's does; only a
/// panic escaping the drop aborts.
static __attribute__((noinline)) int catch_point(void (*call)(void *), void *arg,
                                               int catches) {
  jmp_buf env;
  // Its address bounds the frames a forced unwind runs (`unwind_stop`).
  volatile char here = 0;
  jmp_buf *outer = unwind;
  uintptr_t outer_bound = unwind_bound;
  int outer_catches = unwind_catches;
  int outer_running = cleanup_running;
  int outer_cancelling = cancelling;
  size_t outer_cleanup_held = cleanup_held;
  uintptr_t outer_fp = unwind_fp;
  size_t outer_held = held_floor;
  char *outer_code = raised_code;
  char *outer_message = raised_message;
  size_t outer_len = raised_len;
  // `volatile`: read after `longjmp`.
  volatile int panicked = 0;
  held_floor = held_len;
  cleanup_running = 0;
  cancelling = 0;
  raised_code = NULL;
  raised_message = NULL;
  if (setjmp(env) == 0) {
    unwind = &env;
    unwind_bound = (uintptr_t)&here;
    unwind_fp = (uintptr_t)__builtin_frame_address(0);
    unwind_catches = catches;
    call(arg);
  } else {
    panicked = 1;
    caught_cancel = cancelling;
    if (catches) {
      free(caught_code);
      free(caught_message);
      caught_code = raised_code;
      caught_message = raised_message;
      caught_len = raised_len;
    }
  }
  raised_code = outer_code;
  raised_message = outer_message;
  raised_len = outer_len;
  unwind = outer;
  unwind_bound = outer_bound;
  unwind_catches = outer_catches;
  cleanup_running = outer_running;
  cancelling = outer_cancelling;
  cleanup_held = outer_cleanup_held;
  unwind_fp = outer_fp;
  held_floor = outer_held;
  return panicked;
}

/// Run `call(arg)`; 1 when it panicked, which on a spawned thread ends only
/// the call: its frames' drops ran and the locks it took are released and
/// poisoned. On the main thread a panic still ends the process. For `std`'s
/// own worker loops, not a language feature.
int shiba_rt_thread_contain(void (*call)(void *), void *arg) {
  if (current == NULL) {
    call(arg);
    return 0;
  }
  return catch_point(call, arg, 0);
}

/// Run `call(arg)`; 1 when it panicked, on any thread. The panic's
/// frames are abandoned once their drops ran, and the locks they took are
/// released and poisoned. `shiba_rt_caught` then has the panic's text.
int shiba_rt_catch(void (*call)(void *), void *arg) {
  return catch_point(call, arg, 1);
}

/// The last caught panic on this thread: its code (`code_len` bytes) is
/// returned, its message is at `*message`.
const char *shiba_rt_caught(size_t *code_len, size_t *message_len) {
  *code_len = caught_code == NULL ? 0 : strlen(caught_code);
  *message_len = caught_message == NULL ? 0 : caught_len;
  return caught_code == NULL ? "" : caught_code;
}

/// Whether the last unwind caught on this thread was a cancel.
int32_t shiba_rt_caught_cancel(void) { return caught_cancel; }

/// The last caught panic's message on this thread.
const char *shiba_rt_caught_message(void) {
  return caught_message == NULL ? "" : caught_message;
}

/// Start `start(arg)` on a new thread with a stack of `stack` bytes. Stores
/// the handle in `*out`; returns 0, or the error number.
int shiba_rt_thread_spawn_sized(void (*start)(void *), void *arg, size_t stack,
                                void **out) {
  shiba_thread *t = calloc(1, sizeof *t);
  if (t == NULL) {
    return ENOMEM;
  }
  t->start = start;
  t->arg = arg;
  t->refs = 2;
  shiba_rt_threaded = 1;
  vc_spawned(t, 1);
  pthread_attr_t attr;
  pthread_attr_init(&attr);
  int failed = pthread_attr_setstacksize(&attr, stack);
  if (failed == 0) {
    failed = pthread_create(&t->tid, &attr, trampoline, t);
  }
  pthread_attr_destroy(&attr);
  if (failed != 0) {
    vc_spawned(t, -1);
    free(t);
    return failed;
  }
  *out = t;
  return 0;
}

/// `shiba_rt_thread_spawn_sized` with an 8 MiB stack.
int shiba_rt_thread_spawn(void (*start)(void *), void *arg, void **out) {
  return shiba_rt_thread_spawn_sized(start, arg, (size_t)8 << 20, out);
}
#endif

/// Name the calling thread for debuggers and `ps`. Linux keeps 15 bytes.
/// Does nothing where the system has no call for it.
void shiba_rt_thread_set_name(const char *name) {
#if defined(__linux__)
  prctl(PR_SET_NAME, name, 0, 0, 0);
#elif defined(__APPLE__)
  pthread_setname_np(name);
#else
  (void)name;
#endif
}

/// Wait for the thread; 1 when it panicked.
int shiba_rt_thread_join(void *raw) {
  shiba_thread *t = raw;
  if (VC_ON()) {
    vc_join(t);
  }
  pthread_join(t->tid, NULL);
  t->joined = 1;
  return t->panicked;
}

/// This spawned thread's handle, whose slot holds the text of a panic
/// `shiba_rt_thread_contain` caught; NULL on the main thread.
void *shiba_rt_thread_current(void) {
#ifdef __wasi__
  return NULL;
#else
  return current;
#endif
}

/// The panic code (NUL-terminated) and message of a joined thread.
const char *shiba_rt_thread_panic_code(void *raw) {
  shiba_thread *t = raw;
  return t->code == NULL ? "" : t->code;
}

const char *shiba_rt_thread_panic_message(void *raw, size_t *len) {
  shiba_thread *t = raw;
  *len = t->message == NULL ? 0 : t->message_len;
  return t->message == NULL ? "" : t->message;
}

int shiba_rt_thread_finished(void *raw) {
  shiba_thread *t = raw;
  return __atomic_load_n(&t->finished, __ATOMIC_SEQ_CST);
}

/// Give up the handle, detaching the thread if it was never joined.
void shiba_rt_thread_release(void *raw) {
  shiba_thread *t = raw;
  if (!t->joined) {
    pthread_detach(t->tid);
  }
  drop_ref(t);
}

static void os_sleep(uint64_t nanos) {
  struct timespec left;
  left.tv_sec = (time_t)(nanos / 1000000000u);
  left.tv_nsec = (long)(nanos % 1000000000u);
  while (nanosleep(&left, &left) != 0 && errno == EINTR) {
  }
}

void shiba_rt_thread_sleep(uint64_t nanos) {
  if (VC_ON() && vc_sleep(nanos)) {
    return;
  }
  os_sleep(nanos);
}

/// Sleep by the OS clock even while paused (polling a child, say).
void shiba_rt_thread_sleep_real(uint64_t nanos) {
  uint64_t io = shiba_rt_io_begin();
  os_sleep(nanos);
  shiba_rt_io_end(io);
}

void shiba_rt_thread_yield(void) { sched_yield(); }

/// How deep this thread is in `std::panic`'s hook trampoline.
static __thread int hook_depth = 0;

/// The hook trampoline entering (1) or leaving (-1) a hook.
void shiba_rt_hook_running(int32_t delta) { hook_depth += delta; }

/// Whether this thread is panicking: running the panic hook or dropping its
/// frames' values (Rust's `thread::panicking`).
int32_t shiba_rt_panicking(void) {
  return hook_depth > 0 || (cleanup_running != 0 && !cancelling);
}

/// Whether this thread is dropping what a cancelled call held.
int32_t shiba_rt_cancelling(void) { return cleanup_running && cancelling; }

/// The number of CPUs the process may use, at least 1.
size_t shiba_rt_thread_parallelism(void) {
#ifdef __wasi__
  return 1;
#elif defined(_WIN32)
  DWORD count = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
  return count < 1 ? 1 : (size_t)count;
#else
  long count = sysconf(_SC_NPROCESSORS_ONLN);
  return count < 1 ? 1 : (size_t)count;
#endif
}

// ---- virtual clock -------------------------------------------------
//
// `std::time::testing::pause` makes the monotonic clock virtual: `now` moves
// only by `advance` or auto-advance, and sleeps and timed condvar waits wait
// on it (a deadline in `vc_head`), not on the OS. Waits on sockets, pipes and
// children keep their OS timeouts.
//
// Every live shiba thread (`vc_live`) is in one state:
//   timed    a virtual sleep or timed condvar wait
//   idle     an untimed condvar wait or a `join`: only another thread wakes it
//   blocked  in I/O, on a contended lock, a `Once` or a real sleep
//   unknown  alive at `pause` and not seen since
//   running  the rest
// A spawned child still running counts as blocked: a thread polling it
// with `try_wait` and `sleep` is waiting on real work, not idle.
// Auto-advance: none running and none blocked or unknown -> jump to the
// earliest deadline. None running but some blocked or unknown -> the earliest
// deadline waits its span out in real time, then fires (never earlier than
// the OS clock would, so I/O cannot be timed out early, nor hang). Any
// running -> time stands still. A notify or a thread's exit moves its waiter
// out of idle at once, so a woken thread not yet scheduled counts as running.

enum { VC_REAL, VC_PAUSED, VC_RESUMED };
enum { VC_WAITING, VC_NOTIFIED, VC_TIME, VC_ENDED };

uint64_t shiba_rt_vc_now = 0;
uint64_t shiba_rt_vc_offset = 0;

typedef struct vc_node {
  struct vc_node *prev;
  struct vc_node *next;
  void *key; // the condvar's slot; NULL for a sleep
  uint64_t deadline; // UINT64_MAX: untimed
  int fired;
  int by_advance;
  int real; // waiting out its span in real time
  pthread_cond_t cv;
} vc_node;

static pthread_mutex_t vc_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t vc_settled = PTHREAD_COND_INITIALIZER;
static pthread_cond_t vc_joined; // timed: `cond_init` at the first pause
static int vc_ready = 0;
static vc_node *vc_head = NULL;
static vc_node *vc_tail = NULL;
static uint64_t vc_epoch = 0;
static int64_t vc_live = 1;
static int64_t vc_timed, vc_idle, vc_blocked, vc_unknown;
/// Threads `advance` woke that have not blocked again.
static int64_t vc_pending;
static __thread uint64_t vc_seen = 0;
static __thread uint64_t vc_owes = 0;

static uint64_t os_mono(void) {
  struct timespec now;
  clock_gettime(CLOCK_MONOTONIC, &now);
  return (uint64_t)now.tv_sec * 1000000000ull + (uint64_t)now.tv_nsec;
}

static int vc_paused(void) {
  return __atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED) == VC_PAUSED;
}

static uint64_t vc_now(void) {
  return __atomic_load_n(&shiba_rt_vc_now, __ATOMIC_RELAXED);
}

static uint64_t vc_after(uint64_t nanos) {
  uint64_t now = vc_now();
  return nanos >= UINT64_MAX - 1 - now ? UINT64_MAX - 1 : now + nanos;
}

/// The calling thread is blocking: it is no longer unknown, and an
/// `advance` that woke it may return.
static void vc_see(void) {
  if (vc_seen != vc_epoch) {
    vc_seen = vc_epoch;
    if (vc_unknown > 0) {
      vc_unknown--;
    }
  }
  if (vc_owes != 0 && vc_owes == vc_epoch) {
    vc_owes = 0;
    if (vc_pending > 0 && --vc_pending == 0) {
      pthread_cond_broadcast(&vc_settled);
    }
  }
}

#if !defined(__wasi__) && !defined(_WIN32)
/// Children spawned and not yet seen to exit; `vc_lock` held.
static pid_t *vc_kids = NULL;
static size_t vc_nkids = 0;
static size_t vc_capkids = 0;

void shiba_rt_vc_child(int32_t pid) {
  pthread_mutex_lock(&vc_lock);
  if (vc_nkids == vc_capkids) {
    size_t cap = vc_capkids == 0 ? 8 : vc_capkids * 2;
    pid_t *grown = realloc(vc_kids, cap * sizeof *grown);
    if (grown == NULL) {
      pthread_mutex_unlock(&vc_lock);
      return;
    }
    vc_kids = grown;
    vc_capkids = cap;
  }
  vc_kids[vc_nkids++] = (pid_t)pid;
  pthread_mutex_unlock(&vc_lock);
}

/// Children still running: exited (peeked, not reaped) and reaped ones drop.
static int64_t vc_kids_live(void) {
  size_t keep = 0;
  for (size_t i = 0; i < vc_nkids; i++) {
    siginfo_t info;
    info.si_pid = 0;
    if (waitid(P_PID, (id_t)vc_kids[i], &info, WEXITED | WNOHANG | WNOWAIT) ==
            0 &&
        info.si_pid == 0) {
      vc_kids[keep++] = vc_kids[i];
    }
  }
  vc_nkids = keep;
  return (int64_t)keep;
}
#else
static size_t vc_nkids = 0;
void shiba_rt_vc_child(int32_t pid) { (void)pid; }
static int64_t vc_kids_live(void) { return 0; }
#endif

/// Threads in I/O, unknown ones and running children: real work outside the
/// clock.
static int64_t vc_outside(void) {
  return vc_blocked + vc_unknown + vc_kids_live();
}

static int64_t vc_running(void) {
  return __atomic_load_n(&vc_live, __ATOMIC_SEQ_CST) - vc_timed - vc_idle -
         vc_blocked - vc_unknown;
}

/// Nothing runs, but something may yet: deadlines wait in real time.
static int vc_fallback(void) {
  int64_t running = vc_running();
  return running < 0 || (running == 0 && vc_outside() > 0);
}

static void vc_fire_due(int by_advance) {
  uint64_t now = vc_now();
  for (vc_node *n = vc_head; n != NULL; n = n->next) {
    if (n->fired == VC_WAITING && n->deadline != UINT64_MAX &&
        n->deadline <= now) {
      n->fired = VC_TIME;
      n->by_advance = by_advance;
      vc_pending += by_advance;
      vc_timed--;
      pthread_cond_signal(&n->cv);
    }
  }
}

static vc_node *vc_earliest(void) {
  vc_node *best = NULL;
  for (vc_node *n = vc_head; n != NULL; n = n->next) {
    if (n->fired == VC_WAITING && n->deadline != UINT64_MAX &&
        (best == NULL || n->deadline < best->deadline)) {
      best = n;
    }
  }
  return best;
}

static void vc_set_now(uint64_t at) {
  if (at > vc_now()) {
    __atomic_store_n(&shiba_rt_vc_now, at, __ATOMIC_RELAXED);
  }
}

/// Auto-advance after a thread stopped running.
static void vc_kick(void) {
  int64_t running = vc_running();
  if (running > 0) {
    return;
  }
  vc_node *first = vc_earliest();
  if (first == NULL) {
    return;
  }
  if (running == 0 && vc_outside() == 0) {
    vc_set_now(first->deadline);
    vc_fire_due(0);
    return;
  }
  for (vc_node *n = vc_head; n != NULL; n = n->next) {
    if (n->fired == VC_WAITING && n->deadline != UINT64_MAX && !n->real) {
      pthread_cond_signal(&n->cv);
    }
  }
}

static void vc_link(vc_node *n, void *key, uint64_t deadline) {
  n->key = key;
  n->deadline = deadline;
  n->fired = VC_WAITING;
  n->by_advance = 0;
  n->real = 0;
  cond_init(&n->cv);
  n->next = NULL;
  n->prev = vc_tail;
  if (vc_tail != NULL) {
    vc_tail->next = n;
  } else {
    vc_head = n;
  }
  vc_tail = n;
  if (deadline == UINT64_MAX) {
    vc_idle++;
  } else {
    vc_timed++;
  }
  vc_see();
  vc_fire_due(0);
  vc_kick();
}

/// Wait until `n` fires or the clock resumes; `vc_lock` held.
static void vc_block(vc_node *n) {
  uint64_t real_end = 0; // OS time the real wait ends; 0 when not in one
  while (n->fired == VC_WAITING) {
    if (n->deadline != UINT64_MAX && vc_fallback()) {
      uint64_t now = vc_now();
      uint64_t os = os_mono();
      uint64_t end = os + (n->deadline > now ? n->deadline - now : 0);
      if (real_end == 0 || end < real_end) {
        real_end = end;
      }
      uint64_t left = real_end > os ? real_end - os : 0;
      // A running child ends without waking anyone: look again soon.
      if (vc_nkids > 0 && left > 20000000) {
        left = 20000000;
      }
      n->real = 1;
      os_timed_wait(&n->cv, &vc_lock, left);
      n->real = 0;
      if (n->fired == VC_WAITING && os_mono() >= real_end && vc_fallback()) {
        vc_set_now(n->deadline);
        vc_fire_due(0);
      }
    } else {
      if (real_end != 0) {
        real_end = 0;
        vc_kick();
        if (n->fired != VC_WAITING) {
          continue;
        }
      }
      pthread_cond_wait(&n->cv, &vc_lock);
    }
  }
}

static void vc_unlink(vc_node *n) {
  if (n->prev != NULL) {
    n->prev->next = n->next;
  } else {
    vc_head = n->next;
  }
  if (n->next != NULL) {
    n->next->prev = n->prev;
  } else {
    vc_tail = n->prev;
  }
  pthread_cond_destroy(&n->cv);
  if (n->fired == VC_TIME && n->by_advance) {
    vc_owes = vc_epoch;
  }
}

/// 1 when the sleep ran on the virtual clock.
static int vc_sleep(uint64_t nanos) {
  pthread_mutex_lock(&vc_lock);
  if (!vc_paused()) {
    pthread_mutex_unlock(&vc_lock);
    return 0;
  }
  vc_node n;
  vc_link(&n, NULL, vc_after(nanos));
  vc_block(&n);
  vc_unlink(&n);
  int ended = n.fired == VC_ENDED;
  uint64_t deadline = n.deadline;
  pthread_mutex_unlock(&vc_lock);
  if (ended) {
    // Resumed meanwhile: the rest by the OS clock, from where it resumed.
    uint64_t now = os_mono() + __atomic_load_n(&shiba_rt_vc_offset,
                                               __ATOMIC_RELAXED);
    if (deadline > now) {
      os_sleep(deadline - now);
    }
  }
  return 1;
}

/// The paused `shiba_rt_condvar_wait`; -1 when not paused after all.
static int vc_condvar_wait(void *slot, shiba_mutex *m, uint64_t nanos) {
  pthread_mutex_lock(&vc_lock);
  if (!vc_paused()) {
    pthread_mutex_unlock(&vc_lock);
    return -1;
  }
  vc_node n;
  vc_link(&n, slot, nanos == UINT64_MAX ? UINT64_MAX : vc_after(nanos));
  pthread_mutex_unlock(&m->mutex);
  vc_block(&n);
  vc_unlink(&n);
  pthread_mutex_unlock(&vc_lock);
  lock_mutex(&m->mutex);
  // Resumed meanwhile: a spurious wakeup, which every caller loops on.
  return n.fired == VC_TIME;
}

static void vc_notify(void *slot, int all) {
  pthread_mutex_lock(&vc_lock);
  for (vc_node *n = vc_head; n != NULL && vc_paused(); n = n->next) {
    if (n->fired == VC_WAITING && n->key == slot) {
      n->fired = VC_NOTIFIED;
      if (n->deadline == UINT64_MAX) {
        vc_idle--;
      } else {
        vc_timed--;
      }
      pthread_cond_signal(&n->cv);
      if (!all) {
        break;
      }
    }
  }
  pthread_mutex_unlock(&vc_lock);
}

static void vc_spawned(shiba_thread *t, int delta) {
  __atomic_fetch_add(&vc_live, delta, __ATOMIC_SEQ_CST);
  // After the count: a `pause` between the two leaves it unknown, which
  // only slows auto-advance, never hastens it.
  t->vc_epoch = __atomic_load_n(&vc_epoch, __ATOMIC_SEQ_CST);
}

static void vc_start(shiba_thread *t) { vc_seen = t->vc_epoch; }

static void vc_exit(shiba_thread *t) {
  if (vc_paused()) {
    pthread_mutex_lock(&vc_lock);
    if (vc_paused()) {
      vc_see();
      if (t->vc_joining) {
        t->vc_joining = 0;
        vc_idle--;
      }
      __atomic_fetch_sub(&vc_live, 1, __ATOMIC_SEQ_CST);
      __atomic_store_n(&t->finished, 1, __ATOMIC_SEQ_CST);
      pthread_cond_broadcast(&vc_joined);
      vc_kick();
      pthread_mutex_unlock(&vc_lock);
      return;
    }
    pthread_mutex_unlock(&vc_lock);
  }
  __atomic_fetch_sub(&vc_live, 1, __ATOMIC_SEQ_CST);
}

static void vc_join(shiba_thread *t) {
  pthread_mutex_lock(&vc_lock);
  uint64_t epoch = vc_epoch;
  if (vc_paused() && !__atomic_load_n(&t->finished, __ATOMIC_SEQ_CST)) {
    t->vc_joining = 1;
    vc_idle++;
    vc_see();
    vc_kick();
    // Polled too: an exit that read the clock as unpaused does not signal.
    while (t->vc_joining && vc_paused() && vc_epoch == epoch &&
           !__atomic_load_n(&t->finished, __ATOMIC_SEQ_CST)) {
      os_timed_wait(&vc_joined, &vc_lock, 10000000);
    }
    if (t->vc_joining) {
      t->vc_joining = 0;
      if (vc_paused() && vc_epoch == epoch) {
        vc_idle--;
      }
    }
  }
  pthread_mutex_unlock(&vc_lock);
}

uint64_t shiba_rt_io_begin(void) {
  if (!vc_paused()) {
    return 0;
  }
  uint64_t token = 0;
  pthread_mutex_lock(&vc_lock);
  if (vc_paused()) {
    vc_blocked++;
    vc_see();
    vc_kick();
    token = vc_epoch;
  }
  pthread_mutex_unlock(&vc_lock);
  return token;
}

void shiba_rt_io_end(uint64_t token) {
  if (token == 0) {
    return;
  }
  int saved = errno;
  pthread_mutex_lock(&vc_lock);
  if (vc_paused() && vc_epoch == token) {
    vc_blocked--;
  }
  pthread_mutex_unlock(&vc_lock);
  errno = saved;
}

/// Pause the clock: 0, or 1 when it already is, 2 where unsupported.
int shiba_rt_clock_pause(void) {
#ifdef __wasi__
  return 2;
#else
  pthread_mutex_lock(&vc_lock);
  int mode = __atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED);
  if (mode == VC_PAUSED) {
    pthread_mutex_unlock(&vc_lock);
    return 1;
  }
  if (!vc_ready) {
    cond_init(&vc_joined);
    vc_ready = 1;
  }
  uint64_t now = os_mono();
  if (mode == VC_RESUMED) {
    now += __atomic_load_n(&shiba_rt_vc_offset, __ATOMIC_RELAXED);
  }
  __atomic_store_n(&shiba_rt_vc_now, now, __ATOMIC_RELAXED);
  __atomic_store_n(&vc_epoch, vc_epoch + 1, __ATOMIC_SEQ_CST);
  vc_timed = vc_idle = vc_blocked = vc_pending = 0;
  int64_t others = __atomic_load_n(&vc_live, __ATOMIC_SEQ_CST) - 1;
  vc_unknown = others > 0 ? others : 0;
  vc_seen = vc_epoch;
  vc_owes = 0;
  __atomic_store_n(&shiba_rt_vc_mode, VC_PAUSED, __ATOMIC_RELEASE);
  pthread_mutex_unlock(&vc_lock);
  return 0;
#endif
}

/// Resume the OS clock from where the virtual one stands; every virtual
/// wait wakes and goes on by the OS clock.
void shiba_rt_clock_resume(void) {
  pthread_mutex_lock(&vc_lock);
  if (vc_paused()) {
    __atomic_store_n(&shiba_rt_vc_offset, vc_now() - os_mono(),
                     __ATOMIC_RELAXED);
    __atomic_store_n(&shiba_rt_vc_mode, VC_RESUMED, __ATOMIC_RELEASE);
    for (vc_node *n = vc_head; n != NULL; n = n->next) {
      if (n->fired == VC_WAITING) {
        n->fired = VC_ENDED;
        pthread_cond_signal(&n->cv);
      }
    }
    vc_timed = vc_idle = vc_blocked = vc_unknown = vc_pending = 0;
    pthread_cond_broadcast(&vc_settled);
    pthread_cond_broadcast(&vc_joined);
  }
  pthread_mutex_unlock(&vc_lock);
}

/// Move the paused clock by `nanos`, through each deadline on the way:
/// fire the waiters due there and return once each has blocked again or
/// ended. 1 when the clock is not paused.
int shiba_rt_clock_advance(uint64_t nanos) {
  pthread_mutex_lock(&vc_lock);
  if (!vc_paused()) {
    pthread_mutex_unlock(&vc_lock);
    return 1;
  }
  uint64_t epoch = vc_epoch;
  // A thread an `advance` woke that advances again has run its turn.
  if (vc_owes == epoch) {
    vc_owes = 0;
    if (vc_pending > 0 && --vc_pending == 0) {
      pthread_cond_broadcast(&vc_settled);
    }
  }
  uint64_t target = vc_after(nanos);
  for (;;) {
    vc_node *first = vc_earliest();
    uint64_t at = first != NULL && first->deadline <= target ? first->deadline
                                                             : target;
    vc_set_now(at);
    vc_fire_due(1);
    while (vc_pending > 0 && vc_paused() && vc_epoch == epoch) {
      pthread_cond_wait(&vc_settled, &vc_lock);
    }
    if (!vc_paused() || vc_epoch != epoch || at == target) {
      break;
    }
  }
  pthread_mutex_unlock(&vc_lock);
  return 0;
}
