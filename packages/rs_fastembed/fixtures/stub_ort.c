// A small stand-in for ONNX Runtime, for the tests of the shim. For each token its output holds
// the id, the mask and how many inputs there are. The name of the model says what it is like:
// "bad" does not load, "fails" does not run, "types" takes token_type_ids, "ints" gives integers,
// "several" has more than one output, one with a long name. "live" does not load and tells how
// many sessions and values are not released yet.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "onnxruntime_c_api.h"

#ifndef VERSION
#define VERSION "1.99.0"
#endif
#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT __attribute__((visibility("default")))
#endif

struct OrtStatus { const char *text; };
struct OrtSession { char model[1024]; };
struct OrtValue { int64_t dims[3]; int64_t *ids; float *made; int ints; };

static OrtAllocator memory;
static OrtApi api;
static OrtApiBase base;
static int live;  // sessions and values that are not released

static OrtStatus *fail(const char *text) {
    OrtStatus *s = malloc(sizeof *s);
    s->text = text;
    return s;
}
static const char *ORT_API_CALL message(const OrtStatus *s) { return s->text; }
static void ORT_API_CALL free_status(OrtStatus *s) { free(s); }
static OrtStatus *ORT_API_CALL env(OrtLoggingLevel l, const char *id, OrtEnv **out) {
    (void)l; (void)id; *out = (OrtEnv *)&base; return NULL;
}
static OrtStatus *ORT_API_CALL quiet(const OrtEnv *e) { (void)e; return NULL; }
static OrtStatus *ORT_API_CALL options(OrtSessionOptions **out) {
    *out = (OrtSessionOptions *)&base; return NULL;
}
static OrtStatus *ORT_API_CALL level(OrtSessionOptions *o, GraphOptimizationLevel l) {
    (void)o; return l == ORT_ENABLE_ALL ? NULL : fail("level");
}
static OrtStatus *ORT_API_CALL threads(OrtSessionOptions *o, int n) {
    (void)o; return n == 3 ? fail("three threads") : NULL;
}
static void ORT_API_CALL free_options(OrtSessionOptions *o) { (void)o; }
static OrtStatus *ORT_API_CALL session(const OrtEnv *e, const ORTCHAR_T *path,
                                       const OrtSessionOptions *o, OrtSession **out) {
    (void)e; (void)o;
    OrtSession *s = calloc(1, sizeof *s);
    // The name of the file only.
    const ORTCHAR_T *name = path;
    for (const ORTCHAR_T *c = path; *c; c++) {
        if (*c == '/' || *c == '\\') name = c + 1;
    }
    for (int i = 0; name[i] && i < 1023; i++) s->model[i] = (char)name[i];
    if (strstr(s->model, "live")) {
        static char told[32];
        free(s);
        snprintf(told, sizeof told, "%d live", live);
        return fail(told);
    }
    if (strstr(s->model, "bad")) { free(s); return fail("a bad model"); }
    live++;
    *out = s;
    return NULL;
}
static void ORT_API_CALL free_session(OrtSession *s) { live--; free(s); }
static OrtStatus *ORT_API_CALL info(enum OrtAllocatorType t, enum OrtMemType m, OrtMemoryInfo **out) {
    (void)t; (void)m; *out = (OrtMemoryInfo *)&base; return NULL;
}
static void ORT_API_CALL free_info(OrtMemoryInfo *m) { (void)m; }
static OrtStatus *ORT_API_CALL inputs(const OrtSession *s, size_t *n) {
    *n = strstr(s->model, "types") ? 3 : 2; return NULL;
}
static OrtStatus *ORT_API_CALL outputs(const OrtSession *s, size_t *n) {
    *n = strstr(s->model, "several") ? 2 : 1; return NULL;
}
static char *copy(const char *text) {
    char *out = malloc(strlen(text) + 1);
    return strcpy(out, text);
}
static OrtStatus *ORT_API_CALL input(const OrtSession *s, size_t i, OrtAllocator *a, char **out) {
    static const char *names[] = {"input_ids", "attention_mask", "token_type_ids"};
    (void)s; (void)a; *out = copy(names[i]); return NULL;
}
static OrtStatus *ORT_API_CALL output(const OrtSession *s, size_t i, OrtAllocator *a, char **out) {
    (void)a;
    static char pooler[400];
    memset(pooler, 'p', sizeof pooler - 1);
    *out = copy(strstr(s->model, "several") ? (i ? "last_hidden_state" : pooler) : "any");
    return NULL;
}
static OrtStatus *ORT_API_CALL default_memory(OrtAllocator **out) { *out = &memory; return NULL; }
static OrtStatus *ORT_API_CALL free_name(OrtAllocator *a, void *p) { (void)a; free(p); return NULL; }
static OrtStatus *ORT_API_CALL tensor(const OrtMemoryInfo *m, void *data, size_t bytes,
                                      const int64_t *shape, size_t rank,
                                      ONNXTensorElementDataType t, OrtValue **out) {
    (void)m;
    if (rank != 2 || t != ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64 ||
        bytes != (size_t)(shape[0] * shape[1]) * 8) return fail("a bad input");
    OrtValue *v = calloc(1, sizeof *v);
    v->dims[0] = shape[0];
    v->dims[1] = shape[1];
    v->ids = data;
    live++;
    *out = v;
    return NULL;
}
static OrtStatus *ORT_API_CALL run(OrtSession *s, const OrtRunOptions *r, const char *const *names,
                                   const OrtValue *const *given, size_t count,
                                   const char *const *wanted, size_t wanted_count, OrtValue **out) {
    static const char *known[] = {"input_ids", "attention_mask", "token_type_ids"};
    (void)r;
    for (size_t i = 0; i < count; i++) {
        if (strcmp(names[i], known[i])) return fail("a bad input name");
    }
    if (strstr(s->model, "fails")) return fail("a bad run");
    if (wanted_count != 1 || strcmp(wanted[0], strstr(s->model, "several") ? "last_hidden_state" : "any"))
        return fail("a bad output");
    OrtValue *v = calloc(1, sizeof *v);
    int64_t n = given[0]->dims[0] * given[0]->dims[1];
    v->dims[0] = given[0]->dims[0];
    v->dims[1] = given[0]->dims[1];
    v->dims[2] = 3;
    v->made = malloc((size_t)(n ? n : 1) * 3 * sizeof(float));
    v->ints = strstr(s->model, "ints") != NULL;
    for (int64_t i = 0; i < n; i++) {
        v->made[3 * i] = (float)given[0]->ids[i];
        v->made[3 * i + 1] = (float)given[1]->ids[i];
        v->made[3 * i + 2] = (float)count;
    }
    live++;
    *out = v;
    return NULL;
}
static void ORT_API_CALL free_value(OrtValue *v) { live--; free(v->made); free(v); }
static OrtStatus *ORT_API_CALL is_tensor(const OrtValue *v, int *out) { (void)v; *out = 1; return NULL; }
static OrtStatus *ORT_API_CALL shape(const OrtValue *v, OrtTensorTypeAndShapeInfo **out) {
    *out = (OrtTensorTypeAndShapeInfo *)v; return NULL;
}
static OrtStatus *ORT_API_CALL kind(const OrtTensorTypeAndShapeInfo *i, enum ONNXTensorElementDataType *out) {
    *out = ((const OrtValue *)i)->ints ? ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64 : ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT;
    return NULL;
}
static OrtStatus *ORT_API_CALL rank(const OrtTensorTypeAndShapeInfo *i, size_t *n) { (void)i; *n = 3; return NULL; }
static OrtStatus *ORT_API_CALL dims(const OrtTensorTypeAndShapeInfo *i, int64_t *out, size_t n) {
    memcpy(out, ((const OrtValue *)i)->dims, n * sizeof(int64_t)); return NULL;
}
static OrtStatus *ORT_API_CALL data(OrtValue *v, void **out) { *out = v->made; return NULL; }
static void ORT_API_CALL free_shape(OrtTensorTypeAndShapeInfo *i) { (void)i; }

