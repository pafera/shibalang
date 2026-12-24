/* A native macOS window with a WKWebView in it, for `packages/webview`.
 *
 * The Objective-C side is written in plain C over the runtime
 * (`objc/runtime.h`, `objc/message.h`), the approach the `webview/webview`
 * library takes, so a program that uses this package needs no `.m`
 * compilation: the driver compiles `.c` sources and nothing else.
 *
 * Every handle is an int64_t so shiba never sees a pointer type: 0 is null.
 * A call that can fail takes `err`/`err_cap` and returns 0, leaving a
 * NUL-terminated message in the buffer.
 *
 * Everything AppKit runs on the main thread. The window entry points refuse a
 * call from another thread rather than corrupt the runtime;
 * `shiba_wv_app_dispatch` and `shiba_wv_app_quit` are safe from any thread.
 *
 * A callback is a plain C function pointer plus an opaque context, so the
 * shiba layer keeps its closures on its own side of the boundary. The context
 * is passed back unchanged and is never dereferenced here.
 */
#include "shiba_webview.h"

#include <limits.h>
#include <stdint.h>
#include <string.h>

/* Exact match, as Rust `browser_panel_loopback_tls.rs:34-36`: never a prefix
 * or suffix (`localhost.evil.com`, `127.0.0.1.nip.io`). */
int32_t shiba_wv_is_loopback_host(const char *host) {
    if (host == NULL) {
        return 0;
    }
    return strcmp(host, "127.0.0.1") == 0 || strcmp(host, "localhost") == 0 ||
           strcmp(host, "::1") == 0 || strcmp(host, "[::1]") == 0;
}

/* ---- drag and drop: the payload --------------------------------------- */

/* The encoding is the same on every platform, so it is written once here and
 * all three implementations call it: a test of the encoding runs anywhere,
 * and the decoder in lib.shiba is one pure function. */

/* Little-endian writers, so the payload is the same on any host. */
static void put_u8(uint8_t *out, int32_t *at, uint8_t value) {
    out[*at] = value;
    *at += 1;
}
static void put_u32(uint8_t *out, int32_t *at, uint32_t value) {
    for (int32_t shift = 0; shift < 32; shift += 8) {
        out[*at] = (uint8_t)((value >> shift) & 0xFF);
        *at += 1;
    }
}
static void put_i32(uint8_t *out, int32_t *at, int32_t value) {
    put_u32(out, at, (uint32_t)value);
}

static int32_t text_len(const char *text) {
    return (int32_t)(text == NULL ? 0 : strlen(text));
}

/* `SIZE_MAX` is "too big to encode": a drag whose paths sum past what one
 * payload can carry is dropped rather than encoded into a wrapped length. */
size_t shiba_wv_drop_encoded_len(int32_t kind, const char *const *paths,
                                 int32_t count) {
    if (count < 0) {
        count = 0;
    }
    /* Accumulated in `size_t` with an overflow check: paths summing past 2 GiB
     * wrap an `int32_t` negative, and `emit_drop`'s `malloc((size_t)need)`
     * then asks for a huge block. */
    size_t need = 1;
    if (kind == SHIBA_WV_DROP_ENTER || kind == SHIBA_WV_DROP_DROP) {
        need += 4;
        for (int32_t at = 0; at < count; at += 1) {
            size_t len = paths[at] == NULL ? 0 : strlen(paths[at]);
            if (need > (size_t)INT32_MAX - 4 || len > (size_t)INT32_MAX - need - 4) {
                return SIZE_MAX;
            }
            need += 4 + len;
        }
    }
    if (kind != SHIBA_WV_DROP_LEAVE) {
        need += 8;
    }
    return need > (size_t)INT32_MAX ? SIZE_MAX : need;
}

size_t shiba_wv_drop_encode(int32_t kind, const char *const *paths, int32_t count,
                            int32_t x, int32_t y, uint8_t *out, size_t cap) {
    if (count < 0) {
        count = 0;
    }
    size_t need = shiba_wv_drop_encoded_len(kind, paths, count);
    if (need == SIZE_MAX) {
        /* Nothing can hold it, so there is no length to answer with. */
        return 0;
    }
    if (out == NULL || cap < need) {
        return need;
    }
    int32_t at = 0;
    put_u8(out, &at, (uint8_t)kind);
    if (kind == SHIBA_WV_DROP_ENTER || kind == SHIBA_WV_DROP_DROP) {
        put_u32(out, &at, (uint32_t)count);
        for (int32_t index = 0; index < count; index += 1) {
            const char *text = paths[index];
            int32_t len = text_len(text);
            put_u32(out, &at, (uint32_t)len);
            if (len > 0) {
                memcpy(out + at, text, (size_t)len);
                at += len;
            }
        }
    }
    if (kind != SHIBA_WV_DROP_LEAVE) {
        put_i32(out, &at, x);
        put_i32(out, &at, y);
    }
    return at;
}

#if !defined(__APPLE__) && !defined(_WIN32)

/* Every entry point answers "unsupported" so the shiba side's `Err` is real on a
 * platform with no window server. `c_build` compiles this file on every target,
 * so a bare `#error` here would break a Linux build outright.
 *
 * Each signature is the header's, exactly: a stub that disagreed would fail to
 * compile on the target it exists to serve. */

#include <stdio.h>
#include <string.h>

static void unsupported(char *err, int32_t cap) {
    if (err != NULL && cap > 0) {
#if defined(__linux__) && !defined(__ANDROID__)
        snprintf(err, (size_t)cap, "%s", "not supported on Linux yet");
#else
        snprintf(err, (size_t)cap, "%s", "no window server on this platform");
#endif
    }
}

/* `shiba_webview_gtk.c` has these. */
#if !defined(__linux__) || defined(__ANDROID__)
int64_t shiba_wv_app_new(const char *name, char *err, int32_t cap) {
    (void)name;
    unsupported(err, cap);
    return 0;
}
void shiba_wv_app_menu_edit_quit(int64_t app) { (void)app; }
void shiba_wv_app_set_menu_handler(int64_t app, void *ctx,
                                   void (*run)(void *, const char *)) {
    (void)app;
    (void)ctx;
    (void)run;
}
int32_t shiba_wv_app_set_menu(int64_t app, const char *spec, char *err,
                              int32_t err_cap) {
    (void)app;
    (void)spec;
    unsupported(err, err_cap);
    return 0;
}
void shiba_wv_app_run(int64_t app) { (void)app; }
void shiba_wv_app_quit(int64_t app) { (void)app; }
int32_t shiba_wv_app_dispatch(int64_t app, void *ctx, void (*run)(void *)) {
    (void)app;
    (void)ctx;
    (void)run;
    return 0;
}

int64_t shiba_wv_window_new(int64_t app, const char *title, int32_t width,
                            int32_t height, char *err, int32_t cap) {
    (void)app;
    (void)title;
    (void)width;
    (void)height;
    unsupported(err, cap);
    return 0;
}
int32_t shiba_wv_app_schemes(int64_t app, const char *schemes, char *err,
                             int32_t cap) {
    (void)app;
    (void)schemes;
    unsupported(err, cap);
    return 0;
}
int64_t shiba_wv_window_new_own(int64_t app, const char *title, int32_t width,
                                int32_t height, const char *init_script,
                                const char *body_origin, void *ctx,
                                void (*on_request)(void *, int64_t, const char *,
                                                   const char *, const char *,
                                                   const uint8_t *, size_t),
                                char *err, int32_t cap) {
    (void)app;
    (void)title;
    (void)width;
    (void)height;
    (void)init_script;
    (void)body_origin;
    (void)ctx;
    (void)on_request;
    unsupported(err, cap);
    return 0;
}
int32_t shiba_wv_request_answer(int64_t request, int32_t status,
                                const char *headers, const uint8_t *body,
                                size_t body_len) {
    (void)request;
    (void)status;
    (void)headers;
    (void)body;
    (void)body_len;
    return 0;
}
int64_t shiba_wv_request_pending(void) { return 0; }
int32_t shiba_wv_window_eval(int64_t win, const char *js, void *ctx,
                             void (*done)(void *, int32_t, const char *, int32_t)) {
    (void)win;
    (void)js;
    (void)ctx;
    (void)done;
    return 0;
}
int32_t shiba_wv_window_navigate(int64_t win, const char *url, char *err,
                                 int32_t cap) {
    (void)win;
    (void)url;
    unsupported(err, cap);
    /* -1, as the header documents and every sibling stub does: 0 would say the
     * navigation happened. */
    return -1;
}
void shiba_wv_window_load_html(int64_t win, const char *html, const char *base) {
    (void)win;
    (void)html;
    (void)base;
}
void shiba_wv_window_set_navigation(int64_t win, void *ctx,
                                    int32_t (*allow)(void *, const char *)) {
    (void)win;
    (void)ctx;
    (void)allow;
}
void shiba_wv_window_set_new_window(int64_t win, void *ctx,
                                    void (*open)(void *, const char *)) {
    (void)win;
    (void)ctx;
    (void)open;
}
void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t)) {
    (void)win;
    (void)ctx;
    (void)event;
}
void shiba_wv_window_set_close(int64_t win, void *ctx,
                               void (*closed)(void *)) {
    (void)win;
    (void)ctx;
    (void)closed;
}
void shiba_wv_window_set_close_veto(int64_t win, void *ctx,
                                    int32_t (*allow)(void *)) {
    (void)win;
    (void)ctx;
    (void)allow;
}
int32_t shiba_wv_window_set_title(int64_t win, const char *title, char *err,
                                  int32_t err_cap) {
    (void)win;
    (void)title;
    unsupported(err, err_cap);
    return -1;
}
int32_t shiba_wv_window_focus(int64_t win) {
    (void)win;
    return 0;
}
int32_t shiba_wv_window_hide(int64_t win) {
    (void)win;
    return 0;
}
int32_t shiba_wv_window_frame(int64_t win, int32_t *x, int32_t *y,
                              int32_t *width, int32_t *height) {
    (void)win;
    (void)x;
    (void)y;
    (void)width;
    (void)height;
    return 0;
}
int32_t shiba_wv_window_content_size(int64_t win, int32_t *width,
                                     int32_t *height) {
    (void)win;
    (void)width;
    (void)height;
    return 0;
}
void shiba_wv_window_set_frame(int64_t win, int32_t x, int32_t y, int32_t width,
                               int32_t height) {
    (void)win;
    (void)x;
    (void)y;
    (void)width;
    (void)height;
}
int32_t shiba_wv_window_is_maximized(int64_t win) {
    (void)win;
    return 0;
}
int32_t shiba_wv_window_last_frame(int64_t win, int32_t *x, int32_t *y,
                                   int32_t *width, int32_t *height,
                                   int32_t *maximized) {
    (void)win;
    (void)x;
    (void)y;
    (void)width;
    (void)height;
    (void)maximized;
    return 0;
}
void shiba_wv_window_set_maximized(int64_t win, int32_t maximized) {
    (void)win;
    (void)maximized;
}
void shiba_wv_window_set_frame_changed(int64_t win, void *ctx,
                                       void (*changed)(void *, int32_t, int32_t,
                                                       int32_t, int32_t,
                                                       int32_t)) {
    (void)win;
    (void)ctx;
    (void)changed;
}
int32_t shiba_wv_screens(int32_t *out, int32_t cap) {
    (void)out;
    (void)cap;
    return 0;
}
void shiba_wv_window_close(int64_t win) { (void)win; }
int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y) {
    (void)win;
    (void)x;
    (void)y;
    return 0;
}
int32_t shiba_wv_window_new_window_probe(int64_t win) {
    (void)win;
    return 0;
}
int32_t shiba_wv_window_visible_probe(int64_t win) {
    (void)win;
    return 0;
}
int32_t shiba_wv_window_free(int64_t win) {
    (void)win;
    return 0;
}
#endif

int64_t shiba_wv_child_new(int64_t app, int64_t parent_win, double x, double y,
                           double w, double h, const char *init_script,
                           const uint8_t *store_id, int32_t ephemeral,
                           int32_t hidden, char *err, int32_t cap) {
    (void)app;
    (void)parent_win;
    (void)x;
    (void)y;
    (void)w;
    (void)h;
    (void)init_script;
    (void)store_id;
    (void)ephemeral;
    (void)hidden;
    unsupported(err, cap);
    return 0;
}
int32_t shiba_wv_child_is_detached(int64_t child) {
    (void)child;
    return -1;
}
int32_t shiba_wv_child_set_frame(int64_t child, double x, double y, double w,
                                 double h) {
    (void)child;
    (void)x;
    (void)y;
    (void)w;
    (void)h;
    return -1;
}
void shiba_wv_child_set_visible(int64_t child, int32_t visible) {
    (void)child;
    (void)visible;
}
void shiba_wv_child_set_closed(int64_t child, void *ctx, void (*closed)(void *)) {
    (void)child;
    (void)ctx;
    (void)closed;
}
int32_t shiba_wv_child_new_window_probe(int64_t child) {
    (void)child;
    return 0;
}
int32_t shiba_wv_child_free(int64_t child) {
    (void)child;
    return -1;
}
int32_t shiba_wv_child_navigate(int64_t child, const char *url, char *err,
                                int32_t err_cap) {
    (void)child;
    (void)url;
    unsupported(err, err_cap);
    return -1;
}
int32_t shiba_wv_child_reload(int64_t child, char *err, int32_t err_cap) {
    (void)child;
    unsupported(err, err_cap);
    return -1;
}
int32_t shiba_wv_child_url(int64_t child, char *out, int32_t cap) {
    (void)child;
    (void)out;
    (void)cap;
    return -1;
}
void shiba_wv_child_set_load(int64_t child, void *ctx,
                             void (*event)(void *, int32_t phase)) {
    (void)child;
    (void)ctx;
    (void)event;
}
int32_t shiba_wv_child_store_kind(int64_t child) {
    (void)child;
    return -1;
}
int32_t shiba_wv_child_eval(int64_t child, const char *js, void *ctx,
                            void (*done)(void *, int32_t kind, const char *text,
                                         int32_t len)) {
    (void)child;
    (void)js;
    (void)ctx;
    (void)done;
    return 0;
}
int32_t shiba_wv_child_snapshot(int64_t child, void *ctx,
                                void (*done)(void *, const uint8_t *png,
                                             int32_t len, const char *err)) {
    (void)child;
    (void)ctx;
    (void)done;
    return 0;
}
int64_t shiba_wv_child_pending_calls(void) { return 0; }
int32_t shiba_wv_child_test_challenge(const char *method, const uint8_t *host,
                                      int32_t host_len, int32_t with_trust, int32_t *calls,
                                      int64_t *disposition) {
    (void)method;
    (void)host;
    (void)host_len;
    (void)with_trust;
    (void)calls;
    (void)disposition;
    return 0;
}
double shiba_wv_child_backing_scale(int64_t child) {
    (void)child;
    return 0;
}
int32_t shiba_wv_child_title(int64_t child, char *out, int32_t cap) {
    (void)child;
    (void)out;
    (void)cap;
    return -1;
}
int32_t shiba_wv_child_frame(int64_t child, double *x, double *y, double *w,
                             double *h) {
    (void)child;
    (void)x;
    (void)y;
    (void)w;
    (void)h;
    return 0;
}
int32_t shiba_wv_child_is_topmost(int64_t child) {
    (void)child;
    return 0;
}
int32_t shiba_wv_child_close_window(int64_t child) {
    (void)child;
    return 0;
}
int32_t shiba_wv_window_clear_content(int64_t win) {
    (void)win;
    return 0;
}
#if !defined(__linux__) || defined(__ANDROID__)
int32_t shiba_wv_dialog_open(const char *title, const char *directory,
                             int32_t can_files, int32_t can_dirs,
                             int32_t multiple, const char *extensions,
                             char *out, int32_t cap, char *err, int32_t err_cap) {
    (void)title;
    (void)directory;
    (void)can_files;
    (void)can_dirs;
    (void)multiple;
    (void)extensions;
    (void)out;
    (void)cap;
    unsupported(err, err_cap);
    return -1;
}
int32_t shiba_wv_dialog_save(const char *title, const char *directory,
                             const char *default_name, char *out, int32_t cap,
                             char *err, int32_t err_cap) {
    (void)title;
    (void)directory;
    (void)default_name;
    (void)out;
    (void)cap;
    unsupported(err, err_cap);
    return -1;
}
int32_t shiba_wv_dialog_message(const char *title, const char *message,
                                const char *buttons, int32_t def, char *err,
                                int32_t err_cap) {
    (void)title;
    (void)message;
    (void)buttons;
    (void)def;
    unsupported(err, err_cap);
    return -2;
}
#endif
int32_t shiba_wv_pasteboard_read_text(char *out, int32_t cap) {
    (void)out;
    (void)cap;
    return 0;
}
int32_t shiba_wv_pasteboard_write_text(const char *text) {
    (void)text;
    return -1;
}
int32_t shiba_wv_pasteboard_read_png(uint8_t *out, int32_t cap) {
    (void)out;
    (void)cap;
    return 0;
}
int32_t shiba_wv_pasteboard_write_png(const uint8_t *png, int32_t len) {
    (void)png;
    (void)len;
    return 0;
}
int32_t shiba_wv_pasteboard_write_tiff(const uint8_t *tiff, int32_t len) {
    (void)tiff;
    (void)len;
    return 0;
}
#if !defined(__linux__) || defined(__ANDROID__)
int32_t shiba_wv_app_menu_probe(int64_t app, int32_t *count, char *title,
                                int32_t index, int32_t cap) {
    (void)app;
    (void)count;
    (void)title;
    (void)index;
    (void)cap;
    return -1;
}
int32_t shiba_wv_is_main_thread(void) { return 0; }
int32_t shiba_wv_dialog_last_answer(char *out, int32_t cap) {
    (void)out;
    (void)cap;
    return -1;
}
#endif

#elif defined(__APPLE__)

#include <dispatch/dispatch.h>
#include <limits.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

#include <objc/message.h>
#include <objc/runtime.h>

/* ---- the runtime, typed ------------------------------------------------ */

/* AppKit's `NSEventTypeApplicationDefined`. Spelled here rather than pulled from
 * a header: the value is part of the documented enum and has not moved. */
#define SHIBA_WV_EVENT_APPLICATION_DEFINED 15

typedef struct { double x, y; } NSPoint;
typedef struct { double w, h; } NSSize;
typedef struct { NSPoint origin; NSSize size; } NSRect;

static id cls(const char *name) { return (id)objc_getClass(name); }
static SEL sel(const char *name) { return sel_registerName(name); }

/* One cast per message signature: the variadic form cannot carry an NSRect,
 * which AppKit's window initialiser takes by value. */
