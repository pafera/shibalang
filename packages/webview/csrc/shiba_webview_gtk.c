/* The Linux half of `packages/webview`: a GTK 3 window with a WebKitGTK view.
 *
 * The library is opened at run time (`libwebkit2gtk-4.1.so.0`, WebKitGTK 2.40 or
 * later), so a program builds without its headers and starts without it:
 * `shiba_wv_app_new` then says what is missing. The few functions used are
 * declared here, as the macOS half declares AppKit's.
 *
 * GTK runs on the main thread. A window is named by a number that is never used
 * twice; only the main thread looks one up, so a call from another thread finds
 * nothing. `shiba_webview.c` holds the stubs for what Linux lacks.
 */
#if defined(__linux__) && !defined(__ANDROID__)

#define _GNU_SOURCE
#include "shiba_webview.h"

#include <dlfcn.h>
#include <locale.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/syscall.h>
#include <unistd.h>

typedef struct {
    uint32_t domain;
    int code;
    char *message;
} GError_;
typedef struct GSList_ {
    void *data;
    struct GSList_ *next;
} GSList_;
typedef struct {
    int x, y, width, height;
} Rect;
typedef void (*Handler)(void);
typedef void (*AsyncReady)(void *source, void *result, void *data);

/* name, result, arguments. */
#define CALLS(X)                                                                  \
    X(gtk_disable_setlocale, void, (void))                                        \
    X(gtk_init_check, int, (int *, char ***))                                     \
    X(gtk_main, void, (void))                                                     \
    X(gtk_main_quit, void, (void))                                                \
    X(gtk_main_level, unsigned, (void))                                           \
    X(gtk_window_new, void *, (int))                                              \
    X(gtk_window_set_title, void, (void *, const char *))                         \
    X(gtk_window_set_default_size, void, (void *, int, int))                      \
    X(gtk_window_present, void, (void *))                                         \
    X(gtk_window_get_position, void, (void *, int *, int *))                      \
    X(gtk_window_get_size, void, (void *, int *, int *))                          \
    X(gtk_window_move, void, (void *, int, int))                                  \
    X(gtk_window_resize, void, (void *, int, int))                                \
    X(gtk_window_is_maximized, int, (void *))                                     \
    X(gtk_window_maximize, void, (void *))                                        \
    X(gtk_window_unmaximize, void, (void *))                                      \
    X(gtk_container_add, void, (void *, void *))                                  \
    X(gtk_widget_show_all, void, (void *))                                        \
    X(gtk_widget_hide, void, (void *))                                            \
    X(gtk_widget_destroy, void, (void *))                                         \
    X(gtk_widget_grab_focus, void, (void *))                                      \
    X(gtk_file_chooser_native_new, void *,                                        \
      (const char *, void *, int, const char *, const char *))                    \
    X(gtk_native_dialog_run, int, (void *))                                       \
    X(gtk_native_dialog_hide, void, (void *))                                     \
    X(gtk_dialog_response, void, (void *, int))                                   \
    X(gtk_file_chooser_set_current_folder, int, (void *, const char *))           \
    X(gtk_file_chooser_set_current_name, void, (void *, const char *))            \
    X(gtk_file_chooser_set_select_multiple, void, (void *, int))                  \
    X(gtk_file_chooser_set_do_overwrite_confirmation, void, (void *, int))        \
    X(gtk_file_chooser_add_filter, void, (void *, void *))                        \
    X(gtk_file_chooser_get_filenames, GSList_ *, (void *))                        \
    X(gtk_file_filter_new, void *, (void))                                        \
    X(gtk_file_filter_set_name, void, (void *, const char *))                     \
    X(gtk_file_filter_add_pattern, void, (void *, const char *))                  \
    X(gtk_message_dialog_new, void *, (void *, int, int, int, const char *, ...)) \
    X(gtk_dialog_add_button, void *, (void *, const char *, int))                 \
    X(gtk_dialog_set_default_response, void, (void *, int))                       \
    X(gtk_dialog_run, int, (void *))                                              \
    X(gtk_window_is_active, int, (void *))                                        \
    X(g_slist_free_full, void, (GSList_ *, void (*)(void *)))                     \
    X(g_free, void, (void *))                                                     \
    X(gtk_widget_get_mapped, int, (void *))                                       \
    X(gtk_widget_get_allocated_width, int, (void *))                              \
    X(gtk_widget_get_allocated_height, int, (void *))                             \
    X(gdk_display_get_default, void *, (void))                                    \
    X(gdk_display_get_n_monitors, int, (void *))                                  \
    X(gdk_display_get_monitor, void *, (void *, int))                             \
    X(gdk_monitor_get_workarea, void, (void *, Rect *))                           \
    X(g_set_application_name, void, (const char *))                               \
    X(g_idle_add_full, unsigned, (int, int (*)(void *), void *, void (*)(void *))) \
    X(g_timeout_add, unsigned, (unsigned, int (*)(void *), void *))               \
    X(g_signal_connect_data, unsigned long,                                       \
      (void *, const char *, Handler, void *, void *, int))                       \
    X(g_object_ref, void *, (void *))                                             \
    X(g_object_ref_sink, void *, (void *))                                        \
    X(g_object_unref, void, (void *))                                             \
    X(g_error_free, void, (GError_ *))                                            \
    X(g_bytes_get_data, const void *, (void *, size_t *))                         \
    X(g_bytes_unref, void, (void *))                                              \
    X(g_utf8_validate, int, (const char *, ssize_t, const char **))               \
    X(g_uri_peek_scheme, const char *, (const char *))                            \
    X(g_input_stream_read, ssize_t, (void *, void *, size_t, void *, GError_ **)) \
    X(g_memory_input_stream_new_from_data, void *,                                \
      (const void *, ssize_t, void (*)(void *)))                                  \
    X(soup_message_headers_new, void *, (int))                                    \
    X(soup_message_headers_append, void, (void *, const char *, const char *))    \
    X(soup_message_headers_foreach, void,                                         \
      (void *, void (*)(const char *, const char *, void *), void *))             \
    X(jsc_value_is_null, int, (void *))                                           \
    X(jsc_value_is_undefined, int, (void *))                                      \
    X(jsc_value_is_string, int, (void *))                                         \
    X(jsc_value_to_string_as_bytes, void *, (void *))                             \
    X(webkit_web_context_get_default, void *, (void))                             \
    X(webkit_web_context_register_uri_scheme, void,                               \
      (void *, const char *, void (*)(void *, void *), void *, void (*)(void *))) \
    X(webkit_download_cancel, void, (void *))                                     \
    X(webkit_user_content_manager_new, void *, (void))                            \
    X(webkit_user_content_manager_add_script, void, (void *, void *))             \
    X(webkit_user_script_new, void *,                                             \
      (const char *, int, int, const char *const *, const char *const *))         \
    X(webkit_user_script_unref, void, (void *))                                   \
    X(webkit_web_view_new_with_user_content_manager, void *, (void *))            \
    X(webkit_web_view_load_uri, void, (void *, const char *))                     \
    X(webkit_web_view_load_html, void, (void *, const char *, const char *))      \
    X(webkit_web_view_evaluate_javascript, void,                                  \
      (void *, const char *, ssize_t, const char *, const char *, void *,         \
       AsyncReady, void *))                                                       \
    X(webkit_web_view_evaluate_javascript_finish, void *,                         \
      (void *, void *, GError_ **))                                               \
    X(webkit_navigation_policy_decision_get_navigation_action, void *, (void *))  \
    X(webkit_navigation_action_get_request, void *, (void *))                     \
    X(webkit_uri_request_get_uri, const char *, (void *))                         \
    X(webkit_policy_decision_ignore, void, (void *))                              \
    X(webkit_uri_scheme_request_get_uri, const char *, (void *))                  \
    X(webkit_uri_scheme_request_get_http_method, const char *, (void *))          \
    X(webkit_uri_scheme_request_get_http_headers, void *, (void *))               \
    X(webkit_uri_scheme_request_get_http_body, void *, (void *))                  \
    X(webkit_uri_scheme_request_get_web_view, void *, (void *))                   \
    X(webkit_uri_scheme_request_finish_with_response, void, (void *, void *))     \
    X(webkit_uri_scheme_response_new, void *, (void *, int64_t))                  \
    X(webkit_uri_scheme_response_set_status, void, (void *, unsigned, const char *)) \
    X(webkit_uri_scheme_response_set_content_type, void, (void *, const char *))  \
    X(webkit_uri_scheme_response_set_http_headers, void, (void *, void *))

