#ifndef SHIBA_SHERPA_H
#define SHIBA_SHERPA_H

#include <stdint.h>

// sherpa-onnx is dlopen'ed by `shiba_sherpa_load`; nothing is linked but libdl.
// Calls that can fail take `err`/`err_cap` and write a NUL-terminated message on -1.

/// dlopen `lib_path`, resolve the symbols used, require the library's version to equal
/// `expected_version`. Idempotent for the same path; another path is an error.
int32_t shiba_sherpa_load(const char *lib_path, const char *expected_version, char *err,
                          int32_t err_cap);

/// A transducer recognizer; returns a handle (> 0), or 0 with `err` set.
int64_t shiba_sherpa_recognizer_new(const char *encoder, const char *decoder, const char *joiner,
                                    const char *tokens, const char *model_type,
                                    int32_t num_threads, char *err, int32_t err_cap);

/// One stream per call. `*tokens` is `*count` NUL-terminated tokens back to back;
/// `*timestamps`/`*durations` hold `*count` floats. With no timestamps `*count` is 0.
/// `rate` must be 8000-192000 with lcm(rate, 16000) <= INT32_MAX (-1 otherwise); under 10 ms of audio gives empty text.
/// Free the outputs with `shiba_sherpa_result_free`.
int32_t shiba_sherpa_decode(int64_t rec, int32_t rate, const float *samples, int64_t n,
                            char **text, int32_t *count, char **tokens, float **timestamps,
                            float **durations, char *err, int32_t err_cap);

void shiba_sherpa_result_free(char *text, char *tokens, float *timestamps, float *durations);

void shiba_sherpa_recognizer_free(int64_t rec);

#endif