static id msg(id object, const char *name) {
    return ((id (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static id msg_id_id(id object, const char *name, id argument) {
    return ((id (*)(id, SEL, id))objc_msgSend)(object, sel(name), argument);
}
static id msg_id_cstr(id object, const char *name, const char *argument) {
    return ((id (*)(id, SEL, const char *))objc_msgSend)(object, sel(name),
                                                        argument);
}
static id msg_id_rect_id(id object, const char *name, NSRect rect, id last) {
    return ((id (*)(id, SEL, NSRect, id))objc_msgSend)(object, sel(name), rect,
                                                       last);
}
static id msg_id_rect_mask(id object, const char *name, NSRect rect,
                           uint64_t mask, uint64_t backing, bool defer) {
    return ((id (*)(id, SEL, NSRect, uint64_t, uint64_t, bool))objc_msgSend)(
        object, sel(name), rect, mask, backing, defer);
}
static void msg_void_id_id(id object, const char *name, id first, id second) {
    ((void (*)(id, SEL, id, id))objc_msgSend)(object, sel(name), first, second);
}
/* `+otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:
 * subtype:data1:data2:` -- the class-method shape, so the receiver is the class
 * object and the first argument is an `int64_t` type code. */
static id msg_class_event(id klass, const char *name, int64_t type, NSPoint at,
                          uint64_t flags, double when, int64_t window,
                          id context, int16_t subtype, int64_t data1,
                          int64_t data2) {
    return ((id (*)(id, SEL, int64_t, NSPoint, uint64_t, double, int64_t, id,
                    int16_t, int64_t, int64_t))objc_msgSend)(
        klass, sel(name), type, at, flags, when, window, context, subtype,
        data1, data2);
}
static void msg_void_id(id object, const char *name, id argument) {
    ((void (*)(id, SEL, id))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_bool(id object, const char *name, bool argument) {
    ((void (*)(id, SEL, bool))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_i64(id object, const char *name, int64_t argument) {
    ((void (*)(id, SEL, int64_t))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_rect_bool(id object, const char *name, NSRect rect,
                               bool flag) {
    ((void (*)(id, SEL, NSRect, bool))objc_msgSend)(object, sel(name), rect,
                                                    flag);
}
static NSRect msg_rect(id object, const char *name) {
    return ((NSRect (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static NSPoint msg_point(id object, const char *name) {
    return ((NSPoint (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static uint64_t msg_u64(id object, const char *name) {
    return ((uint64_t (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static bool msg_bool_sel(id object, const char *name, SEL argument) {
    return ((bool (*)(id, SEL, SEL))objc_msgSend)(object, sel(name), argument);
}
static bool msg_bool_class(id object, const char *name, Class argument) {
    return ((bool (*)(id, SEL, Class))objc_msgSend)(object, sel(name), argument);
}
static bool msg_bool(id object, const char *name) {
    return ((bool (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static id msg_id_u64(id object, const char *name, uint64_t argument) {
    return ((id (*)(id, SEL, uint64_t))objc_msgSend)(object, sel(name), argument);
}
static const char *msg_cstr(id object, const char *name) {
    return ((const char *(*)(id, SEL))objc_msgSend)(object, sel(name));
}
static void msg_void_u64(id object, const char *name, uint64_t argument) {
    ((void (*)(id, SEL, uint64_t))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_none(id object, const char *name) {
    ((void (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static int64_t msg_i64(id object, const char *name) {
    return ((int64_t (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static bool msg_bool_id(id object, const char *name, id argument) {
    return ((bool (*)(id, SEL, id))objc_msgSend)(object, sel(name), argument);
}
static bool msg_bool_id_id(id object, const char *name, id first, id second) {
    return ((bool (*)(id, SEL, id, id))objc_msgSend)(object, sel(name), first,
                                                    second);
}
static const void *msg_ptr(id object, const char *name) {
    return ((const void *(*)(id, SEL))objc_msgSend)(object, sel(name));
}
static id msg_id_i64_id(id object, const char *name, int64_t first, id second) {
    return ((id (*)(id, SEL, int64_t, id))objc_msgSend)(object, sel(name), first,
                                                       second);
}

/* The head of a block AppKit handed us. Blocks are only ever *invoked* here,
 * never built: the two functions below read the invoke pointer out and call it. */
typedef struct {
    void *isa;
    int32_t flags;
    int32_t reserved;
    void *invoke;
    void *descriptor;
    int64_t tag;
} Block;

/* Run the block AppKit handed us: its invoke pointer, the block itself, and
 * the arguments the signature carries. The two forms are not interchangeable:
 * the `preferences:` navigation method's block takes the policy AND the
 * preferences object, and calling it with one argument reads the second out of
 * whatever the register happens to hold. */
static void block_call(void *block, int64_t value) {
    void (*invoke)(void *, int64_t) = (void (*)(void *, int64_t))((Block *)block)->invoke;
    invoke(block, value);
}

static void block_call_two(void *block, int64_t first, void *second) {
    void (*invoke)(void *, int64_t, void *) = (void (*)(void *, int64_t, void *))((Block *)block)->invoke;
    invoke(block, first, second);
}

/* ---- errors ------------------------------------------------------------ */

static void fail(char *err, int32_t cap, const char *message) {
    if (err == NULL || cap <= 0) {
        return;
    }
    int32_t len = (int32_t)strlen(message);
    if (len > cap - 1) {
        len = cap - 1;
    }
    memcpy(err, message, (size_t)len);
    err[len] = '\0';
}

/* Whether this call runs on the main thread, which every AppKit call needs. */
static bool on_main(void) { return pthread_main_np() != 0; }

/* ---- per-handle state -------------------------------------------------- */

/* What a window's delegates need. One per window, owned by the handle. */
typedef struct WindowState {
    /* The handle a caller holds is this slot's generation, not this
     * address. Two windows can occupy one address over time, so a pointer alone
     * cannot tell a stale handle from a live one. */
    uint64_t id;
    id window;
    id webview;
    id window_delegate;
    id navigation_delegate;
    id ui_delegate;
    void *nav_ctx;
    int32_t (*nav_allow)(void *, const char *);
    void *new_ctx;
    void (*new_open)(void *, const char *);
    void *drop_ctx;
    void (*drop_event)(void *, const uint8_t *, int32_t);
    void *close_ctx;
    void (*close_run)(void *);
    /* The close veto `windowShouldClose:` asks; NULL allows. */
    void *veto_ctx;
    int32_t (*veto_allow)(void *);
    void *frame_ctx;
    void (*frame_changed)(void *, int32_t, int32_t, int32_t, int32_t, int32_t);
    /* The last frame worth persisting: the current unzoomed frame (a zoomed
     * window's live frame is the screen, which nobody wants restored as
     * their window rect) plus whether the window is zoomed. Captured on
     * every move, resize and zoom, and once more as the window closes --
     * after which `shiba_wv_window_frame` refuses to answer. */
    int32_t unzoom_x;
    int32_t unzoom_y;
    int32_t unzoom_w;
    int32_t unzoom_h;
    int32_t has_unzoom;
    int32_t last_maximized;
    int32_t closed;
    /* The program's own schemes; NULL without them. */
    id scheme_handler;
    char *body_origin;
    void *request_ctx;
    void (*request_run)(void *, int64_t, const char *, const char *, const char *,
                        const uint8_t *, size_t);
} WindowState;

typedef struct AppState {
    id application;
    id menu;
    char name[64];
    /* Set once `run` has returned: the main queue is no longer drained, so a
     * job posted after that would sit in it forever. `app_dispatch` reports
     * this rather than letting a caller leak its closure silently. Atomic
     * because the main thread writes it and a worker thread reads it. */
    _Atomic int32_t run_finished;
    /* The custom-menu handler and its retained target object. The
     * target is created once and never released, so items built by
     * `shiba_wv_app_set_menu` keep a live target; its indexed ivar holds
     * this AppState, like a delegate's holds its WindowState. */
    void *menu_ctx;
    void (*menu_run)(void *, const char *);
    id menu_target;
} AppState;

/* The one application this process has, which AppKit also makes a singleton. */
static AppState g_app;

static AppState *app_state(int64_t handle) { return (AppState *)(intptr_t)handle; }

/* The windows this process owns. A handle is only ever the state it named:
 * `free` clears its slot, so a handle that outlived its window (or one that
 * never named a window) is refused instead of dereferenced -- and instead of
 * aliasing whatever window the allocator later put at the same address. */
#define MAX_WINDOWS 256
static _Atomic(WindowState *) g_windows[MAX_WINDOWS];

/* The generation the next window gets. Monotonic and never reused, so a
 * handle that outlived its window can never name a later one -- even one the
 * allocator placed at the same address. */
static _Atomic(uint64_t) g_next_window_id = 1;

/* A handle is `generation << 32 | (slot + 1)`, so slot 0 is distinguishable
 * from "no handle" (0). Decoded by `window_state`. */
#define WINDOW_SLOT_BITS 32u

static int64_t window_handle_of(uint64_t id, int32_t slot) {
    return (int64_t)((id << WINDOW_SLOT_BITS) | (uint64_t)(slot + 1));
}

/* The slot `state` holds, or -1. */
static int32_t window_slot(WindowState *state) {
    for (int32_t at = 0; at < MAX_WINDOWS; at += 1) {
        if (atomic_load(&g_windows[at]) == state) {
            return at;
        }
    }
    return -1;
}

/* Take the first free slot for `state`, or -1 when every one is live. A slot
 * taken here also stamps `state->id`, which is what the handle carries. */
static int32_t window_admit(WindowState *state) {
    for (int32_t at = 0; at < MAX_WINDOWS; at += 1) {
        WindowState *empty = NULL;
        if (atomic_compare_exchange_strong(&g_windows[at], &empty, state)) {
            state->id = atomic_fetch_add(&g_next_window_id, 1);
            return at;
        }
    }
    return -1;
}

/* Give up `state`'s slot, so the handle stops naming it. */
static void window_forget(WindowState *state) {
    int32_t slot = window_slot(state);
    if (slot >= 0) {
        atomic_store(&g_windows[slot], (WindowState *)NULL);
    }
}

/* The state `handle` names, or NULL when it names no live window. The slot must
 * hold a live state whose generation is the handle's: a reused address fails
 * that test. */
static WindowState *window_state(int64_t handle) {
    if (handle == 0) {
        return NULL;
    }
    /* Unsigned throughout: a forged handle whose low word is 0x80000000 would
     * be signed-overflow UB under `(int32_t)x - 1`. */
    uint32_t low = (uint32_t)((uint64_t)handle & 0xffffffffu);
    if (low == 0) {
        return NULL;
    }
    uint32_t slot = low - 1;
    if (slot >= (uint32_t)MAX_WINDOWS) {
        return NULL;
    }
    uint64_t id = (uint64_t)handle >> WINDOW_SLOT_BITS;
    WindowState *state = atomic_load(&g_windows[slot]);
    if (state == NULL || state->id != id) {
        return NULL;
    }
    return state;
}

/* The window state a delegate instance carries in its indexed ivar. */
static WindowState *delegate_state(id self) {
    return *(WindowState **)object_getIndexedIvars(self);
}

/* Remember the window's frame and zoomed state, and tell the frame-changed
 * hook. Runs on the main thread (a delegate method or a window entry point),
 * which is where the hook's closure expects to run. The hook receives the
 * frame a caller should persist: the unzoomed rect, plus the zoomed flag. */
static void capture_frame(WindowState *state) {
    if (state == NULL || state->window == NULL) {
        return;
    }
    NSRect frame = msg_rect(state->window, "frame");
    int32_t zoomed = msg_bool(state->window, "isZoomed") ? 1 : 0;
    if (!zoomed) {
        state->unzoom_x = (int32_t)frame.origin.x;
        state->unzoom_y = (int32_t)frame.origin.y;
        state->unzoom_w = (int32_t)frame.size.w;
        state->unzoom_h = (int32_t)frame.size.h;
        state->has_unzoom = 1;
    }
    state->last_maximized = zoomed;
    if (state->frame_changed != NULL) {
        int32_t x = state->has_unzoom ? state->unzoom_x : (int32_t)frame.origin.x;
        int32_t y = state->has_unzoom ? state->unzoom_y : (int32_t)frame.origin.y;
        int32_t w = state->has_unzoom ? state->unzoom_w : (int32_t)frame.size.w;
        int32_t h = state->has_unzoom ? state->unzoom_h : (int32_t)frame.size.h;
        state->frame_changed(state->frame_ctx, x, y, w, h, zoomed);
    }
}

/* ---- drag and drop: the payload --------------------------------------- */

/* The shared encoder (`put_u8` … `shiba_wv_drop_encode`) lives above the
 * platform split, so nothing to declare here. */

/* ---- delegate methods (declared here: the classes are made from them) -- */

static void window_will_close(id self, SEL _cmd, id notification);
static bool window_should_close(id self, SEL _cmd, id window);
static id make_instance(Class made, size_t extra);
static id pool_open(void);
static void pool_close(id pool);
static void window_did_change_frame(id self, SEL _cmd, id notification);
static void decide_with_action(id self, SEL _cmd, id webview, id action,
                               void *handler);
static void decide_with_preferences(id self, SEL _cmd, id webview, id action,
                                    id preferences, void *handler);
static id create_webview(id self, SEL _cmd, id webview, id configuration,
                         id action, id features);
static uint64_t drop_enter(id self, SEL _cmd, id info);
static uint64_t drop_over(id self, SEL _cmd, id info);
static bool drop_perform(id self, SEL _cmd, id info);
static void drop_exit(id self, SEL _cmd, id info);
static void emit_drop(WindowState *state, int32_t kind, id paths, NSPoint point);

/* ---- the application --------------------------------------------------- */

int64_t shiba_wv_app_new(const char *name, char *err, int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; call App::new there");
        return 0;
    }
    if (g_app.application != NULL) {
        return (int64_t)(intptr_t)&g_app;
    }
    id application = msg(cls("NSApplication"), "sharedApplication");
    if (application == NULL) {
        fail(err, err_cap, "NSApplication is unavailable: this process has no window server");
        return 0;
    }
    /* NSApplicationActivationPolicyRegular: a Dock icon and keyboard focus. */
    msg_void_i64(application, "setActivationPolicy:", 0);
    g_app.application = application;
    size_t len = name == NULL ? 0 : strlen(name);
    if (len >= sizeof(g_app.name)) {
        len = sizeof(g_app.name) - 1;
    }
    if (len > 0) {
        memcpy(g_app.name, name, len);
    } else {
        memcpy(g_app.name, "ShibaCode", 9);
        len = 9;
    }
    g_app.name[len] = '\0';
    return (int64_t)(intptr_t)&g_app;
}

static id nsstring(const char *text) {
    return msg_id_cstr(cls("NSString"), "stringWithUTF8String:", text);
}

/* One menu item sending `action` to the first responder with `key` as its key
 * equivalent, or a separator when `action` is NULL. */
static id menu_item(const char *title, const char *action, const char *key) {
    if (action == NULL) {
        return msg(cls("NSMenuItem"), "separatorItem");
    }
    id item = msg_id_id(msg(cls("NSMenuItem"), "alloc"), "init", (id)0);
    msg_void_id(item, "setTitle:", nsstring(title));
    ((void (*)(id, SEL, SEL))objc_msgSend)(item, sel("setAction:"), sel(action));
    if (key != NULL && key[0] != '\0') {
        msg_void_id(item, "setKeyEquivalent:", nsstring(key));
    }
    return item;
}

/* A top-level item holding `submenu` under `title`. */
static id submenu_item(const char *title, id submenu) {
    id item = msg_id_id(msg(cls("NSMenuItem"), "alloc"), "init", (id)0);
    msg_void_id(submenu, "setTitle:", nsstring(title));
    msg_void_id(item, "setSubmenu:", submenu);
    return item;
}

/* The custom menu's one retained target. A click reads the item's
 * id from its representedObject (the NSString the spec carried) and hands
 * it to whatever handler the app installed; a nil representedObject or a
 * menu with no handler yet is a no-op. The target holds the AppState in its
 * indexed ivar, like a window's delegates hold their WindowState. Its class
 * is made on first use, on the main thread, by `shiba_wv_app_set_menu`. */
static void menu_click(id self, SEL _cmd, id item) {
    (void)_cmd;
    AppState *state = *(AppState **)object_getIndexedIvars(self);
    if (state == NULL || state->menu_run == NULL || item == NULL) {
        return;
    }
    id text = msg(item, "representedObject");
    const char *id_text = text == NULL ? NULL : msg_cstr(text, "UTF8String");
    if (id_text != NULL) {
        state->menu_run(state->menu_ctx, id_text);
    }
}

static Class menu_target_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVMenuTarget",
                                      sizeof(void *));
        class_addMethod(made, sel("shibaMenuClicked:"), (IMP)menu_click, "v@:@");
        objc_registerClassPair(made);
    }
    return made;
}

static id menu_target_for(AppState *state) {
    if (state->menu_target == NULL) {
        id target = make_instance(menu_target_class(), sizeof(void *));
        if (target != NULL) {
            target = msg_id_id(target, "init", (id)0);
            *(void **)object_getIndexedIvars(target) = state;
            state->menu_target = target; /* retained for the process */
        }
    }
    return state->menu_target;
}

void shiba_wv_app_set_menu_handler(int64_t app, void *ctx,
                                   void (*run)(void *, const char *)) {
    AppState *state = app_state(app);
    if (state == NULL) {
        return;
    }
    __atomic_store_n(&state->menu_ctx, ctx, __ATOMIC_RELEASE);
    __atomic_store_n(&state->menu_run, run, __ATOMIC_RELEASE);
}

/* Predefined kinds, as lib.shiba numbers them: C owns each title, action and
 * key equivalent, so the shiba side sends only the code. 10 is Quit, which
 * the spec names besides the ten the task lists. */
typedef struct {
    const char *title;
    const char *action;
    const char *key;
    uint32_t mask;
} Predefined;

/* Modifier bits as lib.shiba sends them: the NSEvent modifier masks' own
 * bits (Cmd 0x100000, Ctrl 0x40000, Alt 0x80000, Shift 0x20000). */
#define MOD_CMD 0x100000u
#define MOD_CTRL 0x40000u
#define MOD_ALT 0x80000u
#define MOD_SHIFT 0x20000u

static const Predefined PREDEFINED[] = {
    [0] = {"About", "orderFrontStandardAboutPanel:", "", 0},
    [1] = {"Undo", "undo:", "z", MOD_CMD},
    [2] = {"Redo", "redo:", "Z", MOD_CMD | MOD_SHIFT},
    [3] = {"Cut", "cut:", "x", MOD_CMD},
    [4] = {"Copy", "copy:", "c", MOD_CMD},
    [5] = {"Paste", "paste:", "v", MOD_CMD},
    [6] = {"Select All", "selectAll:", "a", MOD_CMD},
    [7] = {"Minimize", "performMiniaturize:", "m", MOD_CMD},
    [8] = {"Zoom", "performZoom:", "", 0},
    [9] = {"Close", "performClose:", "w", MOD_CMD},
    [10] = {"Quit", "terminate:", "q", MOD_CMD},
};

static id predefined_item(int32_t code) {
    if (code < 0 || code >= (int32_t)(sizeof(PREDEFINED) / sizeof(PREDEFINED[0]))) {
        return NULL;
    }
    const Predefined *what = &PREDEFINED[code];
    id item = msg_id_id(msg(cls("NSMenuItem"), "alloc"), "init", (id)0);
    msg_void_id(item, "setTitle:", nsstring(what->title));
    ((void (*)(id, SEL, SEL))objc_msgSend)(item, sel("setAction:"), sel(what->action));
    msg_void_id(item, "setTarget:", (id)0); /* nil: walk the responder chain */
    if (what->key[0] != '\0') {
        msg_void_id(item, "setKeyEquivalent:", nsstring(what->key));
        msg_void_u64(item, "setKeyEquivalentModifierMask:", what->mask);
    }
    return item;
}

/* Parse a run of digits: the whole rest of a `p` token, or one `c` field. */
static bool parse_code(const char *text, int32_t *out) {
    if (text == NULL || *text == '\0') {
        return false;
    }
    int64_t value = 0;
    for (const char *at = text; *at != '\0'; at += 1) {
        if (*at < '0' || *at > '9') {
            return false;
        }
        value = value * 10 + (*at - '0');
        /* The bound is int32 range, not a round million: a modifier mask
         * is an NSEvent bitfield (Cmd|Shift alone is 1179648), and capping
         * at 1000000 refused every shifted chord's item — and with silent
         * set_menu, the whole menu. The int64 accumulator cannot wrap
         * before this check trips within a few more digits. */
        if (value > 2147483647) {
            return false;
        }
    }
    *out = (int32_t)value;
    return true;
}

/* Parse `c<id>|<title>|<key>|<mask>|<enabled>`, splitting the token in
 * place: each '|' becomes a NUL, so the fields are separate strings. */
static bool parse_custom(char *token, char **id_out, char **title_out,
                         char **key_out, int32_t *mask_out, int32_t *enabled_out) {
    char *fields[5];
    int32_t count = 0;
    fields[count++] = token + 1; /* past the 'c' */
    for (char *at = token + 1; *at != '\0'; at += 1) {
        if (*at == '|') {
            *at = '\0';
            if (count >= 5) {
                return false;
            }
            fields[count++] = at + 1;
        }
    }
    /* An empty key field is a valid item with no accelerator (mask ignored):
     * most host items carry none, and refusing them refused the whole menu. */
    if (count != 5 || fields[0][0] == '\0') {
        return false;
    }
    int32_t mask = 0;
    int32_t enabled = 0;
    if (!parse_code(fields[3], &mask) || !parse_code(fields[4], &enabled)) {
        return false;
    }
    *id_out = fields[0];
    *title_out = fields[1];
    *key_out = fields[2];
    *mask_out = mask;
    *enabled_out = enabled;
    return true;
}

static id custom_item(AppState *state, char *id_text, char *title, char *key,
                      int32_t mask, int32_t enabled) {
    id item = msg_id_id(msg(cls("NSMenuItem"), "alloc"), "init", (id)0);
    msg_void_id(item, "setTitle:", nsstring(title));
    ((void (*)(id, SEL, SEL))objc_msgSend)(item, sel("setAction:"),
                                          sel("shibaMenuClicked:"));
    msg_void_id(item, "setTarget:", menu_target_for(state));
    msg_void_id(item, "setRepresentedObject:", nsstring(id_text));
    if (key != NULL && key[0] != '\0') {
        msg_void_id(item, "setKeyEquivalent:", nsstring(key));
        msg_void_u64(item, "setKeyEquivalentModifierMask:", (uint64_t)(uint32_t)mask);
    }
    msg_void_bool(item, "setEnabled:", enabled != 0);
    return item;
}

/* Release the menu `setMainMenu:` is about to replace, so replacing the
 * main menu does not leak one tree per replace. state->menu is retained by
 * us (alloc/init +1, also retained by NSApplication); releasing before the
 * new setMainMenu: is safe because the app keeps its own reference. */
static void release_old_menu(AppState *state) {
    if (state->menu != NULL) {
        msg_void_id(state->menu, "release", (id)0);
        state->menu = NULL;
    }
}

void shiba_wv_app_menu_edit_quit(int64_t app) {
    AppState *state = app_state(app);
    if (state == NULL || state->application == NULL || !on_main()) {
        return;
    }
    id main_menu = msg_id_id(msg(cls("NSMenu"), "alloc"), "init", (id)0);

    id app_menu = msg_id_id(msg(cls("NSMenu"), "alloc"), "init", (id)0);
    /* Cmd+Q routes through this item's terminate: action into the responder
     * chain; without the item AppKit swallows the key. */
    msg_void_id(app_menu, "addItem:", menu_item("Quit", "terminate:", "q"));
    msg_void_id(main_menu, "addItem:", submenu_item(state->name, app_menu));

    /* The Edit items are load-bearing too: Cmd+C/V dispatch through them into
     * the responder chain, reaching a terminal pane's hidden textarea. */
    id edit_menu = msg_id_id(msg(cls("NSMenu"), "alloc"), "init", (id)0);
    msg_void_id(edit_menu, "addItem:", menu_item("Undo", "undo:", "z"));
    msg_void_id(edit_menu, "addItem:", menu_item("Redo", "redo:", "Z"));
    msg_void_id(edit_menu, "addItem:", menu_item(NULL, NULL, NULL));
    msg_void_id(edit_menu, "addItem:", menu_item("Cut", "cut:", "x"));
    msg_void_id(edit_menu, "addItem:", menu_item("Copy", "copy:", "c"));
    msg_void_id(edit_menu, "addItem:", menu_item("Paste", "paste:", "v"));
    msg_void_id(edit_menu, "addItem:", menu_item("Select All", "selectAll:", "a"));
    msg_void_id(main_menu, "addItem:", submenu_item("Edit", edit_menu));

    release_old_menu(state);
    msg_void_id(state->application, "setMainMenu:", main_menu);
    state->menu = main_menu;
}

/* Install a caller-built menu from the line spec lib.shiba encodes:
 * one submenu per line, `t<title>` then tab-separated entries -- `s` a
 * separator, `p<code>` a predefined item, `c<id>|<title>|<key>|<mask>|<1|0>`
 * a custom one. Built whole and installed only when every line parsed, so a
 * malformed spec leaves the previous menu in place. */
int32_t shiba_wv_app_set_menu(int64_t app, const char *spec, char *err,
                              int32_t err_cap) {
    AppState *state = app_state(app);
    if (state == NULL || state->application == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; install the menu there");
        return 0;
    }
    if (spec == NULL || spec[0] == '\0' || menu_target_for(state) == NULL) {
        fail(err, err_cap, "the menu spec is empty");
        return 0;
    }
    id pool = pool_open();
    char *owned = strdup(spec);
    if (owned == NULL) {
        pool_close(pool);
        fail(err, err_cap, "out of memory");
        return 0;
    }
    id main_menu = msg_id_id(msg(cls("NSMenu"), "alloc"), "init", (id)0);
    bool ok = true;
    char *line = owned;
    while (*line != '\0' && ok) {
        char *next = strchr(line, '\n');
        if (next != NULL) {
            *next = '\0';
            next += 1;
        } else {
            next = line + strlen(line);
        }
        if (line[0] == '\0') {
            line = next;
            continue;
        }
        if (line[0] != 't') {
            ok = false;
            break;
        }
        char *title = line + 1;
        char *tab = strchr(title, '\t');
        if (tab != NULL) {
            *tab = '\0';
        }
        id submenu = msg_id_id(msg(cls("NSMenu"), "alloc"), "init", (id)0);
        msg_void_id(submenu, "setTitle:", nsstring(title));
        char *entry = tab; /* its tab is now the title's NUL: entry+1 is the first token */
        while (ok && entry != NULL) {
            entry += 1;
            if (*entry == '\0' || *entry == '\n') {
                break;
            }
            char *end = strchr(entry, '\t');
            char saved = '\0';
            if (end != NULL) {
                saved = *end;
                *end = '\0';
            }
            if (strcmp(entry, "s") == 0) {
                msg_void_id(submenu, "addItem:",
                            msg(cls("NSMenuItem"), "separatorItem"));
            } else if (entry[0] == 'p') {
                int32_t code = 0;
                id item = parse_code(entry + 1, &code) ? predefined_item(code) : NULL;
                if (item == NULL) {
                    ok = false;
                } else {
                    msg_void_id(submenu, "addItem:", item);
                }
            } else if (entry[0] == 'c') {
                char *id_text = NULL;
                char *item_title = NULL;
                char *key = NULL;
                int32_t mask = 0;
                int32_t enabled = 0;
                if (!parse_custom(entry, &id_text, &item_title, &key, &mask,
                                  &enabled)) {
                    ok = false;
                } else {
                    msg_void_id(submenu,
                                "addItem:",
                                custom_item(state, id_text, item_title, key, mask,
                                            enabled));
                }
            } else {
                ok = false;
            }
            if (end != NULL) {
                *end = saved;
            }
            entry = end;
        }
        if (ok) {
            msg_void_id(main_menu, "addItem:", submenu_item(title, submenu));
        }
        line = next;
    }
    free(owned);
    if (!ok) {
        pool_close(pool);
        fail(err, err_cap, "the menu spec is malformed; the previous menu stays");
        return 0;
    }
    release_old_menu(state);
    msg_void_id(state->application, "setMainMenu:", main_menu);
    state->menu = main_menu;
    pool_close(pool);
    return 1;
}

/* Test-only probe: whether the installed main menu has `count` top-level
 * items and one titled `title` at `index`. Proves a set_menu spec actually
 * installed, which the click callback alone cannot (no handler runs until a
 * user clicks). Main thread only; -1 off-main or with no menu. */
int32_t shiba_wv_app_menu_probe(int64_t app, int32_t *count, char *title,
                                int32_t index, int32_t cap) {
    AppState *state = app_state(app);
    if (state == NULL || state->application == NULL || !on_main()) {
        return -1;
    }
    id menu = msg(state->application, "mainMenu");
    if (menu == NULL) {
        return -1;
    }
    if (count != NULL) {
        *count = (int32_t)msg_u64(menu, "numberOfItems");
    }
    if (title != NULL && cap > 0) {
        uint64_t items = msg_u64(menu, "numberOfItems");
        if (index < 0 || (uint64_t)index >= items) {
            title[0] = '\0';
            return 0;
        }
        id item = ((id (*)(id, SEL, uint64_t))objc_msgSend)(
            menu, sel("itemAtIndex:"), (uint64_t)index);
        /* The menu bar shows the submenu's title; the holder item's own
         * title is the "NSMenuItem" default unless set, so ask the submenu
         * when the item has one. */
        id sub = item == NULL ? NULL : msg(item, "submenu");
        id text = sub != NULL ? msg(sub, "title") : (item == NULL ? NULL : msg(item, "title"));
        const char *bytes = text == NULL ? NULL : msg_cstr(text, "UTF8String");
        size_t len = bytes == NULL ? 0 : strlen(bytes);
        if (len >= (size_t)cap) {
            len = (size_t)(cap - 1);
        }
        if (bytes != NULL && len > 0) {
            memcpy(title, bytes, len);
        }
        title[len] = '\0';
        return 1;
    }
    return 1;
}

/* Whether the caller is the main thread (pthread_main_np). The dialog entry
 * points use it to run inline instead of dispatching to a run loop they are
 * blocking. */
int32_t shiba_wv_is_main_thread(void) { return on_main() ? 1 : 0; }

/* Guards the boundary between queueing a job and closing the queue: `dispatch`
 * checks `run_finished` and enqueues under it, and `run` sets `run_finished`
 * under it, so every job answered `1` was enqueued before the drain below. */
static pthread_mutex_t g_queue = PTHREAD_MUTEX_INITIALIZER;

/* Jobs queued since the process started, which is how the drain after `run`
 * tells whether the pass it just ran left another one behind. */
static _Atomic int64_t g_queued;

/* CoreFoundation, declared here rather than pulled from a header. */
extern const void *kCFRunLoopDefaultMode;
extern const void *kCFRunLoopCommonModes;
extern int32_t CFRunLoopRunInMode(const void *mode, double seconds, bool stop);
extern void *CFRunLoopGetMain(void);
extern void CFRunLoopPerformBlock(void *loop, const void *mode, void (^block)(void));
extern void CFRunLoopWakeUp(void *loop);

/* The jobs, oldest first, under `g_queue`. Not libdispatch's main queue: a job
 * of that one that opens a dialog holds up all others until it is answered. */
typedef struct QueuedJob {
    void *ctx;
    void (*run)(void *);
    struct QueuedJob *next;
} QueuedJob;
static QueuedJob *g_jobs;
static QueuedJob **g_jobs_end = &g_jobs;

static void run_next_job(void);

static void wake_for_job(void) {
    CFRunLoopPerformBlock(CFRunLoopGetMain(), kCFRunLoopCommonModes, ^{
        run_next_job();
    });
    CFRunLoopWakeUp(CFRunLoopGetMain());
}

static void run_next_job(void) {
    pthread_mutex_lock(&g_queue);
    QueuedJob *job = g_jobs;
    if (job != NULL) {
        g_jobs = job->next;
        if (g_jobs == NULL) {
            g_jobs_end = &g_jobs;
        }
    }
    bool more = g_jobs != NULL;
    pthread_mutex_unlock(&g_queue);
    if (job == NULL) {
        return;
    }
    if (more) {
        /* This job may open a dialog, whose loop sees only what is asked now. */
        wake_for_job();
    }
    void *ctx = job->ctx;
    void (*run)(void *) = job->run;
    free(job);
    run(ctx);
}

int32_t shiba_wv_app_dispatch(int64_t app, void *ctx, void (*run)(void *)) {
    if (run == NULL) {
        return 0;
    }
    QueuedJob *job = malloc(sizeof(QueuedJob));
    if (job == NULL) {
        return 0;
    }
    *job = (QueuedJob){ctx, run, NULL};
    AppState *state = app_state(app);
    pthread_mutex_lock(&g_queue);
    if (state != NULL && atomic_load(&state->run_finished)) {
        /* Nothing will ever drain this, so say so and let the caller free it. */
        pthread_mutex_unlock(&g_queue);
        free(job);
        return 0;
    }
    *g_jobs_end = job;
    g_jobs_end = &job->next;
    atomic_fetch_add(&g_queued, 1);
    /* Under the lock, so that the drain after `run` finds it. */
    wake_for_job();
    pthread_mutex_unlock(&g_queue);
    return 1;
}

/* Run the queue's jobs once the loop has returned. A job the loop's last
 * turn queued would otherwise sit there forever while `dispatch` had answered
 * `1`; a job one of these queues is caught by the next pass, and the bound
 * stops a job that keeps queueing from hanging the return. */
static void drain_main_queue(void) {
    int64_t seen = atomic_load(&g_queued);
    for (int32_t pass = 0; pass < 8; pass += 1) {
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, false);
        int64_t now = atomic_load(&g_queued);
        if (now == seen) {
            return;
        }
        seen = now;
    }
}

/* The program quits: an open dialog is cancelled, and no other opens. Main
 * thread only. */
static bool g_quitting;

/* The main-thread half of a quit posted from another thread. */
static void run_quit(void *ctx) {
    AppState *state = (AppState *)ctx;
    if (state == NULL || state->application == NULL) {
        return;
    }
    g_quitting = true;
    /* A dialog has a loop of its own, and `stop:` would end only that one. */
    id dialog = msg(state->application, "modalWindow");
    if (dialog != NULL) {
        if (msg_bool_class(dialog, "isKindOfClass:", (Class)cls("NSSavePanel"))) {
            msg_void_id(dialog, "cancel:", (id)0);
        } else {
            msg_void_id(state->application, "stopModal", (id)0);
        }
    } else {
        msg_void_id(state->application, "stop:", (id)0);
    }
    /* Either only takes effect when the loop next looks for an event, and a
     * loop with no window event pending blocks in `nextEventMatchingMask:`
     * forever. Posting an application-defined event is what wakes it, which is
     * why a quit from a worker thread needs it. */
    id event = msg_class_event(cls("NSEvent"), "otherEventWithType:location:"
        "modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
        (int64_t)SHIBA_WV_EVENT_APPLICATION_DEFINED, (NSPoint){0, 0}, (uint64_t)0,
        (double)0, (int64_t)0, (id)0, (int16_t)0, (int64_t)0, (int64_t)0);
    if (event != NULL) {
        msg_void_id_id(state->application, "postEvent:atStart:", event, (id)1);
    }
}

/* Show an alert or a panel. A quit that comes meanwhile cancels it, answers 0
 * (a stopped alert may say that its button was pressed), and goes on after it. */
static int64_t run_dialog(id dialog) {
    if (g_quitting) {
        return 0;
    }
    int64_t answer = msg_i64(dialog, "runModal");
    if (g_quitting) {
        run_quit(&g_app);
        return 0;
    }
    return answer;
}

void shiba_wv_app_quit(int64_t app) {
    AppState *state = app_state(app);
    if (state == NULL || state->application == NULL) {
        return;
    }
    if (on_main()) {
        run_quit(state);
        return;
    }
    shiba_wv_app_dispatch(app, state, run_quit);
}

void shiba_wv_app_run(int64_t app) {
    AppState *state = app_state(app);
    if (state == NULL || state->application == NULL || !on_main()) {
        return;
    }
    msg_void_id(state->application, "finishLaunching", (id)0);
    msg_void_id(state->application, "activateIgnoringOtherApps:", (id)1);
    /* A quit before the loop counts: `stop:` had nothing to stop. */
    if (!g_quitting) {
        msg(state->application, "run");
    }
    /* The run loop has exited. Close the queue first -- every `dispatch` that
     * answered `1` enqueued under the lock, so it is in the queue now -- then
     * run what the last turn left behind. */
    pthread_mutex_lock(&g_queue);
    atomic_store(&state->run_finished, 1);
    pthread_mutex_unlock(&g_queue);
    drain_main_queue();
}

/* ---- the delegate classes ---------------------------------------------- */

/* NSWindowStyleMask: 1 titled, 2 closable, 4 miniaturizable, 8 resizable. */
#define WINDOW_STYLE 15
/* NSBackingStoreBuffered. */
#define BACKING_BUFFERED 2

static Class window_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVWindowDelegate", sizeof(void *));
        class_addMethod(made, sel("windowWillClose:"), (IMP)window_will_close, "v@:@");
        class_addMethod(made, sel("windowShouldClose:"), (IMP)window_should_close, "c@:@");
        class_addMethod(made, sel("windowDidMove:"), (IMP)window_did_change_frame, "v@:@");
        class_addMethod(made, sel("windowDidResize:"), (IMP)window_did_change_frame, "v@:@");
        objc_registerClassPair(made);
    }
    return made;
}

static Class navigation_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVNavigationDelegate", sizeof(void *));
        class_addMethod(made, sel("webView:decidePolicyForNavigationAction:decisionHandler:"),
                        (IMP)decide_with_action, "v@:@@@");
        class_addMethod(made, sel("webView:decidePolicyForNavigationAction:preferences:decisionHandler:"),
                        (IMP)decide_with_preferences, "v@:@@@@");
        objc_registerClassPair(made);
    }
    return made;
}

/* `webView:createWebViewWithConfiguration:...` is declared on WKUIDelegate, and
 * WebKit only ever consults `webView.UIDelegate`, so it cannot live on the
 * navigation delegate class: a method there is never called. */
static Class ui_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVUIDelegate", sizeof(void *));
        class_addMethod(made, sel("webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:"),
                        (IMP)create_webview, "@@:@@@@");
        objc_registerClassPair(made);
    }
    return made;
}

static Class drop_view_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        /* A WKWebView subclass, so its NSDraggingDestination methods stand in
         * front of the ones WebKit installs and a file drag reaches the
         * window's callback. */
        made = objc_allocateClassPair((Class)cls("WKWebView"), "ShibaWVWebView", sizeof(void *));
        class_addMethod(made, sel("draggingEntered:"), (IMP)drop_enter, "Q@:@");
        class_addMethod(made, sel("draggingUpdated:"), (IMP)drop_over, "Q@:@");
        class_addMethod(made, sel("performDragOperation:"), (IMP)drop_perform, "c@:@");
        class_addMethod(made, sel("draggingExited:"), (IMP)drop_exit, "v@:@");
        objc_registerClassPair(made);
    }
    return made;
}

/* One instance of `made`, holding `state` in its indexed ivar.
 *
 * `class_createInstance(cls, extraBytes)` is what reserves the ivar space: the
 * third argument to `objc_allocateClassPair` sizes the class *object*, not its
 * instances, so `alloc` (which asks for zero extra bytes) leaves no room and the
 * write below would land in malloc slack past the instance. */
static id make_instance(Class made, size_t extra) {
    id object = class_createInstance(made, extra);
    if (object != NULL) {
        *(WindowState **)object_getIndexedIvars(object) = NULL;
    }
    return object;
}

static id make_delegate(Class made, void *state) {
    id object = make_instance(made, sizeof(void *));
    if (object == NULL) {
        return NULL;
    }
    object = msg_id_id(object, "init", (id)0);
    *(void **)object_getIndexedIvars(object) = state;
    return object;
}

/* ---- the window -------------------------------------------------------- */

/* A pool for the autoreleased temporaries one call makes -- the title's
 * `NSString`, the drag types' `NSArray` -- which are otherwise drained only
 * when the run loop next turns. A caller that builds windows in a loop without
 * running the loop would grow by a title and an array per window; with the
 * pool the temporaries go as the call returns. */
static id pool_open(void) {
    return msg(cls("NSAutoreleasePool"), "new");
}

static void pool_close(id pool) {
    if (pool != NULL) {
        msg_void_id(pool, "release", (id)0);
    }
}

/* ---- the program's own schemes ------------------------------------------ */

#define MAX_SCHEMES 8
#define SCHEME_CAP 32
#define MAX_BODY ((size_t)64 << 20)

/* Set once, before the first window, on the main thread. */
static char g_schemes[MAX_SCHEMES][SCHEME_CAP];
static int32_t g_scheme_count;

int32_t shiba_wv_app_schemes(int64_t app, const char *schemes, char *err,
                             int32_t err_cap) {
    AppState *application = app_state(app);
    if (application == NULL || application->application == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; name the schemes there");
        return 0;
    }
    if (g_scheme_count > 0 || atomic_load(&g_next_window_id) != 1) {
        fail(err, err_cap, "the schemes are named once, before the first window");
        return 0;
    }
    char found[MAX_SCHEMES][SCHEME_CAP];
    int32_t count = 0;
    const char *at = schemes == NULL ? "" : schemes;
    while (*at != '\0') {
        size_t len = strcspn(at, " ");
        if (len == 0) {
            at += 1;
            continue;
        }
        bool good = len < SCHEME_CAP && at[0] >= 'a' && at[0] <= 'z';
        for (size_t i = 0; good && i < len; i += 1) {
            char c = at[i];
            good = (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '+' ||
                   c == '-' || c == '.';
        }
        if (!good || count == MAX_SCHEMES) {
            fail(err, err_cap, good ? "too many schemes" : "not a scheme's name");
            return 0;
        }
        memcpy(found[count], at, len);
        found[count][len] = '\0';
        /* WebKit raises for each of these. */
        bool taken = msg_bool_id(cls("WKWebView"), "handlesURLScheme:", nsstring(found[count]));
        for (int32_t i = 0; i < count; i += 1) {
            taken = taken || strcmp(found[i], found[count]) == 0;
        }
        if (taken) {
            fail(err, err_cap, "a scheme is WebKit's own, or named twice");
            return 0;
        }
        count += 1;
        at += len;
    }
    if (count == 0) {
        fail(err, err_cap, "no schemes");
        return 0;
    }
    memcpy(g_schemes, found, sizeof g_schemes);
    g_scheme_count = count;
    return 1;
}

/* One request WebKit waits on. Only the main thread touches `task`. */
typedef struct Request {
    int64_t id;
    WindowState *window;
    id task;
    bool answered;
    struct Request *next;
} Request;

/* Guards the list and each `answered`. */
static pthread_mutex_t g_requests_lock = PTHREAD_MUTEX_INITIALIZER;
static Request *g_requests;
/* Never reused, so a late answer reaches no later request. */
static int64_t g_next_request = 1;

/* Take out the first request that has this id, task or window; the caller owns
 * it. Main thread only. */
static Request *request_take(int64_t id, void *task, WindowState *window) {
    pthread_mutex_lock(&g_requests_lock);
    Request **at = &g_requests;
    while (*at != NULL && (*at)->id != id && (void *)(*at)->task != task &&
           (*at)->window != window) {
        at = &(*at)->next;
    }
    Request *found = *at;
    if (found != NULL) {
        *at = found->next;
    }
    pthread_mutex_unlock(&g_requests_lock);
    return found;
}

static void request_free(Request *request) {
    msg_void_id(request->task, "release", (id)0);
    free(request);
}

int64_t shiba_wv_request_pending(void) {
    int64_t count = 0;
    pthread_mutex_lock(&g_requests_lock);
    for (Request *at = g_requests; at != NULL; at = at->next) {
        count += 1;
    }
    pthread_mutex_unlock(&g_requests_lock);
    return count;
}

/* An answer on its way to the main thread: the header lines, then the body. */
typedef struct Answer {
    int64_t request;
    int32_t status;
    char *headers;
    uint8_t *body;
    size_t body_len;
} Answer;

static void answer_free(Answer *answer) {
    free(answer->headers);
    free(answer->body);
    free(answer);
}

static id nsstring_of(const char *text, size_t len) {
    id made = ((id (*)(id, SEL, const void *, uint64_t, uint64_t))objc_msgSend)(
        msg(cls("NSString"), "alloc"), sel("initWithBytes:length:encoding:"), text,
        (uint64_t)len, 4 /* NSUTF8StringEncoding */);
    return made == NULL ? NULL : msg(made, "autorelease");
}

/* "name: value\n" lines as an NSDictionary. */
static id header_fields(const char *lines) {
    id fields = msg(cls("NSMutableDictionary"), "dictionary");
    const char *at = lines == NULL ? "" : lines;
    while (*at != '\0') {
        size_t len = strcspn(at, "\n");
        const char *colon = memchr(at, ':', len);
        if (colon != NULL && colon != at) {
            const char *value = colon + 1;
            const char *end = at + len;
            while (value < end && *value == ' ') {
                value += 1;
            }
            while (end > value && (end[-1] == '\r' || end[-1] == ' ')) {
                end -= 1;
            }
            id name = nsstring_of(at, (size_t)(colon - at));
            id text = nsstring_of(value, (size_t)(end - value));
            if (name != NULL && text != NULL) {
                msg_void_id_id(fields, "setObject:forKey:", text, name);
            }
        }
        at += len;
        if (*at == '\n') {
            at += 1;
        }
    }
    return fields;
}

/* Answer `task`, which WebKit has not stopped. Main thread only. */
static void task_answer(id task, int32_t status, const char *headers,
                        const uint8_t *body, size_t body_len) {
    id url = msg(msg(task, "request"), "URL");
    id response = ((id (*)(id, SEL, id, int64_t, id, id))objc_msgSend)(
        msg(cls("NSHTTPURLResponse"), "alloc"),
        sel("initWithURL:statusCode:HTTPVersion:headerFields:"), url, (int64_t)status,
        nsstring("HTTP/1.1"), header_fields(headers));
    if (response == NULL) {
        return;
    }
    msg_void_id(task, "didReceiveResponse:", response);
    msg_void_id(response, "release", (id)0);
    if (body_len > 0) {
        id data = ((id (*)(id, SEL, const void *, uint64_t))objc_msgSend)(
            cls("NSData"), sel("dataWithBytes:length:"), body, (uint64_t)body_len);
        msg_void_id(task, "didReceiveData:", data);
    }
    msg_void_none(task, "didFinish");
}

static void answer_run(void *ctx) {
    Answer *answer = (Answer *)ctx;
    Request *request = request_take(answer->request, NULL, NULL);
    if (request != NULL) {
        id pool = pool_open();
        task_answer(request->task, answer->status, answer->headers, answer->body,
                    answer->body_len);
        request_free(request);
        pool_close(pool);
    }
    answer_free(answer);
}

int32_t shiba_wv_request_answer(int64_t request, int32_t status,
                                const char *headers, const uint8_t *body,
                                size_t body_len) {
    if (status < 200 || status > 599 || (body == NULL && body_len > 0)) {
        return 0;
    }
    Answer *answer = calloc(1, sizeof(Answer));
    if (answer == NULL) {
        return 0;
    }
    answer->request = request;
    answer->status = status;
    answer->headers = strdup(headers == NULL ? "" : headers);
    answer->body = malloc(body_len == 0 ? 1 : body_len);
    answer->body_len = body_len;
    if (answer->headers == NULL || answer->body == NULL) {
        answer_free(answer);
        return 0;
    }
    if (body_len > 0) {
        memcpy(answer->body, body, body_len);
    }
    pthread_mutex_lock(&g_requests_lock);
    Request *at = g_requests;
    while (at != NULL && at->id != request) {
        at = at->next;
    }
    bool open = at != NULL && !at->answered;
    if (open) {
        at->answered = true;
    }
    pthread_mutex_unlock(&g_requests_lock);
    if (!open || !shiba_wv_app_dispatch((int64_t)(intptr_t)&g_app, answer, answer_run)) {
        answer_free(answer);
        return 0;
    }
    return 1;
}

/* A growing buffer. */
typedef struct Bytes {
    uint8_t *data;
    size_t len;
    size_t cap;
    bool failed;
} Bytes;

static void bytes_add(Bytes *bytes, const void *data, size_t len) {
    if (bytes->failed || len == 0) {
        return;
    }
    if (len > bytes->cap - bytes->len) {
        size_t cap = bytes->cap < 256 ? 256 : bytes->cap;
        while (cap - bytes->len < len) {
            cap *= 2;
        }
        uint8_t *grown = realloc(bytes->data, cap);
        if (grown == NULL) {
            bytes->failed = true;
            return;
        }
        bytes->data = grown;
        bytes->cap = cap;
    }
    memcpy(bytes->data + bytes->len, data, len);
    bytes->len += len;
}

/* The request's headers as lines, and a NUL. */
static void read_headers(id request, Bytes *out) {
    id fields = msg(request, "allHTTPHeaderFields");
    id names = fields == NULL ? NULL : msg(fields, "allKeys");
    uint64_t count = names == NULL ? 0 : msg_u64(names, "count");
    for (uint64_t i = 0; i < count; i += 1) {
        id name = msg_id_u64(names, "objectAtIndex:", i);
        const char *lower = msg_cstr(msg(name, "lowercaseString"), "UTF8String");
        const char *value = msg_cstr(msg_id_id(fields, "objectForKey:", name), "UTF8String");
        /* A line break would make a header of its own. */
        if (lower == NULL || value == NULL || strpbrk(value, "\r\n") != NULL) {
            continue;
        }
        bytes_add(out, lower, strlen(lower));
        bytes_add(out, ": ", 2);
        bytes_add(out, value, strlen(value));
        bytes_add(out, "\n", 1);
    }
    bytes_add(out, "", 1);
}

/* The body, up to one byte past the most that is taken. */
static void read_body(id request, Bytes *out) {
    id data = msg(request, "HTTPBody");
    if (data != NULL) {
        size_t len = (size_t)msg_u64(data, "length");
        bytes_add(out, msg_ptr(data, "bytes"), len > MAX_BODY ? MAX_BODY + 1 : len);
        return;
    }
    id stream = msg(request, "HTTPBodyStream");
    if (stream == NULL) {
        return;
    }
    uint8_t *part = malloc(65536);
    if (part == NULL) {
        out->failed = true;
        return;
    }
    msg_void_none(stream, "open");
    while (out->len <= MAX_BODY && !out->failed) {
        int64_t got = ((int64_t (*)(id, SEL, uint8_t *, uint64_t))objc_msgSend)(
            stream, sel("read:maxLength:"), part, 65536);
        if (got <= 0) {
            out->failed = out->failed || got < 0;
            break;
        }
        bytes_add(out, part, (size_t)got);
    }
    msg_void_none(stream, "close");
    free(part);
}

/* Whether the page that asks is the one whose bodies are read. */
static bool may_send_body(const WindowState *state, id request) {
    const char *origin = msg_cstr(
        msg_id_id(request, "valueForHTTPHeaderField:", nsstring("Origin")), "UTF8String");
    return state != NULL && state->body_origin != NULL && state->body_origin[0] != '\0' &&
           origin != NULL && strcmp(origin, state->body_origin) == 0;
}

/* webView:startURLSchemeTask: */
static void scheme_start(id self, SEL _cmd, id webview, id task) {
    (void)_cmd;
    (void)webview;
    WindowState *state = delegate_state(self);
    Request *made = state == NULL ? NULL : calloc(1, sizeof(Request));
    id asked = msg(task, "request");
    const char *url = msg_cstr(msg(msg(asked, "URL"), "absoluteString"), "UTF8String");
    const char *method = msg_cstr(msg(asked, "HTTPMethod"), "UTF8String");
    Bytes headers = {0};
    Bytes body = {0};
    read_headers(asked, &headers);
    if (may_send_body(state, asked)) {
        read_body(asked, &body);
    }
    if (made == NULL || url == NULL || headers.failed || body.failed || body.len > MAX_BODY) {
        free(made);
        task_answer(task, body.len > MAX_BODY ? 413 : 500, NULL, NULL, 0);
    } else {
        made->window = state;
        made->task = msg(task, "retain");
        pthread_mutex_lock(&g_requests_lock);
        int64_t request = g_next_request;
        g_next_request += 1;
        made->id = request;
        made->next = g_requests;
        g_requests = made;
        pthread_mutex_unlock(&g_requests_lock);
        state->request_run(state->request_ctx, request, method == NULL ? "GET" : method, url,
                           (const char *)headers.data,
                           body.data == NULL ? (const uint8_t *)"" : body.data, body.len);
    }
    free(headers.data);
    free(body.data);
}

/* webView:stopURLSchemeTask: -- using the task after this raises. */
static void scheme_stop(id self, SEL _cmd, id webview, id task) {
    (void)self;
    (void)_cmd;
    (void)webview;
    Request *request = request_take(0, (void *)task, NULL);
    if (request != NULL) {
        request_free(request);
    }
}

static Class scheme_handler_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVSchemeHandler", sizeof(void *));
        class_addMethod(made, sel("webView:startURLSchemeTask:"), (IMP)scheme_start, "v@:@@");
        class_addMethod(made, sel("webView:stopURLSchemeTask:"), (IMP)scheme_stop, "v@:@@");
        class_addProtocol(made, objc_getProtocol("WKURLSchemeHandler"));
        objc_registerClassPair(made);
    }
    return made;
}

/* Forget the window's requests, and let its handler outlive it: WebKit may keep
 * that a little longer. */
static void scheme_detach(WindowState *state) {
    Request *request;
    while ((request = request_take(0, NULL, state)) != NULL) {
        request_free(request);
    }
    if (state->scheme_handler != NULL) {
        *(WindowState **)object_getIndexedIvars(state->scheme_handler) = NULL;
        msg_void_id(state->scheme_handler, "release", (id)0);
        state->scheme_handler = NULL;
    }
    free(state->body_origin);
    state->body_origin = NULL;
}

/* Run `source` before each page's own scripts. */
static void add_init_script(id configuration, const char *text, bool main_only) {
    id source = text == NULL || text[0] == '\0' ? (id)0 : nsstring(text);
    id script = source == NULL ? (id)0 : ((id (*)(id, SEL, id, int64_t, bool))objc_msgSend)(
        msg(cls("WKUserScript"), "alloc"),
        sel("initWithSource:injectionTime:forMainFrameOnly:"), source,
        0 /* WKUserScriptInjectionTimeAtDocumentStart */, main_only);
    if (script != NULL) {
        msg_void_id(msg(configuration, "userContentController"), "addUserScript:", script);
        msg_void_id(script, "release", (id)0);
    }
}

/* What a page of the program's own has beside a window's rest. */
typedef struct Own {
    const char *init_script;
    const char *body_origin;
    void *ctx;
    void (*run)(void *, int64_t, const char *, const char *, const char *,
                const uint8_t *, size_t);
} Own;

static int64_t window_new(int64_t app, const char *title, int32_t width,
                          int32_t height, const Own *own, char *err,
                          int32_t err_cap);

int64_t shiba_wv_window_new(int64_t app, const char *title, int32_t width,
                            int32_t height, char *err, int32_t err_cap) {
    id pool = pool_open();
    int64_t handle = window_new(app, title, width, height, NULL, err, err_cap);
    pool_close(pool);
    return handle;
}

int64_t shiba_wv_window_new_own(int64_t app, const char *title, int32_t width,
                                int32_t height, const char *init_script,
                                const char *body_origin, void *ctx,
                                void (*on_request)(void *, int64_t, const char *,
                                                   const char *, const char *,
                                                   const uint8_t *, size_t),
                                char *err, int32_t err_cap) {
    if (on_request == NULL || g_scheme_count == 0) {
        fail(err, err_cap, "name the schemes first");
        return 0;
    }
    Own own = {init_script, body_origin, ctx, on_request};
    id pool = pool_open();
    int64_t handle = window_new(app, title, width, height, &own, err, err_cap);
    pool_close(pool);
    return handle;
}

static int64_t window_new(int64_t app, const char *title, int32_t width,
                          int32_t height, const Own *own, char *err,
                          int32_t err_cap) {
    AppState *application = app_state(app);
    if (application == NULL || application->application == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; create the window there");
        return 0;
    }
    if (width <= 0 || height <= 0) {
        fail(err, err_cap, "a window needs a positive width and height");
        return 0;
    }
    WindowState *state = calloc(1, sizeof(WindowState));
    if (state == NULL) {
        fail(err, err_cap, "out of memory");
        return 0;
    }
    NSRect frame = {{100.0, 100.0}, {(double)width, (double)height}};
    id window = msg_id_rect_mask(msg(cls("NSWindow"), "alloc"),
                                 "initWithContentRect:styleMask:backing:defer:",
                                 frame, WINDOW_STYLE, BACKING_BUFFERED, false);
    if (window == NULL) {
        free(state);
        fail(err, err_cap, "AppKit refused the window");
        return 0;
    }
    state->window = window;
    if (title != NULL) {
        msg_void_id(window, "setTitle:", nsstring(title));
    }
    /* The handle owns the window; a user close must not free it under us. */
    msg_void_bool(window, "setReleasedWhenClosed:", false);

    id configuration = msg_id_id(msg(cls("WKWebViewConfiguration"), "alloc"), "init", (id)0);
    if (own != NULL) {
        state->request_ctx = own->ctx;
        state->request_run = own->run;
        state->body_origin = strdup(own->body_origin == NULL ? "" : own->body_origin);
        state->scheme_handler = make_delegate(scheme_handler_class(), state);
        add_init_script(configuration, own->init_script, true);
        for (int32_t i = 0; i < g_scheme_count; i += 1) {
            msg_void_id_id(configuration, "setURLSchemeHandler:forURLScheme:",
                           state->scheme_handler, nsstring(g_schemes[i]));
        }
    }
    NSRect bounds = {{0.0, 0.0}, {(double)width, (double)height}};
    /* The drop hooks are methods on the web view subclass itself and read
     * `state` from the instance's indexed ivar, so the instance must be built by
     * `make_delegate` -- an `alloc`/`init` pair leaves that ivar zero and every
     * one of the four drag methods returns early. `initWithFrame:configuration:`
     * is then sent to it. */
    /* The ivar space is reserved here and the designated initialiser runs on
     * it: `alloc` asks for no extra bytes, so the drag methods would read NULL. */
    id webview = make_instance(drop_view_class(), sizeof(void *));
    if (webview != NULL) {
        webview = msg_id_rect_id(webview, "initWithFrame:configuration:", bounds,
                                 configuration);
        *(WindowState **)object_getIndexedIvars(webview) = state;
    }
    /* `initWithFrame:configuration:` keeps its own reference to the
     * configuration, so ours is done: without this every window leaks one. */
    if (configuration != NULL) {
        msg_void_id(configuration, "release", (id)0);
    }
    if (webview == NULL) {
        if (window != NULL) {
            msg_void_id(window, "release", (id)0);
        }
        scheme_detach(state);
        free(state);
        fail(err, err_cap, "WebKit refused the web view");
        return 0;
    }
    state->webview = webview;

    /* The handle only names a window this process admitted, which is what makes
     * a stale or invented handle an error instead of a dereference. */
    int32_t slot = window_admit(state);
    if (slot < 0) {
        msg_void_id(webview, "release", (id)0);
        msg_void_id(window, "release", (id)0);
        scheme_detach(state);
        free(state);
        fail(err, err_cap,
             "too many windows: free one (drop it) before opening another");
        return 0;
    }

    state->window_delegate = make_delegate(window_delegate_class(), state);
    msg_void_id(window, "setDelegate:", state->window_delegate);
    state->navigation_delegate = make_delegate(navigation_delegate_class(), state);
    msg_void_id(webview, "setNavigationDelegate:", state->navigation_delegate);
    /* WKUIDelegate is a separate slot, and `window.open` only reaches it. */
    state->ui_delegate = make_delegate(ui_delegate_class(), state);
    msg_void_id(webview, "setUIDelegate:", state->ui_delegate);

    /* A file drag arrives as a file URL. */
    id types = msg_id_id(cls("NSArray"), "arrayWithObject:", nsstring("public.file-url"));
    msg_void_id(webview, "registerForDraggedTypes:", types);

    msg_void_id(window, "setContentView:", webview);
    msg_void_id(window, "makeKeyAndOrderFront:", (id)0);
    msg_void_id(application->application, "activateIgnoringOtherApps:", (id)1);
    capture_frame(state);
    return window_handle_of(state->id, slot);
}

int32_t shiba_wv_window_navigate(int64_t win, const char *url, char *err,
                                 int32_t err_cap) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        fail(err, err_cap, "this window is closed; navigate refused");
        return -1;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; navigate there");
        return -1;
    }
    if (state->closed) {
        fail(err, err_cap, "this window is closed; navigate refused");
        return -1;
    }
    if (url == NULL) {
        fail(err, err_cap, "navigate needs a URL");
        return -1;
    }
    id target = msg_id_id(cls("NSURL"), "URLWithString:", nsstring(url));
    if (target == NULL) {
        fail(err, err_cap, "not a URL WebKit accepts");
        return -1;
    }
    msg_void_id(state->webview, "loadRequest:",
                msg_id_id(cls("NSURLRequest"), "requestWithURL:", target));
    return 0;
}

void shiba_wv_window_load_html(int64_t win, const char *html, const char *base) {
    WindowState *state = window_state(win);
    if (state == NULL || html == NULL || !on_main()) {
        return;
    }
    id root = (id)0;
    if (base != NULL && base[0] != '\0') {
        root = msg_id_id(cls("NSURL"), "URLWithString:", nsstring(base));
    }
    ((void (*)(id, SEL, id, id))objc_msgSend)(
        state->webview, sel("loadHTMLString:baseURL:"), nsstring(html), root);
}

void shiba_wv_window_set_navigation(int64_t win, void *ctx,
                                   int32_t (*allow)(void *, const char *)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->nav_ctx = ctx;
    state->nav_allow = allow;
}

void shiba_wv_window_set_new_window(int64_t win, void *ctx,
                                    void (*open)(void *, const char *)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->new_ctx = ctx;
    state->new_open = open;
}

void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->drop_ctx = ctx;
    state->drop_event = event;
}

void shiba_wv_window_set_close(int64_t win, void *ctx, void (*closed)(void *)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->close_ctx = ctx;
    state->close_run = closed;
}

void shiba_wv_window_set_close_veto(int64_t win, void *ctx,
                                    int32_t (*allow)(void *)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->veto_ctx = ctx;
    state->veto_allow = allow;
}

int32_t shiba_wv_window_set_title(int64_t win, const char *title, char *err,
                                  int32_t err_cap) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed) {
        fail(err, err_cap, "this window is closed; set_title refused");
        return -1;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; set the title there");
        return -1;
    }
    if (title == NULL) {
        fail(err, err_cap, "set_title needs a title");
        return -1;
    }
    msg_void_id(state->window, "setTitle:", nsstring(title));
    return 0;
}

void shiba_wv_window_set_frame_changed(int64_t win, void *ctx,
                                       void (*changed)(void *, int32_t, int32_t,
                                                       int32_t, int32_t,
                                                       int32_t)) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        return;
    }
    state->frame_ctx = ctx;
    state->frame_changed = changed;
    /* Report the current frame at once: the creation/restore capture ran
     * before this hook existed, so without this the first persisted frame
     * would wait for the first move -- and a kill before any move would
     * lose even the default geometry. */
    capture_frame(state);
}

int32_t shiba_wv_window_focus(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return 0;
    }
    msg_void_bool(state->window, "setIsMiniaturized:", false);
    msg_void_id(state->window, "makeKeyAndOrderFront:", (id)0);
    msg_void_id(g_app.application, "activateIgnoringOtherApps:", (id)1);
    return 1;
}

int32_t shiba_wv_window_hide(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return 0;
    }
    msg_void_id(state->window, "orderOut:", (id)0);
    return 1;
}

int32_t shiba_wv_window_frame(int64_t win, int32_t *x, int32_t *y,
                              int32_t *width, int32_t *height) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return 0;
    }
    NSRect frame = msg_rect(state->window, "frame");
    if (x != NULL) {
        *x = (int32_t)frame.origin.x;
    }
    if (y != NULL) {
        *y = (int32_t)frame.origin.y;
    }
    if (width != NULL) {
        *width = (int32_t)frame.size.w;
    }
    if (height != NULL) {
        *height = (int32_t)frame.size.h;
    }
    return 1;
}

int32_t shiba_wv_window_content_size(int64_t win, int32_t *width,
                                     int32_t *height) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return 0;
    }
    /* The content view's bounds in points: the frame without the title bar. */
    id content = msg(state->window, "contentView");
    if (content == NULL) {
        return 0;
    }
    NSRect bounds = msg_rect(content, "bounds");
    if (width != NULL) {
        *width = (int32_t)bounds.size.w;
    }
    if (height != NULL) {
        *height = (int32_t)bounds.size.h;
    }
    return 1;
}

void shiba_wv_window_set_frame(int64_t win, int32_t x, int32_t y, int32_t width,
                               int32_t height) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return;
    }
    NSRect frame = {{(double)x, (double)y}, {(double)width, (double)height}};
    msg_void_rect_bool(state->window, "setFrame:display:", frame, true);
    /* A programmatic move is still the window's frame: capture it (and fire
     * the frame-changed hook, if any) so a later close or kill persists the
     * restored rect, not the creation rect. */
    capture_frame(state);
}

int32_t shiba_wv_window_is_maximized(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return 0;
    }
    return msg_bool(state->window, "isZoomed") ? 1 : 0;
}

int32_t shiba_wv_window_last_frame(int64_t win, int32_t *x, int32_t *y,
                                   int32_t *width, int32_t *height,
                                   int32_t *maximized) {
    WindowState *state = window_state(win);
    if (state == NULL || !state->has_unzoom) {
        return 0;
    }
    if (x != NULL) {
        *x = state->unzoom_x;
    }
    if (y != NULL) {
        *y = state->unzoom_y;
    }
    if (width != NULL) {
        *width = state->unzoom_w;
    }
    if (height != NULL) {
        *height = state->unzoom_h;
    }
    if (maximized != NULL) {
        *maximized = state->last_maximized;
    }
    return 1;
}

void shiba_wv_window_set_maximized(int64_t win, int32_t maximized) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || state->window == NULL || !on_main()) {
        return;
    }
    int32_t zoomed = msg_bool(state->window, "isZoomed") ? 1 : 0;
    if ((maximized != 0) == zoomed) {
        return;
    }
    /* `performZoom:` toggles: zoom when plain, unzoom when zoomed, which is
     * exactly the state asked for once the two are known to differ. */
    msg_void_id(state->window, "performZoom:", (id)0);
    capture_frame(state);
}

int32_t shiba_wv_screens(int32_t *out, int32_t cap) {
    if (out == NULL || cap < 4 || !on_main()) {
        return 0;
    }
    id screens = msg(cls("NSScreen"), "screens");
    if (screens == NULL) {
        return 0;
    }
    uint64_t count = msg_u64(screens, "count");
    int32_t groups = 0;
    uint64_t at = 0;
    while (at < count && (groups + 1) * 4 <= cap) {
        id screen = ((id (*)(id, SEL, uint64_t))objc_msgSend)(
            screens, sel("objectAtIndex:"), at);
        if (screen == NULL) {
            break;
        }
        NSRect visible = msg_rect(screen, "visibleFrame");
        out[groups * 4 + 0] = (int32_t)visible.origin.x;
        out[groups * 4 + 1] = (int32_t)visible.origin.y;
        out[groups * 4 + 2] = (int32_t)visible.size.w;
        out[groups * 4 + 3] = (int32_t)visible.size.h;
        groups += 1;
        at += 1;
    }
    return groups;
}

void shiba_wv_window_close(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return;
    }
    /* `performClose:`, not `close`: AppKit only asks `windowShouldClose:`
     * (the close veto) on the performClose path — a bare `close` never asks.
     * With no veto registered this is the close button's own path. */
    msg_void_id(state->window, "performClose:", (id)0);
    /* When the ask says yes, `window_will_close` sets `closed` while the
     * close runs, and that is where the close callback fires. When it says
     * no the window is still open and must stay usable, so nothing is set
     * here: an earlier version set `closed` unconditionally and would have
     * marked a vetoed window closed. */
}

int32_t shiba_wv_window_visible_probe(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->webview == NULL || state->closed || !on_main()) {
        return 0;
    }
    return (msg_bool(state->window, "isVisible") &&
            !msg_bool(state->webview, "isHiddenOrHasHiddenAncestor"))
               ? 1
               : 0;
}

int32_t shiba_wv_window_new_window_probe(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->webview == NULL || !on_main()) {
        return 0;
    }
    /* WebKit consults `webView.UIDelegate` and nothing else, so the proof that
     * a `window.open` reaches the callback is that slot holds a class carrying
     * `createWebViewWithConfiguration:` with this window's state in its ivar.
     * A method on the navigation delegate would answer 0 here. */
    id ui = msg(state->webview, "UIDelegate");
    if (ui == NULL || ui != state->ui_delegate) {
        return 0;
    }
    SEL create = sel("webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:");
    if (!msg_bool_sel(ui, "respondsToSelector:", create)) {
        return 0;
    }
    return delegate_state(ui) == state ? 1 : 0;
}

int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y) {
    WindowState *state = window_state(win);
    if (state == NULL || state->webview == NULL || !on_main()) {
        return 0;
    }
    /* The web view's own indexed ivar, read exactly as the four AppKit drag
     * methods read it. A web view built with `alloc`/`init` alone carries a zero
     * there and every drop event is silently dropped, so the smoke test asks
     * this rather than pretending a drag it cannot perform happened. */
    WindowState *from_view = delegate_state(state->webview);
    if (from_view != state || state->drop_event == NULL) {
        return 0;
    }
    emit_drop(state, SHIBA_WV_DROP_OVER, NULL, (NSPoint){(double)x, (double)y});
    return 1;
}

