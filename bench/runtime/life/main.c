#include <stdio.h>
#include <stdlib.h>

static long next(long *seed) {
    *seed = (*seed * 1103515245 + 12345) % 2147483648L;
    return *seed / 65536;
}

static void step(const unsigned char *cur, unsigned char *out, size_t w, size_t h) {
    for (size_t y = 0; y < h; y++) {
        size_t up = (y + h - 1) % h, down = (y + 1) % h;
        for (size_t x = 0; x < w; x++) {
            size_t left = (x + w - 1) % w, right = (x + 1) % w;
            unsigned char n = cur[up * w + left] + cur[up * w + x] + cur[up * w + right] + cur[y * w + left] + cur[y * w + right] + cur[down * w + left] + cur[down * w + x] + cur[down * w + right];
            int alive = cur[y * w + x] == 1;
            out[y * w + x] = (n == 3 || (alive && n == 2)) ? 1 : 0;
        }
    }
}

int main(void) {
    size_t w = 256, h = 256;
    long seed = 3;
    unsigned char *a = malloc(w * h), *b = malloc(w * h);
    for (size_t i = 0; i < w * h; i++) {
        a[i] = next(&seed) % 4 == 0 ? 1 : 0;
        b[i] = 0;
    }
    for (int gen = 0; gen < 2800; gen++) {
        if (gen % 2 == 0) step(a, b, w, h);
        else step(b, a, w, h);
    }
    long live = 0, checksum = 0;
    for (size_t i = 0; i < w * h; i++) {
        if (a[i] == 1) {
            live++;
            checksum = (checksum * 31 + (long)i) % 1000000007L;
        }
    }
    printf("live %ld checksum %ld\n", live, checksum);
    free(a);
    free(b);
    return 0;
}
