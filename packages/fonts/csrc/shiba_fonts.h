#ifndef SHIBA_FONTS_H
#define SHIBA_FONTS_H

#include <stdint.h>

// No system header is needed and nothing is linked but libdl: AppKit and the
// Objective-C runtime are dlopen'ed on first use, so a program that never
// enumerates fonts pays nothing at startup. The file compiles on every
// platform; off macOS every call answers "unavailable".
//
// A call that can fail takes `err`/`err_cap`: on a non-zero status the buffer
// holds a NUL-terminated message.
//
// Status: 0 ok, 3 unavailable (no AppKit, not macOS), 4 other, 5 invalid argument.

/// Writes the font family names as one packed buffer — each name's UTF-8 bytes
/// followed by a NUL — and sets `*out_len` to its full length; nothing is copied
/// when it is larger than `cap`, so the caller can size a retry. With
/// `monospace != 0`, only the families owning a fixed-pitch face are written.
/// `out_len` must not be NULL, `cap` must be >= 0, and `out` must not be NULL
/// when `cap > 0`; violations answer status 5 (invalid argument) and nothing
/// is dereferenced or copied.
int32_t shiba_fonts_list(int32_t monospace, uint8_t *out, int32_t cap, int32_t *out_len,
                         char *err, int32_t err_cap);

#endif
