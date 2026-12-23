#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    long records = 3000000;
    size_t cap = (size_t)records * 32 + 1;
    unsigned char *text = malloc(cap);
    size_t at = 0;
    for (long i = 0; i < records; i++) {
        at += (size_t)snprintf((char *)text + at, cap - at, "{\"id\":%ld,\"score\":%ld}\n", i, (i * 7) % 100);
    }
    long lines = 0, digits = 0;
    for (size_t i = 0; i < at; i++) {
        if (text[i] == 10) lines++;
        if (text[i] >= '0' && text[i] <= '9') digits++;
    }
    printf("len %ld records %ld digits %ld\n", (long)at, lines, digits);
    free(text);
    return 0;
}