static struct {
#define FIELD(name, result, args) result(*name) args;
    CALLS(FIELD)
#undef FIELD
} lib;

static void fail(char *err, int32_t cap, const char *text) {
    if (err != NULL && cap > 0) {
        snprintf(err, (size_t)cap, "%s", text);
    }
}

static bool on_main(void) { return (pid_t)syscall(SYS_gettid) == getpid(); }

int32_t shiba_wv_is_main_thread(void) { return on_main() ? 1 : 0; }

/* Fill `lib`, once. */
static bool open_library(char *err, int32_t cap) {
    static bool opened;
    if (opened) {
        return true;
    }
    void *found = dlopen("libwebkit2gtk-4.1.so.0", RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE);
    if (found == NULL) {
        fail(err, cap,
             "WebKitGTK is not installed: this program needs libwebkit2gtk-4.1.so.0 "
             "(Debian and Ubuntu: libwebkit2gtk-4.1-0; Fedora: webkit2gtk4.1; "
             "Arch: webkit2gtk-4.1)");
        return false;
    }
    /* The search covers GTK and the rest, which the library links. */
#define LOAD(name, result, args)                                                  \
    {                                                                             \
        void *at = dlsym(found, #name);                                           \
        if (at == NULL) {                                                         \
            fail(err, cap, "WebKitGTK is too old, 2.40 is needed: no " #name);    \
            return false;                                                         \
        }                                                                         \
        memcpy(&lib.name, &at, sizeof at);                                        \
    }
    CALLS(LOAD)
#undef LOAD
    opened = true;
    return true;
}

/* ---- the application ---------------------------------------------------- */

#define APP ((int64_t)1)
/* Set last by `app_new`, which makes `lib` safe to read from any thread. */
static atomic_bool g_ready;

typedef struct Job {
    void *ctx;
    void (*run)(void *);
    struct Job *next;
} Job;

/* Guards the queue and `g_ended`: a job accepted before the loop ended is in the
 * queue when it is drained. */
static pthread_mutex_t g_queue_lock = PTHREAD_MUTEX_INITIALIZER;
static Job *g_first;
static Job **g_last = &g_first;
static bool g_ended;

static void on_download(void *context, void *download, void *data) {
    (void)context;
    (void)data;
    lib.webkit_download_cancel(download);
}

int64_t shiba_wv_app_new(const char *name, char *err, int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "GTK runs on the main thread; call App::new there");
        return 0;
    }
    if (atomic_load(&g_ready)) {
        return APP;
    }
    if (!open_library(err, err_cap)) {
        return 0;
    }
    /* Text input needs the character type; the rest of the locale would change
     * how the program itself reads and prints numbers. */
    lib.gtk_disable_setlocale();
    setlocale(LC_CTYPE, "");
    if (!lib.gtk_init_check(NULL, NULL)) {
        fail(err, err_cap, "no display: neither a Wayland nor an X11 server answers");
        return 0;
    }
    if (name != NULL && lib.g_utf8_validate(name, -1, NULL)) {
        lib.g_set_application_name(name);
    }
    /* WebKit would save whatever any page or frame offers in the user's downloads. */
    lib.g_signal_connect_data(lib.webkit_web_context_get_default(), "download-started",
                              (Handler)on_download, NULL, NULL, 0);
    atomic_store(&g_ready, true);
    return APP;
}

/* Whether this is the application, called on its thread. */
static bool app_here(int64_t app, char *err, int32_t err_cap) {
    if (app != APP || !atomic_load(&g_ready)) {
        fail(err, err_cap, "no application: call App::new first");
        return false;
    }
    if (!on_main()) {
        fail(err, err_cap, "GTK runs on the main thread; call this there");
        return false;
    }
    return true;
}