static int32_t window_free(int64_t win);

int32_t shiba_wv_window_free(int64_t win) {
    id pool = pool_open();
    int32_t freed = window_free(win);
    pool_close(pool);
    return freed;
}

static int32_t window_free(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        /* Already freed, or never a window: nothing to do, and nothing leaked
         * that this call owns. */
        return 1;
    }
    if (!on_main()) {
        /* The state is still live and its delegates still call the caller's
         * closures, so it must keep them: `0` is how it learns that. */
        return 0;
    }
    /* The handle stops naming this state before anything is freed, so no later
     * call can reach it -- nor alias a new window at the same address. */
    window_forget(state);
    /* Close first: the delegates are still attached, and a close after the
     * `WindowState` is gone would run `window_will_close` against freed heap.
     * `window_state` then refuses every later call on this handle. */
    state->closed = 1;
    if (state->window != NULL) {
        msg_void_id(state->window, "setDelegate:", (id)0);
        msg_void_id(state->window, "close", (id)0);
    }
    if (state->webview != NULL) {
        msg_void_id(state->webview, "setNavigationDelegate:", (id)0);
        msg_void_id(state->webview, "setUIDelegate:", (id)0);
    }
    if (state->window_delegate != NULL) {
        msg_void_id(state->window_delegate, "release", (id)0);
    }
    if (state->navigation_delegate != NULL) {
        msg_void_id(state->navigation_delegate, "release", (id)0);
    }
    if (state->ui_delegate != NULL) {
        msg_void_id(state->ui_delegate, "release", (id)0);
    }
    /* Both delegate slots are detached above, so nothing can reach this web
     * view again. `class_createInstance` gave it to us at +1 and
     * `setContentView:`'s own retain dies with the window: without this every
     * window leaks a WKWebView and its WebKit content process. */
    if (state->webview != NULL) {
        msg_void_id(state->webview, "release", (id)0);
    }
    if (state->window != NULL) {
        msg_void_id(state->window, "release", (id)0);
    }
    scheme_detach(state);
    free(state);
    return 1;
}

