// `stat` is the call a file finder spends its time in, and the runtime
// benchmarks were all arithmetic. Same work in all three languages.
#include <stdio.h>
#include <sys/stat.h>

int main(void) {
  unsigned long long total = 0;
  for (int i = 0; i < 200000; i++) {
    struct stat st;
    if (stat("/", &st) == 0) {
      total += (unsigned long long)st.st_size;
    }
  }
  printf("%llu\n", total);
  return 0;
}