static bool run_next_job(void) {
    pthread_mutex_lock(&g_queue_lock);
    Job *job = g_first;
    if (job != NULL) {
        g_first = job->next;
        if (g_first == NULL) {
            g_last = &g_first;
        }
    }
    pthread_mutex_unlock(&g_queue_lock);
    if (job == NULL) {
        return false;
    }
    job->run(job->ctx);
    free(job);
    return true;
}

static int on_idle(void *data) {
    (void)data;
    run_next_job();
    return 0;
}

int32_t shiba_wv_app_dispatch(int64_t app, void *ctx, void (*run)(void *)) {
    if (app != APP || run == NULL || !atomic_load(&g_ready)) {
        return 0;
    }
    Job *job = malloc(sizeof(Job));
    if (job == NULL) {
        return 0;
    }
    *job = (Job){ctx, run, NULL};
    pthread_mutex_lock(&g_queue_lock);
    bool open = !g_ended;
    if (open) {
        *g_last = job;
        g_last = &job->next;
    }
    pthread_mutex_unlock(&g_queue_lock);
    if (!open) {
        free(job);
        return 0;
    }
    lib.g_idle_add_full(0 /* G_PRIORITY_DEFAULT */, on_idle, NULL, NULL);
    return 1;
}

/* The dialogs that wait for an answer, the newest first. Each has a loop of its
 * own, which `gtk_main_quit` does not end. */
typedef struct Asking {
    void *dialog;
    void (*cancel)(void *dialog);
    struct Asking *next;
} Asking;
static Asking *g_asking;
/* No dialog opens any more. */
static bool g_quitting;

static void quit_now(void) {
    g_quitting = true;
    for (Asking *at = g_asking; at != NULL; at = at->next) {
        at->cancel(at->dialog);
    }
    /* No loop yet: a dialog before it runs this, and `app_run` sees the mark. */
    if (lib.gtk_main_level() > 0) {
        lib.gtk_main_quit();
    }
}

static void run_quit(void *ctx) {
    (void)ctx;
    quit_now();
}

void shiba_wv_app_quit(int64_t app) {
    if (app == APP && atomic_load(&g_ready) && on_main() && lib.gtk_main_level() > 0) {
        quit_now();
        return;
    }
    /* Before the loop, it ends the loop's first turn. */
    shiba_wv_app_dispatch(app, NULL, run_quit);
}

void shiba_wv_app_run(int64_t app) {
    if (!app_here(app, NULL, 0) || lib.gtk_main_level() > 0) {
        return;
    }
    if (!g_quitting) {
        lib.gtk_main();
    }
    pthread_mutex_lock(&g_queue_lock);
    g_ended = true;
    pthread_mutex_unlock(&g_queue_lock);
    /* None can be added now, so this ends. */
    while (run_next_job()) {
    }
}

int32_t shiba_wv_screens(int32_t *out, int32_t cap) {
    if (out == NULL || !app_here(APP, NULL, 0)) {
        return 0;
    }
    void *display = lib.gdk_display_get_default();
    int count = display == NULL ? 0 : lib.gdk_display_get_n_monitors(display);
    int32_t groups = 0;
    for (int at = 0; at < count && groups < cap / 4; at += 1) {
        void *monitor = lib.gdk_display_get_monitor(display, at);
        if (monitor != NULL) {
            Rect area = {0};
            lib.gdk_monitor_get_workarea(monitor, &area);
            memcpy(out + groups * 4, &area, sizeof area);
            groups += 1;
        }
    }
    return groups;
}

/* No menu bar on Linux yet. */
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
    fail(err, err_cap, "menus are not supported on Linux yet");
    return 0;
}
int32_t shiba_wv_app_menu_probe(int64_t app, int32_t *count, char *title,
                                int32_t index, int32_t cap) {
    (void)app;
    (void)count;
    (void)title;
    (void)index;
    (void)cap;
    return -1;
}

/* ---- windows ------------------------------------------------------------ */

typedef void (*OnRequest)(void *, int64_t, const char *, const char *, const char *,
                          const uint8_t *, size_t);

typedef struct Window {
    int64_t id;
    void *window;
    void *view;
    bool closed;
    /* The last frame while not maximized. */
    Rect frame;
    bool maximized;
    /* `on_settled` is to run. */
    bool settling;
    char *body_origin;
    void *request_ctx;
    OnRequest request_run;
    void *nav_ctx;
    int32_t (*nav_allow)(void *, const char *);
    void *new_ctx;
    void (*new_open)(void *, const char *);
    void *close_ctx;
    void (*close_run)(void *);
    void *veto_ctx;
    int32_t (*veto_allow)(void *);
    void *frame_ctx;
    void (*frame_changed)(void *, int32_t, int32_t, int32_t, int32_t, int32_t);
    struct Window *next;
} Window;

/* Main thread only. A callback may free its own window, so whatever runs one
 * looks the window up again. */
static Window *g_windows;
static int64_t g_next_window = 1;

static Window *window_of(int64_t win) {
    Window *at = on_main() ? g_windows : NULL;
    while (at != NULL && at->id != win) {
        at = at->next;
    }
    return at;
}

/* A window that is open; else NULL, with `err` filled. */
static Window *open_window(int64_t win, char *err, int32_t err_cap) {
    Window *state = window_of(win);
    if (state == NULL || state->closed) {
        fail(err, err_cap,
             on_main() ? "this window is closed"
                       : "GTK runs on the main thread; call this there");
        return NULL;
    }
    return state;
}

static int64_t id_of(void *data) { return (int64_t)(intptr_t)data; }

static void connect(void *object, const char *signal, Handler handler, int64_t win) {
    lib.g_signal_connect_data(object, signal, handler, (void *)(intptr_t)win, NULL, 0);
}

static void read_frame(Window *state, Rect *out) {
    lib.gtk_window_get_position(state->window, &out->x, &out->y);
    lib.gtk_window_get_size(state->window, &out->width, &out->height);
}

static void capture_frame(int64_t win) {
    Window *state = window_of(win);
    if (state == NULL || state->closed) {
        return;
    }
    state->maximized = lib.gtk_window_is_maximized(state->window) != 0;
    if (!state->maximized) {
        read_frame(state, &state->frame);
    }
    if (state->frame_changed != NULL) {
        state->frame_changed(state->frame_ctx, state->frame.x, state->frame.y,
                             state->frame.width, state->frame.height,
                             state->maximized ? 1 : 0);
    }
}