/* ---- the browser pane's child web view -------------------------------- */

/* What one pane owns. `parent_view` is the content view it was added to,
 * retained so `removeFromSuperview` never reaches a view the app window freed;
 * `window` is the detached window, or nil. */
typedef struct ChildState {
    id webview;
    id parent_view;
    id window;
    id window_delegate;
    id navigation_delegate;
    id ui_delegate;
    void *closed_ctx;
    void (*closed_run)(void *);
    void *load_ctx;
    void (*load_run)(void *, int32_t);
    int32_t store_kind;
    int64_t parent_win;
    int32_t slot;
    int32_t detached;
    int32_t closed;
} ChildState;

/* The panes this process owns. A handle is `generation << 8 | (slot + 1)`, so
 * a freed handle never names a later pane in the same slot (no ABA), and a
 * stale or invented one is an error, not a dereference. */
#define MAX_CHILDREN 64
#define CHILD_SLOT_BITS 8
static _Atomic(ChildState *) g_children[MAX_CHILDREN];
/* 0 while a slot is empty or being filled; no live handle has generation 0. */
static _Atomic int64_t g_child_gens[MAX_CHILDREN];
static _Atomic int64_t g_child_next_gen = 1;

/* Admit `state`, answering its handle, or 0 when every slot is live. */
static int64_t child_admit(ChildState *state) {
    for (int32_t at = 0; at < MAX_CHILDREN; at += 1) {
        ChildState *empty = NULL;
        if (atomic_compare_exchange_strong(&g_children[at], &empty, state)) {
            int64_t gen = atomic_fetch_add(&g_child_next_gen, 1);
            atomic_store(&g_child_gens[at], gen);
            state->slot = at;
            return (gen << CHILD_SLOT_BITS) | (int64_t)(at + 1);
        }
    }
    return 0;
}

