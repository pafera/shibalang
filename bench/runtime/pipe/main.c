#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct {
    long lo, hi, partial;
} Job;

static void *sum_range(void *raw) {
    Job *job = raw;
    long sum = 0;
    for (long i = job->lo; i <= job->hi; i++) sum += (i * i) % 7;
    job->partial = sum;
    return NULL;
}

int main(void) {
    long n = 2800000000;
    long workers = 4;
    pthread_t threads[4];
    Job jobs[4];
    for (long k = 0; k < workers; k++) {
        jobs[k].lo = (n * k) / workers + 1;
        jobs[k].hi = (n * (k + 1)) / workers;
        jobs[k].partial = 0;
        pthread_create(&threads[k], NULL, sum_range, &jobs[k]);
    }
    long total = 0;
    for (long k = 0; k < workers; k++) {
        pthread_join(threads[k], NULL);
        total += jobs[k].partial;
    }
    printf("total %ld joined %ld\n", total, total);
    return 0;
}
