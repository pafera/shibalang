#include "shiba_ort.h"

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "onnxruntime_c_api.h"

typedef struct {
    const OrtApi *api;
    OrtEnv *env;
} Library;

typedef struct {
    const OrtApi *api;
    OrtSession *session;
    OrtMemoryInfo *memory;
} Session;

typedef const OrtApiBase *(ORT_API_CALL *GetBase)(void);

#ifdef _WIN32
// The text in UTF-16, to be freed; NULL if it is not UTF-8.
static wchar_t *wide(const char *text) {
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, -1, NULL, 0);
    wchar_t *out = n > 0 ? malloc((size_t)n * sizeof(wchar_t)) : NULL;
    if (out != NULL) MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, -1, out, n);
    return out;
}
#endif

static GetBase open_library(const char *path, char *err, int32_t cap) {
#ifdef _WIN32
    wchar_t *name = wide(path);
    // The libraries that it needs are looked for beside it, beside the program and in the
    // system's folder, never in the current one. This takes no `/`.
    for (wchar_t *c = name; c != NULL && *c; c++) {
        if (*c == L'/') *c = L'\\';
    }
    HMODULE h = name ? LoadLibraryExW(name, NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
                                                      LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
                     : NULL;
    DWORD code = GetLastError();
    free(name);
    if (h == NULL) {
        snprintf(err, (size_t)cap, "Win32 error %lu: cannot load %s", (unsigned long)code, path);
        return NULL;
    }
    GetBase base = (GetBase)(void *)GetProcAddress(h, "OrtGetApiBase");
#else
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (h == NULL) {
        const char *why = dlerror();
        snprintf(err, (size_t)cap, "%s: cannot load %s", why ? why : "unknown", path);
        return NULL;
    }
    GetBase base;
    *(void **)&base = dlsym(h, "OrtGetApiBase");
#endif
    if (base == NULL) snprintf(err, (size_t)cap, "no ONNX Runtime: %s", path);
    return base;
}

// Whether `status` is an error; its message goes to `err`.
static int failed(const OrtApi *api, OrtStatus *status, char *err, int32_t cap) {
    if (status == NULL) return 0;
    snprintf(err, (size_t)cap, "%s", api->GetErrorMessage(status));
    api->ReleaseStatus(status);
    return 1;
}

int64_t shiba_ort_load(const char *path, char *err, int32_t cap) {
    GetBase get = open_library(path, err, cap);
    if (get == NULL) return 0;
    const OrtApiBase *base = get();
    const char *version = base->GetVersionString();
    // An older one has no table for this version, and says so on stderr when asked for it.
    int major = 0, minor = 0;
    sscanf(version, "%d.%d", &major, &minor);
    const OrtApi *api = major > 1 || (major == 1 && minor >= ORT_API_VERSION)
                            ? base->GetApi(ORT_API_VERSION)
                            : NULL;
    if (api == NULL) {
        snprintf(err, (size_t)cap, "ONNX Runtime %s %s: %s", version,
                 major > 1 ? "no longer has the functions of 1.17" : "is too old, 1.17 is needed",
                 path);
        return 0;
    }
    Library *library = calloc(1, sizeof *library);
    if (library == NULL) return 0;
    library->api = api;
    if (failed(api, api->CreateEnv(ORT_LOGGING_LEVEL_ERROR, "fastembed", &library->env), err, cap)) {
        free(library);
        return 0;
    }
    // Microsoft's builds for Windows report their use otherwise.
    OrtStatus *status = api->DisableTelemetryEvents(library->env);
    if (status != NULL) api->ReleaseStatus(status);
    return (int64_t)(intptr_t)library;
}

int64_t shiba_ort_open(int64_t handle, const char *model, int32_t threads, char *err,
                       int32_t cap) {
    const Library *library = (const Library *)(intptr_t)handle;
    const OrtApi *api = library->api;
    OrtSessionOptions *options = NULL;
    Session *session = calloc(1, sizeof *session);
    if (session == NULL) return 0;
    session->api = api;
#ifdef _WIN32
    wchar_t *path = wide(model);
#else
    const char *path = model;
#endif
    int bad = path == NULL || failed(api, api->CreateSessionOptions(&options), err, cap) ||
              failed(api, api->SetSessionGraphOptimizationLevel(options, ORT_ENABLE_ALL), err, cap) ||
              (threads > 0 && failed(api, api->SetIntraOpNumThreads(options, threads), err, cap)) ||
              failed(api, api->CreateSession(library->env, path, options, &session->session), err, cap) ||
              failed(api, api->CreateCpuMemoryInfo(OrtArenaAllocator, OrtMemTypeDefault, &session->memory), err, cap);
    if (options != NULL) api->ReleaseSessionOptions(options);
#ifdef _WIN32
    free(path);
#endif
    if (bad) {
        shiba_ort_free((int64_t)(intptr_t)session);
        return 0;
    }
    return (int64_t)(intptr_t)session;
}

int32_t shiba_ort_name(int64_t handle, int32_t output, int32_t index, char *name, int32_t cap) {
    const Session *s = (const Session *)(intptr_t)handle;
    char err[8];
    size_t count = 0;
    OrtAllocator *memory = NULL;
    char *found = NULL;
    if (failed(s->api, output ? s->api->SessionGetOutputCount(s->session, &count)
                              : s->api->SessionGetInputCount(s->session, &count), err, sizeof err) ||
        index < 0 || (size_t)index >= count ||
        failed(s->api, s->api->GetAllocatorWithDefaultOptions(&memory), err, sizeof err) ||
        failed(s->api, output ? s->api->SessionGetOutputName(s->session, (size_t)index, memory, &found)
                              : s->api->SessionGetInputName(s->session, (size_t)index, memory, &found),
               err, sizeof err)) {
        return -1;
    }
    int32_t length = (int32_t)strlen(found);
    snprintf(name, (size_t)cap, "%s", found);
    failed(s->api, s->api->AllocatorFree(memory, found), err, sizeof err);
    return length;
}

int64_t shiba_ort_run(int64_t handle, const int64_t *ids, const int64_t *mask,
                      const int64_t *types, int64_t rows, int64_t columns, const char *output,
                      const float **data, int64_t *dims, int32_t *rank, char *err, int32_t cap) {
    const Session *s = (const Session *)(intptr_t)handle;
    const OrtApi *api = s->api;
    const char *names[3] = {"input_ids", "attention_mask", "token_type_ids"};
    const int64_t *given[3] = {ids, mask, types};
    const int64_t shape[2] = {rows, columns};
    OrtValue *inputs[3] = {NULL, NULL, NULL};
    size_t count = types == NULL ? 2 : 3;
    OrtValue *result = NULL;
    OrtTensorTypeAndShapeInfo *info = NULL;
    ONNXTensorElementDataType kind = ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
    size_t parts = 0;
    int ok = 1, tensor = 0;
    for (size_t i = 0; ok && i < count; i++) {
        // The runtime does not write to its inputs.
        ok = !failed(api, api->CreateTensorWithDataAsOrtValue(
                              s->memory, (void *)(uintptr_t)given[i],
                              (size_t)(rows * columns) * sizeof(int64_t), shape, 2,
                              ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &inputs[i]), err, cap);
    }
    ok = ok && !failed(api, api->Run(s->session, NULL, names, (const OrtValue *const *)inputs, count,
                                     &output, 1, &result), err, cap);
    if (ok && (failed(api, api->IsTensor(result, &tensor), err, cap) || !tensor)) {
        snprintf(err, (size_t)cap, "the output %s is not a tensor", output);
        ok = 0;
    }
    ok = ok && !failed(api, api->GetTensorTypeAndShape(result, &info), err, cap) &&
         !failed(api, api->GetTensorElementType(info, &kind), err, cap) &&
         !failed(api, api->GetDimensionsCount(info, &parts), err, cap);
    if (ok && (kind != ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT || parts > 8)) {
        snprintf(err, (size_t)cap, "the output %s has numbers of kind %d in %d dimensions", output,
                 (int)kind, (int)parts);
        ok = 0;
    }
    ok = ok && !failed(api, api->GetDimensions(info, dims, parts), err, cap) &&
         !failed(api, api->GetTensorMutableData(result, (void **)(uintptr_t)data), err, cap);
    *rank = (int32_t)parts;
    if (info != NULL) api->ReleaseTensorTypeAndShapeInfo(info);
    for (size_t i = 0; i < count; i++) {
        if (inputs[i] != NULL) api->ReleaseValue(inputs[i]);
    }
    if (!ok && result != NULL) api->ReleaseValue(result);
    return ok ? (int64_t)(intptr_t)result : 0;
}

void shiba_ort_result_free(int64_t handle, int64_t result) {
    const Session *s = (const Session *)(intptr_t)handle;
    s->api->ReleaseValue((OrtValue *)(intptr_t)result);
}

void shiba_ort_free(int64_t handle) {
    Session *s = (Session *)(intptr_t)handle;
    if (s->session != NULL) s->api->ReleaseSession(s->session);
    if (s->memory != NULL) s->api->ReleaseMemoryInfo(s->memory);
    free(s);
}
