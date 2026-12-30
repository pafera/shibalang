// Tests of runtime/shiba_rt/random.c, with an OS source that counts and can fail.
#ifdef __APPLE__
#define MAC
#endif
#ifdef WITHOUT_APPLE
// The path of the other systems, on a Mac.
#undef __APPLE__
#endif
#include "../../../runtime/shiba_rt/random.c"

#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/syscall.h>
#endif

#define CHECK(ok)                                                              \
  do {                                                                         \
    if (!(ok)) {                                                               \
      fprintf(stderr, "random.c:%d: %s\n", __LINE__, #ok);                     \
      _exit(1);                                                                \
    }                                                                          \
  } while (0)

static _Atomic int asked = 0;
static _Atomic int fails = 0;

int shiba_rt_random_fill(uint8_t *buf, size_t len) {
  asked++;
  if (fails) {
    return -EIO;
  }
  int fd = open("/dev/urandom", O_RDONLY);
  while (len > 0) {
    ssize_t got = read(fd, buf, len);
    CHECK(got > 0);
    buf += got;
    len -= (size_t)got;
  }
  close(fd);
  return 0;
}

static thread_random *own(void) {
  thread_random *at = state();
  CHECK(at != NULL);
  return at;
}

static int within(const void *all, size_t size, const void *part, size_t len) {
  for (size_t i = 0; i + len <= size; i++) {
    if (memcmp((const char *)all + i, part, len) == 0) {
      return 1;
    }
  }
  return 0;
}

/// ChaCha12 of one block, word by word.
static void plain(const uint32_t *key, uint64_t counter, uint32_t *out) {
  uint32_t s[16] = {0x61707865, 0x3320646e, 0x79622d32, 0x6b206574};
  memcpy(s + 4, key, KEY);
  s[12] = (uint32_t)counter;
  s[13] = (uint32_t)(counter >> 32);
  memcpy(out, s, BLOCK);
  static const int at[8][4] = {{0, 4, 8, 12}, {1, 5, 9, 13},  {2, 6, 10, 14},
                               {3, 7, 11, 15}, {0, 5, 10, 15}, {1, 6, 11, 12},
                               {2, 7, 8, 13}, {3, 4, 9, 14}};
  for (int i = 0; i < 6 * 8; i++) {
    const int *q = at[i % 8];
    QUARTER(out[q[0]], out[q[1]], out[q[2]], out[q[3]]);
  }
  for (int i = 0; i < 16; i++) {
    out[i] += s[i];
  }
}

static void the_stream(void) {
  // A zero key: the first bytes of the published test vector for 12 rounds.
  static const uint8_t known[16] = {0x9b, 0xf4, 0x9a, 0x6a, 0x07, 0x55,
                                    0xf9, 0x53, 0x81, 0x1f, 0xce, 0x12,
                                    0x5f, 0x26, 0x83, 0xd5};
  uint32_t key[KEY / 4] = {0};
  uint8_t all[16 * BLOCK];
  uint32_t block[16];
  stream(key, 0, all, 16);
  CHECK(memcmp(all, known, sizeof known) == 0);
  static const uint64_t from[] = {0, 8, 0xfffffffe, 0xffffffffffff};
  for (size_t i = 0; i < sizeof from / sizeof *from; i++) {
    key[i] = 0x9e3779b9u * (uint32_t)(i + 1);
    stream(key, from[i], all, 16);
    for (uint64_t b = 0; b < 16; b++) {
      plain(key, from[i] + b, block);
      CHECK(memcmp(block, all + b * BLOCK, BLOCK) == 0);
    }
  }
}

/// Nothing is given twice, and nothing given is left in the state.
static void what_is_given_is_gone(void) {
  static uint8_t out[70000];
  static const size_t sizes[] = {1,   7,   8,   479,  480,   481,   511,  512,
                                 513, 735, 736, 1023, 1024,  4096,  65535, 65536,
                                 65537};
  for (size_t i = 0; i < sizeof sizes / sizeof *sizes; i++) {
    size_t size = sizes[i];
    memset(out, 0xaa, sizeof out);
    CHECK(shiba_rt_random_thread(out, size) == 0);
    CHECK(out[size] == 0xaa);
    thread_random *at = own();
    for (size_t j = 0; j < at->used; j++) {
      CHECK(at->buffer[j] == 0);
    }
    for (size_t j = 0; j + 16 <= size; j += 16) {
      CHECK(!within(at, sizeof *at, out + j, 16));
    }
    for (size_t j = 0; j + 48 <= size && j < 4096; j += 16) {
      CHECK(!within(out + j + 16, size - j - 16, out + j, 16));
    }
  }
}

static void it_is_seeded_again(void) {
  uint8_t out[16];
  asked = 0;
  for (int i = 0; i < 1024 * 1024 / 16; i++) {
    CHECK(shiba_rt_random_thread(out, sizeof out) == 0);
  }
  CHECK(asked >= 16 && asked <= 18);
}

/// What a forked child draws. `bare`: no `pthread_atfork` handler runs.
static void in_child(uint8_t *out, size_t len, int bare) {
  int ends[2];
  CHECK(pipe(ends) == 0);
#ifdef __linux__
  pid_t child = bare && alive != NULL
                    ? (pid_t)syscall(SYS_clone, SIGCHLD, NULL, NULL, NULL, NULL)
                    : fork();
#else
  (void)bare;
  pid_t child = fork();
#endif
  if (child == 0) {
    CHECK(shiba_rt_random_thread(out, len) == 0);
    CHECK(write(ends[1], out, len) == (ssize_t)len);
    _exit(0);
  }
  CHECK(child > 0 && read(ends[0], out, len) == (ssize_t)len);
  int status = 1;
  CHECK(waitpid(child, &status, 0) == child && status == 0);
  close(ends[0]);
  close(ends[1]);
}

static void a_child_has_numbers_of_its_own(void) {
  for (size_t used = 0; used < 600; used += 37) {
    uint8_t warm[600], one[64], two[64], here[64];
    CHECK(shiba_rt_random_thread(warm, used) == 0);
    in_child(one, sizeof one, 0);
    in_child(two, sizeof two, 1);
    CHECK(shiba_rt_random_thread(here, sizeof here) == 0);
    CHECK(memcmp(one, two, 64) != 0);
    CHECK(memcmp(one, here, 64) != 0);
    CHECK(memcmp(two, here, 64) != 0);
  }
}

static int early = 0;
static uint8_t early_out[64];

/// Registered before the generator's own handler, so it runs first.
static void early_handler(void) {
  if (early) {
    CHECK(shiba_rt_random_thread(early_out, sizeof early_out) == 0);
  }
}

static void a_handler_in_the_child_has_new_numbers(void) {
  uint8_t here[64];
  int ends[2];
  CHECK(pipe(ends) == 0);
  early = 1;
  pid_t child = fork();
  if (child == 0) {
    CHECK(write(ends[1], early_out, 64) == 64);
    _exit(0);
  }
  early = 0;
  CHECK(child > 0 && read(ends[0], early_out, 64) == 64);
  CHECK(waitpid(child, NULL, 0) == child);
  CHECK(shiba_rt_random_thread(here, sizeof here) == 0);
  CHECK(memcmp(here, early_out, 64) != 0);
}

#ifdef MAC
/// There a `vfork` copies the memory, and runs no handler.
static void a_vfork_has_new_numbers(void) {
  uint8_t here[64], theirs[64];
  int ends[2];
  CHECK(pipe(ends) == 0);
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  pid_t child = vfork();
#pragma clang diagnostic pop
  if (child == 0) {
    uint8_t out[64];
    CHECK(shiba_rt_random_thread(out, 64) == 0);
    CHECK(write(ends[1], out, 64) == 64);
    _exit(0);
  }
  CHECK(child > 0 && read(ends[0], theirs, 64) == 64);
  CHECK(waitpid(child, NULL, 0) == child);
  CHECK(shiba_rt_random_thread(here, 64) == 0);
  CHECK(memcmp(here, theirs, 64) != 0);
}
#endif

static void *draws_in_zero(void *out) {
  thread_random *at = own();
  CHECK(draw(at, 0, out, 64) == 0);
  static const uint8_t zeros[64];
  CHECK(memcmp(out, zeros, 64) != 0);
  return NULL;
}

/// A new state is seeded in each generation, also in 0.
static void a_new_state_is_always_seeded(void) {
  uint8_t out[64] = {0};
  pthread_t thread;
  CHECK(pthread_create(&thread, NULL, draws_in_zero, out) == 0);
  pthread_join(thread, NULL);
}

static void *draws(void *out) {
  CHECK(shiba_rt_random_thread(out, 64) == 0);
  return NULL;
}

static void a_thread_has_numbers_of_its_own(void) {
  uint8_t out[9][64];
  pthread_t threads[8];
  for (int i = 0; i < 8; i++) {
    CHECK(pthread_create(&threads[i], NULL, draws, out[i]) == 0);
  }
  draws(out[8]);
  for (int i = 0; i < 8; i++) {
    pthread_join(threads[i], NULL);
  }
  for (int i = 0; i < 9; i++) {
    for (int j = 0; j < i; j++) {
      CHECK(memcmp(out[i], out[j], 64) != 0);
    }
  }
}

static void *fails_to_start(void *out) {
  CHECK(shiba_rt_random_thread(out, 8) == -EIO);
  CHECK(shiba_rt_random_thread(out, 8) == -EIO);
  return NULL;
}

/// Without the OS's source there are no numbers: not in a new thread, not after
/// `RESEED` bytes and not in a child.
static void a_failing_source_is_told(void) {
  uint8_t out[16];
  pthread_t thread;
  fails = 1;
  CHECK(pthread_create(&thread, NULL, fails_to_start, out) == 0);
  pthread_join(thread, NULL);
  size_t made = 0;
  while (shiba_rt_random_thread(out, sizeof out) == 0) {
    made += sizeof out;
    CHECK(made <= RESEED);
  }
  CHECK(shiba_rt_random_thread(out, 1) == -EIO);
  fails = 0;
  CHECK(shiba_rt_random_thread(out, sizeof out) == 0);
  fails = 1;
  CHECK(shiba_rt_random_thread(out, 1) == 0);
  pid_t child = fork();
  if (child == 0) {
    _exit(shiba_rt_random_thread(out, 1) == -EIO ? 0 : 1);
  }
  int status = 1;
  CHECK(waitpid(child, &status, 0) == child && status == 0);
  fails = 0;
}

static void a_call_within_a_call_asks_the_os(void) {
  uint8_t out[16];
  own()->busy = 1;
#ifndef __APPLE__
  asked = 0;
  CHECK(shiba_rt_random_thread(out, sizeof out) == 0);
  CHECK(asked == 1);
#else
  CHECK(shiba_rt_random_thread(out, sizeof out) == 0);
#endif
  CHECK(own()->busy == 1);
  own()->busy = 0;
}

int main(void) {
  CHECK(pthread_atfork(NULL, NULL, early_handler) == 0);
  the_stream();
  what_is_given_is_gone();
  it_is_seeded_again();
  a_child_has_numbers_of_its_own();
  a_handler_in_the_child_has_new_numbers();
#ifdef MAC
  a_vfork_has_new_numbers();
#endif
  a_thread_has_numbers_of_its_own();
  a_new_state_is_always_seeded();
  a_failing_source_is_told();
  a_call_within_a_call_asks_the_os();
  return 0;
}
