// POSIX threads, clocks and sleeping on Win32 (docs/windows.md).
// Declarations: win/include/pthread.h, time.h and sched.h.

#define WIN32_LEAN_AND_MEAN
#include <limits.h>
#include <windows.h>
#include <process.h>

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdlib.h>
#include <time.h>

// ---- threads ----------------------------------------------------------------

// A thread `pthread_create` started, or one met first by `pthread_self`.
// Freed by whichever of the thread's end and `pthread_join`/`detach` comes
// last (`refs` starts at 2); a thread met by `pthread_self` is never freed.
struct shiba_win_thread {
  HANDLE handle;
  DWORD id;
  void *(*start)(void *);
  void *arg;
  void *result;
  volatile LONG refs;
};

static __declspec(thread) struct shiba_win_thread *current = NULL;

static void release(struct shiba_win_thread *t) {
  if (InterlockedDecrement(&t->refs) == 0) {
    if (t->handle != NULL) {
      CloseHandle(t->handle);
    }
    free(t);
  }
}

static unsigned __stdcall trampoline(void *raw) {
  struct shiba_win_thread *t = raw;
  current = t;
  t->result = t->start(t->arg);
  release(t);
  return 0;
}

int pthread_create(pthread_t *thread, const pthread_attr_t *attr,
                   void *(*start)(void *), void *arg) {
  struct shiba_win_thread *t = calloc(1, sizeof *t);
  if (t == NULL) {
    return EAGAIN;
  }
  t->start = start;
  t->arg = arg;
  t->refs = 2;
  size_t stack = attr != NULL ? attr->stack_size : 0;
  unsigned id = 0;
  // Reserve, not commit, the stack: what pthreads does with a stack size.
  uintptr_t handle = _beginthreadex(NULL, (unsigned)stack, trampoline, t,
                                    CREATE_SUSPENDED | STACK_SIZE_PARAM_IS_A_RESERVATION, &id);
  if (handle == 0) {
    free(t);
    return EAGAIN;
  }
  t->handle = (HANDLE)handle;
  t->id = id;
  *thread = t;
  ResumeThread(t->handle);
  return 0;
}

int pthread_join(pthread_t thread, void **result) {
  if (thread == NULL || thread->handle == NULL) {
    return ESRCH;
  }
  if (thread->id == GetCurrentThreadId()) {
    return EDEADLK;
  }
  WaitForSingleObject(thread->handle, INFINITE);
  if (result != NULL) {
    *result = thread->result;
  }
  release(thread);
  return 0;
}

int pthread_detach(pthread_t thread) {
  if (thread == NULL || thread->handle == NULL) {
    return ESRCH;
  }
  release(thread);
  return 0;
}

pthread_t pthread_self(void) {
  if (current == NULL) {
    struct shiba_win_thread *t = calloc(1, sizeof *t);
    if (t == NULL) {
      abort();
    }
    t->id = GetCurrentThreadId();
    t->refs = 1;
    current = t;
  }
  return current;
}

int pthread_equal(pthread_t a, pthread_t b) {
  return a != NULL && b != NULL && a->id == b->id;
}

int pthread_attr_init(pthread_attr_t *attr) {
  attr->stack_size = 0;
  return 0;
}

int pthread_attr_destroy(pthread_attr_t *attr) {
  (void)attr;
  return 0;
}

int pthread_attr_setstacksize(pthread_attr_t *attr, size_t size) {
  // `_beginthreadex` takes 32 bits.
  if (size > UINT_MAX) {
    return EINVAL;
  }
  attr->stack_size = size;
  return 0;
}

int pthread_attr_getstacksize(const pthread_attr_t *attr, size_t *size) {
  *size = attr->stack_size;
  return 0;
}

// ---- mutexes and read-write locks -------------------------------------------

#define SRW(lock) ((PSRWLOCK)&(lock)->srw)

int pthread_mutex_init(pthread_mutex_t *mutex, const pthread_mutexattr_t *attr) {
  (void)attr;
  InitializeSRWLock(SRW(mutex));
  return 0;
}

int pthread_mutex_destroy(pthread_mutex_t *mutex) {
  (void)mutex;
  return 0;
}

int pthread_mutex_lock(pthread_mutex_t *mutex) {
  AcquireSRWLockExclusive(SRW(mutex));
  return 0;
}

int pthread_mutex_trylock(pthread_mutex_t *mutex) {
  return TryAcquireSRWLockExclusive(SRW(mutex)) ? 0 : EBUSY;
}