/* The close button and `shiba_wv_window_close`. The window is only hidden; its
 * view lives until the handle is freed. */
static void close_window(int64_t win) {
    Window *state = window_of(win);
    if (state == NULL || state->closed) {
        return;
    }
    if (state->veto_allow != NULL && state->veto_allow(state->veto_ctx) == 0) {
        return;
    }
    capture_frame(win);
    state = window_of(win);
    if (state == NULL || state->closed) {
        return;
    }
    state->closed = true;
    lib.gtk_widget_hide(state->window);
    if (state->close_run != NULL) {
        state->close_run(state->close_ctx);
    }
}

static int on_delete(void *widget, void *event, void *data) {
    (void)widget;
    (void)event;
    close_window(id_of(data));
    /* GTK is not to destroy it. */
    return 1;
}

static int on_settled(void *data) {
    Window *state = window_of(id_of(data));
    if (state != NULL) {
        state->settling = false;
        capture_frame(state->id);
    }
    return 0;
}

/* The new size and the maximized state come as two events, in either order, so
 * read both a little later: else the maximized size could pass for the normal one. */
static int on_frame_event(void *widget, void *event, void *data) {
    (void)widget;
    (void)event;
    Window *state = window_of(id_of(data));
    if (state != NULL && !state->settling) {
        state->settling = true;
        lib.g_timeout_add(100, on_settled, data);
    }
    return 0;
}

static const char *navigation_url(void *action) {
    void *request = action == NULL ? NULL : lib.webkit_navigation_action_get_request(action);
    const char *url = request == NULL ? NULL : lib.webkit_uri_request_get_uri(request);
    return url == NULL ? "" : url;
}

static int on_policy(void *view, void *decision, int kind, void *data) {
    (void)view;
    Window *state = window_of(id_of(data));
    if (kind != 0 /* WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION */ || state == NULL ||
        state->nav_allow == NULL) {
        return 0;
    }
    const char *url = navigation_url(
        lib.webkit_navigation_policy_decision_get_navigation_action(decision));
    /* WebKitGTK does not say which frame asks, so frames are asked about too,
     * except for what only a frame can load. */
    if (strcmp(url, "about:srcdoc") == 0 || state->nav_allow(state->nav_ctx, url) != 0) {
        return 0;
    }
    lib.webkit_policy_decision_ignore(decision);
    return 1;
}

static void *on_create(void *view, void *action, void *data) {
    (void)view;
    Window *state = window_of(id_of(data));
    if (state != NULL && state->new_open != NULL) {
        state->new_open(state->new_ctx, navigation_url(action));
    }
    return NULL;
}

static int64_t window_new(int64_t app, const char *title, int32_t width, int32_t height,
                          const char *init_script, const char *body_origin, void *ctx,
                          OnRequest on_request, char *err, int32_t err_cap) {
    if (!app_here(app, err, err_cap)) {
        return 0;
    }
    if (width <= 0 || height <= 0) {
        fail(err, err_cap, "a window needs a positive width and height");
        return 0;
    }
    Window *state = calloc(1, sizeof(Window));
    char *origin = strdup(body_origin == NULL ? "" : body_origin);
    if (state == NULL || origin == NULL) {
        free(state);
        free(origin);
        fail(err, err_cap, "out of memory");
        return 0;
    }
    void *content = lib.webkit_user_content_manager_new();
    if (init_script != NULL && init_script[0] != '\0') {
        void *script = lib.webkit_user_script_new(
            init_script, 1 /* the top frame */, 0 /* at document start */, NULL, NULL);
        lib.webkit_user_content_manager_add_script(content, script);
        lib.webkit_user_script_unref(script);
    }
    state->id = g_next_window;
    g_next_window += 1;
    state->body_origin = origin;
    state->request_ctx = ctx;
    state->request_run = on_request;
    state->window = lib.gtk_window_new(0 /* GTK_WINDOW_TOPLEVEL */);
    state->view =
        lib.g_object_ref_sink(lib.webkit_web_view_new_with_user_content_manager(content));
    lib.g_object_unref(content);
    state->next = g_windows;
    g_windows = state;

    if (title != NULL) {
        lib.gtk_window_set_title(state->window, title);
    }
    lib.gtk_window_set_default_size(state->window, width, height);
    lib.gtk_container_add(state->window, state->view);
    int64_t win = state->id;
    connect(state->window, "delete-event", (Handler)on_delete, win);
    connect(state->window, "configure-event", (Handler)on_frame_event, win);
    connect(state->window, "window-state-event", (Handler)on_frame_event, win);
    connect(state->view, "decide-policy", (Handler)on_policy, win);
    connect(state->view, "create", (Handler)on_create, win);
    lib.gtk_widget_show_all(state->window);
    lib.gtk_widget_grab_focus(state->view);
    capture_frame(win);
    return win;
}

int64_t shiba_wv_window_new(int64_t app, const char *title, int32_t width,
                            int32_t height, char *err, int32_t err_cap) {
    return window_new(app, title, width, height, NULL, NULL, NULL, NULL, err, err_cap);
}

int32_t shiba_wv_window_navigate(int64_t win, const char *url, char *err,
                                 int32_t err_cap) {
    Window *state = open_window(win, err, err_cap);
    if (state == NULL) {
        return -1;
    }
    if (url == NULL || lib.g_uri_peek_scheme(url) == NULL) {
        fail(err, err_cap, "not a URL");
        return -1;
    }
    lib.webkit_web_view_load_uri(state->view, url);
    return 0;
}

void shiba_wv_window_load_html(int64_t win, const char *html, const char *base) {
    Window *state = window_of(win);
    if (state != NULL && html != NULL) {
        lib.webkit_web_view_load_html(state->view, html,
                                      base == NULL || base[0] == '\0' ? NULL : base);
    }
}

void shiba_wv_window_set_navigation(int64_t win, void *ctx,
                                    int32_t (*allow)(void *, const char *)) {
    Window *state = window_of(win);
    if (state != NULL) {
        state->nav_ctx = ctx;
        state->nav_allow = allow;
    }
}

