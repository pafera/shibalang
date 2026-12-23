#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    char *name;
    size_t region;
} Customer;

typedef struct {
    char *customer;
    long amount;
} Order;

typedef struct {
    char *key;
    size_t value;
} Slot;

#define CAP (1u << 19)

static long next(long *seed) {
    *seed = (*seed * 1103515245 + 12345) % 2147483648L;
    return *seed / 65536;
}

static unsigned hash(const char *s) {
    unsigned h = 2166136261u;
    for (; *s; s++) h = (h ^ (unsigned char)*s) * 16777619u;
    return h;
}

static void insert(Slot *table, char *key, size_t value) {
    unsigned slot = hash(key) & (CAP - 1);
    while (table[slot].key && strcmp(table[slot].key, key) != 0) slot = (slot + 1) & (CAP - 1);
    table[slot].key = key;
    table[slot].value = value;
}

static Slot *find(Slot *table, const char *key) {
    unsigned slot = hash(key) & (CAP - 1);
    while (table[slot].key) {
        if (strcmp(table[slot].key, key) == 0) return &table[slot];
        slot = (slot + 1) & (CAP - 1);
    }
    return NULL;
}

static int big(long amount) {
    return amount >= 500;
}

int main(void) {
    long seed = 31;
    size_t ncust = 200000, nord = 3000000;
    Customer *customers = malloc(ncust * sizeof(Customer));
    for (size_t i = 0; i < ncust; i++) {
        char tmp[32];
        snprintf(tmp, sizeof tmp, "c%zu", i);
        customers[i].name = strdup(tmp);
        customers[i].region = (size_t)(next(&seed) % 16);
    }
    Order *orders = malloc(nord * sizeof(Order));
    for (size_t i = 0; i < nord; i++) {
        char tmp[32];
        long hi = next(&seed);
        long lo = next(&seed);
        long amount = next(&seed) % 1000;
        snprintf(tmp, sizeof tmp, "c%ld", (hi * 32768 + lo) % 300000);
        orders[i].customer = strdup(tmp);
        orders[i].amount = amount;
    }
    Slot *table = calloc(CAP, sizeof(Slot));
    for (size_t i = 0; i < ncust; i++) insert(table, strdup(customers[i].name), i);
    long totals[16] = {0};
    long matched = 0, large = 0;
    for (size_t i = 0; i < nord; i++) {
        Slot *hit = find(table, orders[i].customer);
        if (hit) {
            totals[customers[hit->value].region] += orders[i].amount;
            matched++;
            if (big(orders[i].amount)) large++;
        }
    }
    long checksum = 0;
    for (int r = 0; r < 16; r++) checksum += totals[r] * (r + 1);
    printf("matched %ld large %ld first %ld checksum %ld\n", matched, large, totals[0], checksum);
    return 0;
}
