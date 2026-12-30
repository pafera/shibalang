// The shibalang runtime: a random generator for each thread, for the `rs_rand` package.
//
// Only a program that calls `shiba_rt_random_thread` links this file. The numbers are those of
// ChaCha with 12 rounds, keyed by the OS's source (`shiba_rt_random_fill`):
//
// - Each refill makes the next key too, and every byte is wiped once it is given out. So who
//   reads the memory later finds nothing that was given before.
// - After `RESEED` bytes, and in a forked child, new bytes of the OS go into the key. If the OS
//   gives none, the caller gets the error and no number.
// - A state is wiped when its thread ends.

#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#ifndef _WIN32
#include <unistd.h>
#endif
#ifdef __APPLE__
#include <sys/random.h>
#endif
#ifdef __linux__
#include <sys/mman.h>
#ifndef MADV_WIPEONFORK
#define MADV_WIPEONFORK 18
#endif
#endif

int shiba_rt_random_fill(uint8_t *buf, size_t len);

enum {
  BLOCK = 64,
  KEY = 32,
  /// Blocks that `stream` makes at once.
  LANES = 4,
  /// Bytes of a refill; the first `KEY` of them are the next key.
  BUFFER = 8 * BLOCK,
  /// As in the crate `rand`.
  RESEED = 64 * 1024,
  /// From this length on Apple's source, which has AES hardware, is faster.
  DIRECT = 1024,
};

typedef struct {
  uint32_t key[KEY / 4];
  /// `buffer[used..]` has not been given out; the rest is 0.
  size_t used;
  /// Bytes made since the OS's went into the key.
  size_t made;
  /// `generation()` when they did; 0 is none.
  uint64_t seeded;
  /// Set while a call is at work here, for a signal handler that calls too.
  volatile int busy;
  uint8_t buffer[BUFFER];
} thread_random;

/// Zero `size` bytes, also where the compiler sees that nothing reads them.
static void wipe(void *at, size_t size) {
  memset(at, 0, size);
  __asm__ volatile("" : : "r"(at) : "memory");
}

// ---- the stream -------------------------------------------------------------

/// One word of each of `LANES` blocks.
typedef uint32_t lanes __attribute__((vector_size(4 * LANES)));

#define ROTATE(x, by) (((x) << (by)) | ((x) >> (32 - (by))))
#define QUARTER(a, b, c, d)                                                    \
  do {                                                                         \
    a += b, d = ROTATE(d ^ a, 16);                                             \
    c += d, b = ROTATE(b ^ c, 12);                                             \
    a += b, d = ROTATE(d ^ a, 8);                                              \
    c += d, b = ROTATE(b ^ c, 7);                                              \
  } while (0)

/// `blocks` (a multiple of `LANES`) of the stream of `key`, from block `counter` on.
static void stream(const uint32_t key[KEY / 4], uint64_t counter, uint8_t *out,
                   size_t blocks) {
  // "expand 32-byte k"
  static const uint32_t word[4] = {0x61707865, 0x3320646e, 0x79622d32,
                                   0x6b206574};
  lanes start[16], x[16];
  uint32_t done[LANES][16];
  for (int i = 0; i < 16; i++) {
    uint32_t value = i < 4 ? word[i] : i < 12 ? key[i - 4] : 0;
    for (int lane = 0; lane < LANES; lane++) {
      start[i][lane] = value;
    }
  }
  for (; blocks > 0; blocks -= LANES, counter += LANES, out += LANES * BLOCK) {
    for (int lane = 0; lane < LANES; lane++) {
      start[12][lane] = (uint32_t)(counter + (uint64_t)lane);
      start[13][lane] = (uint32_t)((counter + (uint64_t)lane) >> 32);
    }
    memcpy(x, start, sizeof x);
    for (int round = 0; round < 12; round += 2) {
      QUARTER(x[0], x[4], x[8], x[12]);
      QUARTER(x[1], x[5], x[9], x[13]);
      QUARTER(x[2], x[6], x[10], x[14]);
      QUARTER(x[3], x[7], x[11], x[15]);
      QUARTER(x[0], x[5], x[10], x[15]);
      QUARTER(x[1], x[6], x[11], x[12]);
      QUARTER(x[2], x[7], x[8], x[13]);
      QUARTER(x[3], x[4], x[9], x[14]);
    }
    for (int i = 0; i < 16; i++) {
      x[i] += start[i];
      for (int lane = 0; lane < LANES; lane++) {
        done[lane][i] = x[i][lane];
      }
    }
    memcpy(out, done, sizeof done);
  }
  wipe(start, sizeof start);
  wipe(x, sizeof x);
  wipe(done, sizeof done);
}

// ---- forks ------------------------------------------------------------------

/// Counts the forks that led to this process, from 1.
static uint32_t forks = 1;
/// A word that the kernel zeroes in every child, or NULL. It also sees a child
/// of `clone` or of the bare system call, which run no `pthread_atfork` handler.
static uint32_t *alive = NULL;

static void forked(void) { __atomic_add_fetch(&forks, 1, __ATOMIC_ACQ_REL); }

/// Differs from what it was before a fork.
static uint64_t generation(void) {
  if (alive != NULL && __atomic_load_n(alive, __ATOMIC_ACQUIRE) == 0) {
    forked();
    __atomic_store_n(alive, 1, __ATOMIC_RELEASE);
  }
  uint64_t process = 0;
#if !defined(_WIN32) && !defined(__wasi__)
  // No handler runs after a `vfork`, which copies on macOS, or before one that
  // was registered earlier. `getpid` is a system call only on Linux.
  if (alive == NULL) {
    process = (uint64_t)(uint32_t)getpid() << 32;
  }
#endif
  return process | __atomic_load_n(&forks, __ATOMIC_ACQUIRE);
}

