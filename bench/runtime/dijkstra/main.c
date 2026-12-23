#include <limits.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct {
    long cost;
    size_t node;
} Entry;

typedef struct {
    Entry *items;
    size_t len, cap;
} Heap;

// min-heap on (cost, node)
static int below(Entry a, Entry b) {
    return a.cost < b.cost || (a.cost == b.cost && a.node < b.node);
}

static void push(Heap *h, Entry e) {
    if (h->len == h->cap) {
        h->cap = h->cap ? h->cap * 2 : 16;
        h->items = realloc(h->items, h->cap * sizeof(Entry));
    }
    size_t i = h->len++;
    h->items[i] = e;
    while (i > 0) {
        size_t parent = (i - 1) / 2;
        if (!below(h->items[i], h->items[parent])) break;
        Entry t = h->items[i];
        h->items[i] = h->items[parent];
        h->items[parent] = t;
        i = parent;
    }
}

static Entry pop(Heap *h) {
    Entry top = h->items[0];
    h->items[0] = h->items[--h->len];
    size_t i = 0;
    for (;;) {
        size_t l = 2 * i + 1, r = l + 1, m = i;
        if (l < h->len && below(h->items[l], h->items[m])) m = l;
        if (r < h->len && below(h->items[r], h->items[m])) m = r;
        if (m == i) break;
        Entry t = h->items[i];
        h->items[i] = h->items[m];
        h->items[m] = t;
        i = m;
    }
    return top;
}

static long next(long *seed) {
    *seed = (*seed * 1103515245 + 12345) % 2147483648L;
    return *seed / 65536;
}

static void relax(long *dist, Heap *heap, const long *cost, long from, size_t to) {
    long candidate = from + cost[to];
    if (candidate < dist[to]) {
        dist[to] = candidate;
        Entry e = {candidate, to};
        push(heap, e);
    }
}

int main(void) {
    size_t side = 2000;
    long seed = 5;
    long *cost = malloc(side * side * sizeof(long));
    long *dist = malloc(side * side * sizeof(long));
    for (size_t i = 0; i < side * side; i++) cost[i] = next(&seed) % 9 + 1;
    for (size_t i = 0; i < side * side; i++) dist[i] = LONG_MAX;
    Heap heap = {0};
    dist[0] = 0;
    Entry start = {0, 0};
    push(&heap, start);
    while (heap.len > 0) {
        Entry top = pop(&heap);
        if (top.cost > dist[top.node]) continue;
        size_t x = top.node % side, y = top.node / side;
        if (x > 0) relax(dist, &heap, cost, top.cost, top.node - 1);
        if (x + 1 < side) relax(dist, &heap, cost, top.cost, top.node + 1);
        if (y > 0) relax(dist, &heap, cost, top.cost, top.node - side);
        if (y + 1 < side) relax(dist, &heap, cost, top.cost, top.node + side);
    }
    long total = 0, farthest = 0;
    for (size_t i = 0; i < side * side; i++) {
        total += dist[i];
        if (dist[i] > farthest) farthest = dist[i];
    }
    printf("corner %ld farthest %ld total %ld\n", dist[side * side - 1], farthest, total);
    free(cost);
    free(dist);
    free(heap.items);
    return 0;
}
