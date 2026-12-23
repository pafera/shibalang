#include <stdio.h>
#include <stdlib.h>

typedef struct {
    int copy;
    size_t a, b; // literal: a = byte; copy: a = offset, b = length
} Token;

typedef struct {
    Token *items;
    size_t len, cap;
} Tokens;

static long next(long *seed) {
    *seed = (*seed * 1103515245 + 12345) % 2147483648L;
    return *seed / 65536;
}

static unsigned char *generate(size_t n) {
    long seed = 11;
    unsigned char *data = malloc(n);
    size_t len = 0;
    while (len < n) {
        size_t pos = len;
        if (pos >= 64 && next(&seed) % 3 != 0) {
            size_t window = pos < 4096 ? pos : 4096;
            size_t off = (size_t)next(&seed) % window + 1;
            size_t count = (size_t)next(&seed) % 32 + 3;
            size_t k = 0;
            while (k < count && len < n) {
                data[len] = data[len - off];
                len++;
                k++;
            }
        } else {
            data[len++] = (unsigned char)(next(&seed) % 64);
        }
    }
    return data;
}

static void emit(Tokens *t, Token token) {
    if (t->len == t->cap) {
        t->cap = t->cap ? t->cap * 2 : 1024;
        t->items = realloc(t->items, t->cap * sizeof(Token));
    }
    t->items[t->len++] = token;
}

static Tokens compress(const unsigned char *data, size_t n) {
    long *head = malloc(65536 * sizeof(long));
    for (int i = 0; i < 65536; i++) head[i] = -1;
    Tokens tokens = {0};
    size_t pos = 0;
    while (pos < n) {
        size_t best = 0, best_off = 0;
        if (pos + 3 <= n) {
            size_t h = ((size_t)data[pos] * 961 + (size_t)data[pos + 1] * 31 + data[pos + 2]) % 65536;
            long cand = head[h];
            head[h] = (long)pos;
            if (cand >= 0 && pos - (size_t)cand <= 4096) {
                size_t c = (size_t)cand, len = 0;
                while (pos + len < n && len < 258 && data[c + len] == data[pos + len]) len++;
                if (len >= 3) {
                    best = len;
                    best_off = pos - c;
                }
            }
        }
        if (best >= 3) {
            Token t = {1, best_off, best};
            emit(&tokens, t);
            pos += best;
        } else {
            Token t = {0, data[pos], 0};
            emit(&tokens, t);
            pos++;
        }
    }
    free(head);
    return tokens;
}

static unsigned char *decompress(const Tokens *tokens, size_t n, size_t *out_len) {
    unsigned char *out = malloc(n);
    size_t len = 0;
    for (size_t i = 0; i < tokens->len; i++) {
        const Token *t = &tokens->items[i];
        if (!t->copy) {
            out[len++] = (unsigned char)t->a;
        } else {
            size_t start = len - t->a;
            for (size_t k = 0; k < t->b; k++) {
                out[len] = out[start + k];
                len++;
            }
        }
    }
    *out_len = len;
    return out;
}

int main(void) {
    size_t n = 28000000;
    unsigned char *data = generate(n);
    Tokens tokens = compress(data, n);
    size_t restored_len;
    unsigned char *restored = decompress(&tokens, n, &restored_len);
    long literals = 0, copied = 0;
    for (size_t i = 0; i < tokens.len; i++) {
        if (tokens.items[i].copy) copied += (long)tokens.items[i].b;
        else literals++;
    }
    int same = restored_len == n;
    long checksum = 0;
    for (size_t i = 0; i < n; i++) {
        if (i < restored_len && restored[i] != data[i]) same = 0;
        checksum = (checksum * 131 + data[i]) % 1000000007L;
    }
    printf("tokens %zu literals %ld copied %ld roundtrip %s checksum %ld\n", tokens.len, literals, copied, same ? "true" : "false", checksum);
    free(data);
    free(restored);
    free(tokens.items);
    return 0;
}