void shiba_wv_window_set_new_window(int64_t win, void *ctx,
                                    void (*open)(void *, const char *)) {
    Window *state = window_of(win);
    if (state != NULL) {
        state->new_ctx = ctx;
        state->new_open = open;
    }
}

void shiba_wv_window_set_close(int64_t win, void *ctx, void (*closed)(void *)) {
    Window *state = window_of(win);
    if (state != NULL) {
        state->close_ctx = ctx;
        state->close_run = closed;
    }
}

void shiba_wv_window_set_close_veto(int64_t win, void *ctx, int32_t (*allow)(void *)) {
    Window *state = window_of(win);
    if (state != NULL) {
        state->veto_ctx = ctx;
        state->veto_allow = allow;
    }
}

void shiba_wv_window_set_frame_changed(int64_t win, void *ctx,
                                       void (*changed)(void *, int32_t, int32_t, int32_t,
                                                       int32_t, int32_t)) {
    Window *state = window_of(win);
    if (state != NULL) {
        state->frame_ctx = ctx;
        state->frame_changed = changed;
        capture_frame(win);
    }
}

/* File drops are not reported on Linux yet. */
void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t)) {
    (void)win;
    (void)ctx;
    (void)event;
}
int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y) {
    (void)win;
    (void)x;
    (void)y;
    return 0;
}

int32_t shiba_wv_window_set_title(int64_t win, const char *title, char *err,
                                  int32_t err_cap) {
    Window *state = open_window(win, err, err_cap);
    if (state == NULL) {
        return -1;
    }
    if (title == NULL) {
        fail(err, err_cap, "set_title needs a title");
        return -1;
    }
    lib.gtk_window_set_title(state->window, title);
    return 0;
}

int32_t shiba_wv_window_focus(int64_t win) {
    Window *state = open_window(win, NULL, 0);
    if (state == NULL) {
        return 0;
    }
    lib.gtk_window_present(state->window);
    lib.gtk_widget_grab_focus(state->view);
    return 1;
}

int32_t shiba_wv_window_hide(int64_t win) {
    Window *state = open_window(win, NULL, 0);
    if (state == NULL) {
        return 0;
    }
    lib.gtk_widget_hide(state->window);
    return 1;
}

static void put(int32_t *out, int32_t value) {
    if (out != NULL) {
        *out = value;
    }
}

int32_t shiba_wv_window_frame(int64_t win, int32_t *x, int32_t *y, int32_t *width,
                              int32_t *height) {
    Window *state = open_window(win, NULL, 0);
    if (state == NULL) {
        return 0;
    }
    Rect frame = {0};
    read_frame(state, &frame);
    put(x, frame.x);
    put(y, frame.y);
    put(width, frame.width);
    put(height, frame.height);
    return 1;
}

int32_t shiba_wv_window_last_frame(int64_t win, int32_t *x, int32_t *y, int32_t *width,
                                   int32_t *height, int32_t *maximized) {
    Window *state = window_of(win);
    if (state == NULL) {
        return 0;
    }
    put(x, state->frame.x);
    put(y, state->frame.y);
    put(width, state->frame.width);
    put(height, state->frame.height);
    put(maximized, state->maximized ? 1 : 0);
    return 1;
}

int32_t shiba_wv_window_content_size(int64_t win, int32_t *width, int32_t *height) {
    Window *state = open_window(win, NULL, 0);
    if (state == NULL) {
        return 0;
    }
    put(width, lib.gtk_widget_get_allocated_width(state->view));
    put(height, lib.gtk_widget_get_allocated_height(state->view));
    return 1;
}

void shiba_wv_window_set_frame(int64_t win, int32_t x, int32_t y, int32_t width,
                               int32_t height) {
    Window *state = open_window(win, NULL, 0);
    if (state != NULL && width > 0 && height > 0) {
        lib.gtk_window_move(state->window, x, y);
        lib.gtk_window_resize(state->window, width, height);
        capture_frame(win);
    }
}

int32_t shiba_wv_window_is_maximized(int64_t win) {
    Window *state = open_window(win, NULL, 0);
    return state != NULL && lib.gtk_window_is_maximized(state->window) ? 1 : 0;
}

void shiba_wv_window_set_maximized(int64_t win, int32_t maximized) {
    Window *state = open_window(win, NULL, 0);
    if (state != NULL && maximized != 0) {
        lib.gtk_window_maximize(state->window);
    } else if (state != NULL) {
        lib.gtk_window_unmaximize(state->window);
    }
}

void shiba_wv_window_close(int64_t win) { close_window(win); }

int32_t shiba_wv_window_visible_probe(int64_t win) {
    Window *state = open_window(win, NULL, 0);
    return state != NULL && lib.gtk_widget_get_mapped(state->view) ? 1 : 0;
}

/* `create` is connected as the window is made. */
int32_t shiba_wv_window_new_window_probe(int64_t win) {
    return window_of(win) != NULL ? 1 : 0;
}

/* ---- the program's own schemes ------------------------------------------ */

#define MAX_SCHEMES 8
#define SCHEME_CAP 32
#define MAX_BODY ((size_t)64 << 20)

static bool g_schemes_named;

/* A request WebKit waits on. Only the main thread touches `task`. */
typedef struct Request {
    int64_t id;
    int64_t window;
    void *task;
    bool answered;
    struct Request *next;
} Request;

/* Guards the list and each `answered`. */
static pthread_mutex_t g_requests_lock = PTHREAD_MUTEX_INITIALIZER;
static Request *g_requests;
static int64_t g_next_request = 1;

