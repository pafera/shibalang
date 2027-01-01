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
typedef struct GList_ {
    void *data;
    struct GList_ *next;
    struct GList_ *prev;
} GList_;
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
    X(gtk_window_iconify, void, (void *))                                         \
    X(gtk_window_add_accel_group, void, (void *, void *))                         \
    X(gtk_window_remove_accel_group, void, (void *, void *))                      \
    X(gtk_accel_group_new, void *, (void))                                        \
    X(gtk_box_new, void *, (int, int))                                            \
    X(gtk_box_pack_start, void, (void *, void *, int, int, unsigned))             \
    X(gtk_box_pack_end, void, (void *, void *, int, int, unsigned))               \
    X(gtk_menu_bar_new, void *, (void))                                           \
    X(gtk_menu_new, void *, (void))                                               \
    X(gtk_menu_item_new_with_label, void *, (const char *))                       \
    X(gtk_separator_menu_item_new, void *, (void))                                \
    X(gtk_menu_item_set_submenu, void, (void *, void *))                          \
    X(gtk_menu_shell_append, void, (void *, void *))                              \
    X(gtk_widget_add_accelerator, void,                                           \
      (void *, const char *, void *, unsigned, int, int))                         \
    X(gtk_widget_set_sensitive, void, (void *, int))                              \
    X(gtk_widget_get_type, size_t, (void))                                        \
    X(gtk_settings_get_default, void *, (void))                                   \
    X(gtk_show_about_dialog, void, (void *, const char *, ...))                   \
    X(gtk_drag_get_data, void, (void *, void *, void *, uint32_t))                \
    X(gtk_drag_finish, void, (void *, int, int, uint32_t))                        \
    X(gtk_drag_get_source_widget, void *, (void *))                               \
    X(gtk_selection_data_get_uris, char **, (void *))                             \
    X(gtk_selection_data_get_target, void *, (void *))                            \
    X(gdk_atom_intern, void *, (const char *, int))                               \
    X(gdk_drag_context_list_targets, GList_ *, (void *))                          \
    X(gdk_drag_context_get_actions, int, (void *))                                \
    X(gdk_drag_context_get_suggested_action, int, (void *))                       \
    X(gdk_drag_status, void, (void *, int, uint32_t))                             \
    X(gdk_unicode_to_keyval, unsigned, (uint32_t))                                \
    X(g_object_set, void, (void *, const char *, ...))                            \
    X(g_signal_lookup, unsigned, (const char *, size_t))                          \
    X(g_signal_handler_find, unsigned long,                                       \
      (void *, int, unsigned, uint32_t, void *, void *, void *))                  \
    X(g_signal_handler_block, void, (void *, unsigned long))                      \
    X(g_signal_handler_unblock, void, (void *, unsigned long))                    \
    X(g_signal_emit_by_name, void, (void *, const char *, ...))                   \
    X(g_source_remove, int, (unsigned))                                           \
    X(g_strfreev, void, (char **))                                                \
    X(g_filename_from_uri, char *, (const char *, char **, GError_ **))           \
    X(webkit_web_view_execute_editing_command, void, (void *, const char *))      \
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
static char *g_name;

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
        g_name = strdup(name);
    }
    /* F10 belongs to the page, as a terminal in it needs the key. */
    lib.g_object_set(lib.gtk_settings_get_default(), "gtk-menu-bar-accel", "", NULL);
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

/* ---- windows ------------------------------------------------------------ */

typedef void (*OnRequest)(void *, int64_t, const char *, const char *, const char *,
                          const uint8_t *, size_t);

/* Who answers the drag over a window. */
enum {
    DRAG_ASKED, /* waiting for its addresses */
    DRAG_FILES, /* this file: it holds files */
    DRAG_PAGE   /* WebKit: text, a link, or something from the page itself */
};

typedef struct {
    /* WebKit's own handlers, blocked while `on_drop` is in use. */
    unsigned long page[4];
    bool taken;
    /* A signal is on its way to WebKit's handler. */
    bool forwarding;
    /* How many of our own questions for addresses are not answered yet. */
    int asks;
    /* NULL is no drag. */
    void *context;
    int owner;
    char **paths;
    int32_t count;
    int32_t x, y;
    /* Dropped before its addresses came. */
    bool dropped;
    uint32_t dropped_at;
    /* The source of `on_left`, or 0. */
    unsigned leaving;
} Drag;

