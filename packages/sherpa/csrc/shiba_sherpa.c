#include "shiba_sherpa.h"

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#include <pthread.h>
#endif
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "c-api.h"

static struct {
    const char *(*version)(void);
    const SherpaOnnxOfflineRecognizer *(*create)(const SherpaOnnxOfflineRecognizerConfig *);
    void (*destroy)(const SherpaOnnxOfflineRecognizer *);
    const SherpaOnnxOfflineStream *(*stream_new)(const SherpaOnnxOfflineRecognizer *);
    void (*stream_free)(const SherpaOnnxOfflineStream *);
    void (*accept)(const SherpaOnnxOfflineStream *, int32_t, const float *, int32_t);
    void (*decode)(const SherpaOnnxOfflineRecognizer *, const SherpaOnnxOfflineStream *);
    const SherpaOnnxOfflineRecognizerResult *(*result)(const SherpaOnnxOfflineStream *);
    void (*result_free)(const SherpaOnnxOfflineRecognizerResult *);
} api;

#ifdef _WIN32
static SRWLOCK lock = SRWLOCK_INIT;
#define LOCK() AcquireSRWLockExclusive(&lock)
#define UNLOCK() ReleaseSRWLockExclusive(&lock)
#define dlsym(h, name) ((void *)GetProcAddress((HMODULE)(h), (name)))
#define dlclose(h) FreeLibrary((HMODULE)(h))

// LoadLibraryW of the UTF-8 path; NULL with the reason in `why` on failure.
static void *win_open(const char *path, char *why, size_t why_cap) {
    int w = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    wchar_t *wide = w > 0 ? (wchar_t *)malloc((size_t)w * sizeof(wchar_t)) : NULL;
    if (wide == NULL || MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wide, w) != w) {
        free(wide);
        snprintf(why, why_cap, "path is not valid UTF-8");
        return NULL;
    }
    HMODULE h = LoadLibraryW(wide);
    free(wide);
    if (h == NULL) {
        DWORD e = GetLastError();
        DWORD n = FormatMessageA(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, NULL,
                                 e, 0, why, (DWORD)why_cap, NULL);
        while (n > 0 && (why[n - 1] == '\r' || why[n - 1] == '\n' || why[n - 1] == ' ')) {
            why[--n] = 0;
        }
        if (n == 0) snprintf(why, why_cap, "Win32 error %lu", (unsigned long)e);
    }
    return h;
}
#else
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
#define LOCK() pthread_mutex_lock(&lock)
#define UNLOCK() pthread_mutex_unlock(&lock)
#endif
static void *handle;
static char loaded_path[1024];

static void set_err(char *err, int32_t cap, const char *format, ...) {
    va_list args;
    if (err == NULL || cap <= 0) return;
    va_start(args, format);
    vsnprintf(err, (size_t)cap, format, args);
    va_end(args);
}

int32_t shiba_sherpa_load(const char *lib_path, const char *expected_version, char *err,
                          int32_t err_cap) {
    int32_t rc = -1;
    LOCK();
    if (handle != NULL) {
        if (strcmp(loaded_path, lib_path) == 0) {
            rc = 0;
        } else {
            set_err(err, err_cap, "sherpa-onnx is already loaded from %s", loaded_path);
        }
        goto done;
    }
#ifdef _WIN32
    char win_why[512];
    void *h = win_open(lib_path, win_why, sizeof win_why);
    if (h == NULL) {
        set_err(err, err_cap, "cannot load %s: %s", lib_path, win_why);
        goto done;
    }
#else
    void *h = dlopen(lib_path, RTLD_NOW | RTLD_LOCAL);
    if (h == NULL) {
        const char *why = dlerror();
        set_err(err, err_cap, "cannot load %s: %s", lib_path, why ? why : "unknown");
        goto done;
    }
#endif
#define SYM(field, name) \
    do { \
        *(void **)&api.field = dlsym(h, name); \
        if (api.field == NULL) { \
            set_err(err, err_cap, "missing symbol %s", name); \
            memset(&api, 0, sizeof api); \
            dlclose(h); \
            goto done; \
        } \
    } while (0)
    SYM(version, "SherpaOnnxGetVersionStr");
    const char *got = api.version();
    if (got == NULL || strcmp(got, expected_version) != 0) {
        set_err(err, err_cap, "sherpa-onnx %s is not the pinned %s", got ? got : "(none)",
                expected_version);
        memset(&api, 0, sizeof api);
        dlclose(h);
        goto done;
    }
    SYM(create, "SherpaOnnxCreateOfflineRecognizer");
    SYM(destroy, "SherpaOnnxDestroyOfflineRecognizer");
    SYM(stream_new, "SherpaOnnxCreateOfflineStream");
    SYM(stream_free, "SherpaOnnxDestroyOfflineStream");
    SYM(accept, "SherpaOnnxAcceptWaveformOffline");
    SYM(decode, "SherpaOnnxDecodeOfflineStream");
    SYM(result, "SherpaOnnxGetOfflineStreamResult");
    SYM(result_free, "SherpaOnnxDestroyOfflineRecognizerResult");
#undef SYM
    handle = h;
    snprintf(loaded_path, sizeof loaded_path, "%s", lib_path);
    rc = 0;
done:
    UNLOCK();
    return rc;
}