// ---- the state of a thread --------------------------------------------------

#ifdef __wasi__
static thread_random only;
static thread_random *state(void) { return &only; }
#else
static pthread_key_t state_key;
static pthread_once_t start_once = PTHREAD_ONCE_INIT;
/// Whether no thread can have a state, as all keys are taken.
static int start_failed = 0;

/// At the end of a thread.
static void state_end(void *at) {
  wipe(at, sizeof(thread_random));
  free(at);
}

static void start(void) {
  start_failed = pthread_key_create(&state_key, state_end) != 0;
#ifndef _WIN32
  start_failed = start_failed || pthread_atfork(NULL, NULL, forked) != 0;
#endif
#ifdef __linux__
  size_t page = (size_t)sysconf(_SC_PAGESIZE);
  void *at = mmap(NULL, page, PROT_READ | PROT_WRITE,
                  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (at != MAP_FAILED) {
    // Not in Linux before 4.14.
    if (madvise(at, page, MADV_WIPEONFORK) == 0) {
      *(uint32_t *)at = 1;
      alive = at;
    } else {
      munmap(at, page);
    }
  }
#endif
}

/// This thread's, or NULL.
static thread_random *state(void) {
  pthread_once(&start_once, start);
  if (start_failed) {
    return NULL;
  }
  thread_random *own = pthread_getspecific(state_key);
  if (own == NULL) {
    own = calloc(1, sizeof *own);
    if (own != NULL && pthread_setspecific(state_key, own) != 0) {
      free(own);
      own = NULL;
    }
  }
  return own;
}
#endif

/// Put new bytes of the OS into the key and drop the buffer. 0, or `-errno`.
static int seed(thread_random *own, uint64_t now) {
  uint32_t fresh[KEY / 4];
  // Not `used`: a number of before the fork may be given out no more.
  own->seeded = 0;
  int code = shiba_rt_random_fill((uint8_t *)fresh, sizeof fresh);
  if (code == 0) {
    for (int i = 0; i < KEY / 4; i++) {
      own->key[i] ^= fresh[i];
    }
    wipe(own->buffer, sizeof own->buffer);
    own->used = BUFFER;
    own->made = 0;
    own->seeded = now;
  }
  wipe(fresh, sizeof fresh);
  return code;
}

/// Fill the buffer and replace the key.
static void refill(thread_random *own) {
  stream(own->key, 0, own->buffer, BUFFER / BLOCK);
  memcpy(own->key, own->buffer, KEY);
  wipe(own->buffer, KEY);
  own->used = KEY;
  own->made += BUFFER;
}

/// Fill `out` in generation `now`. 0, or `-errno`.
static int draw(thread_random *own, uint64_t now, uint8_t *out, size_t len) {
  // Never seeded, or a fork since. `forks` may wrap to 0.
  if (own->seeded == 0 || own->seeded != now) {
    int code = seed(own, now);
    if (code != 0) {
      return code;
    }
  }
  for (;;) {
    size_t part = BUFFER - own->used;
    if (part > len) {
      part = len;
    }
    memcpy(out, own->buffer + own->used, part);
    wipe(own->buffer + own->used, part);
    own->used += part;
    out += part;
    len -= part;
    if (len == 0) {
      return 0;
    }
    if (own->made >= RESEED) {
      int code = seed(own, now);
      if (code != 0) {
        return code;
      }
    }
    // A long run goes straight to `out`, from the blocks after a refill's; the
    // refill then replaces the key they came from.
    size_t whole = len < RESEED ? len : RESEED;
    whole -= whole % (LANES * BLOCK);
    if (whole >= BUFFER) {
      stream(own->key, BUFFER / BLOCK, out, whole / BLOCK);
      own->made += whole;
      out += whole;
      len -= whole;
    }
    refill(own);
  }
}

/// The OS's bytes for a signal handler within a call of this thread.
static int fill_in_handler(uint8_t *out, size_t len) {
#ifdef __APPLE__
  // `arc4random_buf` has a lock, which the interrupted call may hold.
  while (len > 0) {
    size_t part = len < 256 ? len : 256;
    if (getentropy(out, part) != 0) {
      return -errno;
    }
    out += part;
    len -= part;
  }
  return 0;
#else
  return shiba_rt_random_fill(out, len);
#endif
}

/// Fill `out` with `len` bytes of this thread's generator. 0, or `-errno`; then
/// what is in `out` must not be used. A signal handler should not call this: as
/// `arc4random_buf` has a lock, macOS may stop the program, but no number is bad.
int shiba_rt_random_thread(uint8_t *out, size_t len) {
#ifdef __APPLE__
  if (len >= DIRECT) {
    return shiba_rt_random_fill(out, len);
  }
#endif
  thread_random *own = state();
  if (own == NULL) {
    return shiba_rt_random_fill(out, len);
  }
  if (own->busy) {
    return fill_in_handler(out, len);
  }
  own->busy = 1;
  __atomic_signal_fence(__ATOMIC_SEQ_CST);
  int code;
  uint64_t now;
  // Once more if a signal handler forked meanwhile, and this is the child.
  do {
    now = generation();
    code = draw(own, now, out, len);
  } while (code == 0 && generation() != now);
  __atomic_signal_fence(__ATOMIC_SEQ_CST);
  own->busy = 0;
  return code;
}
