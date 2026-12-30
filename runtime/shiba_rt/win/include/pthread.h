// POSIX threads for the Windows runtime (docs/windows.md), on Win32
// SRW locks, condition variables and one-time initialization.
//
// Only what the runtime uses. Every lock is non-recursive, as the runtime's
// pthread locks are on macOS and Linux. Implemented in `win/pthread.c`.
#ifndef SHIBA_WIN_PTHREAD_H
#define SHIBA_WIN_PTHREAD_H

#include <stddef.h>
#include <stdint.h>
#include <time.h>

#include "shiba_win.h"

typedef struct shiba_win_thread *pthread_t;

typedef struct {
  size_t stack_size;
} pthread_attr_t;

// An SRW lock: `{0}` is unlocked, so a static initializer is all zeros.
typedef struct {
  void *srw;
} pthread_mutex_t;
typedef int pthread_mutexattr_t;
#define PTHREAD_MUTEX_INITIALIZER {0}

// An SRW lock and whether its holder is a writer: `ReleaseSRWLock*` must
// name the mode, and `pthread_rwlock_unlock` does not.
typedef struct {
  void *srw;
  volatile long writer;
} pthread_rwlock_t;
typedef int pthread_rwlockattr_t;
#define PTHREAD_RWLOCK_INITIALIZER {0, 0}

// A condition variable and the clock its absolute deadlines are read on.
typedef struct {
  void *cv;
  int clock;
} pthread_cond_t;
typedef struct {
  int clock;
} pthread_condattr_t;
#define PTHREAD_COND_INITIALIZER {0, 0 /* CLOCK_REALTIME */}

typedef struct {
  void *once;
} pthread_once_t;
#define PTHREAD_ONCE_INIT {0}

typedef unsigned long pthread_key_t;

int pthread_create(pthread_t *thread, const pthread_attr_t *attr,
                   void *(*start)(void *), void *arg);
int pthread_join(pthread_t thread, void **result);
int pthread_detach(pthread_t thread);
pthread_t pthread_self(void);
int pthread_equal(pthread_t a, pthread_t b);

int pthread_attr_init(pthread_attr_t *attr);
int pthread_attr_destroy(pthread_attr_t *attr);
int pthread_attr_setstacksize(pthread_attr_t *attr, size_t size);
int pthread_attr_getstacksize(const pthread_attr_t *attr, size_t *size);

int pthread_mutex_init(pthread_mutex_t *mutex, const pthread_mutexattr_t *attr);
int pthread_mutex_destroy(pthread_mutex_t *mutex);
int pthread_mutex_lock(pthread_mutex_t *mutex);
int pthread_mutex_trylock(pthread_mutex_t *mutex);
int pthread_mutex_unlock(pthread_mutex_t *mutex);

int pthread_rwlock_init(pthread_rwlock_t *lock, const pthread_rwlockattr_t *attr);
int pthread_rwlock_destroy(pthread_rwlock_t *lock);
int pthread_rwlock_rdlock(pthread_rwlock_t *lock);
int pthread_rwlock_wrlock(pthread_rwlock_t *lock);
int pthread_rwlock_tryrdlock(pthread_rwlock_t *lock);
int pthread_rwlock_trywrlock(pthread_rwlock_t *lock);
int pthread_rwlock_unlock(pthread_rwlock_t *lock);

int pthread_condattr_init(pthread_condattr_t *attr);
int pthread_condattr_destroy(pthread_condattr_t *attr);
int pthread_condattr_setclock(pthread_condattr_t *attr, int clock);
int pthread_cond_init(pthread_cond_t *cond, const pthread_condattr_t *attr);
int pthread_cond_destroy(pthread_cond_t *cond);
int pthread_cond_wait(pthread_cond_t *cond, pthread_mutex_t *mutex);
int pthread_cond_timedwait(pthread_cond_t *cond, pthread_mutex_t *mutex,
                           const struct timespec *deadline);
int pthread_cond_signal(pthread_cond_t *cond);
int pthread_cond_broadcast(pthread_cond_t *cond);

int pthread_once(pthread_once_t *once, void (*init)(void));

int pthread_key_create(pthread_key_t *key, void (*end)(void *));
int pthread_setspecific(pthread_key_t key, const void *value);
void *pthread_getspecific(pthread_key_t key);

#endif
