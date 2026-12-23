#include <math.h>
#include <stdio.h>
#include <stdlib.h>

static double a(long i, long j) {
    double di = (double)i, dj = (double)j;
    return 1.0 / ((di + dj) * (di + dj + 1.0) / 2.0 + di + 1.0);
}

static void multiply_av(long n, const double *v, double *out) {
    for (long i = 0; i < n; i++) {
        double sum = 0.0;
        for (long j = 0; j < n; j++) sum += a(i, j) * v[j];
        out[i] = sum;
    }
}

static void multiply_atv(long n, const double *v, double *out) {
    for (long i = 0; i < n; i++) {
        double sum = 0.0;
        for (long j = 0; j < n; j++) sum += a(j, i) * v[j];
        out[i] = sum;
    }
}

int main(void) {
    long n = 4000;
    double *u = malloc(sizeof(double) * n);
    double *v = malloc(sizeof(double) * n);
    for (long i = 0; i < n; i++) {
        u[i] = 1.0;
        v[i] = 0.0;
    }
    for (int round = 0; round < 10; round++) {
        multiply_av(n, u, v);
        multiply_atv(n, v, u);
    }
    double vbv = 0.0, vv = 0.0;
    for (long i = 0; i < n; i++) {
        vbv += u[i] * v[i];
        vv += v[i] * v[i];
    }
    printf("norm %ld\n", (long)(sqrt(sqrt(vbv / vv)) * 1000000000.0));
    free(u);
    free(v);
    return 0;
}
