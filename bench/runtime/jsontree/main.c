#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { NUL, NUM, STR, ARR, OBJ };

typedef struct Value Value;
struct Value {
    int tag;
    long num;
    char *str;
    char **keys;
    Value *items;
    size_t len, cap;
};

typedef struct {
    long nodes, sum, bytes, deepest;
} Stats;

static long next(long *seed) {
    *seed = (*seed * 1103515245 + 12345) % 2147483648L;
    return *seed / 65536;
}

typedef struct {
    char *buf;
    size_t len, cap;
} Str;

static void put(Str *s, const char *text) {
    size_t n = strlen(text);
    if (s->len + n + 1 > s->cap) {
        s->cap = (s->len + n + 1) * 2;
        s->buf = realloc(s->buf, s->cap);
    }
    memcpy(s->buf + s->len, text, n + 1);
    s->len += n;
}

static void gen(Str *out, long *seed, long depth) {
    char tmp[32];
    long r = next(seed) % 8;
    if (depth >= 5) r %= 4;
    if (r == 0) {
        put(out, "null");
    } else if (r < 3) {
        snprintf(tmp, sizeof tmp, "%ld", next(seed));
        put(out, tmp);
    } else if (r == 3) {
        snprintf(tmp, sizeof tmp, "\"s%ld\"", next(seed) % 1000);
        put(out, tmp);
    } else if (r < 6) {
        long count = next(seed) % 4 + 1;
        put(out, "[");
        for (long j = 0; j < count; j++) {
            if (j > 0) put(out, ",");
            gen(out, seed, depth + 1);
        }
        put(out, "]");
    } else {
        long count = next(seed) % 4 + 1;
        put(out, "{");
        for (long j = 0; j < count; j++) {
            if (j > 0) put(out, ",");
            snprintf(tmp, sizeof tmp, "\"k%ld\":", j);
            put(out, tmp);
            gen(out, seed, depth + 1);
        }
        put(out, "}");
    }
}

typedef struct {
    const unsigned char *src;
    size_t len, pos;
} Parser;

static void skip_ws(Parser *p) {
    while (p->pos < p->len && (p->src[p->pos] == ' ' || p->src[p->pos] == '\n')) p->pos++;
}

static char *parse_string(Parser *p) {
    p->pos++;
    size_t start = p->pos;
    while (p->src[p->pos] != '"') p->pos++;
    size_t n = p->pos - start;
    char *s = malloc(n + 1);
    memcpy(s, p->src + start, n);
    s[n] = 0;
    p->pos++;
    return s;
}

static Value parse_value(Parser *p) {
    skip_ws(p);
    Value v = {0};
    unsigned char c = p->src[p->pos];
    if (c == 'n') {
        p->pos += 4;
        v.tag = NUL;
        return v;
    }
    if (c == '"') {
        v.tag = STR;
        v.str = parse_string(p);
        return v;
    }
    if (c == '[' || c == '{') {
        int obj = c == '{';
        v.tag = obj ? OBJ : ARR;
        p->pos++;
        for (;;) {
            if (obj) {
                skip_ws(p);
                char *key = parse_string(p);
                p->pos++;
                if (v.len == v.cap) {
                    v.cap = v.cap ? v.cap * 2 : 4;
                    v.keys = realloc(v.keys, v.cap * sizeof(char *));
                    v.items = realloc(v.items, v.cap * sizeof(Value));
                }
                v.keys[v.len] = key;
            } else if (v.len == v.cap) {
                v.cap = v.cap ? v.cap * 2 : 4;
                v.items = realloc(v.items, v.cap * sizeof(Value));
            }
            Value child = parse_value(p);
            v.items[v.len++] = child;
            skip_ws(p);
            unsigned char d = p->src[p->pos++];
            if (d == (obj ? '}' : ']')) break;
        }
        return v;
    }
    long n = 0;
    while (p->pos < p->len && p->src[p->pos] >= '0' && p->src[p->pos] <= '9') {
        n = n * 10 + (p->src[p->pos] - '0');
        p->pos++;
    }
    v.tag = NUM;
    v.num = n;
    return v;
}

static void walk(const Value *v, long depth, Stats *stats) {
    stats->nodes++;
    if (depth > stats->deepest) stats->deepest = depth;
    switch (v->tag) {
    case NUL: break;
    case NUM: stats->sum += v->num; break;
    case STR: stats->bytes += (long)strlen(v->str); break;
    case ARR:
        for (size_t i = 0; i < v->len; i++) walk(&v->items[i], depth + 1, stats);
        break;
    case OBJ:
        for (size_t i = 0; i < v->len; i++) {
            stats->bytes += (long)strlen(v->keys[i]);
            walk(&v->items[i], depth + 1, stats);
        }
        break;
    }
}

static void release(Value *v) {
    if (v->tag == STR) free(v->str);
    for (size_t i = 0; i < v->len; i++) {
        release(&v->items[i]);
        if (v->tag == OBJ) free(v->keys[i]);
    }
    free(v->items);
    free(v->keys);
}

int main(void) {
    Str text = {0};
    long seed = 17;
    for (int i = 0; i < 270000; i++) {
        gen(&text, &seed, 0);
        put(&text, "\n");
    }
    Parser p = {(const unsigned char *)text.buf, text.len, 0};
    Stats stats = {0};
    long docs = 0;
    for (;;) {
        skip_ws(&p);
        if (p.pos >= p.len) break;
        Value doc = parse_value(&p);
        walk(&doc, 0, &stats);
        release(&doc);
        docs++;
    }
    printf("len %zu docs %ld nodes %ld sum %ld bytes %ld deepest %ld\n", text.len, docs, stats.nodes, stats.sum, stats.bytes, stats.deepest);
    free(text.buf);
    return 0;
}