typedef struct Window {
    int64_t id;
    void *window;
    /* Holds the menu bar, if there is one, above the view. */
    void *box;
    void *view;
    void *bar;
    void *keys;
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
    void *drop_ctx;
    void (*drop_event)(void *, const uint8_t *, int32_t);
    Drag drag;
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

/* ---- the menu bar ------------------------------------------------------- */

/* The menu's spec; each window builds a bar of its own from it. */
static char *g_menu;
static void *_Atomic g_menu_ctx;
static void (*_Atomic g_menu_run)(void *, const char *);

/* Modifier bits as menu.shiba sends them. */
#define MOD_CMD 0x100000u
#define MOD_CTRL 0x40000u
#define MOD_ALT 0x80000u
#define MOD_SHIFT 0x20000u

/* The title, and the WebKit editing command for those that are one. Only Quit has a
 * key: GTK would take the others from the page, and WebKit has the editing keys. */
static const struct {
    const char *title;
    const char *command;
} PREDEFINED[] = {
    {"About", NULL},
    {"Undo", "Undo"},
    {"Redo", "Redo"},
    {"Cut", "Cut"},
    {"Copy", "Copy"},
    {"Paste", "Paste"},
    {"Select All", "SelectAll"},
    {"Minimize", NULL},
    {"Zoom", NULL},
    {"Close", NULL},
    {"Quit", NULL},
};
enum { P_ABOUT = 0, P_MINIMIZE = 7, P_ZOOM, P_CLOSE, P_QUIT, P_CUSTOM };

/* What an item does; freed with its signal handler. */
typedef struct {
    int64_t window;
    int32_t code;
    char id[];
} Click;

static void free_click(void *click, void *closure) {
    (void)closure;
    free(click);
}

static void on_menu_item(void *item, void *data) {
    (void)item;
    const Click *click = data;
    if (click->code == P_CUSTOM) {
        void (*run)(void *, const char *) = atomic_load(&g_menu_run);
        if (run != NULL) {
            run(atomic_load(&g_menu_ctx), click->id);
        }
        return;
    }
    Window *state = window_of(click->window);
    if (click->code == P_QUIT) {
        quit_now();
    } else if (state == NULL || state->closed) {
        return;
    } else if (PREDEFINED[click->code].command != NULL) {
        lib.webkit_web_view_execute_editing_command(state->view,
                                                    PREDEFINED[click->code].command);
    } else if (click->code == P_ABOUT) {
        lib.gtk_show_about_dialog(state->window, "program-name",
                                  g_name == NULL ? "" : g_name, NULL);
    } else if (click->code == P_MINIMIZE) {
        lib.gtk_window_iconify(state->window);
    } else if (click->code == P_ZOOM) {
        if (lib.gtk_window_is_maximized(state->window)) {
            lib.gtk_window_unmaximize(state->window);
        } else {
            lib.gtk_window_maximize(state->window);
        }
    } else if (click->code == P_CLOSE) {
        close_window(click->window);
    }
}

/* A whole number, at most INT32_MAX; else -1. */
static int32_t parse_number(const char *text) {
    int64_t value = 0;
    if (*text == '\0') {
        return -1;
    }
    for (; *text != '\0'; text += 1) {
        if (*text < '0' || *text > '9') {
            return -1;
        }
        value = value * 10 + (*text - '0');
        if (value > INT32_MAX) {
            return -1;
        }
    }
    return (int32_t)value;
}

/* `key` is one ASCII character or `F1` to `F12`. Cmd is Ctrl here. */
static void add_key(void *item, void *keys, const char *key, uint32_t mask) {
    unsigned value = 0;
    if (key[0] == 'F' && key[1] != '\0') {
        value = 0xffbe /* GDK_KEY_F1 */ + (unsigned)parse_number(key + 1) - 1;
    } else if (key[0] != '\0') {
        char c = key[0];
        value = lib.gdk_unicode_to_keyval((uint32_t)(c >= 'A' && c <= 'Z' ? c | 32 : c));
    }
    if (value != 0) {
        int mods = ((mask & MOD_SHIFT) != 0 ? 1 : 0) |
                   ((mask & (MOD_CMD | MOD_CTRL)) != 0 ? 4 : 0) |
                   ((mask & MOD_ALT) != 0 ? 8 : 0);
        lib.gtk_widget_add_accelerator(item, "activate", keys, value, mods,
                                       1 /* GTK_ACCEL_VISIBLE */);
    }
}

/* One entry of the spec, which this cuts into its fields; NULL if it is malformed. */
static void *build_item(int64_t win, void *keys, char *entry) {
    if (strcmp(entry, "s") == 0) {
        return lib.gtk_separator_menu_item_new();
    }
    int32_t code = P_CUSTOM;
    /* `c<id>|<title>|<key>|<mask>|<enabled>` */
    char *field[5] = {"", "", "", "0", "1"};
    if (entry[0] == 'p') {
        code = parse_number(entry + 1);
        if (code < 0 || code >= P_CUSTOM) {
            return NULL;
        }
        field[1] = (char *)PREDEFINED[code].title;
    } else if (entry[0] == 'c') {
        char *rest = entry + 1;
        for (int at = 0; at < 5; at += 1) {
            field[at] = strsep(&rest, "|");
            if (field[at] == NULL) {
                return NULL;
            }
        }
        if (rest != NULL || field[0][0] == '\0') {
            return NULL;
        }
    } else {
        return NULL;
    }
    int32_t mask = parse_number(field[3]);
    int32_t enabled = parse_number(field[4]);
    Click *click = malloc(sizeof(Click) + strlen(field[0]) + 1);
    if (mask < 0 || enabled < 0 || click == NULL) {
        free(click);
        return NULL;
    }
    click->window = win;
    click->code = code;
    strcpy(click->id, field[0]);
    void *item = lib.gtk_menu_item_new_with_label(field[1]);
    lib.g_signal_connect_data(item, "activate", (Handler)on_menu_item, click,
                              (void (*)(void *))(Handler)free_click, 0);
    if (code == P_QUIT) {
        add_key(item, keys, "q", MOD_CTRL);
    } else {
        add_key(item, keys, field[2], (uint32_t)mask);
    }
    lib.gtk_widget_set_sensitive(item, enabled != 0);
    return item;
}

/* A bar for the window `win`, owned by the caller; NULL if the spec is malformed. */
static void *build_bar(int64_t win, void *keys, const char *spec) {
    char *owned = strdup(spec);
    if (owned == NULL) {
        return NULL;
    }
    void *bar = lib.g_object_ref_sink(lib.gtk_menu_bar_new());
    bool fine = true;
    char *rest = owned;
    char *line;
    while (fine && (line = strsep(&rest, "\n")) != NULL) {
        if (line[0] == '\0') {
            continue;
        }
        char *entry = strsep(&line, "\t");
        if (entry[0] != 't') {
            fine = false;
            break;
        }
        void *top = lib.gtk_menu_item_new_with_label(entry + 1);
        void *menu = lib.gtk_menu_new();
        lib.gtk_menu_item_set_submenu(top, menu);
        lib.gtk_menu_shell_append(bar, top);
        while (fine && (entry = strsep(&line, "\t")) != NULL && entry[0] != '\0') {
            void *item = build_item(win, keys, entry);
            fine = item != NULL;
            if (fine) {
                lib.gtk_menu_shell_append(menu, item);
            }
        }
    }
    free(owned);
    if (!fine) {
        lib.gtk_widget_destroy(bar);
        lib.g_object_unref(bar);
        return NULL;
    }
    return bar;
}

static void drop_bar(Window *state) {
    if (state->bar != NULL) {
        lib.gtk_window_remove_accel_group(state->window, state->keys);
        lib.gtk_widget_destroy(state->bar);
        lib.g_object_unref(state->bar);
        lib.g_object_unref(state->keys);
        state->bar = NULL;
        state->keys = NULL;
    }
}

/* Give a window the menu as it is now. */
static void put_bar(Window *state) {
    drop_bar(state);
    if (g_menu == NULL) {
        return;
    }
    void *keys = lib.gtk_accel_group_new();
    void *bar = build_bar(state->id, keys, g_menu);
    if (bar == NULL) {
        lib.g_object_unref(keys);
        return;
    }
    state->bar = bar;
    state->keys = keys;
    lib.gtk_window_add_accel_group(state->window, keys);
    lib.gtk_box_pack_start(state->box, bar, 0, 0, 0);
    lib.gtk_widget_show_all(bar);
}

void shiba_wv_app_set_menu_handler(int64_t app, void *ctx,
                                   void (*run)(void *, const char *)) {
    if (app == APP) {
        atomic_store(&g_menu_ctx, ctx);
        atomic_store(&g_menu_run, run);
    }
}

int32_t shiba_wv_app_set_menu(int64_t app, const char *spec, char *err,
                              int32_t err_cap) {
    if (!app_here(app, err, err_cap)) {
        return 0;
    }
    if (spec == NULL || spec[0] == '\0') {
        fail(err, err_cap, "the menu spec is empty");
        return 0;
    }
    /* Built once for no window, to refuse a bad spec before any bar changes. */
    void *keys = lib.gtk_accel_group_new();
    void *trial = lib.g_utf8_validate(spec, -1, NULL) ? build_bar(0, keys, spec) : NULL;
    if (trial != NULL) {
        lib.gtk_widget_destroy(trial);
        lib.g_object_unref(trial);
    }
    lib.g_object_unref(keys);
    char *kept = trial == NULL ? NULL : strdup(spec);
    if (kept == NULL) {
        fail(err, err_cap, "the menu spec is malformed; the previous menu stays");
        return 0;
    }
    free(g_menu);
    g_menu = kept;
    for (Window *at = g_windows; at != NULL; at = at->next) {
        if (!at->closed) {
            put_bar(at);
        }
    }
    return 1;
}

void shiba_wv_app_menu_edit_quit(int64_t app) {
    static const char EDIT[] = "\tp10\ntEdit\tp1\tp2\ts\tp3\tp4\tp5\tp6\n";
    const char *name = g_name == NULL || g_name[0] == '\0' ? "File" : g_name;
    size_t size = strlen(name) + sizeof EDIT + 1;
    char *spec = malloc(size);
    if (spec == NULL) {
        return;
    }
    snprintf(spec, size, "t%s%s", name, EDIT);
    /* A tab or a line break in the name would end the title. */
    for (size_t at = 1; at <= strlen(name); at += 1) {
        if (spec[at] == '\t' || spec[at] == '\n') {
            spec[at] = ' ';
        }
    }
    shiba_wv_app_set_menu(app, spec, NULL, 0);
    free(spec);
}

int32_t shiba_wv_app_menu_probe(int64_t app, int32_t *count, char *title,
                                int32_t index, int32_t cap) {
    if (!app_here(app, NULL, 0) || g_menu == NULL) {
        return -1;
    }
    int32_t tops = 0;
    bool found = false;
    if (title != NULL && cap > 0) {
        title[0] = '\0';
    }
    for (const char *line = g_menu; *line != '\0';) {
        size_t len = strcspn(line, "\n");
        if (len > 0) {
            if (tops == index && title != NULL && cap > 0) {
                snprintf(title, (size_t)cap, "%.*s", (int)strcspn(line + 1, "\t\n"), line + 1);
                found = true;
            }
            tops += 1;
        }
        line += len;
        line += *line == '\n';
    }
    if (count != NULL) {
        *count = tops;
    }
    return found || title == NULL ? 1 : 0;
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
    state->box = lib.gtk_box_new(1 /* GTK_ORIENTATION_VERTICAL */, 0);
    lib.gtk_container_add(state->window, state->box);
    lib.gtk_box_pack_end(state->box, state->view, 1, 1, 0);
    put_bar(state);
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

/* ---- file drops --------------------------------------------------------- */

/* GTK asks the view about a drag through four signals, and WebKit's handlers, which
 * are connected first, answer all of them. With `on_drop` in use those are blocked
 * and the ones below decide: a drag of files is the program's, and the signals of any
 * other are sent once more with WebKit's handler in place. */

static const char *const DRAG_SIGNALS[4] = {"drag-motion", "drag-leave", "drag-drop",
                                            "drag-data-received"};
enum { S_MOTION, S_LEAVE, S_DROP, S_RECEIVED };

/* The callback may free the window: look it up again after this. */
static void emit_drop(Window *state, int32_t kind, char **paths, int32_t count, int32_t x,
                      int32_t y) {
    if (state->drop_event == NULL) {
        return;
    }
    const char *const *all = (const char *const *)paths;
    size_t need = shiba_wv_drop_encoded_len(kind, all, count);
    uint8_t *bytes = need == SIZE_MAX ? NULL : malloc(need);
    if (bytes != NULL) {
        shiba_wv_drop_encode(kind, all, count, x, y, bytes, need);
        state->drop_event(state->drop_ctx, bytes, (int32_t)need);
        free(bytes);
    }
}

static void free_paths(char **paths, int32_t count) {
    for (int32_t at = 0; at < count; at += 1) {
        lib.g_free(paths[at]);
    }
    free(paths);
}

static void drag_forget(Window *state) {
    Drag *drag = &state->drag;
    if (drag->leaving != 0) {
        lib.g_source_remove(drag->leaving);
        drag->leaving = 0;
    }
    if (drag->dropped) {
        /* The source waits for an end, even of a drop that is given up. */
        drag->dropped = false;
        lib.gtk_drag_finish(drag->context, 0, 0, drag->dropped_at);
    }
    if (drag->context != NULL) {
        lib.g_object_unref(drag->context);
        drag->context = NULL;
    }
    free_paths(drag->paths, drag->count);
    drag->paths = NULL;
    drag->count = 0;
}

/* Let WebKit's handler answer `signal` once. It may ask for the data there, and the
 * answer comes within that call when the drag began in this program. */
static void page_opens(Window *state, int signal) {
    state->drag.forwarding = true;
    lib.g_signal_handler_unblock(state->view, state->drag.page[signal]);
    if (signal != S_RECEIVED) {
        lib.g_signal_handler_unblock(state->view, state->drag.page[S_RECEIVED]);
    }
}
static void page_shuts(int64_t win, int signal) {
    Window *state = window_of(win);
    if (state != NULL) {
        lib.g_signal_handler_block(state->view, state->drag.page[signal]);
        if (signal != S_RECEIVED) {
            lib.g_signal_handler_block(state->view, state->drag.page[S_RECEIVED]);
        }
        state->drag.forwarding = false;
    }
}

/* Note a drag that is new, and ask for its addresses if it may hold files. Wayland
 * has one context for every drag, so each must be forgotten when it ends. */
static void drag_begin(Window *state, void *context, uint32_t time) {
    Drag *drag = &state->drag;
    if (drag->context == context) {
        return;
    }
    drag_forget(state);
    drag->context = lib.g_object_ref(context);
    drag->owner = DRAG_PAGE;
    void *uris = lib.gdk_atom_intern("text/uri-list", 0);
    /* A link or a picture dragged inside this program has an address too. */
    if (lib.gtk_drag_get_source_widget(context) != NULL) {
        return;
    }
    for (GList_ *at = lib.gdk_drag_context_list_targets(context); at != NULL; at = at->next) {
        if (at->data == uris) {
            drag->owner = DRAG_ASKED;
            drag->asks += 1;
            lib.gtk_drag_get_data(state->view, context, uris, time);
            return;
        }
    }
}

/* The drag left, and no drop followed. */
static int on_left(void *data) {
    Window *state = window_of(id_of(data));
    if (state != NULL) {
        state->drag.leaving = 0;
        bool entered = state->drag.owner == DRAG_FILES;
        drag_forget(state);
        if (entered) {
            emit_drop(state, SHIBA_WV_DROP_LEAVE, NULL, 0, 0, 0);
        }
    }
    return 0;
}

static int on_drag_motion(void *view, void *context, int x, int y, unsigned time,
                          void *data) {
    int64_t win = id_of(data);
    Window *state = window_of(win);
    if (state == NULL || state->drag.forwarding ||
        (state->drag.dropped && state->drag.context == context)) {
        return 0;
    }
    if (state->drag.leaving != 0) {
        /* It left and is back, or is the next one. */
        lib.g_source_remove(state->drag.leaving);
        on_left(data);
        state = window_of(win);
        if (state == NULL) {
            return 0;
        }
    }
    drag_begin(state, context, time);
    /* The answer may have come at once. */
    state = window_of(win);
    if (state == NULL || state->drag.context != context) {
        return 0;
    }
    if (state->drag.owner == DRAG_PAGE) {
        int taken = 0;
        page_opens(state, S_MOTION);
        lib.g_signal_emit_by_name(view, DRAG_SIGNALS[S_MOTION], context, x, y, time, &taken);
        page_shuts(win, S_MOTION);
        return taken;
    }
    state->drag.x = x;
    state->drag.y = y;
    /* Copy when the source lets us: nothing is to remove the files. */
    int copy = lib.gdk_drag_context_get_actions(context) & 2 /* GDK_ACTION_COPY */;
    lib.gdk_drag_status(
        context, copy != 0 ? copy : lib.gdk_drag_context_get_suggested_action(context), time);
    if (state->drag.owner == DRAG_FILES) {
        emit_drop(state, SHIBA_WV_DROP_OVER, NULL, 0, x, y);
    }
    return 1;
}

static void on_drag_leave(void *view, void *context, unsigned time, void *data) {
    int64_t win = id_of(data);
    Window *state = window_of(win);
    if (state == NULL || state->drag.forwarding || state->drag.context != context ||
        state->drag.dropped) {
        return;
    }
    if (state->drag.owner == DRAG_PAGE) {
        page_opens(state, S_LEAVE);
        lib.g_signal_emit_by_name(view, DRAG_SIGNALS[S_LEAVE], context, time);
        page_shuts(win, S_LEAVE);
        state = window_of(win);
    }
    if (state != NULL && state->drag.leaving == 0) {
        /* GTK says "leave" before a drop too, so wait for what follows. */
        state->drag.leaving = lib.g_timeout_add(0, on_left, data);
    }
}

/* Hand over the files of a drop. */
static void drag_done(Window *state, uint32_t time) {
    Drag *drag = &state->drag;
    char **paths = drag->paths;
    int32_t count = drag->count;
    int32_t x = drag->x;
    int32_t y = drag->y;
    drag->paths = NULL;
    drag->count = 0;
    drag->dropped = false;
    lib.gtk_drag_finish(drag->context, 1, 0 /* do not delete them */, time);
    drag_forget(state);
    emit_drop(state, SHIBA_WV_DROP_DROP, paths, count, x, y);
    free_paths(paths, count);
}

static int on_drag_drop(void *view, void *context, int x, int y, unsigned time, void *data) {
    int64_t win = id_of(data);
    Window *state = window_of(win);
    if (state == NULL || state->drag.forwarding) {
        return 0;
    }
    drag_begin(state, context, time);
    state = window_of(win);
    if (state == NULL || state->drag.context != context) {
        return 0;
    }
    if (state->drag.owner == DRAG_PAGE) {
        int taken = 0;
        page_opens(state, S_DROP);
        lib.g_signal_emit_by_name(view, DRAG_SIGNALS[S_DROP], context, x, y, time, &taken);
        page_shuts(win, S_DROP);
        state = window_of(win);
        if (state != NULL) {
            drag_forget(state);
        }
        return taken;
    }
    if (state->drag.leaving != 0) {
        lib.g_source_remove(state->drag.leaving);
        state->drag.leaving = 0;
    }
    state->drag.x = x;
    state->drag.y = y;
    if (state->drag.owner == DRAG_FILES) {
        drag_done(state, time);
    } else {
        state->drag.dropped = true;
        state->drag.dropped_at = time;
    }
    return 1;
}

/* Whether a file address with this host is a file here; most have none. */
static bool is_here(const char *host) {
    char own[256] = "";
    gethostname(own, sizeof own - 1);
    return host == NULL || strcasecmp(host, "localhost") == 0 || strcasecmp(host, own) == 0;
}

/* The local files among `uris`. A name that is not UTF-8 cannot be handed over. */
static void read_paths(Drag *drag, char **uris) {
    int32_t total = 0;
    while (uris != NULL && uris[total] != NULL) {
        total += 1;
    }
    drag->paths = calloc((size_t)total + 1, sizeof(char *));
    for (int32_t at = 0; drag->paths != NULL && at < total; at += 1) {
        char *host = NULL;
        char *path = lib.g_filename_from_uri(uris[at], &host, NULL);
        if (path != NULL && is_here(host) && lib.g_utf8_validate(path, -1, NULL)) {
            drag->paths[drag->count] = path;
            drag->count += 1;
        } else {
            lib.g_free(path);
        }
        lib.g_free(host);
    }
}

static void on_drag_received(void *view, void *context, int x, int y, void *selection,
                             unsigned info, unsigned time, void *data) {
    int64_t win = id_of(data);
    Window *state = window_of(win);
    if (state == NULL || state->drag.forwarding) {
        return;
    }
    Drag *drag = &state->drag;
    /* Answers come in the order of the questions. */
    bool ours = drag->asks > 0 && lib.gtk_selection_data_get_target(selection) ==
                                      lib.gdk_atom_intern("text/uri-list", 0);
    if (!ours) {
        page_opens(state, S_RECEIVED);
        lib.g_signal_emit_by_name(view, DRAG_SIGNALS[S_RECEIVED], context, x, y, selection,
                                  info, time);
        page_shuts(win, S_RECEIVED);
        return;
    }
    drag->asks -= 1;
    if (drag->context != context || drag->owner != DRAG_ASKED) {
        /* Too late: that drag is over. */
        return;
    }
    char **uris = lib.gtk_selection_data_get_uris(selection);
    read_paths(drag, uris);
    lib.g_strfreev(uris);
    if (drag->count == 0) {
        /* Addresses of something else: the next motion goes to WebKit. */
        drag->owner = DRAG_PAGE;
        if (drag->dropped) {
            drag_forget(state);
        }
        return;
    }
    drag->owner = DRAG_FILES;
    emit_drop(state, SHIBA_WV_DROP_ENTER, drag->paths, drag->count, drag->x, drag->y);
    state = window_of(win);
    if (state != NULL && state->drag.context == context && state->drag.dropped) {
        drag_done(state, state->drag.dropped_at);
    }
}

void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t)) {
    static const Handler OURS[4] = {(Handler)on_drag_motion, (Handler)on_drag_leave,
                                    (Handler)on_drag_drop, (Handler)on_drag_received};
    Window *state = window_of(win);
    if (state == NULL) {
        return;
    }
    state->drop_ctx = ctx;
    state->drop_event = event;
    if (state->drag.taken) {
        return;
    }
    unsigned long page[4];
    for (int at = 0; at < 4; at += 1) {
        unsigned signal = lib.g_signal_lookup(DRAG_SIGNALS[at], lib.gtk_widget_get_type());
        page[at] = lib.g_signal_handler_find(state->view, 1 /* G_SIGNAL_MATCH_ID */, signal, 0,
                                             NULL, NULL, NULL);
        if (page[at] == 0) {
            /* A WebKit that takes drags another way keeps them. */
            return;
        }
    }
    state->drag.taken = true;
    for (int at = 0; at < 4; at += 1) {
        state->drag.page[at] = page[at];
        lib.g_signal_handler_block(state->view, page[at]);
        connect(state->view, DRAG_SIGNALS[at], OURS[at], win);
    }
}

int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y) {
    Window *state = window_of(win);
    if (state == NULL || state->drop_event == NULL || !state->drag.taken) {
        return 0;
    }
    emit_drop(state, SHIBA_WV_DROP_OVER, NULL, 0, x, y);
    return 1;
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
    drag_forget(state);
    drop_bar(state);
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