/* The generation goes first, so a stale handle cannot match the slot while
 * the next pane fills it. */
static void child_forget(ChildState *state) {
    atomic_store(&g_child_gens[state->slot], (int64_t)0);
    atomic_store(&g_children[state->slot], (ChildState *)NULL);
}

/* The pane `handle` names, or NULL. Checked before the thread, so a bad
 * handle is the same answer from any thread. */
static ChildState *child_state(int64_t handle) {
    if (handle <= 0) {
        return NULL;
    }
    int64_t slot = (handle & ((1 << CHILD_SLOT_BITS) - 1)) - 1;
    int64_t gen = handle >> CHILD_SLOT_BITS;
    if (slot < 0 || slot >= MAX_CHILDREN || gen == 0) {
        return NULL;
    }
    if (atomic_load(&g_child_gens[slot]) != gen) {
        return NULL;
    }
    return atomic_load(&g_children[slot]);
}

static ChildState *child_of(id self) {
    return *(ChildState **)object_getIndexedIvars(self);
}

/* A detached pane's window closing: the user's close, unless `free` (which
 * sets `closed` first) is the one closing it. */
static void pane_window_will_close(id self, SEL _cmd, id notification) {
    (void)_cmd;
    (void)notification;
    ChildState *state = child_of(self);
    if (state == NULL || state->closed) {
        return;
    }
    state->closed = 1;
    if (state->closed_run != NULL) {
        state->closed_run(state->closed_ctx);
    }
}

/* Rust's `on_new_window` → `NewWindowResponse::Deny`: no second web view, and
 * nothing is told. */
static id pane_create_webview(id self, SEL _cmd, id webview, id configuration,
                              id action, id features) {
    (void)self;
    (void)_cmd;
    (void)webview;
    (void)configuration;
    (void)action;
    (void)features;
    return (id)0;
}

static Class pane_window_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVPaneWindowDelegate", sizeof(void *));
        class_addMethod(made, sel("windowWillClose:"), (IMP)pane_window_will_close, "v@:@");
        objc_registerClassPair(made);
    }
    return made;
}

/* A main-frame load: phase 1 on commit, 2 on finish. The hook is read into
 * locals first because it may free this pane; nothing here touches `state`
 * afterwards. */
static void pane_load_event(id self, int32_t phase) {
    ChildState *state = child_of(self);
    if (state == NULL || state->closed || state->load_run == NULL) {
        return;
    }
    void (*run)(void *, int32_t) = state->load_run;
    void *ctx = state->load_ctx;
    run(ctx, phase);
}

static void pane_did_commit(id self, SEL _cmd, id webview, id navigation) {
    (void)_cmd;
    (void)webview;
    (void)navigation;
    pane_load_event(self, 1);
}

static void pane_did_finish(id self, SEL _cmd, id webview, id navigation) {
    (void)_cmd;
    (void)webview;
    (void)navigation;
    pane_load_event(self, 2);
}

/* NSURLSessionAuthChallengeDisposition (NSURLSession.h). */
#define AUTH_USE_CREDENTIAL 0
#define AUTH_DEFAULT_HANDLING 1
/* NSUTF8StringEncoding (NSString.h). */
#define NS_UTF8_ENCODING 4

extern id NSURLAuthenticationMethodServerTrust;

/* Whether `a` and `b` are equal NSStrings. */
static bool ns_equal(id a, id b) {
    return ((bool (*)(id, SEL, id))objc_msgSend)(a, sel("isEqualToString:"), b);
}

/* The host's UTF-8 text when it has no embedded U+0000 (which would end the C
 * string early and let `localhost\0.evil.com` pass as `localhost`), else NULL. */
static const char *challenge_host(id host) {
    if (host == NULL) {
        return NULL;
    }
    const char *text = msg_cstr(host, "UTF8String");
    uint64_t bytes = ((uint64_t (*)(id, SEL, uint64_t))objc_msgSend)(
        host, sel("lengthOfBytesUsingEncoding:"), NS_UTF8_ENCODING);
    if (text == NULL || strlen(text) != bytes) {
        return NULL;
    }
    return text;
}

/* webView:didReceiveAuthenticationChallenge:completionHandler: (Rust
 * `browser_panel_loopback_tls.rs:38-96`). Trust the server only for a
 * ServerTrust challenge on an exact loopback host with a live `serverTrust`;
 * everything else is default handling, never a cancel and never a blanket
 * trust. `handler` is called exactly once on every path: nothing below
 * raises, and each early exit falls through to the default answer. */
static void pane_did_receive_challenge(id self, SEL _cmd, id webview, id challenge,
                                       void *handler) {
    (void)self;
    (void)_cmd;
    (void)webview;
    if (handler == NULL) {
        return;
    }
    id space = challenge == NULL ? NULL : msg(challenge, "protectionSpace");
    if (space != NULL) {
        id method = msg(space, "authenticationMethod");
        const char *host = challenge_host(msg(space, "host"));
        if (method != NULL && NSURLAuthenticationMethodServerTrust != NULL &&
            ns_equal(method, NSURLAuthenticationMethodServerTrust) &&
            shiba_wv_is_loopback_host(host)) {
            id trust = msg(space, "serverTrust");
            if (trust != NULL) {
                id credential = msg_id_id(cls("NSURLCredential"), "credentialForTrust:", trust);
                if (credential != NULL) {
                    block_call_two(handler, AUTH_USE_CREDENTIAL, credential);
                    return;
                }
            }
        }
    }
    block_call_two(handler, AUTH_DEFAULT_HANDLING, (id)0);
}

/* No `decidePolicyForNavigationAction` method: WebKit then allows every
 * navigation, which is the pane's exemption from the app window's guard
 * (Rust `nav_guard.rs` ignores every webview but `main`). The two load
 * methods are wry's `PageLoadEvent::Started` and `Finished`; a failed
 * provisional load fires neither. */
static Class pane_navigation_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVPaneNavigationDelegate", sizeof(void *));
        class_addMethod(made, sel("webView:didCommitNavigation:"), (IMP)pane_did_commit, "v@:@@");
        class_addMethod(made, sel("webView:didFinishNavigation:"), (IMP)pane_did_finish, "v@:@@");
        class_addMethod(made, sel("webView:didReceiveAuthenticationChallenge:completionHandler:"),
                        (IMP)pane_did_receive_challenge, "v@:@@@?");
        objc_registerClassPair(made);
    }
    return made;
}

static Class pane_ui_delegate_class(void) {
    static Class made = Nil;
    if (made == Nil) {
        made = objc_allocateClassPair((Class)cls("NSObject"), "ShibaWVPaneUIDelegate", sizeof(void *));
        class_addMethod(made, sel("webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:"),
                        (IMP)pane_create_webview, "@@:@@@@");
        objc_registerClassPair(made);
    }
    return made;
}

/* NSViewMinYMargin and NSViewMaxYMargin (NSView.h). */
#define VIEW_MIN_Y_MARGIN 8
#define VIEW_MAX_Y_MARGIN 32
/* NSWindowAbove (NSGraphics.h). */
#define WINDOW_ABOVE 1

static bool frame_ok(double x, double y, double w, double h) {
    /* `x == x` is false for NaN; the bounds reject infinities. */
    return x == x && y == y && w == w && h == h && x > -1e9 && x < 1e9 &&
           y > -1e9 && y < 1e9 && w >= 0 && w < 1e9 && h >= 0 && h < 1e9;
}

/* A top-left rect in `content` as `content` itself measures it. */
static NSRect pane_rect(id content, double x, double y, double w, double h) {
    if (msg_bool(content, "isFlipped")) {
        return (NSRect){{x, y}, {w, h}};
    }
    NSRect bounds = msg_rect(content, "bounds");
    return (NSRect){{x, bounds.size.h - y - h}, {w, h}};
}

static void msg_void_rect(id object, const char *name, NSRect rect) {
    ((void (*)(id, SEL, NSRect))objc_msgSend)(object, sel(name), rect);
}

static void msg_void_size(id object, const char *name, NSSize size) {
    ((void (*)(id, SEL, NSSize))objc_msgSend)(object, sel(name), size);
}

/* Make `state->webview` a subview of `content`, above the rest. 1 when the
 * subview count grew, 0 when AppKit did not take it. */
static int32_t pane_embed(ChildState *state, id content, double x, double y,
                          double w, double h) {
    uint64_t before = msg_u64(msg(content, "subviews"), "count");
    msg_void_rect(state->webview, "setFrame:", pane_rect(content, x, y, w, h));
    /* Pinned to the top until the front end re-sends bounds.
     * NSViewMinYMargin (8) is the top only in an
     * unflipped view; a flipped one (the app's WKWebView) needs
     * NSViewMaxYMargin (32). */
    msg_void_u64(state->webview, "setAutoresizingMask:",
                 msg_bool(content, "isFlipped") ? VIEW_MAX_Y_MARGIN : VIEW_MIN_Y_MARGIN);
    ((void (*)(id, SEL, id, int64_t, id))objc_msgSend)(
        content, sel("addSubview:positioned:relativeTo:"), state->webview,
        (int64_t)WINDOW_ABOVE, (id)0);
    uint64_t after = msg_u64(msg(content, "subviews"), "count");
    if (after <= before) {
        return 0;
    }
    state->parent_view = msg(content, "retain");
    return 1;
}

/* A detached pane window of w x h holding only the pane. */
static int32_t pane_detach(ChildState *state, double w, double h,
                           int32_t hidden) {
    NSRect frame = {{100.0, 100.0}, {w, h}};
    id window = msg_id_rect_mask(msg(cls("NSWindow"), "alloc"),
                                 "initWithContentRect:styleMask:backing:defer:",
                                 frame, WINDOW_STYLE, BACKING_BUFFERED, false);
    if (window == NULL) {
        return 0;
    }
    msg_void_bool(window, "setReleasedWhenClosed:", false);
    msg_void_id(window, "setTitle:", nsstring("Browser"));
    state->window = window;
    state->detached = 1;
    state->window_delegate = make_delegate(pane_window_delegate_class(), state);
    msg_void_id(window, "setDelegate:", state->window_delegate);
    msg_void_id(window, "setContentView:", state->webview);
    if (!hidden) {
        msg_void_id(window, "makeKeyAndOrderFront:", (id)0);
    }
    return 1;
}

static void child_release(ChildState *state);

/* Load `url` text in `state`'s web view. 0, or -1 with `err` filled. A `file:`
 * URL goes through loadFileURL:allowingReadAccessToURL: with itself as the
 * grant. */
static int32_t pane_load(ChildState *state, const char *url, char *err, int32_t err_cap) {
    /* macOS 14+ parses "" into an empty URL rather than nil. */
    id text = url[0] == '\0' ? (id)0 : nsstring(url);
    id target = text == NULL ? (id)0 : msg_id_id(cls("NSURL"), "URLWithString:", text);
    /* No scheme ("foo/bar.html", "a b c"): nothing would load; Rust's
     * `Url::parse` refuses it too. */
    if (target == NULL || msg(target, "scheme") == NULL) {
        fail(err, err_cap, "not a valid URL");
        return -1;
    }
    if (msg_bool(target, "isFileURL")) {
        /* `file://otherhost/x` would read the local `/x`. */
        id host = msg(target, "host");
        const char *name = host == NULL ? "" : msg_cstr(host, "UTF8String");
        if (name == NULL || (name[0] != '\0' && strcasecmp(name, "localhost") != 0)) {
            fail(err, err_cap, "a file: URL on another host names no local path");
            return -1;
        }
        /* The grant is the URL itself; WebKit widens it. */
        msg_void_id_id(state->webview, "loadFileURL:allowingReadAccessToURL:", target, target);
        return 0;
    }
    msg_void_id(state->webview, "loadRequest:",
                msg_id_id(cls("NSURLRequest"), "requestWithURL:", target));
    return 0;
}

/* WebKit throws NSInvalidArgumentException (uncaught: the process aborts) from
 * dataStoreForIdentifier: for the all-zero id and for ...01 (WTF's empty and
 * deleted UUID values). Such an id takes the default store, as Rust's retry. */
static bool store_id_usable(const uint8_t *id) {
    for (int32_t at = 0; at < 15; at += 1) {
        if (id[at] != 0) {
            return true;
        }
    }
    return id[15] > 1;
}

/* The init script (every frame, before the page) and the data store, set on
 * `configuration` before the web view exists. Rust: wry's
 * `initialization_script_for_all_frames`, `incognito` and
 * `data_store_identifier`. Records which store it chose. */
static void pane_configure(ChildState *state, id configuration,
                           const char *init_script, const uint8_t *store_id,
                           int32_t ephemeral) {
    add_init_script(configuration, init_script, false);
    id store = (id)0;
    id klass = cls("WKWebsiteDataStore");
    if (ephemeral) {
        store = msg(klass, "nonPersistentDataStore");
        state->store_kind = 2;
    } else if (store_id != NULL && store_id_usable(store_id) &&
               msg_bool_sel(klass, "respondsToSelector:", sel("dataStoreForIdentifier:"))) {
        /* A class method that macOS 14 added; the shared store is the fallback
         * Rust's retry lands on. */
        id uuid = ((id (*)(id, SEL, const uint8_t *))objc_msgSend)(
            msg(cls("NSUUID"), "alloc"), sel("initWithUUIDBytes:"), store_id);
        if (uuid != NULL) {
            store = msg_id_id(klass, "dataStoreForIdentifier:", uuid);
            msg_void_id(uuid, "release", (id)0);
            if (store != NULL) {
                state->store_kind = 1;
            }
        }
    }
    if (store != NULL) {
        msg_void_id(configuration, "setWebsiteDataStore:", store);
    }
}

