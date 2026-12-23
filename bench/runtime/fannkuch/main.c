#include <stdio.h>

static long flips(long *perm) {
    long k = perm[0];
    long n = 0;
    while (k != 0) {
        long lo = 0, hi = k;
        while (lo < hi) {
            long t = perm[lo];
            perm[lo] = perm[hi];
            perm[hi] = t;
            lo++;
            hi--;
        }
        n++;
        k = perm[0];
    }
    return n;
}

static void permute(long *perm, long n, long *total, long *worst) {
    if (n == 1) {
        long f = flips(perm);
        *total += f;
        if (f > *worst) *worst = f;
        return;
    }
    for (long i = 0; i < n; i++) {
        permute(perm, n - 1, total, worst);
        long t;
        if (n % 2 == 0) {
            t = perm[i];
            perm[i] = perm[n - 1];
        } else {
            t = perm[0];
            perm[0] = perm[n - 1];
        }
        perm[n - 1] = t;
    }
}

int main(void) {
    enum { N = 11 };
    long perm[N];
    for (long i = 0; i < N; i++) perm[i] = i;
    long total = 0, worst = 0;
    permute(perm, N, &total, &worst);
    printf("total %ld max %ld\n", total, worst);
    return 0;
}
