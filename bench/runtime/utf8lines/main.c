#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
  size_t n = 10485760;
  unsigned char *chunk = malloc(n);
  for (size_t i = 0; i < n; i += 2) { chunk[i] = 'y'; chunk[i + 1] = '\n'; }
  size_t total = 0;
  for (int round = 0; round < 10; round++) {
    for (size_t at = 0; at < n; at += 2) {
      unsigned char *line = malloc(2);
      if ((chunk[at] | chunk[at + 1]) & 0x80) return 1;
      memcpy(line, chunk + at, 2);
      total += 2;
      __asm__ volatile("" : : "r"(line) : "memory");
      free(line);
    }
  }
  printf("bytes %zu\n", total);
  return 0;
}