static int64_t child_new(int64_t app, int64_t parent_win, double x, double y,
                         double w, double h, const char *init_script,
                         const uint8_t *store_id, int32_t ephemeral,
                         int32_t hidden, char *err, int32_t err_cap) {
    AppState *application = app_state(app);
    if (application == NULL || application->application == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    /* Before the parent is read: its state is the main thread's. */
    if (!on_main()) {
        fail(err, err_cap, "off the main thread: AppKit runs there; create the pane there");
        return 0;
    }
    WindowState *parent = NULL;
    if (parent_win != 0) {
        parent = window_state(parent_win);
        if (parent == NULL || parent->closed) {
            fail(err, err_cap, "the parent window is closed");
            return 0;
        }
    }
    if (!frame_ok(x, y, w, h)) {
        fail(err, err_cap, "a pane needs a finite frame with a non-negative size");
        return 0;
    }
    ChildState *state = calloc(1, sizeof(ChildState));
    if (state == NULL) {
        fail(err, err_cap, "out of memory");
        return 0;
    }
    /* Configured exactly as `window_new` does; a plain WKWebView, not the drop
     * subclass, so a drop over the pane never reaches the app's callback. */
    id configuration = msg_id_id(msg(cls("WKWebViewConfiguration"), "alloc"), "init", (id)0);
    if (configuration != NULL) {
        pane_configure(state, configuration, init_script, store_id, ephemeral);
    }
    NSRect bounds = {{0.0, 0.0}, {w, h}};
    id webview = msg_id_rect_id(msg(cls("WKWebView"), "alloc"),
                                "initWithFrame:configuration:", bounds, configuration);
    if (configuration != NULL) {
        msg_void_id(configuration, "release", (id)0);
    }
    if (webview == NULL) {
        free(state);
        fail(err, err_cap, "WebKit refused the web view");
        return 0;
    }
    state->webview = webview;
    /* wry's `devtools(true)`: Safari's Web Inspector may attach (macOS 13.3+). */
    if (msg_bool_sel(webview, "respondsToSelector:", sel("setInspectable:"))) {
        msg_void_bool(webview, "setInspectable:", true);
    }
    int64_t handle = child_admit(state);
    if (handle == 0) {
        msg_void_id(webview, "release", (id)0);
        free(state);
        fail(err, err_cap, "too many browser panes: free one before opening another");
        return 0;
    }
    state->navigation_delegate = make_delegate(pane_navigation_delegate_class(), state);
    msg_void_id(webview, "setNavigationDelegate:", state->navigation_delegate);
    state->ui_delegate = make_delegate(pane_ui_delegate_class(), state);
    msg_void_id(webview, "setUIDelegate:", state->ui_delegate);

    id content = parent == NULL ? (id)0 : msg(parent->window, "contentView");
    int32_t placed = content != NULL && pane_embed(state, content, x, y, w, h);
    if (!placed && !pane_detach(state, w, h, hidden)) {
        child_forget(state);
        child_release(state);
        fail(err, err_cap, "AppKit refused the pane's window");
        return 0;
    }
    if (placed) {
        state->parent_win = parent_win;
    }
    /* Rust starts the pane at about:blank. */
    pane_load(state, "about:blank", NULL, 0);
    return handle;
}

int64_t shiba_wv_child_new(int64_t app, int64_t parent_win, double x, double y,
                           double w, double h, const char *init_script,
                           const uint8_t *store_id, int32_t ephemeral,
                           int32_t hidden, char *err, int32_t err_cap) {
    id pool = pool_open();
    int64_t handle = child_new(app, parent_win, x, y, w, h, init_script, store_id,
                               ephemeral, hidden, err, err_cap);
    pool_close(pool);
    return handle;
}

int32_t shiba_wv_child_is_detached(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    return state->detached ? 1 : 0;
}

int32_t shiba_wv_child_set_frame(int64_t child, double x, double y, double w,
                                 double h) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->closed || !frame_ok(x, y, w, h)) {
        return -1;
    }
    if (state->detached) {
        msg_void_size(state->window, "setContentSize:", (NSSize){w, h});
        return 0;
    }
    /* A pane whose window was closed or freed has no page to sit over. */
    WindowState *parent = window_state(state->parent_win);
    if (parent == NULL || parent->closed) {
        return -1;
    }
    msg_void_rect(state->webview, "setFrame:", pane_rect(state->parent_view, x, y, w, h));
    return 0;
}

void shiba_wv_child_set_visible(int64_t child, int32_t visible) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->detached) {
        return;
    }
    msg_void_bool(state->webview, "setHidden:", visible == 0);
}

void shiba_wv_child_set_closed(int64_t child, void *ctx, void (*closed)(void *)) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return;
    }
    state->closed_ctx = ctx;
    state->closed_run = closed;
}

/* The pane `child` names if it can be driven now, else NULL with `err` filled. */
static ChildState *live_child(int64_t child, char *err, int32_t err_cap) {
    ChildState *state = child_state(child);
    if (state == NULL) {
        fail(err, err_cap, "this browser pane is freed");
        return NULL;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; call there");
        return NULL;
    }
    if (state->closed) {
        fail(err, err_cap, "this browser pane is closed");
        return NULL;
    }
    return state;
}

int32_t shiba_wv_child_navigate(int64_t child, const char *url, char *err,
                                int32_t err_cap) {
    ChildState *state = live_child(child, err, err_cap);
    if (state == NULL) {
        return -1;
    }
    if (url == NULL) {
        fail(err, err_cap, "navigate needs a URL");
        return -1;
    }
    id pool = pool_open();
    int32_t code = pane_load(state, url, err, err_cap);
    pool_close(pool);
    return code;
}

int32_t shiba_wv_child_reload(int64_t child, char *err, int32_t err_cap) {
    ChildState *state = live_child(child, err, err_cap);
    if (state == NULL) {
        return -1;
    }
    id pool = pool_open();
    msg(state->webview, "reload");
    pool_close(pool);
    return 0;
}

/* Copy `text` (UTF-8, may be NULL) into `out`, cut to `cap`, and answer the
 * bytes it needs with its NUL; 0 for no text. */
static int32_t text_out(const char *text, char *out, int32_t cap) {
    if (text == NULL) {
        return 0;
    }
    size_t need = strlen(text) + 1;
    if (need > (size_t)INT32_MAX) {
        need = (size_t)INT32_MAX;
    }
    if (out != NULL && cap > 0) {
        size_t keep = need - 1 < (size_t)(cap - 1) ? need - 1 : (size_t)(cap - 1);
        memcpy(out, text, keep);
        out[keep] = '\0';
    }
    return (int32_t)need;
}

int32_t shiba_wv_child_url(int64_t child, char *out, int32_t cap) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    id pool = pool_open();
    id url = msg(state->webview, "URL");
    int32_t need = url == NULL ? 0 : text_out(msg_cstr(msg(url, "absoluteString"), "UTF8String"), out, cap);
    pool_close(pool);
    return need;
}

int32_t shiba_wv_child_title(int64_t child, char *out, int32_t cap) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    id pool = pool_open();
    id title = msg(state->webview, "title");
    int32_t need = title == NULL ? 0 : text_out(msg_cstr(title, "UTF8String"), out, cap);
    pool_close(pool);
    return need;
}

void shiba_wv_child_set_load(int64_t child, void *ctx,
                             void (*event)(void *, int32_t phase)) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return;
    }
    state->load_ctx = ctx;
    state->load_run = event;
}

int32_t shiba_wv_child_store_kind(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    return state->store_kind;
}

/* ---- eval and snapshot: completion blocks built by hand ---------------- */

/* The Clang Block ABI without -fblocks. A literal shaped as a stack block,
 * with copy/dispose helpers and a signature, is made a heap block by
 * _Block_copy (refcount 1, ours). WebKit copies it again (refcount 2), we
 * release ours after the send, and WebKit's last release runs dispose, which
 * frees the PaneCall. So the call lives exactly as long as some block
 * reference does, and a handler WebKit releases unrun still answers once.
 * Do not free the block in invoke: _Block_release reads a block's flags after
 * invoke returns, so that is a use after free. */
extern void *_NSConcreteStackBlock[32];
extern void *_Block_copy(const void *block);
extern void _Block_release(const void *block);

#define SHIBA_BLOCK_HAS_COPY_DISPOSE (1 << 25)
#define SHIBA_BLOCK_HAS_SIGNATURE (1 << 30)

/* One eval or snapshot in flight: exactly one of the two `done`s is set. */
typedef struct PaneCall {
    int64_t child;
    /* Instead of a pane. */
    int64_t window;
    void *ctx;
    void (*eval_done)(void *, int32_t, const char *, int32_t);
    void (*snap_done)(void *, const uint8_t *, int32_t, const char *);
    int32_t answered;
} PaneCall;

typedef struct ShibaBlockDesc {
    unsigned long reserved;
    unsigned long size;
    void (*copy)(void *dst, const void *src);
    void (*dispose)(const void *block);
    const char *signature;
} ShibaBlockDesc;

typedef struct ShibaBlock {
    void *isa;
    int32_t flags;
    int32_t reserved;
    void *invoke;
    const ShibaBlockDesc *desc;
    PaneCall *call;
} ShibaBlock;

static _Atomic int64_t g_pending_calls;

static void call_free(PaneCall *call) {
    free(call);
    atomic_fetch_sub(&g_pending_calls, 1);
}

/* Answer `call` with an error text, once. */
static void call_fail(PaneCall *call, const char *text) {
    call->answered = 1;
    if (call->eval_done != NULL) {
        call->eval_done(call->ctx, 3, text, (int32_t)strlen(text));
    } else {
        call->snap_done(call->ctx, NULL, 0, text);
    }
}

/* Stack to heap: the memmove already copied `call`; the heap copy owns it. */
static void block_copy_helper(void *dst, const void *src) {
    (void)dst;
    (void)src;
}

/* The last release of the heap copy. */
static void block_dispose_helper(const void *block) {
    PaneCall *call = ((const ShibaBlock *)block)->call;
    if (!call->answered) {
        call_fail(call, call->window != 0 ? "the window went away before the call finished"
                                          : "the browser pane went away before the call finished");
    }
    call_free(call);
}

/* `void (^)(id, NSError *)` and `void (^)(NSImage *, NSError *)`, as clang
 * encodes them. */
static const ShibaBlockDesc g_eval_desc = {0, sizeof(ShibaBlock), block_copy_helper,
                                           block_dispose_helper, "v24@?0@8@\"NSError\"16"};
static const ShibaBlockDesc g_snap_desc = {0, sizeof(ShibaBlock), block_copy_helper,
                                           block_dispose_helper,
                                           "v24@?0@\"NSImage\"8@\"NSError\"16"};

typedef struct { uint64_t location, length; } ShibaRange;

/* `string` as UTF-8 in a malloc'd buffer the caller frees, `*len` bytes and a
 * NUL. Converted here from UTF-16 because NSString's lossy UTF-8 answers
 * nothing for a lone surrogate; that becomes U+FFFD. NULL for nil. */
static char *utf8_of(id string, int32_t *len) {
    *len = 0;
    if (string == NULL) {
        return NULL;
    }
    uint64_t units = msg_u64(string, "length");
    if (units > (uint64_t)INT32_MAX / 3) {
        units = (uint64_t)INT32_MAX / 3;
    }
    uint16_t *wide = malloc((size_t)(units == 0 ? 1 : units) * sizeof(uint16_t));
    char *out = malloc((size_t)units * 3 + 1);
    if (wide == NULL || out == NULL) {
        free(wide);
        free(out);
        return NULL;
    }
    ((void (*)(id, SEL, uint16_t *, ShibaRange))objc_msgSend)(
        string, sel("getCharacters:range:"), wide, (ShibaRange){0, units});
    size_t at = 0;
    for (uint64_t i = 0; i < units; i += 1) {
        uint32_t c = wide[i];
        if (c >= 0xD800 && c <= 0xDBFF && i + 1 < units && wide[i + 1] >= 0xDC00 &&
            wide[i + 1] <= 0xDFFF) {
            c = 0x10000 + ((c - 0xD800) << 10) + (uint32_t)(wide[i + 1] - 0xDC00);
            i += 1;
        } else if (c >= 0xD800 && c <= 0xDFFF) {
            c = 0xFFFD;
        }
        if (c < 0x80) {
            out[at++] = (char)c;
        } else if (c < 0x800) {
            out[at++] = (char)(0xC0 | (c >> 6));
            out[at++] = (char)(0x80 | (c & 0x3F));
        } else if (c < 0x10000) {
            out[at++] = (char)(0xE0 | (c >> 12));
            out[at++] = (char)(0x80 | ((c >> 6) & 0x3F));
            out[at++] = (char)(0x80 | (c & 0x3F));
        } else {
            out[at++] = (char)(0xF0 | (c >> 18));
            out[at++] = (char)(0x80 | ((c >> 12) & 0x3F));
            out[at++] = (char)(0x80 | ((c >> 6) & 0x3F));
            out[at++] = (char)(0x80 | (c & 0x3F));
        }
    }
    out[at] = '\0';
    free(wide);
    *len = (int32_t)at;
    return out;
}

static int32_t data_len(id data) {
    uint64_t len = data == NULL ? 0 : msg_u64(data, "length");
    return len > (uint64_t)INT32_MAX ? INT32_MAX : (int32_t)len;
}

/* Answer an eval with `string`'s text. */
static void eval_text(PaneCall *call, int32_t kind, id string) {
    int32_t len = 0;
    char *text = utf8_of(string, &len);
    call->answered = 1;
    call->eval_done(call->ctx, kind, text == NULL ? "" : text, len);
    free(text);
}

static void eval_invoke(ShibaBlock *block, id result, id error) {
    PaneCall *call = block->call;
    if (call->answered) {
        return;
    }
    id pool = pool_open();
    if (call->window != 0 && window_state(call->window) == NULL) {
        call_fail(call, "the window is not open");
    } else if (call->window == 0 && child_state(call->child) == NULL) {
        call_fail(call, "the browser pane is not open");
    } else if (error != NULL) {
        eval_text(call, 3, msg(error, "localizedDescription"));
    } else if (result == NULL || msg_bool_class(result, "isKindOfClass:", objc_getClass("NSNull"))) {
        call->answered = 1;
        call->eval_done(call->ctx, 0, NULL, 0);
    } else if (msg_bool_class(result, "isKindOfClass:", objc_getClass("NSString"))) {
        eval_text(call, 1, result);
    } else {
        eval_text(call, 2, msg(result, "description"));
    }
    pool_close(pool);
}

/* Rust's `nsimage_to_png`: TIFF, then a bitmap rep, then PNG. */
static void snap_png(PaneCall *call, id image) {
    id tiff = msg(image, "TIFFRepresentation");
    if (tiff == NULL) {
        call_fail(call, "snapshot image had no representation");
        return;
    }
    id rep = msg_id_id(cls("NSBitmapImageRep"), "imageRepWithData:", tiff);
    if (rep == NULL) {
        call_fail(call, "snapshot image could not be read as a bitmap");
        return;
    }
    id png = ((id (*)(id, SEL, uint64_t, id))objc_msgSend)(
        rep, sel("representationUsingType:properties:"), 4 /* NSBitmapImageFileTypePNG */,
        msg(cls("NSDictionary"), "dictionary"));
    if (png == NULL || msg_u64(png, "length") > (uint64_t)INT32_MAX) {
        call_fail(call, "snapshot could not be encoded as PNG");
        return;
    }
    call->answered = 1;
    call->snap_done(call->ctx, (const uint8_t *)msg(png, "bytes"), data_len(png), NULL);
}

static void snap_invoke(ShibaBlock *block, id image, id error) {
    PaneCall *call = block->call;
    if (call->answered) {
        return;
    }
    id pool = pool_open();
    if (child_state(call->child) == NULL) {
        call_fail(call, "the browser pane is not open");
    } else if (image != NULL) {
        snap_png(call, image);
    } else if (error != NULL) {
        int32_t len = 0;
        char *why = utf8_of(msg(error, "localizedDescription"), &len);
        static const char prefix[] = "snapshot failed: ";
        char *text = malloc(sizeof prefix + (size_t)len);
        if (text == NULL) {
            call_fail(call, "snapshot failed");
        } else {
            memcpy(text, prefix, sizeof prefix - 1);
            if (len > 0) {
                memcpy(text + sizeof prefix - 1, why, (size_t)len);
            }
            text[sizeof prefix - 1 + (size_t)len] = '\0';
            call_fail(call, text);
            free(text);
        }
        free(why);
    } else {
        call_fail(call, "snapshot returned neither an image nor an error");
    }
    pool_close(pool);
}

/* The heap block for `call`, or NULL when the copy failed (`call` is then
 * still the caller's). */
static ShibaBlock *block_new(PaneCall *call, void *invoke, const ShibaBlockDesc *desc) {
    ShibaBlock literal = {_NSConcreteStackBlock,
                          SHIBA_BLOCK_HAS_COPY_DISPOSE | SHIBA_BLOCK_HAS_SIGNATURE,
                          0,
                          invoke,
                          desc,
                          call};
    return (ShibaBlock *)_Block_copy(&literal);
}

static PaneCall *call_new(int64_t child, void *ctx) {
    PaneCall *call = calloc(1, sizeof(PaneCall));
    if (call != NULL) {
        call->child = child;
        call->ctx = ctx;
        atomic_fetch_add(&g_pending_calls, 1);
    }
    return call;
}

static int32_t eval_in(id webview, int64_t child, int64_t window, const char *js, void *ctx,
                       void (*done)(void *, int32_t, const char *, int32_t));

int32_t shiba_wv_child_eval(int64_t child, const char *js, void *ctx,
                            void (*done)(void *, int32_t kind, const char *text,
                                         int32_t len)) {
    ChildState *state = live_child(child, NULL, 0);
    return state == NULL ? 0 : eval_in(state->webview, child, 0, js, ctx, done);
}

int32_t shiba_wv_window_eval(int64_t win, const char *js, void *ctx,
                             void (*done)(void *, int32_t kind, const char *text,
                                          int32_t len)) {
    WindowState *state = on_main() ? window_state(win) : NULL;
    if (state == NULL || state->closed) {
        return 0;
    }
    return eval_in(state->webview, 0, win, js, ctx, done);
}

static int32_t eval_in(id webview, int64_t child, int64_t window, const char *js, void *ctx,
                       void (*done)(void *, int32_t, const char *, int32_t)) {
    if (js == NULL || done == NULL) {
        return 0;
    }
    id pool = pool_open();
    id source = nsstring(js);
    PaneCall *call = source == NULL ? NULL : call_new(child, ctx);
    if (call == NULL) {
        pool_close(pool);
        return 0;
    }
    call->window = window;
    call->eval_done = done;
    ShibaBlock *block = block_new(call, (void *)eval_invoke, &g_eval_desc);
    if (block == NULL) {
        call_free(call);
        pool_close(pool);
        return 0;
    }
    /* No `throws` in WKWebView.h for either send. */
    msg_void_id_id(webview, "evaluateJavaScript:completionHandler:", source, (id)block);
    _Block_release(block);
    pool_close(pool);
    return 1;
}

int32_t shiba_wv_child_snapshot(int64_t child, void *ctx,
                                void (*done)(void *, const uint8_t *png,
                                             int32_t len, const char *err)) {
    ChildState *state = live_child(child, NULL, 0);
    if (state == NULL || done == NULL) {
        return 0;
    }
    PaneCall *call = call_new(child, ctx);
    if (call == NULL) {
        return 0;
    }
    call->snap_done = done;
    ShibaBlock *block = block_new(call, (void *)snap_invoke, &g_snap_desc);
    if (block == NULL) {
        call_free(call);
        return 0;
    }
    id pool = pool_open();
    /* nil configuration: the visible bounds, after screen updates. */
    msg_void_id_id(state->webview, "takeSnapshotWithConfiguration:completionHandler:", (id)0,
                   (id)block);
    _Block_release(block);
    pool_close(pool);
    return 1;
}

int64_t shiba_wv_child_pending_calls(void) { return atomic_load(&g_pending_calls); }