int pthread_mutex_unlock(pthread_mutex_t *mutex) {
  ReleaseSRWLockExclusive(SRW(mutex));
  return 0;
}

int pthread_rwlock_init(pthread_rwlock_t *lock, const pthread_rwlockattr_t *attr) {
  (void)attr;
  InitializeSRWLock(SRW(lock));
  lock->writer = 0;
  return 0;
}

int pthread_rwlock_destroy(pthread_rwlock_t *lock) {
  (void)lock;
  return 0;
}

int pthread_rwlock_rdlock(pthread_rwlock_t *lock) {
  AcquireSRWLockShared(SRW(lock));
  return 0;
}

int pthread_rwlock_wrlock(pthread_rwlock_t *lock) {
  AcquireSRWLockExclusive(SRW(lock));
  lock->writer = 1;
  return 0;
}

int pthread_rwlock_tryrdlock(pthread_rwlock_t *lock) {
  return TryAcquireSRWLockShared(SRW(lock)) ? 0 : EBUSY;
}

int pthread_rwlock_trywrlock(pthread_rwlock_t *lock) {
  if (!TryAcquireSRWLockExclusive(SRW(lock))) {
    return EBUSY;
  }
  lock->writer = 1;
  return 0;
}

int pthread_rwlock_unlock(pthread_rwlock_t *lock) {
  // Only the writer can see `writer` set: no reader holds the lock with it.
  if (lock->writer) {
    lock->writer = 0;
    ReleaseSRWLockExclusive(SRW(lock));
  } else {
    ReleaseSRWLockShared(SRW(lock));
  }
  return 0;
}

// ---- condition variables ----------------------------------------------------

#define CV(cond) ((PCONDITION_VARIABLE)&(cond)->cv)

int pthread_condattr_init(pthread_condattr_t *attr) {
  attr->clock = CLOCK_REALTIME;
  return 0;
}

int pthread_condattr_destroy(pthread_condattr_t *attr) {
  (void)attr;
  return 0;
}

int pthread_condattr_setclock(pthread_condattr_t *attr, int clock) {
  if (clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC) {
    return EINVAL;
  }
  attr->clock = clock;
  return 0;
}

int pthread_cond_init(pthread_cond_t *cond, const pthread_condattr_t *attr) {
  InitializeConditionVariable(CV(cond));
  cond->clock = attr != NULL ? attr->clock : CLOCK_REALTIME;
  return 0;
}

int pthread_cond_destroy(pthread_cond_t *cond) {
  (void)cond;
  return 0;
}

int pthread_cond_wait(pthread_cond_t *cond, pthread_mutex_t *mutex) {
  SleepConditionVariableSRW(CV(cond), SRW(mutex), INFINITE, 0);
  return 0;
}

int pthread_cond_timedwait(pthread_cond_t *cond, pthread_mutex_t *mutex,
                           const struct timespec *deadline) {
  struct timespec now;
  clock_gettime(cond->clock, &now);
  int64_t ns = (int64_t)(deadline->tv_sec - now.tv_sec) * 1000000000 +
               (deadline->tv_nsec - now.tv_nsec);
  if (ns <= 0) {
    return ETIMEDOUT;
  }
  // Round up, so a wakeup is never before the deadline; INFINITE is reserved.
  int64_t ms = (ns + 999999) / 1000000;
  DWORD wait = ms >= (int64_t)INFINITE ? INFINITE - 1 : (DWORD)ms;
  if (!SleepConditionVariableSRW(CV(cond), SRW(mutex), wait, 0)) {
    return GetLastError() == ERROR_TIMEOUT ? ETIMEDOUT : EINVAL;
  }
  return 0;
}

int pthread_cond_signal(pthread_cond_t *cond) {
  WakeConditionVariable(CV(cond));
  return 0;
}

int pthread_cond_broadcast(pthread_cond_t *cond) {
  WakeAllConditionVariable(CV(cond));
  return 0;
}

// ---- once ---------------------------------------------------------------------

static BOOL CALLBACK run_once(PINIT_ONCE once, PVOID init, PVOID *context) {
  (void)once;
  (void)context;
  ((void (*)(void))init)();
  return TRUE;
}

int pthread_once(pthread_once_t *once, void (*init)(void)) {
  InitOnceExecuteOnce((PINIT_ONCE)&once->once, run_once, (PVOID)init, NULL);
  return 0;
}

