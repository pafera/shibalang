#include <stdio.h>
#include <stdlib.h>

int main(void) {
    long n = 20000000;
    char *text = malloc((size_t)n * 9 + 1);
    long at = 0;
    long seed = 7;
    for (long i = 0; i < n; i++) {
        seed = (seed * 1103515245 + 12345) % 2147483648L;
        long length = (seed / 65536) % 8;
        for (long j = 0; j < length; j++) {
            long letter = (seed / (j + 1)) % 26;
            text[at++] = (char)('a' + letter % 6);
        }
        text[at++] = ' ';
    }
    long words = 0, letters = 0, longest = 0, run = 0;
    for (long i = 0; i < at; i++) {
        if (text[i] == ' ') {
            if (run > 0) {
                words++;
                letters += run;
                if (run > longest) longest = run;
                run = 0;
            }
        } else {
            run++;
        }
    }
    if (run > 0) {
        words++;
        letters += run;
        if (run > longest) longest = run;
    }
    printf("words %ld letters %ld longest %ld\n", words, letters, longest);
    free(text);
    return 0;
}
