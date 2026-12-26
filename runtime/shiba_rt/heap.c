// The shibalang runtime: the byte counts of `std::alloc::heap`.
//
// A program that names `std::alloc::heap` links this file, whose constructor
// turns counting on before `main`; no other program has it. Every block then
// comes from malloc (`rt.c`), and its size is kept here by address.

#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*heap_note)(void *ptr, size_t size);
extern heap_note shiba_rt_heap_added;
extern size_t (*shiba_rt_heap_removed)(void *ptr);

typedef struct {
  uintptr_t at;
  size_t size;
} heap_block;

static pthread_mutex_t heap_lock = PTHREAD_MUTEX_INITIALIZER;
// Open addressing, at most half full; `at` 0 is a free place.
static heap_block *heap_table = NULL;
static size_t heap_places = 0;
static size_t heap_blocks = 0;
static intptr_t heap_live = 0;
static intptr_t heap_peak = 0;
// Whether `heap_peak` follows `heap_live`.
static int heap_watched = 1;
// Below 0 in a thread that frees what others allocated.
static __thread intptr_t thread_live = 0;
static __thread intptr_t thread_peak = 0;

static size_t heap_home(uintptr_t at) {
  return (size_t)(((uint64_t)(at >> 4) * 0x9E3779B97F4A7C15ull) >> 20) & (heap_places - 1);
}

static void heap_put(heap_block block) {
  size_t i = heap_home(block.at);
  while (heap_table[i].at != 0) {
    i = (i + 1) & (heap_places - 1);
  }
  heap_table[i] = block;
}

static void heap_grow(void) {
  heap_block *old = heap_table;
  size_t count = heap_places;
  size_t places = count == 0 ? 4096 : count * 2;
  heap_block *table = calloc(places, sizeof *table);
  if (table == NULL) {
    abort();
  }
  heap_table = table;
  heap_places = places;
  for (size_t i = 0; i < count; i++) {
    if (old[i].at != 0) {
      heap_put(old[i]);
    }
  }
  free(old);
}

static void heap_added(void *ptr, size_t size) {
  pthread_mutex_lock(&heap_lock);
  if (heap_blocks * 2 >= heap_places) {
    heap_grow();
  }
  heap_put((heap_block){(uintptr_t)ptr, size});
  heap_blocks++;
  heap_live += (intptr_t)size;
  if (heap_watched && heap_live > heap_peak) {
    heap_peak = heap_live;
  }
  pthread_mutex_unlock(&heap_lock);
  thread_live += (intptr_t)size;
  if (thread_live > thread_peak) {
    thread_peak = thread_live;
  }
}

/// Forget `ptr` and return its size; 0 for a block that is not ours.
static size_t heap_removed(void *ptr) {
  uintptr_t at = (uintptr_t)ptr;
  size_t size = 0;
  pthread_mutex_lock(&heap_lock);
  if (at != 0 && heap_places != 0) {
    size_t mask = heap_places - 1;
    size_t i = heap_home(at);
    while (heap_table[i].at != 0 && heap_table[i].at != at) {
      i = (i + 1) & mask;
    }
    if (heap_table[i].at == at) {
      size = heap_table[i].size;
      heap_live -= (intptr_t)size;
      heap_blocks--;
      // Close the gap: move back each later block that may not stay behind it.
      size_t gap = i;
      for (i = (i + 1) & mask; heap_table[i].at != 0; i = (i + 1) & mask) {
        size_t home = heap_home(heap_table[i].at);
        if (((i - home) & mask) >= ((i - gap) & mask)) {
          heap_table[gap] = heap_table[i];
          gap = i;
        }
      }
      heap_table[gap].at = 0;
    }
  }
  pthread_mutex_unlock(&heap_lock);
  thread_live -= (intptr_t)size;
  return size;
}

#if !defined(__wasi__) && !defined(_WIN32)
static void heap_hold(void) { pthread_mutex_lock(&heap_lock); }
static void heap_let_go(void) { pthread_mutex_unlock(&heap_lock); }
#endif

__attribute__((constructor)) static void heap_start(void) {
#if !defined(__wasi__) && !defined(_WIN32)
  // A forked child has only the thread that forked, whoever held the lock.
  pthread_atfork(heap_hold, heap_let_go, heap_let_go);
#endif
  shiba_rt_heap_removed = heap_removed;
  shiba_rt_heap_added = heap_added;
}

/// The bytes allocated now, or the most there were (`peak`).
intptr_t shiba_rt_heap_bytes(int peak) {
  pthread_mutex_lock(&heap_lock);
  intptr_t bytes = peak ? heap_peak : heap_live;
  pthread_mutex_unlock(&heap_lock);
  return bytes;
}

void shiba_rt_heap_set_peak(intptr_t bytes) {
  pthread_mutex_lock(&heap_lock);
  heap_peak = bytes;
  pthread_mutex_unlock(&heap_lock);
}

void shiba_rt_heap_watch_peak(int on) {
  pthread_mutex_lock(&heap_lock);
  heap_watched = on;
  pthread_mutex_unlock(&heap_lock);
}

/// As `shiba_rt_heap_bytes`, for what this thread allocated and freed.
intptr_t shiba_rt_heap_thread_bytes(int peak) { return peak ? thread_peak : thread_live; }

void shiba_rt_heap_set_thread_peak(intptr_t bytes) { thread_peak = bytes; }