static const OrtApi *ORT_API_CALL get(uint32_t version) { return version == 17 ? &api : NULL; }
static const char *ORT_API_CALL version(void) { return VERSION; }

EXPORT const OrtApiBase *ORT_API_CALL OrtGetApiBase(void) {
    api.GetErrorMessage = message;
    api.ReleaseStatus = free_status;
    api.CreateEnv = env;
    api.DisableTelemetryEvents = quiet;
    api.CreateSessionOptions = options;
    api.SetSessionGraphOptimizationLevel = level;
    api.SetIntraOpNumThreads = threads;
    api.ReleaseSessionOptions = free_options;
    api.CreateSession = session;
    api.ReleaseSession = free_session;
    api.CreateCpuMemoryInfo = info;
    api.ReleaseMemoryInfo = free_info;
    api.SessionGetInputCount = inputs;
    api.SessionGetOutputCount = outputs;
    api.SessionGetInputName = input;
    api.SessionGetOutputName = output;
    api.GetAllocatorWithDefaultOptions = default_memory;
    api.AllocatorFree = free_name;
    api.CreateTensorWithDataAsOrtValue = tensor;
    api.Run = run;
    api.ReleaseValue = free_value;
    api.IsTensor = is_tensor;
    api.GetTensorTypeAndShape = shape;
    api.GetTensorElementType = kind;
    api.GetDimensionsCount = rank;
    api.GetDimensions = dims;
    api.GetTensorMutableData = data;
    api.ReleaseTensorTypeAndShapeInfo = free_shape;
    base.GetApi = get;
    base.GetVersionString = version;
    return &base;
}
