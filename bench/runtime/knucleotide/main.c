#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    char *key;
    long count;
} Entry;

#define CAP 64

static unsigned hash(const char *s) {
    unsigned h = 2166136261u;
    for (; *s; s++) h = (h ^ (unsigned char)*s) * 16777619u;
    return h;
}

int main(void) {
    long n = 20000000;
    char *text = malloc((size_t)n + 1);
    long seed = 42;
    for (long i = 0; i < n; i++) {
        seed = (seed * 1103515245 + 12345) % 2147483648L;
        long index = (seed / 65536) % 4;
        text[i] = "ACGT"[index];
    }
    text[n] = 0;
    Entry table[CAP] = {{0}};
    long kinds = 0;
    for (long i = 0; i + 1 < n; i++) {
        char *key = malloc(3);
        key[0] = text[i];
        key[1] = text[i + 1];
        key[2] = 0;
        unsigned slot = hash(key) % CAP;
        while (table[slot].key && strcmp(table[slot].key, key) != 0) slot = (slot + 1) % CAP;
        if (table[slot].key) {
            free(key);
        } else {
            table[slot].key = key;
            kinds++;
        }
        table[slot].count++;
    }
    long total = 0, aa = 0;
    for (int i = 0; i < CAP; i++) {
        if (!table[i].key) continue;
        total += table[i].count;
        if (strcmp(table[i].key, "AA") == 0) aa = table[i].count;
        free(table[i].key);
    }
    printf("pairs %ld aa %ld kinds %ld\n", total, aa, kinds);
    free(text);
    return 0;
}
