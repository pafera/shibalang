#ifndef SHIBA_ORT_H
#define SHIBA_ORT_H

#include <stdint.h>

// ONNX Runtime is opened by `shiba_ort_load`; nothing is linked but libdl.
// Calls that can fail write a NUL-terminated message to `err`, of `cap` bytes.

/// Open the library at `path`. A handle, or 0. It is never closed: threads of it may run.
int64_t shiba_ort_load(const char *path, char *err, int32_t cap);

/// Load a model with `threads` threads, or as many as the runtime likes for 0. A handle, or 0.
int64_t shiba_ort_open(int64_t library, const char *model, int32_t threads, char *err,
                       int32_t cap);

/// The name of input or, if `output` is not 0, output `index`. Its length, or -1 if there is none.
int32_t shiba_ort_name(int64_t session, int32_t output, int32_t index, char *name, int32_t cap);

/// Run the model on `rows` times `columns` numbers; `types` may be null. A handle, or 0. `*data`
/// are the numbers of `output` and `dims` its shape, of `*rank` parts, 8 at most, until
/// `shiba_ort_result_free`.
int64_t shiba_ort_run(int64_t session, const int64_t *ids, const int64_t *mask,
                      const int64_t *types, int64_t rows, int64_t columns, const char *output,
                      const float **data, int64_t *dims, int32_t *rank, char *err, int32_t cap);

void shiba_ort_result_free(int64_t session, int64_t result);

void shiba_ort_free(int64_t session);

#endif