/* A self-signed certificate (CN=localhost, EC P-256, DER). */
static const uint8_t k_test_cert[] = {
      0x30, 0x82, 0x01, 0x5e, 0x30, 0x82, 0x01, 0x04, 0xa0, 0x03, 0x02, 0x01,
      0x02, 0x02, 0x14, 0x1b, 0xb7, 0xd9, 0x75, 0xbd, 0x53, 0x1f, 0x24, 0xcd,
      0x3a, 0x25, 0x93, 0x8a, 0xeb, 0xf0, 0x1b, 0x99, 0xb9, 0xd5, 0x61, 0x30,
      0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x30,
      0x14, 0x31, 0x12, 0x30, 0x10, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x09,
      0x6c, 0x6f, 0x63, 0x61, 0x6c, 0x68, 0x6f, 0x73, 0x74, 0x30, 0x20, 0x17,
      0x0d, 0x32, 0x36, 0x31, 0x32, 0x31, 0x31, 0x30, 0x36, 0x35, 0x32, 0x33,
      0x31, 0x5a, 0x18, 0x0f, 0x32, 0x31, 0x32, 0x36, 0x31, 0x31, 0x31, 0x37,
      0x30, 0x36, 0x35, 0x32, 0x33, 0x31, 0x5a, 0x30, 0x14, 0x31, 0x12, 0x30,
      0x10, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x09, 0x6c, 0x6f, 0x63, 0x61,
      0x6c, 0x68, 0x6f, 0x73, 0x74, 0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a,
      0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
      0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04, 0x30, 0x6e, 0xf7, 0xef,
      0xe9, 0x3f, 0x43, 0x67, 0x0c, 0xd2, 0x68, 0x81, 0x18, 0x22, 0xff, 0xe6,
      0x24, 0xdc, 0x12, 0x0f, 0x48, 0x97, 0x37, 0x82, 0xb0, 0xaa, 0xf9, 0x13,
      0x01, 0xbd, 0x73, 0x13, 0xc3, 0x1b, 0x98, 0x92, 0xf4, 0x5c, 0xe1, 0xae,
      0xe9, 0x3b, 0x32, 0xfd, 0x0c, 0xb8, 0xb0, 0x5a, 0xc3, 0x2c, 0x2f, 0x68,
      0x67, 0x97, 0xfb, 0xb3, 0xd2, 0x33, 0xf3, 0x5b, 0x60, 0x46, 0x1d, 0xda,
      0xa3, 0x32, 0x30, 0x30, 0x30, 0x1d, 0x06, 0x03, 0x55, 0x1d, 0x0e, 0x04,
      0x16, 0x04, 0x14, 0xd3, 0xd5, 0xe1, 0x4c, 0xb3, 0x6f, 0xce, 0x6b, 0x2d,
      0xcf, 0x10, 0x7a, 0x3b, 0xba, 0x83, 0x56, 0x6f, 0x66, 0xd9, 0xaa, 0x30,
      0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04, 0x05, 0x30,
      0x03, 0x01, 0x01, 0xff, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
      0x3d, 0x04, 0x03, 0x02, 0x03, 0x48, 0x00, 0x30, 0x45, 0x02, 0x21, 0x00,
      0xaf, 0x0e, 0xd9, 0x25, 0x8c, 0xd5, 0xf1, 0xf6, 0x14, 0x40, 0xc0, 0xea,
      0xb8, 0x81, 0xc7, 0x4d, 0x2c, 0xf3, 0xc8, 0x90, 0x0f, 0x9d, 0xed, 0xd7,
      0xee, 0xfb, 0x88, 0x69, 0xff, 0x08, 0x03, 0x8c, 0x02, 0x20, 0x5c, 0x0c,
      0x89, 0x75, 0xce, 0x16, 0xc2, 0xbf, 0x43, 0x11, 0xc8, 0x8c, 0xa6, 0xc3,
      0x3b, 0x8c, 0x93, 0xe2, 0x03, 0x2a, 0x7c, 0x95, 0x2e, 0xa9, 0x00, 0x1e,
      0x9b, 0x29, 0x1b, 0x92, 0xe0, 0xfc
};

/* Security.framework and CoreFoundation, declared here as above (Security's
 * SecCertificate.h, SecPolicy.h, SecTrust.h; CFBase.h): all refs are pointers. */
extern void *SecCertificateCreateWithData(const void *allocator, const void *data);
extern void *SecPolicyCreateBasicX509(void);
extern int32_t SecTrustCreateWithCertificates(const void *certificates, const void *policies,
                                              void **trust);
extern void CFRelease(const void *object);

/* A real SecTrust over `k_test_cert`; the caller releases it. NULL on failure. */
static void *test_trust(void) {
    id der = ((id (*)(id, SEL, const void *, uint64_t))objc_msgSend)(
        cls("NSData"), sel("dataWithBytes:length:"), k_test_cert, sizeof(k_test_cert));
    void *cert = der == NULL ? NULL : SecCertificateCreateWithData(NULL, der);
    void *policy = SecPolicyCreateBasicX509();
    void *trust = NULL;
    if (cert == NULL || policy == NULL ||
        SecTrustCreateWithCertificates(msg_id_id(cls("NSArray"), "arrayWithObject:", cert), policy,
                                       &trust) != 0) {
        trust = NULL;
    }
    if (policy != NULL) CFRelease(policy);
    if (cert != NULL) CFRelease(cert);
    return trust;
}

/* NSURLProtectionSpace has no public way to carry a `serverTrust`, so the
 * test's space is a subclass whose `serverTrust` answers this thread's trust. */
static _Thread_local void *g_test_trust;
static Class g_test_space;
static pthread_once_t g_test_space_once = PTHREAD_ONCE_INIT;

static void *test_space_server_trust(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return (void *)g_test_trust;
}

static void test_space_make(void) {
    Class made = objc_allocateClassPair((Class)cls("NSURLProtectionSpace"), "ShibaWVTestSpace", 0);
    if (made != NULL) {
        class_addMethod(made, sel("serverTrust"), (IMP)test_space_server_trust, "^v@:");
        objc_registerClassPair(made);
        g_test_space = made;
    }
}

static id test_space_class(void) {
    pthread_once(&g_test_space_once, test_space_make);
    return g_test_space != NULL ? (id)g_test_space : cls("NSURLProtectionSpace");
}

/* A stack block that records what the challenge handler is called with. */
typedef struct ChallengeProbe {
    void *isa;
    int32_t flags;
    int32_t reserved;
    void *invoke;
    void *descriptor;
    int32_t calls;
    int64_t disposition;
} ChallengeProbe;

static void challenge_probe_invoke(ChallengeProbe *probe, int64_t disposition, void *credential) {
    (void)credential;
    probe->calls += 1;
    probe->disposition = disposition;
}

int32_t shiba_wv_child_test_challenge(const char *method, const uint8_t *host,
                                      int32_t host_len, int32_t with_trust, int32_t *calls,
                                      int64_t *disposition) {
    if (method == NULL || host == NULL || host_len < 0 || calls == NULL || disposition == NULL) {
        return 0;
    }
    id pool = pool_open();
    id host_text = ((id (*)(id, SEL, const void *, uint64_t, uint64_t))objc_msgSend)(
        msg(cls("NSString"), "alloc"), sel("initWithBytes:length:encoding:"), host,
        (uint64_t)host_len, NS_UTF8_ENCODING);
    void *trust = with_trust ? test_trust() : NULL;
    g_test_trust = trust;
    id space = ((id (*)(id, SEL, id, int64_t, id, id, id))objc_msgSend)(
        msg(test_space_class(), "alloc"),
        sel("initWithHost:port:protocol:realm:authenticationMethod:"), host_text, 443,
        nsstring("https"), (id)0, nsstring(method));
    id challenge = ((id (*)(id, SEL, id, id, int64_t, id, id, id))objc_msgSend)(
        msg(cls("NSURLAuthenticationChallenge"), "alloc"),
        sel("initWithProtectionSpace:proposedCredential:previousFailureCount:failureResponse:error:sender:"),
        space, (id)0, 0, (id)0, (id)0, (id)0);
    ChallengeProbe probe = {_NSConcreteStackBlock, 0, 0, (void *)challenge_probe_invoke, NULL, 0, -1};
    int32_t ok = host_text != NULL && space != NULL && challenge != NULL;
    if (ok) {
        pane_did_receive_challenge((id)0, (SEL)0, (id)0, challenge, &probe);
    }
    *calls = probe.calls;
    *disposition = probe.disposition;
    /* All three are `alloc`/`init` owned, so each owes a release: the probe is
     * called many times by a test, and leaking here grew the process by three
     * objects per call. `nsstring` is not among them — it autoreleases
     * into `pool`. Released in reverse order of creation. */
    if (challenge != NULL) {
        msg_void_id(challenge, "release", (id)0);
    }
    if (space != NULL) {
        msg_void_id(space, "release", (id)0);
    }
    if (host_text != NULL) {
        msg_void_id(host_text, "release", (id)0);
    }
    g_test_trust = NULL;
    if (trust != NULL) {
        CFRelease(trust);
    }
    pool_close(pool);
    return ok && (!with_trust || trust != NULL);
}

double shiba_wv_child_backing_scale(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return 0;
    }
    id window = msg(state->webview, "window");
    return window == NULL ? 0 : ((double (*)(id, SEL))objc_msgSend)(window, sel("backingScaleFactor"));
}

int32_t shiba_wv_child_new_window_probe(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return 0;
    }
    id ui = msg(state->webview, "UIDelegate");
    SEL create = sel("webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:");
    if (ui == NULL || ui != state->ui_delegate || !msg_bool_sel(ui, "respondsToSelector:", create)) {
        return 0;
    }
    /* Ask it: a denied popup is a nil answer. */
    id made = ((id (*)(id, SEL, id, id, id, id))objc_msgSend)(
        ui, create, state->webview, (id)0, (id)0, (id)0);
    return made == NULL && child_of(ui) == state ? 1 : 0;
}

/* Detach and release everything `state` owns, then free it. The handle must
 * already be forgotten. */
static void child_release(ChildState *state) {
    /* Set first, so `close` below does not run the user-close callback. */
    state->closed = 1;
    if (state->window != NULL) {
        msg_void_id(state->window, "setDelegate:", (id)0);
        msg_void_id(state->window, "close", (id)0);
        msg_void_id(state->window, "setContentView:", (id)0);
    }
    if (state->parent_view != NULL) {
        msg_void_id(state->webview, "removeFromSuperview", (id)0);
        msg_void_id(state->parent_view, "release", (id)0);
    }
    msg_void_id(state->webview, "setNavigationDelegate:", (id)0);
    msg_void_id(state->webview, "setUIDelegate:", (id)0);
    /* A delegate someone else retained must not read the freed state. */
    id delegates[3] = {state->window_delegate, state->navigation_delegate, state->ui_delegate};
    for (int32_t at = 0; at < 3; at += 1) {
        if (delegates[at] != NULL) {
            *(void **)object_getIndexedIvars(delegates[at]) = NULL;
        }
    }
    if (state->window_delegate != NULL) {
        msg_void_id(state->window_delegate, "release", (id)0);
    }
    if (state->navigation_delegate != NULL) {
        msg_void_id(state->navigation_delegate, "release", (id)0);
    }
    if (state->ui_delegate != NULL) {
        msg_void_id(state->ui_delegate, "release", (id)0);
    }
    msg_void_id(state->webview, "release", (id)0);
    if (state->window != NULL) {
        msg_void_id(state->window, "release", (id)0);
    }
    free(state);
}

int32_t shiba_wv_child_free(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL) {
        return -1;
    }
    if (!on_main()) {
        return 0;
    }
    id pool = pool_open();
    child_forget(state);
    child_release(state);
    pool_close(pool);
    return 1;
}

int32_t shiba_wv_child_frame(int64_t child, double *x, double *y, double *w,
                             double *h) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || x == NULL || y == NULL || w == NULL || h == NULL) {
        return 0;
    }
    if (state->detached) {
        if (state->closed) {
            return 0;
        }
        NSRect content = msg_rect(msg(state->window, "contentView"), "frame");
        *x = 0;
        *y = 0;
        *w = content.size.w;
        *h = content.size.h;
        return 1;
    }
    NSRect frame = msg_rect(state->webview, "frame");
    *x = frame.origin.x;
    *w = frame.size.w;
    *h = frame.size.h;
    if (msg_bool(state->parent_view, "isFlipped")) {
        *y = frame.origin.y;
    } else {
        *y = msg_rect(state->parent_view, "bounds").size.h - frame.origin.y - frame.size.h;
    }
    return 1;
}

int32_t shiba_wv_child_is_topmost(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->detached) {
        return 0;
    }
    id last = msg(msg(state->parent_view, "subviews"), "lastObject");
    return last == state->webview ? 1 : 0;
}

int32_t shiba_wv_child_close_window(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || !state->detached || state->closed) {
        return 0;
    }
    msg_void_id(state->window, "close", (id)0);
    return 1;
}

int32_t shiba_wv_window_clear_content(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return 0;
    }
    /* `state->webview` keeps its own +1, so `window_free` still releases it. */
    msg_void_id(state->window, "setContentView:", (id)0);
    return 1;
}

/* ---- the delegate methods ---------------------------------------------- */

/* `windowShouldClose:` asks the veto hook, if one is set, before any
 * capture or close callback: a vetoed close leaves the window exactly as it
 * was, and the next ask gets to ask again. */
static bool window_should_close(id self, SEL _cmd, id window) {
    (void)_cmd;
    (void)window;
    WindowState *state = delegate_state(self);
    if (state == NULL || state->closed || state->veto_allow == NULL) {
        return true;
    }
    return state->veto_allow(state->veto_ctx) != 0;
}

static void window_will_close(id self, SEL _cmd, id notification) {
    (void)_cmd;
    (void)notification;
    WindowState *state = delegate_state(self);
    if (state == NULL || state->closed) {
        return;
    }
    /* Capture before the flag goes up: afterwards `shiba_wv_window_frame`
     * refuses, and a caller persisting its window after the run loop ends
     * needs this last frame -- the close button is the usual exit. The
     * frame-changed hook fires here too, so a hook that persists on every
     * change already has it written before the close hook runs. */
    capture_frame(state);
    state->closed = 1;
    if (state->close_run != NULL) {
        state->close_run(state->close_ctx);
    }
}

static void window_did_change_frame(id self, SEL _cmd, id notification) {
    (void)_cmd;
    (void)notification;
    WindowState *state = delegate_state(self);
    if (state == NULL || state->closed) {
        return;
    }
    capture_frame(state);
}

/* Whether a navigation action is the page itself rather than a subframe. */
static int32_t action_is_main_frame(id action) {
    id frame = msg(action, "sourceFrame");
    if (frame == NULL) {
        return 1;
    }
    return msg_bool(frame, "isMainFrame") ? 1 : 0;
}

/* The action's URL, which the caller must not free. */
static const char *action_url(id action) {
    id url = msg(msg(msg(action, "request"), "URL"), "absoluteString");
    const char *text = url == NULL ? NULL : msg_cstr(url, "UTF8String");
    return text == NULL ? "" : text;
}

/* Ask the window's hook: WKNavigationActionPolicy Allow is 1, Cancel is 0. */
static int64_t decide_policy(WindowState *state, id action) {
    if (state != NULL && state->nav_allow != NULL && action_is_main_frame(action)) {
        if (!state->nav_allow(state->nav_ctx, action_url(action))) {
            return 0;
        }
    }
    return 1;
}

/* webView:decidePolicyForNavigationAction:decisionHandler:, whose block takes
 * the policy alone. */
static void decide_with_action(id self, SEL _cmd, id webview, id action,
                               void *handler) {
    (void)_cmd;
    (void)webview;
    block_call(handler, decide_policy(delegate_state(self), action));
}

/* ...preferences:decisionHandler:, whose block takes the policy and the
 * preferences object it answers with. */
static void decide_with_preferences(id self, SEL _cmd, id webview, id action,
                                    id preferences, void *handler) {
    (void)_cmd;
    (void)webview;
    block_call_two(handler, decide_policy(delegate_state(self), action), preferences);
}

/* A `window.open` or `target=_blank`. Answering nil means this window never
 * opens a second WebView, and the callback decides what the URL is worth. */
static id create_webview(id self, SEL _cmd, id webview, id configuration,
                         id action, id features) {
    (void)_cmd;
    (void)webview;
    (void)configuration;
    (void)features;
    WindowState *state = delegate_state(self);
    if (state != NULL && state->new_open != NULL) {
        state->new_open(state->new_ctx, action_url(action));
    }
    return (id)0;
}

/* ---- dialogs and the pasteboard ------------------------------ */

/* `text` (or an empty string when it is NULL) as an NSString, for a setter
 * that takes one and where absence and empty mean the same thing. */
static id nsstring_or_empty(const char *text) {
    return text == NULL ? msg_id_cstr(cls("NSString"), "stringWithUTF8String:", "")
                        : nsstring(text);
}

/* The last open/save answer, retained between the modal call and a later
 * encoding call. The panel runs exactly once per question: a sizing retry
 * re-encodes this instead of showing the user a second modal panel.
 *
 * The retained copy is the FULL answer, built directly from the panel's
 * URLs below — dynamically sized, wholly independent of the caller's
 * first buffer. (Retaining a copy of that buffer instead would retain
 * its truncation: any answer over the first buffer would re-encode cut,
 * silently, at whatever size the caller then asked for.) Every encode
 * attempt — the first into `out`, later ones into a grown buffer — copies
 * from this full retained text, so a grown retry is a re-encode of the
 * whole answer, never a second panel and never a cut copy. */
static char *g_dialog_answer;
static int32_t g_dialog_answer_len; /* bytes needed including the NUL; 0 = cancel/none */

static void retain_clear(void) {
    free(g_dialog_answer);
    g_dialog_answer = NULL;
    g_dialog_answer_len = 0;
}

/* Retain the full newline-joined paths of `urls`, grown to fit them all
 * (never cut to a caller's capacity). The needed length including the
 * NUL, or -1 when it does not fit an int32 or cannot be allocated (the
 * previous retained answer is kept then). */
static int32_t retain_paths(id urls) {
    int64_t total = 1;
    uint64_t count = urls == NULL ? 0 : msg_u64(urls, "count");
    for (uint64_t at = 0; at < count; at += 1) {
        id url = ((id (*)(id, SEL, uint64_t))objc_msgSend)(urls, sel("objectAtIndex:"),
                                                         at);
        id path = url == NULL ? NULL : msg(url, "path");
        const char *text = path == NULL ? NULL : msg_cstr(path, "UTF8String");
        if (text != NULL) {
            total += (int64_t)strlen(text) + (at > 0 ? 1 : 0);
        }
        /* The retained length is an int32 like every size answer here:
         * past that the answer is refused rather than wrapped. */
        if (total > 2147483647) {
            return -1;
        }
    }
    char *copy = malloc((size_t)total);
    if (copy == NULL) {
        return -1;
    }
    size_t written = 0;
    for (uint64_t at = 0; at < count; at += 1) {
        id url = ((id (*)(id, SEL, uint64_t))objc_msgSend)(urls, sel("objectAtIndex:"),
                                                         at);
        id path = url == NULL ? NULL : msg(url, "path");
        const char *text = path == NULL ? NULL : msg_cstr(path, "UTF8String");
        if (text == NULL) {
            continue;
        }
        size_t len = strlen(text);
        if (at > 0) {
            copy[written++] = '\n';
        }
        memcpy(copy + written, text, len);
        written += len;
    }
    copy[written] = '\0';
    free(g_dialog_answer);
    g_dialog_answer = copy;
    g_dialog_answer_len = (int32_t)total;
    return (int32_t)total;
}

/* Retain the full `text` of a save panel's answer (see `retain_paths`):
 * its length including the NUL, 0 for no text, -1 past int32 or on a
 * failed allocation. */
static int32_t retain_text(const char *text) {
    retain_clear();
    if (text == NULL || text[0] == '\0') {
        return 0;
    }
    size_t len = strlen(text) + 1;
    if (len > 2147483647) {
        return -1;
    }
    char *copy = malloc(len);
    if (copy == NULL) {
        return -1;
    }
    memcpy(copy, text, len);
    g_dialog_answer = copy;
    g_dialog_answer_len = (int32_t)len;
    return (int32_t)len;
}

/* Copy the retained answer into `out` (cut to `cap`); the needed length. */
static int32_t take_dialog_answer(char *out, int32_t cap) {
    if (out != NULL && cap > 0) {
        if (g_dialog_answer != NULL && g_dialog_answer_len > 0) {
            size_t kept = (size_t)(g_dialog_answer_len - 1) < (size_t)(cap - 1)
                              ? (size_t)(g_dialog_answer_len - 1)
                              : (size_t)(cap - 1);
            memcpy(out, g_dialog_answer, kept);
            out[kept] = '\0';
        } else {
            out[0] = '\0';
        }
    }
    return g_dialog_answer_len;
}

