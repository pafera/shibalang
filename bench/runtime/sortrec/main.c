#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    long key;
    char name[16];
} Record;

static int compare(const void *left, const void *right) {
    const Record *a = left, *b = right;
    if (a->key != b->key) return a->key < b->key ? -1 : 1;
    return strcmp(a->name, b->name);
}

int main(void) {
    long n = 2000000;
    Record *records = malloc(sizeof(Record) * (size_t)n);
    long seed = 99;
    for (long i = 0; i < n; i++) {
        seed = (seed * 1103515245 + 12345) % 2147483648L;
        records[i].key = (seed / 65536) % 1000000;
        snprintf(records[i].name, sizeof(records[i].name), "item%ld", i % 977);
    }
    qsort(records, (size_t)n, sizeof(Record), compare);
    long sum = 0, last = -1, distinct = 0;
    for (long i = 0; i < n; i++) {
        sum += records[i].key;
        if (records[i].key != last) {
            distinct++;
            last = records[i].key;
        }
    }
    printf("first %ld last %ld sum %ld distinct %ld\n", records[0].key, records[n - 1].key, sum, distinct);
    free(records);
    return 0;
}
