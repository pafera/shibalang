#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int valid(const unsigned char *p, size_t n) {
  size_t i = 0;
  while (i < n) {
    unsigned char b = p[i];
    size_t w;
    if (b < 0x80) { i++; continue; }
    if (b >= 0xC2 && b <= 0xDF) w = 2;
    else if (b >= 0xE0 && b <= 0xEF) w = 3;
    else if (b >= 0xF0 && b <= 0xF4) w = 4;
    else return 0;
    if (n - i < w) return 0;
    for (size_t k = 1; k < w; k++)
      if ((p[i + k] & 0xC0) != 0x80) return 0;
    i += w;
  }
  return 1;
}

int main(void) {
  const char *line = "the quick brown fox jumps over the lazy dog: café ünïcödé 日本語 🙂 0123456789\n";
  size_t ll = strlen(line), n = 0, cap = 10485760 + ll;
  unsigned char *chunk = malloc(cap);
  while (n < 10485760) { memcpy(chunk + n, line, ll); n += ll; }
  size_t total = 0;
  uint64_t check = 0;
  for (size_t round = 0; round < 10; round++) {
    if (!valid(chunk, n)) return 1;
    unsigned char *text = malloc(n);
    memcpy(text, chunk, n);
    total += n;
    check += text[n - 1 - round];
    free(text);
  }
  printf("bytes %zu check %llu\n", total, (unsigned long long)check);
  free(chunk);
  return 0;
}