int32_t shiba_wv_dialog_open(const char *title, const char *directory,
                             int32_t can_files, int32_t can_dirs,
                             int32_t multiple, const char *extensions,
                             char *out, int32_t cap, char *err, int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; show the panel there");
        return -1;
    }
    id pool = pool_open();
    id panel = msg(cls("NSOpenPanel"), "openPanel");
    if (panel == NULL) {
        pool_close(pool);
        fail(err, err_cap, "AppKit refused the open panel");
        return -1;
    }
    if (title != NULL) {
        msg_void_id(panel, "setTitle:", nsstring(title));
    }
    if (directory != NULL && directory[0] != '\0') {
        msg_void_id(panel, "setDirectoryURL:",
                    msg_id_id(cls("NSURL"), "fileURLWithPath:", nsstring(directory)));
    }
    if (!can_files && !can_dirs) {
        pool_close(pool);
        fail(err, err_cap, "the open panel must allow choosing files, directories, or both");
        return -1;
    }
    msg_void_bool(panel, "setCanChooseFiles:", can_files != 0);
    msg_void_bool(panel, "setCanChooseDirectories:", can_dirs != 0);
    msg_void_bool(panel, "setAllowsMultipleSelection:", multiple != 0);
    msg_void_bool(panel, "setResolvesAliases:", true);
    if (extensions != NULL && extensions[0] != '\0') {
        id allowed = msg_id_id(msg(cls("NSMutableArray"), "alloc"), "init", (id)0);
        char *owned = strdup(extensions);
        if (owned != NULL) {
            char *token = owned;
            while (*token != '\0') {
                char *comma = strchr(token, ',');
                if (comma != NULL) {
                    *comma = '\0';
                }
                if (token[0] != '\0') {
                    msg_void_id(allowed, "addObject:", nsstring(token));
                }
                if (comma == NULL) {
                    break;
                }
                token = comma + 1;
            }
            free(owned);
        }
        /* Modern spelling of the deprecated setAllowedFileTypes: (since
         * 10.15): extension strings become UTContentTypes, so "png" means
         * the PNG type rather than a literal filename suffix. */
        id types = msg_id_id(msg(cls("NSMutableArray"), "alloc"), "init", (id)0);
        uint64_t extensions_count = msg_u64(allowed, "count");
        for (uint64_t at = 0; at < extensions_count; at += 1) {
            id ext = ((id (*)(id, SEL, uint64_t))objc_msgSend)(
                allowed, sel("objectAtIndex:"), at);
            id type = ((id (*)(id, SEL, id))objc_msgSend)(
                cls("UTType"), sel("typeWithFilenameExtension:"), ext);
            if (type != NULL) {
                msg_void_id(types, "addObject:", type);
            }
        }
        if (msg_u64(types, "count") > 0) {
            msg_void_id(panel, "setAllowedContentTypes:", types);
        }
    }
    int64_t answer = run_dialog(panel);
    int32_t result = 0;
    if (answer == 1) { /* NSModalResponseOK */
        /* Retain the FULL answer first (see `retain_paths`), then copy it
         * into the caller's possibly-too-small buffer: a cut first copy
         * is reported by the larger needed length, and a grown retry
         * re-encodes the retained whole — never a second runModal. */
        if (retain_paths(msg(panel, "URLs")) < 0) {
            pool_close(pool);
            fail(err, err_cap, "the panel answer could not be retained");
            return -1;
        }
        result = take_dialog_answer(out, cap);
    } else {
        retain_clear();
        if (out != NULL && cap > 0) {
            out[0] = '\0';
        }
    }
    pool_close(pool);
    return result;
}

int32_t shiba_wv_dialog_save(const char *title, const char *directory,
                             const char *default_name, char *out, int32_t cap,
                             char *err, int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; show the panel there");
        return -1;
    }
    id pool = pool_open();
    id panel = msg(cls("NSSavePanel"), "savePanel");
    if (panel == NULL) {
        pool_close(pool);
        fail(err, err_cap, "AppKit refused the save panel");
        return -1;
    }
    if (title != NULL) {
        msg_void_id(panel, "setTitle:", nsstring(title));
    }
    if (directory != NULL && directory[0] != '\0') {
        msg_void_id(panel, "setDirectoryURL:",
                    msg_id_id(cls("NSURL"), "fileURLWithPath:", nsstring(directory)));
    }
    if (default_name != NULL && default_name[0] != '\0') {
        msg_void_id(panel, "setNameFieldStringValue:", nsstring(default_name));
    }
    int64_t answer = run_dialog(panel);
    int32_t result = 0;
    if (answer == 1) {
        id url = msg(panel, "URL");
        id path = url == NULL ? NULL : msg(url, "path");
        const char *text = path == NULL ? NULL : msg_cstr(path, "UTF8String");
        /* Retain the full path first (see `retain_paths`): the first copy
         * into `out` may be cut to `cap`, the retained copy never is. */
        if (retain_text(text) < 0) {
            pool_close(pool);
            fail(err, err_cap, "the panel answer could not be retained");
            return -1;
        }
        result = take_dialog_answer(out, cap);
    } else {
        retain_clear();
        if (out != NULL && cap > 0) {
            out[0] = '\0';
        }
    }
    pool_close(pool);
    return result;
}

/* Re-encode the retained open/save answer without showing a panel again:
 * same size contract as the dialog calls that produced it. Main thread only,
 * like them, so the retained text cannot change under the caller. */
int32_t shiba_wv_dialog_last_answer(char *out, int32_t cap) {
    if (!on_main()) {
        return -1;
    }
    return take_dialog_answer(out, cap);
}

int32_t shiba_wv_dialog_message(const char *title, const char *message,
                                const char *buttons, int32_t def, char *err,
                                int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; show the alert there");
        return -2;
    }
    if (buttons == NULL || buttons[0] == '\0') {
        fail(err, err_cap, "an alert needs at least one button");
        return -2;
    }
    id pool = pool_open();
    id alert = msg_id_id(msg(cls("NSAlert"), "alloc"), "init", (id)0);
    if (alert == NULL) {
        pool_close(pool);
        fail(err, err_cap, "AppKit refused the alert");
        return -2;
    }
    msg_void_id(alert, "setMessageText:", nsstring_or_empty(title));
    msg_void_id(alert, "setInformativeText:", nsstring_or_empty(message));
    char *owned = strdup(buttons);
    id collected = msg_id_id(msg(cls("NSMutableArray"), "alloc"), "init", (id)0);
    int32_t count = 0;
    if (owned != NULL) {
        char *token = owned;
        for (;;) {
            char *newline = strchr(token, '\n');
            if (newline != NULL) {
                *newline = '\0';
            }
            if (token[0] != '\0') {
                msg_void_id(collected, "addObject:", nsstring(token));
                count += 1;
            }
            if (newline == NULL) {
                break;
            }
            token = newline + 1;
        }
        free(owned);
    }
    if (count == 0) {
        msg_void_id(collected, "release", (id)0);
        pool_close(pool);
        fail(err, err_cap, "an alert needs at least one button");
        return -2;
    }
    /* `def` is honoured by making that button NSAlert's default: the button
     * whose keyEquivalent is "\r" is the one Enter presses. Every other
     * button gets "" so none answers Enter (or a mnemonic key) by accident.
     * -1 means no button is default: Enter presses nothing, and only a click
     * dismisses. */
    if (def < -1 || def >= count) {
        msg_void_id(collected, "release", (id)0);
        pool_close(pool);
        fail(err, err_cap, "the default button index is out of range");
        return -2;
    }
    for (int32_t at = 0; at < count; at += 1) {
        id label = ((id (*)(id, SEL, uint64_t))objc_msgSend)(
            collected, sel("objectAtIndex:"), (uint64_t)at);
        id button = msg_id_id(alert, "addButtonWithTitle:", label);
        msg_void_id(button, "setKeyEquivalent:",
                    nsstring(at == def ? "\r" : ""));
    }
    msg_void_id(collected, "release", (id)0);
    int64_t which = run_dialog(alert);
    pool_close(pool);
    if (which < 1000) { /* NSAlertFirstButtonReturn and up */
        return -1;
    }
    return (int32_t)(which - 1000);
}

/* The general pasteboard. NSPasteboard is thread-safe, so these take no
 * main-thread check: a worker can read and write the clipboard directly. */
static id general_pasteboard(void) {
    return msg(cls("NSPasteboard"), "generalPasteboard");
}

int32_t shiba_wv_pasteboard_read_text(char *out, int32_t cap) {
    id board = general_pasteboard();
    if (board == NULL) {
        return 0;
    }
    id text = msg_id_id(board, "stringForType:", nsstring("public.utf8-plain-text"));
    if (text == NULL) {
        text = msg_id_id(board, "stringForType:", nsstring("NSStringPboardType"));
    }
    const char *bytes = text == NULL ? NULL : msg_cstr(text, "UTF8String");
    if (bytes == NULL) {
        return 0;
    }
    size_t len = strlen(bytes);
    int32_t need = (int32_t)(len + 1);
    if (out != NULL && cap > 0) {
        size_t kept = len < (size_t)(cap - 1) ? len : (size_t)(cap - 1);
        memcpy(out, bytes, kept);
        out[kept] = '\0';
    }
    return need;
}

int32_t shiba_wv_pasteboard_write_text(const char *text) {
    if (text == NULL) {
        return -1;
    }
    id board = general_pasteboard();
    if (board == NULL) {
        return -1;
    }
    msg_void_i64(board, "clearContents", 0);
    /* `setString:forType:` takes (string, type). */
    return ((bool (*)(id, SEL, id, id))objc_msgSend)(
               board, sel("setString:forType:"), nsstring(text),
               nsstring("public.utf8-plain-text"))
               ? 0
               : -1;
}

int32_t shiba_wv_pasteboard_read_png(uint8_t *out, int32_t cap) {
    id board = general_pasteboard();
    if (board == NULL) {
        return 0;
    }
    id data = msg_id_id(board, "dataForType:", nsstring("public.png"));
    /* A stored-but-empty public.png (setData:forType: answered YES yet no
     * bytes survived, as on some OS builds) must not shadow a readable
     * TIFF: fall through on length 0 exactly as on nil. */
    if (data == NULL || msg_i64(data, "length") <= 0) {
        id tiff = msg_id_id(board, "dataForType:", nsstring("public.tiff"));
        if (tiff == NULL) {
            return 0;
        }
        id rep = msg_id_id(cls("NSBitmapImageRep"), "imageRepWithData:", tiff);
        if (rep == NULL) {
            return 0;
        }
        data = ((id (*)(id, SEL, uint64_t, id))objc_msgSend)(
            rep, sel("representationUsingType:properties:"),
            (uint64_t)4 /* NSPNGFileType */, (id)0);
        if (data == NULL) {
            return 0;
        }
    }
    int64_t len = msg_i64(data, "length");
    const void *bytes = msg_ptr(data, "bytes");
    if (bytes == NULL || len <= 0) {
        return 0;
    }
    if (out != NULL && cap > 0) {
        size_t kept = (size_t)len < (size_t)cap ? (size_t)len : (size_t)cap;
        memcpy(out, bytes, kept);
    }
    return (int32_t)len;
}

int32_t shiba_wv_pasteboard_write_png(const uint8_t *png, int32_t len) {
    if (png == NULL || len <= 0) {
        return 0;
    }
    id board = general_pasteboard();
    if (board == NULL) {
        return 0;
    }
    id data = ((id (*)(id, SEL, const void *, uint64_t))objc_msgSend)(
        cls("NSData"), sel("dataWithBytes:length:"), png, (uint64_t)len);
    if (data == NULL) {
        return 0;
    }
    id image = msg_id_id(msg(cls("NSImage"), "alloc"), "initWithData:", data);
    if (image == NULL) {
        return 0;
    }
    msg_void_i64(board, "clearContents", 0);
    /* Declare both representations and hand the bytes over directly:
     * `writeObjects:` with an NSImage writes the TIFF the image carries,
     * and on macOS 27 writing that TIFF back out fails
     * (`CGImageDestinationFinalize failed for output type 'public.tiff'`),
     * so a PNG read afterwards finds nothing. The PNG bytes are the
     * caller's own, stored as-is; the TIFF is the image's representation. */
    id types = msg_id_id(msg(cls("NSMutableArray"), "alloc"), "init", (id)0);
    msg_void_id(types, "addObject:", nsstring("public.png"));
    msg_void_id(types, "addObject:", nsstring("public.tiff"));
    ((void (*)(id, SEL, id, id))objc_msgSend)(board, sel("declareTypes:owner:"), types,
                                             (id)0);
    int64_t before = msg_i64(board, "changeCount");
    bool png_ok = ((bool (*)(id, SEL, id, id))objc_msgSend)(
        board, sel("setData:forType:"), data, nsstring("public.png"));
    id tiff = msg(image, "TIFFRepresentation");
    bool tiff_ok = tiff != NULL &&
                   ((bool (*)(id, SEL, id, id))objc_msgSend)(
                       board, sel("setData:forType:"), tiff, nsstring("public.tiff"));
    if (msg_i64(board, "changeCount") != before) {
        /* Another process changed the board under us: what reads back now
         * is theirs, not evidence about our store. Our setData: calls
         * answered for themselves above; a caller that needs read-back
         * proof re-reads (the round-trip test retries). */
        return (png_ok || tiff_ok) ? 1 : 0;
    }
    if (png_ok || tiff_ok) {
        /* Ok only when PNG bytes were stored as-is, or when the TIFF was —
         * a TIFF-only board still reads back (re-encoded), so it is an honest
         * success, not the silent lossy path the png_ok-only rule feared.
         * What must never happen is Ok with nothing readable stored: on
         * some OS builds setData:forType: answers YES for public.png yet
         * the bytes do not survive (an empty NSData reads back), while
         * representationUsingType: on an alpha rep fails to encode at all.
         * So verify: read public.png back; a non-empty answer is the
         * caller's own bytes. An empty/missing one falls through to the
         * TIFF check, and only a readable TIFF left keeps Ok. */
        id stored = msg_id_id(board, "dataForType:", nsstring("public.png"));
        int64_t stored_len = stored == NULL ? 0 : msg_i64(stored, "length");
        if (stored_len > 0) {
            return 1;
        }
        id stored_tiff = msg_id_id(board, "dataForType:", nsstring("public.tiff"));
        if (tiff_ok && stored_tiff != NULL && msg_i64(stored_tiff, "length") > 0) {
            return 1;
        }
        if (msg_i64(board, "changeCount") != before) {
            /* A sibling changed the board during the verify reads above:
             * what read back empty was their clear, not our failed store. */
            return (png_ok || tiff_ok) ? 1 : 0;
        }
    }
    return 0;
}

/* Test-only. Replace the board with only a public.tiff representation of
 * `tiff` (no public.png), so a read exercises the TIFF-to-PNG fallback in
 * `shiba_wv_pasteboard_read_png`. 1 when stored, 0 when the bytes are not a
 * TIFF image. Any-thread safe, like the PNG writer. */
int32_t shiba_wv_pasteboard_write_tiff(const uint8_t *tiff, int32_t len) {
    if (tiff == NULL || len <= 0) {
        return 0;
    }
    id board = general_pasteboard();
    if (board == NULL) {
        return 0;
    }
    id data = ((id (*)(id, SEL, const void *, uint64_t))objc_msgSend)(
        cls("NSData"), sel("dataWithBytes:length:"), tiff, (uint64_t)len);
    if (data == NULL) {
        return 0;
    }
    id image = msg_id_id(msg(cls("NSImage"), "alloc"), "initWithData:", data);
    if (image == NULL) {
        return 0;
    }
    msg_void_i64(board, "clearContents", 0);
    id types = msg_id_id(msg(cls("NSMutableArray"), "alloc"), "init", (id)0);
    msg_void_id(types, "addObject:", nsstring("public.tiff"));
    ((void (*)(id, SEL, id, id))objc_msgSend)(board, sel("declareTypes:owner:"), types,
                                             (id)0);
    bool ok = ((bool (*)(id, SEL, id, id))objc_msgSend)(
        board, sel("setData:forType:"), data, nsstring("public.tiff"));
    return ok ? 1 : 0;
}

/* ---- drag and drop: the AppKit side ------------------------------------ */

/* The web view's drop point, converted from the window's coordinates so a
 * caller reads it from the page's top-left corner. */
static NSPoint drop_point(WindowState *state, id info) {
    NSPoint window_point = msg_point(info, "draggingLocation");
    id content = msg(state->webview, "superview");
    if (content == NULL) {
        return window_point;
    }
    NSPoint local = ((NSPoint (*)(id, SEL, NSPoint, id))objc_msgSend)(
        state->webview, sel("convertPoint:fromView:"), window_point, (id)0);
    /* AppKit's origin is bottom-left; a page's is top-left. A drag below the
     * content view gives a negative y, which is the page's own coordinate for
     * "outside the view": it is passed on, not clamped to zero. */
    NSRect bounds = msg_rect(state->webview, "bounds");
    return (NSPoint){local.x, bounds.size.h - local.y};
}

/* `paths` when it is an NSArray of NSString, nil otherwise. */
static id listed_paths(id paths) {
    if (!msg_bool_class(paths, "isKindOfClass:", objc_getClass("NSArray"))) {
        return NULL;
    }
    Class text = objc_getClass("NSString");
    uint64_t count = msg_u64(paths, "count");
    for (uint64_t at = 0; at < count; at += 1) {
        id path = ((id (*)(id, SEL, uint64_t))objc_msgSend)(paths, sel("objectAtIndex:"), at);
        if (path == NULL || !msg_bool_class(path, "isKindOfClass:", text)) {
            return NULL;
        }
    }
    return paths;
}

/* The file paths a drag carries, as an NSArray of NSString, or nil. */
static id drop_paths(id info) {
    id pasteboard = msg(info, "draggingPasteboard");
    if (pasteboard == NULL) {
        return NULL;
    }
    /* The legacy property list first: it is what Finder still writes, and it
     * needs no class array to be built. A foreign pasteboard may publish that
     * type with anything at all in it, so an array of something else is not a
     * list of paths: `emit_drop` sends `UTF8String` to every element. */
    id listed = msg_id_id(pasteboard, "propertyListForType:", nsstring("NSFilenamesPboardType"));
    if (listed != NULL && listed_paths(listed) != NULL) {
        return listed;
    }
    /* Otherwise the modern type: an NSURL per file, whose path is what a
     * caller wants. */
    id classes = msg_id_id(cls("NSArray"), "arrayWithObject:", (id)objc_getClass("NSURL"));
    id urls = ((id (*)(id, SEL, id, id))objc_msgSend)(
        pasteboard, sel("readObjectsForClasses:options:"), classes, (id)0);
    if (urls == NULL) {
        return NULL;
    }
    uint64_t count = msg_u64(urls, "count");
    id paths = msg_id_u64(cls("NSMutableArray"), "arrayWithCapacity:", count);
    for (uint64_t at = 0; at < count; at += 1) {
        id url = ((id (*)(id, SEL, uint64_t))objc_msgSend)(urls, sel("objectAtIndex:"), at);
        id path = url == NULL ? NULL : msg(url, "path");
        if (path != NULL) {
            msg_void_id(paths, "addObject:", path);
        }
    }
    return paths;
}

/* Emit one drag event, encoding its payload with the same function the tests
 * drive. `paths` is an NSArray of NSString or nil. */
static void emit_drop(WindowState *state, int32_t kind, id paths, NSPoint point) {
    if (state->drop_event == NULL) {
        return;
    }
    int32_t count = paths == NULL ? 0 : (int32_t)msg_u64(paths, "count");
    const char **texts = calloc((size_t)(count > 0 ? count : 1), sizeof(char *));
    if (texts == NULL) {
        return;
    }
    for (int32_t at = 0; at < count; at += 1) {
        id path = ((id (*)(id, SEL, uint64_t))objc_msgSend)(paths, sel("objectAtIndex:"), (uint64_t)at);
        const char *text = path == NULL ? NULL : msg_cstr(path, "UTF8String");
        texts[at] = text == NULL ? "" : text;
    }
    size_t need = shiba_wv_drop_encoded_len(kind, texts, count);
    /* `SIZE_MAX`: the paths are past what one payload can hold, so the event is
     * dropped rather than encoded into a wrapped length. */
    if (need != SIZE_MAX) {
        uint8_t *payload = malloc(need);
        if (payload != NULL) {
            size_t len = shiba_wv_drop_encode(kind, texts, count, (int32_t)point.x,
                                              (int32_t)point.y, payload, need);
            state->drop_event(state->drop_ctx, payload, (int32_t)len);
            free(payload);
        }
    }
    free(texts);
}

/* NSDragOperationCopy: the drag is accepted, and the web view is told so. */
#define DRAG_COPY 1

/* Each of these returns what AppKit's signature says: a drag operation from
 * the two the drag manager reads back, a BOOL from performDragOperation:. A
 * method whose return type disagrees with the selector's runs with a garbage
 * value in the register AppKit reads. */
static uint64_t drop_enter(id self, SEL _cmd, id info) {
    (void)_cmd;
    WindowState *state = delegate_state(self);
    if (state == NULL) {
        return 0;
    }
    emit_drop(state, SHIBA_WV_DROP_ENTER, drop_paths(info), drop_point(state, info));
    return DRAG_COPY;
}

static uint64_t drop_over(id self, SEL _cmd, id info) {
    (void)_cmd;
    WindowState *state = delegate_state(self);
    if (state == NULL) {
        return 0;
    }
    emit_drop(state, SHIBA_WV_DROP_OVER, NULL, drop_point(state, info));
    return DRAG_COPY;
}

static bool drop_perform(id self, SEL _cmd, id info) {
    (void)_cmd;
    WindowState *state = delegate_state(self);
    if (state == NULL) {
        return false;
    }
    emit_drop(state, SHIBA_WV_DROP_DROP, drop_paths(info), drop_point(state, info));
    return true;
}

static void drop_exit(id self, SEL _cmd, id info) {
    (void)_cmd;
    (void)info;
    WindowState *state = delegate_state(self);
    if (state == NULL) {
        return;
    }
    emit_drop(state, SHIBA_WV_DROP_LEAVE, NULL, (NSPoint){0, 0});
}

#endif /* __APPLE__ */