static int ready(char *err, int32_t err_cap) {
    LOCK();
    int ok = handle != NULL;
    UNLOCK();
    if (!ok) set_err(err, err_cap, "sherpa-onnx is not loaded");
    return ok;
}

int64_t shiba_sherpa_recognizer_new(const char *encoder, const char *decoder, const char *joiner,
                                    const char *tokens, const char *model_type,
                                    int32_t num_threads, char *err, int32_t err_cap) {
    if (!ready(err, err_cap)) return 0;
    SherpaOnnxOfflineRecognizerConfig config;
    memset(&config, 0, sizeof config);
    config.model_config.transducer.encoder = encoder;
    config.model_config.transducer.decoder = decoder;
    config.model_config.transducer.joiner = joiner;
    config.model_config.tokens = tokens;
    config.model_config.num_threads = num_threads;
    config.model_config.provider = "cpu";
    config.model_config.model_type = model_type;
    config.decoding_method = "greedy_search";
    config.feat_config.sample_rate = 16000;
    config.feat_config.feature_dim = 80;
    const SherpaOnnxOfflineRecognizer *rec = api.create(&config);
    if (rec == NULL) {
        set_err(err, err_cap, "sherpa-onnx rejected the model configuration");
        return 0;
    }
    return (int64_t)(intptr_t)rec;
}

static char *dup_bytes(const char *src, size_t n) {
    char *out = malloc(n ? n : 1);
    if (out != NULL && n) memcpy(out, src, n);
    return out;
}

int32_t shiba_sherpa_decode(int64_t rec, int32_t rate, const float *samples, int64_t n,
                            char **text, int32_t *count, char **tokens, float **timestamps,
                            float **durations, char *err, int32_t err_cap) {
    *text = NULL;
    *count = 0;
    *tokens = NULL;
    *timestamps = NULL;
    *durations = NULL;
    if (!ready(err, err_cap)) return -1;
    if (rec == 0 || n < 0 || n > INT32_MAX) {
        set_err(err, err_cap, "invalid recognizer or sample count");
        return -1;
    }
    // Out of range rates abort (0) or hang (1, INT32_MAX) in sherpa's resampler.
    // Also abort when lcm(rate, 16000) > INT32_MAX (uncaught Ort::Exception).
    int64_t a = rate, b = 16000;
    while (b != 0 && rate >= 8000 && rate <= 192000) {
        int64_t t = a % b;
        a = b;
        b = t;
    }
    if (rate < 8000 || rate > 192000 || (int64_t)rate / a * 16000 > INT32_MAX) {
        set_err(err, err_cap, "unsupported sample rate %d Hz (8000-192000, lcm with 16000 <= 2^31-1)", rate);
        return -1;
    }
    // Under one 10 ms frame, the encoder throws an uncaught Ort::Exception (abort).
    if (n * 100 < rate) {
        *text = dup_bytes("", 1);
        if (*text == NULL) {
            set_err(err, err_cap, "out of memory");
            return -1;
        }
        return 0;
    }
    const SherpaOnnxOfflineRecognizer *r = (const SherpaOnnxOfflineRecognizer *)(intptr_t)rec;
    const SherpaOnnxOfflineStream *s = api.stream_new(r);
    if (s == NULL) {
        set_err(err, err_cap, "sherpa-onnx could not create a stream");
        return -1;
    }
    api.accept(s, rate, samples, (int32_t)n);
    api.decode(r, s);
    const SherpaOnnxOfflineRecognizerResult *res = api.result(s);
    int32_t rc = -1;
    if (res == NULL) {
        set_err(err, err_cap, "sherpa-onnx returned no result");
        goto out;
    }
    const char *t = res->text ? res->text : "";
    *text = dup_bytes(t, strlen(t) + 1);
    int32_t k = res->timestamps != NULL && res->tokens_arr != NULL ? res->count : 0;
    size_t bytes = 0;
    for (int32_t i = 0; i < k; i++) bytes += strlen(res->tokens_arr[i]) + 1;
    char *toks = malloc(bytes ? bytes : 1);
    float *ts = malloc(sizeof(float) * (size_t)(k ? k : 1));
    float *du = calloc((size_t)(k ? k : 1), sizeof(float));
    if (*text == NULL || toks == NULL || ts == NULL || du == NULL) {
        free(*text);
        free(toks);
        free(ts);
        free(du);
        *text = NULL;
        set_err(err, err_cap, "out of memory");
        goto out;
    }
    char *p = toks;
    for (int32_t i = 0; i < k; i++) {
        size_t len = strlen(res->tokens_arr[i]) + 1;
        memcpy(p, res->tokens_arr[i], len);
        p += len;
    }
    if (k) memcpy(ts, res->timestamps, sizeof(float) * (size_t)k);
    if (k && res->durations != NULL) memcpy(du, res->durations, sizeof(float) * (size_t)k);
    *count = k;
    *tokens = toks;
    *timestamps = ts;
    *durations = du;
    rc = 0;
out:
    if (res != NULL) api.result_free(res);
    api.stream_free(s);
    return rc;
}

void shiba_sherpa_result_free(char *text, char *tokens, float *timestamps, float *durations) {
    free(text);
    free(tokens);
    free(timestamps);
    free(durations);
}

void shiba_sherpa_recognizer_free(int64_t rec) {
    if (rec != 0 && ready(NULL, 0)) api.destroy((const SherpaOnnxOfflineRecognizer *)(intptr_t)rec);
}