// Fiber-local storage calls `end` at a thread's end, for a value that is not
// NULL; without fibers it is the thread's. x64 has one calling convention.
int pthread_key_create(pthread_key_t *key, void (*end)(void *)) {
  DWORD index = FlsAlloc((PFLS_CALLBACK_FUNCTION)end);
  if (index == FLS_OUT_OF_INDEXES) {
    return EAGAIN;
  }
  *key = index;
  return 0;
}

int pthread_setspecific(pthread_key_t key, const void *value) {
  return FlsSetValue(key, (void *)value) ? 0 : ENOMEM;
}

void *pthread_getspecific(pthread_key_t key) { return FlsGetValue(key); }

// ---- scheduling, clocks, sleeping --------------------------------------------

int sched_yield(void) {
  SwitchToThread();
  return 0;
}

// 100 ns ticks between 1601-01-01 (FILETIME) and 1970-01-01.
#define UNIX_EPOCH_TICKS 116444736000000000ULL

static void from_ticks(uint64_t ticks, struct timespec *out) {
  out->tv_sec = (time_t)(ticks / 10000000);
  out->tv_nsec = (long)(ticks % 10000000) * 100;
}

static uint64_t filetime(FILETIME t) {
  return ((uint64_t)t.dwHighDateTime << 32) | t.dwLowDateTime;
}

int clock_gettime(clockid_t clock, struct timespec *now) {
  switch (clock) {
  case CLOCK_REALTIME: {
    FILETIME t;
    GetSystemTimePreciseAsFileTime(&t);
    from_ticks(filetime(t) - UNIX_EPOCH_TICKS, now);
    return 0;
  }
  case CLOCK_MONOTONIC: {
    static LARGE_INTEGER frequency;
    if (frequency.QuadPart == 0) {
      QueryPerformanceFrequency(&frequency);
    }
    LARGE_INTEGER count;
    QueryPerformanceCounter(&count);
    uint64_t f = (uint64_t)frequency.QuadPart;
    uint64_t c = (uint64_t)count.QuadPart;
    now->tv_sec = (time_t)(c / f);
    now->tv_nsec = (long)((c % f) * 1000000000 / f);
    return 0;
  }
  case CLOCK_PROCESS_CPUTIME_ID:
  case CLOCK_THREAD_CPUTIME_ID: {
    FILETIME created, exited, kernel, user;
    BOOL ok = clock == CLOCK_PROCESS_CPUTIME_ID
                  ? GetProcessTimes(GetCurrentProcess(), &created, &exited, &kernel, &user)
                  : GetThreadTimes(GetCurrentThread(), &created, &exited, &kernel, &user);
    if (!ok) {
      return shiba_win_fail();
    }
    from_ticks(filetime(kernel) + filetime(user), now);
    return 0;
  }
  default:
    errno = EINVAL;
    return -1;
  }
}

int clock_getres(clockid_t clock, struct timespec *res) {
  if (clock == CLOCK_MONOTONIC) {
    LARGE_INTEGER frequency;
    QueryPerformanceFrequency(&frequency);
    res->tv_sec = 0;
    res->tv_nsec = (long)(1000000000 / frequency.QuadPart);
    if (res->tv_nsec == 0) {
      res->tv_nsec = 1;
    }
    return 0;
  }
  res->tv_sec = 0;
  res->tv_nsec = 100;
  return 0;
}

int nanosleep(const struct timespec *span, struct timespec *left) {
  if (span->tv_sec < 0 || span->tv_nsec < 0 || span->tv_nsec >= 1000000000) {
    errno = EINVAL;
    return -1;
  }
  // A high-resolution timer sleeps to ~0.5 ms, where `Sleep` rounds to the
  // 15.6 ms tick; negative due times are relative, in 100 ns units.
  HANDLE timer = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                        TIMER_ALL_ACCESS);
  int64_t ticks = (int64_t)span->tv_sec * 10000000 + (span->tv_nsec + 99) / 100;
  if (timer != NULL) {
    LARGE_INTEGER due;
    due.QuadPart = -ticks;
    if (SetWaitableTimer(timer, &due, 0, NULL, NULL, FALSE)) {
      WaitForSingleObject(timer, INFINITE);
      CloseHandle(timer);
      goto done;
    }
    CloseHandle(timer);
  }
  Sleep((DWORD)((ticks + 9999) / 10000));
done:
  if (left != NULL) {
    left->tv_sec = 0;
    left->tv_nsec = 0;
  }
  return 0;
}

struct tm *localtime_r(const time_t *when, struct tm *out) {
  return localtime_s(out, when) == 0 ? out : NULL;
}

struct tm *gmtime_r(const time_t *when, struct tm *out) {
  return gmtime_s(out, when) == 0 ? out : NULL;
}
