// A lock whose guard was leaked may be freed just when a panic in the guard's thread releases it:
// the release counts itself while it uses a lock, and whoever frees one waits for it. This program
// includes the runtime's `thread.c`, to hold the one or the other up.
#include <pthread.h>
#include <stdlib.h>

/// These check, while a panic releases locks, that it counts itself.
static int checked_lock(pthread_mutex_t *mutex);
static int checked_unlock(pthread_mutex_t *mutex);
static int checked_rwlock_unlock(pthread_rwlock_t *lock);
/// Notes that the memory is freed.
static void noted_free(void *memory);

// On Windows these are macros already.
#pragma push_macro("pthread_mutex_lock")
#pragma push_macro("pthread_mutex_unlock")
#pragma push_macro("pthread_rwlock_unlock")
#undef pthread_mutex_lock
#undef pthread_mutex_unlock
#undef pthread_rwlock_unlock
#define pthread_mutex_lock checked_lock
#define pthread_mutex_unlock checked_unlock
#define pthread_rwlock_unlock checked_rwlock_unlock
#define free noted_free
#include "../../../runtime/shiba_rt/thread.c"
#undef free
#pragma pop_macro("pthread_mutex_lock")
#pragma pop_macro("pthread_mutex_unlock")
#pragma pop_macro("pthread_rwlock_unlock")

#define CHECK(what) \
  do { \
    if (!(what)) { \
      fprintf(stderr, "line %d: %s\n", __LINE__, #what); \
      exit(1); \
    } \
  } while (0)

/// Whether a panic releases locks now, and how many of the calls above it has made.
static int panicking, uses;

static void used(void) {
  if (panicking) {
    CHECK(__atomic_load_n(&releasing, __ATOMIC_SEQ_CST) == 1);
    uses++;
  }
}

static int checked_lock(pthread_mutex_t *mutex) {
  used();
  return pthread_mutex_lock(mutex);
}

static int checked_unlock(pthread_mutex_t *mutex) {
  used();
  return pthread_mutex_unlock(mutex);
}

static int checked_rwlock_unlock(pthread_rwlock_t *lock) {
  used();
  return pthread_rwlock_unlock(lock);
}

static int entered, freed;

static void noted_free(void *memory) {
  free(memory);
  __atomic_store_n(&freed, 1, __ATOMIC_SEQ_CST);
}

/// A panic releases what this thread holds, and nothing is left held or counted.
static void release_all(void) {
  panicking = 1;
  uses = 0;
  shiba_rt_locks_release();
  panicking = 0;
  CHECK(uses > 0);
  CHECK(releasing == 0);
}

static void *frees_mutex(void *lock) {
  __atomic_store_n(&entered, 1, __ATOMIC_SEQ_CST);
  shiba_rt_mutex_free(lock);
  return NULL;
}

static void *frees_rwlock(void *lock) {
  __atomic_store_n(&entered, 1, __ATOMIC_SEQ_CST);
  shiba_rt_rwlock_free(lock);
  return NULL;
}

/// `frees` waits as long as a release is counted, and no longer.
static void waits(void *(*frees)(void *), void *lock) {
  entered = 0;
  freed = 0;
  releasing = 1;
  pthread_t other;
  CHECK(pthread_create(&other, NULL, frees, lock) == 0);
  while (__atomic_load_n(&entered, __ATOMIC_SEQ_CST) == 0) {
    sched_yield();
  }
  shiba_rt_thread_sleep(50000000);
  CHECK(__atomic_load_n(&freed, __ATOMIC_SEQ_CST) == 0);
  __atomic_store_n(&releasing, 0, __ATOMIC_SEQ_CST);
  CHECK(pthread_join(other, NULL) == 0);
  CHECK(freed == 1);
}

int main(void) {
  void *mutex = shiba_rt_mutex_new();
  CHECK(shiba_rt_mutex_lock(&mutex) == 0);
  release_all();
  waits(frees_mutex, mutex);
  for (int writes = 0; writes < 2; writes++) {
    void *lock = shiba_rt_rwlock_new();
    CHECK(shiba_rt_rwlock_lock(&lock, writes, 0) == 0);
#if defined(__APPLE__) || defined(_WIN32)
    // As if another thread waits: else it is released without a call.
    ((shiba_rwlock *)lock)->lock.waiting = 1;
#endif
    release_all();
#if defined(__APPLE__) || defined(_WIN32)
    ((shiba_rwlock *)lock)->lock.waiting = 0;
#endif
    waits(frees_rwlock, lock);
  }
  return 0;
}