/* Take out the request with this id, or one of this window; 0 is neither. */
static Request *request_take(int64_t id, int64_t window) {
    pthread_mutex_lock(&g_requests_lock);
    Request **at = &g_requests;
    while (*at != NULL && (*at)->id != id && (*at)->window != window) {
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
    lib.g_object_unref(request->task);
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

/* The header lines and the body on their way to the main thread. */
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

/* Answer `task`. Takes `body`, which `malloc` made, and cuts up `lines`. */
static void task_answer(void *task, int32_t status, char *lines, uint8_t *body,
                        size_t body_len) {
    void *stream =
        lib.g_memory_input_stream_new_from_data(body, (ssize_t)body_len, free);
    void *response = lib.webkit_uri_scheme_response_new(stream, (int64_t)body_len);
    void *headers = lib.soup_message_headers_new(1 /* SOUP_MESSAGE_HEADERS_RESPONSE */);
    lib.webkit_uri_scheme_response_set_status(response, (unsigned)status, NULL);
    char *rest = NULL;
    for (char *line = lines == NULL ? NULL : strtok_r(lines, "\n", &rest); line != NULL;
         line = strtok_r(NULL, "\n", &rest)) {
        char *value = strstr(line, ": ");
        if (value == NULL) {
            continue;
        }
        *value = '\0';
        value += 2;
        lib.soup_message_headers_append(headers, line, value);
        if (strcasecmp(line, "content-type") == 0) {
            lib.webkit_uri_scheme_response_set_content_type(response, value);
        }
    }
    /* This takes `headers`. */
    lib.webkit_uri_scheme_response_set_http_headers(response, headers);
    lib.webkit_uri_scheme_request_finish_with_response(task, response);
    lib.g_object_unref(response);
    lib.g_object_unref(stream);
}

static void answer_run(void *ctx) {
    Answer *answer = ctx;
    Request *request = request_take(answer->request, 0);
    if (request != NULL) {
        task_answer(request->task, answer->status, answer->headers, answer->body,
                    answer->body_len);
        answer->body = NULL;
        request_free(request);
    }
    answer_free(answer);
}

int32_t shiba_wv_request_answer(int64_t request, int32_t status, const char *headers,
                                const uint8_t *body, size_t body_len) {
    if (status < 200 || status > 599 || body_len > (size_t)INT64_MAX ||
        (body == NULL && body_len > 0)) {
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
    if (!open || !shiba_wv_app_dispatch(APP, answer, answer_run)) {
        answer_free(answer);
        return 0;
    }
    return 1;
}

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

typedef struct Asked {
    Bytes lines;
    const char *body_origin;
    /* How many origins it names, and whether each is `body_origin`. */
    int origins;
    bool same;
} Asked;

static void on_header(const char *name, const char *value, void *data) {
    Asked *asked = data;
    if (strcasecmp(name, "origin") == 0) {
        asked->origins += 1;
        asked->same = (asked->origins == 1 || asked->same) &&
                      strcmp(value, asked->body_origin) == 0;
    }
    /* A line break would make a header of its own. */
    if (strpbrk(value, "\r\n") != NULL) {
        return;
    }
    for (const char *at = name; *at != '\0'; at += 1) {
        char lower = *at >= 'A' && *at <= 'Z' ? (char)(*at + ('a' - 'A')) : *at;
        bytes_add(&asked->lines, &lower, 1);
    }
    bytes_add(&asked->lines, ": ", 2);
    bytes_add(&asked->lines, value, strlen(value));
    bytes_add(&asked->lines, "\n", 1);
}

/* The body, up to a little past the most that is taken. */
static void read_body(void *task, Bytes *out) {
    void *stream = lib.webkit_uri_scheme_request_get_http_body(task);
    if (stream == NULL) {
        return;
    }
    uint8_t *part = malloc(65536);
    out->failed = part == NULL;
    while (!out->failed && out->len <= MAX_BODY) {
        ssize_t got = lib.g_input_stream_read(stream, part, 65536, NULL, NULL);
        if (got <= 0) {
            out->failed = got < 0;
            break;
        }
        bytes_add(out, part, (size_t)got);
    }
    free(part);
    lib.g_object_unref(stream);
}

static void on_scheme(void *task, void *data) {
    (void)data;
    void *view = lib.webkit_uri_scheme_request_get_web_view(task);
    Window *state = g_windows;
    while (state != NULL && state->view != view) {
        state = state->next;
    }
    if (state == NULL || state->request_run == NULL) {
        task_answer(task, 404, NULL, NULL, 0);
        return;
    }
    /* The callback may free its window, and `url` and `method` with it. */
    lib.g_object_ref(task);
    Asked asked = {.body_origin = state->body_origin};
    void *headers = lib.webkit_uri_scheme_request_get_http_headers(task);
    if (headers != NULL) {
        lib.soup_message_headers_foreach(headers, on_header, &asked);
    }
    bytes_add(&asked.lines, "", 1);
    /* WebKitGTK 2.54 crashes when it is asked for a body made of a Blob, which any
     * page can send: so ask only for the page that is trusted. */
    Bytes body = {0};
    if (asked.origins > 0 && asked.same && state->body_origin[0] != '\0') {
        read_body(task, &body);
    }
    const char *url = lib.webkit_uri_scheme_request_get_uri(task);
    const char *method = lib.webkit_uri_scheme_request_get_http_method(task);
    Request *made = calloc(1, sizeof(Request));
    if (made == NULL || url == NULL || asked.lines.failed || body.failed ||
        body.len > MAX_BODY) {
        free(made);
        task_answer(task, body.len > MAX_BODY ? 413 : 500, NULL, NULL, 0);
    } else {
        made->window = state->id;
        made->task = lib.g_object_ref(task);
        pthread_mutex_lock(&g_requests_lock);
        int64_t id = g_next_request;
        g_next_request += 1;
        made->id = id;
        made->next = g_requests;
        g_requests = made;
        pthread_mutex_unlock(&g_requests_lock);
        state->request_run(state->request_ctx, id, method == NULL ? "GET" : method, url,
                           (const char *)asked.lines.data, body.data, body.len);
    }
    free(asked.lines.data);
    free(body.data);
    lib.g_object_unref(task);
}

/* The schemes WebKit answers itself, or gives a meaning of its own. */
static bool is_taken(const char *scheme) {
    static const char *const taken[] = {
        "about", "blob",   "data",  "file",     "ftp",    "http", "https",
        "inspector-resource", "javascript", "resource", "webkit", "ws", "wss",
    };
    for (size_t at = 0; at < sizeof taken / sizeof taken[0]; at += 1) {
        if (strcmp(taken[at], scheme) == 0) {
            return true;
        }
    }
    return false;
}

int32_t shiba_wv_app_schemes(int64_t app, const char *schemes, char *err,
                             int32_t err_cap) {
    if (!app_here(app, err, err_cap)) {
        return 0;
    }
    if (g_schemes_named || g_next_window != 1) {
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
        bool good = len < SCHEME_CAP && at[0] >= 'a' && at[0] <= 'z' &&
                    strspn(at, "abcdefghijklmnopqrstuvwxyz0123456789+-.") >= len;
        if (!good || count == MAX_SCHEMES) {
            fail(err, err_cap, good ? "too many schemes" : "not a scheme's name");
            return 0;
        }
        memcpy(found[count], at, len);
        found[count][len] = '\0';
        bool taken = is_taken(found[count]);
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
    /* Not registered as secure: that would let https pages reach them too. */
    void *context = lib.webkit_web_context_get_default();
    for (int32_t i = 0; i < count; i += 1) {
        lib.webkit_web_context_register_uri_scheme(context, found[i], on_scheme, NULL, NULL);
    }
    g_schemes_named = true;
    return 1;
}

int64_t shiba_wv_window_new_own(int64_t app, const char *title, int32_t width,
                                int32_t height, const char *init_script,
                                const char *body_origin, void *ctx, OnRequest on_request,
                                char *err, int32_t err_cap) {
    if (on_request == NULL || !g_schemes_named) {
        fail(err, err_cap, "name the schemes first");
        return 0;
    }
    return window_new(app, title, width, height, init_script, body_origin, ctx, on_request,
                      err, err_cap);
}

/* ---- eval ---------------------------------------------------------------- */

typedef struct Eval {
    int64_t window;
    void *ctx;
    void (*done)(void *, int32_t, const char *, int32_t);
} Eval;

static void eval_error(Eval *eval, const char *text) {
    eval->done(eval->ctx, 3, text, (int32_t)strlen(text));
}

static void on_eval(void *view, void *result, void *data) {
    Eval *eval = data;
    GError_ *error = NULL;
    void *value = lib.webkit_web_view_evaluate_javascript_finish(view, result, &error);
    if (window_of(eval->window) == NULL) {
        eval_error(eval, "the window is not open");
    } else if (value == NULL) {
        eval_error(eval, error == NULL || error->message == NULL ? "the script failed"
                                                                 : error->message);
    } else if (lib.jsc_value_is_null(value) || lib.jsc_value_is_undefined(value)) {
        eval->done(eval->ctx, 0, NULL, 0);
    } else {
        void *bytes = lib.jsc_value_to_string_as_bytes(value);
        size_t len = 0;
        const char *text = bytes == NULL ? NULL : lib.g_bytes_get_data(bytes, &len);
        if (len > INT32_MAX) {
            eval_error(eval, "the answer is too long");
        } else {
            eval->done(eval->ctx, lib.jsc_value_is_string(value) ? 1 : 2,
                       text == NULL ? "" : text, (int32_t)len);
        }
        if (bytes != NULL) {
            lib.g_bytes_unref(bytes);
        }
    }
    if (value != NULL) {
        lib.g_object_unref(value);
    }
    if (error != NULL) {
        lib.g_error_free(error);
    }
    free(eval);
}

int32_t shiba_wv_window_eval(int64_t win, const char *js, void *ctx,
                             void (*done)(void *, int32_t kind, const char *text,
                                          int32_t len)) {
    Window *state = open_window(win, NULL, 0);
    if (state == NULL || js == NULL || done == NULL || !lib.g_utf8_validate(js, -1, NULL)) {
        return 0;
    }
    Eval *eval = malloc(sizeof(Eval));
    if (eval == NULL) {
        return 0;
    }
    *eval = (Eval){win, ctx, done};
    lib.webkit_web_view_evaluate_javascript(state->view, js, -1, NULL, NULL, NULL, on_eval,
                                            eval);
    return 1;
}

int32_t shiba_wv_window_free(int64_t win) {
    if (!on_main()) {
        return 0;
    }
    Window **at = &g_windows;
    while (*at != NULL && (*at)->id != win) {
        at = &(*at)->next;
    }
    Window *state = *at;
    if (state == NULL) {
        return 1;
    }
    /* Off the list first, so that no signal below finds it. */
    *at = state->next;
    Request *request;
    while ((request = request_take(0, win)) != NULL) {
        request_free(request);
    }
    lib.gtk_widget_destroy(state->window);
    lib.g_object_unref(state->view);
    free(state->body_origin);
    free(state);
    return 1;
}

/* ---- dialogs ------------------------------------------------------------ */

/* The last answer, whole: the paths with a newline between. Empty for a cancel. */
static char *g_answer;

/* Run a dialog until it is answered or the program quits: its answer, or
 * GTK_RESPONSE_CANCEL. */
static int ask(void *dialog, int (*run)(void *), void (*cancel)(void *)) {
    if (g_quitting) {
        return -6;
    }
    Asking own = {dialog, cancel, g_asking};
    g_asking = &own;
    int answer = run(dialog);
    g_asking = own.next;
    return answer;
}

static void cancel_message(void *dialog) { lib.gtk_dialog_response(dialog, -6); }

/* The window a dialog stands on: the one in use, or else the newest. */
static void *dialog_parent(void) {
    for (Window *at = g_windows; at != NULL; at = at->next) {
        if (!at->closed && lib.gtk_window_is_active(at->window)) {
            return at->window;
        }
    }
    for (Window *at = g_windows; at != NULL; at = at->next) {
        if (!at->closed) {
            return at->window;
        }
    }
    return NULL;
}

int32_t shiba_wv_dialog_last_answer(char *out, int32_t cap) {
    if (!on_main()) {
        return -1;
    }
    const char *answer = g_answer == NULL ? "" : g_answer;
    if (out != NULL && cap > 0) {
        snprintf(out, (size_t)cap, "%s", answer);
    }
    size_t len = strlen(answer);
    return len == 0 || len >= INT32_MAX ? 0 : (int32_t)len + 1;
}

/* Keep the paths a chooser has. False, with `err` filled, if they cannot be
 * told apart in the answer. */
static bool keep_answer(void *chooser, char *err, int32_t err_cap) {
    GSList_ *all = lib.gtk_file_chooser_get_filenames(chooser);
    size_t len = 0;
    bool plain = true;
    for (GSList_ *at = all; at != NULL; at = at->next) {
        plain = plain && strchr(at->data, '\n') == NULL;
        len += strlen(at->data) + 1;
    }
    char *text = plain ? malloc(len + 1) : NULL;
    if (text != NULL) {
        char *end = text;
        for (GSList_ *at = all; at != NULL; at = at->next) {
            end += sprintf(end, "%s%s", at == all ? "" : "\n", (char *)at->data);
        }
        *end = '\0';
        free(g_answer);
        g_answer = text;
    } else {
        fail(err, err_cap,
             plain ? "out of memory" : "a file whose name has a line break cannot be chosen");
    }
    lib.g_slist_free_full(all, lib.g_free);
    return text != NULL;
}

/* Show a chooser and free it. */
static int32_t run_chooser(void *chooser, const char *directory, char *out, int32_t cap,
                           char *err, int32_t err_cap) {
    if (directory != NULL && directory[0] != '\0') {
        lib.gtk_file_chooser_set_current_folder(chooser, directory);
    }
    free(g_answer);
    g_answer = NULL;
    bool accepted = ask(chooser, lib.gtk_native_dialog_run, lib.gtk_native_dialog_hide) == -3 /* GTK_RESPONSE_ACCEPT */;
    bool kept = !accepted || keep_answer(chooser, err, err_cap);
    lib.g_object_unref(chooser);
    return kept ? shiba_wv_dialog_last_answer(out, cap) : -1;
}

/* One filter for all of `extensions`, each in any case. */
static void add_filter(void *chooser, const char *extensions) {
    void *filter = lib.gtk_file_filter_new();
    char name[256] = "";
    while (*extensions != '\0') {
        size_t len = strcspn(extensions, ",");
        /* `*.[pP][nN][gG]`: what is special in a pattern is no extension. */
        char pattern[256] = "*.";
        size_t at = 2;
        for (size_t i = 0; i < len && at + 5 < sizeof pattern; i += 1) {
            char c = extensions[i];
            bool letter = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');
            if (letter) {
                at += (size_t)sprintf(pattern + at, "[%c%c]", c | 32, c & ~32);
            } else if (strchr("*?[]\\", c) == NULL) {
                pattern[at++] = c;
            }
        }
        pattern[at] = '\0';
        if (at > 2) {
            lib.gtk_file_filter_add_pattern(filter, pattern);
            size_t used = strlen(name);
            snprintf(name + used, sizeof name - used, "%s*.%.*s", used == 0 ? "" : ", ",
                     (int)len, extensions);
        }
        extensions += len;
        extensions += *extensions == ',';
    }
    if (lib.g_utf8_validate(name, -1, NULL)) {
        lib.gtk_file_filter_set_name(filter, name);
    }
    lib.gtk_file_chooser_add_filter(chooser, filter);
}

int32_t shiba_wv_dialog_open(const char *title, const char *directory,
                             int32_t can_files, int32_t can_dirs,
                             int32_t multiple, const char *extensions,
                             char *out, int32_t cap, char *err, int32_t err_cap) {
    if (!app_here(APP, err, err_cap)) {
        return -1;
    }
    if (!can_files && !can_dirs) {
        fail(err, err_cap, "the open panel must allow choosing files, directories, or both");
        return -1;
    }
    /* 0 is GTK_FILE_CHOOSER_ACTION_OPEN, 2 is .._SELECT_FOLDER; none does both. */
    void *chooser =
        lib.gtk_file_chooser_native_new(title, dialog_parent(), can_files ? 0 : 2, NULL, NULL);
    lib.gtk_file_chooser_set_select_multiple(chooser, multiple != 0);
    if (can_files && extensions != NULL && extensions[0] != '\0') {
        add_filter(chooser, extensions);
    }
    return run_chooser(chooser, directory, out, cap, err, err_cap);
}

int32_t shiba_wv_dialog_save(const char *title, const char *directory,
                             const char *default_name, char *out, int32_t cap,
                             char *err, int32_t err_cap) {
    if (!app_here(APP, err, err_cap)) {
        return -1;
    }
    void *chooser = lib.gtk_file_chooser_native_new(
        title, dialog_parent(), 1 /* GTK_FILE_CHOOSER_ACTION_SAVE */, NULL, NULL);
    lib.gtk_file_chooser_set_do_overwrite_confirmation(chooser, 1);
    if (default_name != NULL && default_name[0] != '\0') {
        lib.gtk_file_chooser_set_current_name(chooser, default_name);
    }
    return run_chooser(chooser, directory, out, cap, err, err_cap);
}

int32_t shiba_wv_dialog_message(const char *title, const char *message,
                                const char *buttons, int32_t def, char *err,
                                int32_t err_cap) {
    if (!app_here(APP, err, err_cap)) {
        return -2;
    }
    if (buttons == NULL || buttons[0] == '\0') {
        fail(err, err_cap, "an alert needs a button");
        return -2;
    }
    /* Modal, and gone with its parent; GTK_MESSAGE_OTHER; no buttons yet. */
    void *dialog = lib.gtk_message_dialog_new(dialog_parent(), 3, 4, 0, "%s",
                                              message == NULL ? "" : message);
    lib.gtk_window_set_title(dialog, title == NULL ? "" : title);
    int count = 0;
    while (*buttons != '\0') {
        size_t len = strcspn(buttons, "\n");
        /* An underscore would mark a shortcut; two are one underscore. */
        char *label = malloc(len * 2 + 1);
        if (label != NULL) {
            char *end = label;
            for (size_t i = 0; i < len; i += 1) {
                *end++ = buttons[i];
                if (buttons[i] == '_') {
                    *end++ = '_';
                }
            }
            *end = '\0';
            lib.gtk_dialog_add_button(dialog, label, count);
            free(label);
        }
        count += 1;
        buttons += len;
        buttons += *buttons == '\n';
    }
    if (def >= 0 && def < count) {
        lib.gtk_dialog_set_default_response(dialog, def);
    }
    /* Its parent may be closed, and take it along, while it runs. */
    lib.g_object_ref(dialog);
    int pressed = ask(dialog, lib.gtk_dialog_run, cancel_message);
    lib.gtk_widget_destroy(dialog);
    lib.g_object_unref(dialog);
    return pressed >= 0 && pressed < count ? pressed : -1;
}

#endif
