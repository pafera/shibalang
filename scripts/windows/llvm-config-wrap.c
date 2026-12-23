/* `llvm-config` for llvm-sys, over the LLVM release archive's own
   (scripts/setup-llvm-windows.ps1, docs/windows.md).

   The archive's `llvm-config --system-libs` names the build machine's zstd
   by absolute path (`S:/.../zstd_static.lib`), which rustc's `-l` reads as a
   `name:rename` pair. This forwards every call to the real `llvm-config`
   (REAL, set when compiling) and prints such a word as its file name only;
   the setup script puts that library in the archive's `lib`. */
#include <fcntl.h>
#include <io.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef REAL
#error "compile with -DREAL=\"<path of the real llvm-config.exe>\""
#endif

int main(int argc, char **argv) {
    char cmd[32768];
    size_t used = 0;
    /* `cmd /c` strips the outer quotes: "\"real\" \"arg\" ...". */
    used += (size_t)snprintf(cmd + used, sizeof cmd - used, "\"\"%s\"", REAL);
    for (int i = 1; i < argc && used < sizeof cmd; i++) {
        used += (size_t)snprintf(cmd + used, sizeof cmd - used, " \"%s\"", argv[i]);
    }
    if (used + 2 >= sizeof cmd) {
        fputs("llvm-config wrapper: arguments too long\n", stderr);
        return 2;
    }
    cmd[used++] = '"';
    cmd[used] = 0;
    /* llvm-sys reads `\n`, not `\r\n`. */
    _setmode(_fileno(stdout), _O_BINARY);
    FILE *real = _popen(cmd, "r");
    if (real == NULL) {
        return 1;
    }
    char word[4096];
    size_t n = 0;
    for (;;) {
        int c = fgetc(real);
        if (c == EOF || c == ' ' || c == '\n' || c == '\r') {
            word[n] = 0;
            if (n > 0) {
                const char *zstd = strstr(word, "zstd_static.lib");
                fputs(zstd != NULL && strchr(word, '/') != NULL ? zstd : word, stdout);
            }
            n = 0;
            if (c == EOF) {
                break;
            }
            if (c != '\r') {
                putchar(c);
            }
        } else if (n + 1 < sizeof word) {
            word[n++] = (char)c;
        }
    }
    return _pclose(real);
}
