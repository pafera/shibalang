// The shibalang runtime: what `std::test::Bencher` counts beside the time.
//
// Only a program that names `Bencher` links this file.

#ifdef __linux__
#define _GNU_SOURCE
#endif
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#if defined(__APPLE__)
#include <libproc.h>
#include <sys/resource.h>
#elif defined(__linux__) && __has_include(<linux/perf_event.h>)
#define SHIBA_BENCH_PERF
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#endif

typedef void (*heap_note)(void *ptr, size_t size);
typedef size_t (*heap_forget)(void *ptr);
extern heap_note shiba_rt_heap_added;
extern heap_forget shiba_rt_heap_removed;

static uint64_t bench_count = 0;
static int bench_counts = 0;
static const char *bench_wanted = NULL;
// `heap.c`'s, in a program that has it too.
static heap_note bench_next_added = NULL;
static heap_forget bench_next_removed = NULL;

static void bench_added(void *ptr, size_t size) {
  __atomic_add_fetch(&bench_count, 1, __ATOMIC_RELAXED);
  if (bench_next_added != NULL) {
    bench_next_added(ptr, size);
  }
}

static size_t bench_removed(void *ptr) {
  return bench_next_removed != NULL ? bench_next_removed(ptr) : 0;
}

static void bench_hook(void) {
  if (shiba_rt_heap_added != bench_added) {
    bench_next_added = shiba_rt_heap_added;
    bench_next_removed = shiba_rt_heap_removed;
    shiba_rt_heap_removed = bench_removed;
    shiba_rt_heap_added = bench_added;
  }
}

// Before the first block: which allocator it is from depends on the hook.
__attribute__((constructor)) static void bench_start(void) {
  bench_wanted = getenv("SHIBA_BENCH_ALLOCATIONS");
  bench_counts = bench_wanted != NULL;
  if (bench_counts) {
    bench_hook();
  } else {
    bench_wanted = getenv("SHIBA_BENCH_BATCHES");
  }
}

/// How many blocks were allocated or grown so far; -1 when they are not counted, which
/// makes each slower.
int64_t shiba_rt_bench_allocations(void) {
  if (!bench_counts) {
    return -1;
  }
  // `heap.c` may have started later and taken the hook.
  bench_hook();
  return (int64_t)__atomic_load_n(&bench_count, __ATOMIC_RELAXED);
}

/// How many iterations the call number `at` of `iter` ends with, as `8,1024`; 0 leaves it the
/// choice.
int64_t shiba_rt_bench_iterations(int64_t at) {
  const char *from = bench_wanted;
  for (; from != NULL && at > 0; at--) {
    from = strchr(from, ',');
    from = from != NULL ? from + 1 : NULL;
  }
  return from != NULL ? strtoll(from, NULL, 10) : 0;
}

/// 1 for the first `Bencher`, the benchmark's own; one that it makes itself does not take the
/// iterations of the run before.
int64_t shiba_rt_bench_is_first(void) {
  static int taken = 0;
  return __atomic_exchange_n(&taken, 1, __ATOMIC_RELAXED) == 0;
}

/// How often a `Bencher` measured something so far, this time too when `more` is 1.
int64_t shiba_rt_bench_measured(int64_t more) {
  static int64_t times = 0;
  return __atomic_add_fetch(&times, more, __ATOMIC_RELAXED);
}

/// 1 when a program that this process started and did not wait for yet is there, and its
/// instructions are not counted.
int64_t shiba_rt_bench_has_programs(void) {
#if defined(__APPLE__)
  pid_t one[16];
  // Below 0 it does not tell.
  return proc_listchildpids(getpid(), one, sizeof one) != 0;
#else
  return 0;
#endif
}

/// What this process did so far, for a difference of two calls: the instructions of all its
/// threads, on Linux without those of the kernel; the time in which they were not counted; and
/// the time of the programs it ran, where their instructions are not in the first number.
/// -1 when the system does not tell.
int64_t shiba_rt_bench_read(int64_t out[3]) {
#if defined(__APPLE__)
  struct rusage_info_v4 usage;
  if (proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&usage) != 0 ||
      usage.ri_instructions == 0) {
    return -1;
  }
  out[0] = (int64_t)usage.ri_instructions;
  out[1] = 0;
  out[2] = (int64_t)usage.ri_child_elapsed_abstime;
  return 0;
#elif defined(SHIBA_BENCH_PERF)
  static int counter = -2;
  if (counter == -2) {
    struct perf_event_attr want;
    memset(&want, 0, sizeof want);
    want.size = sizeof want;
    want.type = PERF_TYPE_HARDWARE;
    want.config = PERF_COUNT_HW_INSTRUCTIONS;
    want.exclude_kernel = 1;
    want.exclude_hv = 1;
    // The threads and programs started from here on.
    want.inherit = 1;
    want.read_format = PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING;
    counter = (int)syscall(SYS_perf_event_open, &want, 0, -1, -1, PERF_FLAG_FD_CLOEXEC);
  }
  // The count, and how long it was wanted and ran. Other programs may use the CPU's few
  // counters for a while, and a CPU with two kinds of cores counts on one kind only.
  uint64_t got[3] = {0, 0, 0};
  if (counter < 0 || read(counter, got, sizeof got) != (ssize_t)sizeof got) {
    return -1;
  }
  out[0] = (int64_t)got[0];
  out[1] = (int64_t)(got[1] - got[2]);
  out[2] = 0;
  return 0;
#else
  (void)out;
  return -1;
#endif
}
