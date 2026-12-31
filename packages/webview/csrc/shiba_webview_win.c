/* The Windows implementation of `shiba_webview.h`: a native window holding a
 * WebView2 view, and the browser pane's child web views.
 *
 * The whole file is behind `_WIN32`: on any other target the stub in
 * `shiba_webview.c` (or the AppKit implementation there) is what compiles, so
 * this file is empty. The driver compiles every `.c` source on every target.
 *
 * Conventions, as in `shiba_webview.c`: handles are int64_t (0 = none), errors
 * are 0/-1 with a NUL-terminated message in `err`, input strings are UTF-8 and
 * borrowed for the call, strings handed to a callback live until the callback
 * returns, and callbacks run on the main thread.
 *
 * The shared drop-payload encoder (`shiba_wv_drop_encode`,
 * `shiba_wv_drop_encoded_len`) and `shiba_wv_is_loopback_host` live in
 * `shiba_webview.c`, above the platform split, and are called from here.
 *
 * ---- COM rules ---------------------------------------------------------
 *
 * 1. Argument shapes. A completion handler's `Invoke` gets `(HRESULT, IFoo
 *    *result)`; an event handler's gets `(ICoreWebView2 *sender, IFooEventArgs
 *    *args)`; `CapturePreviewCompleted` gets only `(HRESULT)`. An `HRESULT`
 *    arrives in a pointer-sized register whose upper 32 bits are garbage, so
 *    it is always read as `(HRESULT)(intptr_t)a` -- never `a == NULL`.
 * 2. Borrowed vs owned. Objects passed *into* `Invoke` are borrowed: `AddRef`
 *    before storing one, `Release` when freeing. Getters (`get_CoreWebView2`,
 *    `get_Settings`, `get_AdditionalObjects`, `GetValueAtIndex`,
 *    `QueryInterface`) answer owned references: `Release` each.
 * 3. After `add_Foo(obj, handler, &token)` our own reference to the handler is
 *    released (WebView2 keeps one); the token is kept for `remove_Foo`.
 * 4. Never dereference freed state. A handler holds the `int64_t` handle and
 *    looks the window/child up through the slot/generation table on every
 *    `Invoke`; a stale handle means "do nothing" -- except eval/snapshot,
 *    which still answer (rule 6).
 * 5. No re-entrancy. No wait is ever started from inside a WebView2 event or
 *    completion handler. `g_in_handler` is a depth incremented around every
 *    user callback called from a COM handler; `window_new`/`child_new` with
 *    `g_in_handler > 0` fail. Events fire *during* waits, so after every wait
 *    the parent window and the record being built are looked up again.
 * 6. Exactly once (header ~296-303). Eval/snapshot handlers carry an
 *    `answered` flag, set only where `done` is called, and every path calls
 *    `done` once; see the eval/snapshot section.
 * 7. IIDs: `WebView2.h` defines them `selectany`, so nothing is defined here.
 * 8. Strings are UTF-16: `utf8_to_wide`/`wide_to_utf8` below, and a string
 *    WebView2 hands back is freed with `CoTaskMemFree`.
 */
#if defined(_WIN32)

#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define _CRT_SECURE_NO_WARNINGS
#include <windows.h>
#include <objbase.h>
#include <shlobj.h>
#include <shlwapi.h>

#include "WebView2.h"
#include "shiba_webview.h"

#include <limits.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* ---- errors and strings ------------------------------------------------ */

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

/* UTF-8 to UTF-16 in a malloc'd buffer the caller frees, NULL when `text` is
 * not valid UTF-8 (`MB_ERR_INVALID_CHARS`, so a bad URL is refused rather
 * than silently mangled). */
static wchar_t *utf8_to_wide(const char *text) {
    if (text == NULL) {
        return NULL;
    }
    int32_t units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, -1, NULL, 0);
    if (units <= 0) {
        return NULL;
    }
    wchar_t *out = malloc((size_t)units * sizeof(wchar_t));
    if (out == NULL) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, -1, out, units) <= 0) {
        free(out);
        return NULL;
    }
    return out;
}

/* UTF-16 to UTF-8 in a malloc'd buffer the caller frees. */
static char *wide_to_utf8(const wchar_t *text) {
    if (text == NULL) {
        return NULL;
    }
    int32_t bytes = WideCharToMultiByte(CP_UTF8, 0, text, -1, NULL, 0, NULL, NULL);
    if (bytes <= 0) {
        return NULL;
    }
    char *out = malloc((size_t)bytes);
    if (out == NULL) {
        return NULL;
    }
    if (WideCharToMultiByte(CP_UTF8, 0, text, -1, out, bytes, NULL, NULL) <= 0) {
        free(out);
        return NULL;
    }
    return out;
}

/* Copy `text` (UTF-8, may be NULL) into `out`, cut to `cap`, and answer the
 * bytes it needs with its NUL; 0 for no text. The size contract the header
 * states for `shiba_wv_child_url` and `shiba_wv_child_title`. */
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

/* ---- the main thread --------------------------------------------------- */

/* Recorded before `main` by the C runtime, on the process's first thread. */
static DWORD g_main_tid;
__attribute__((constructor)) static void note_main(void) { g_main_tid = GetCurrentThreadId(); }

static bool on_main(void) { return GetCurrentThreadId() == g_main_tid; }

int32_t shiba_wv_is_main_thread(void) { return on_main() ? 1 : 0; }

/* ---- the generic handler ---------------------------------------------- */

/* Every async call and every event takes an object we implement: all of them
 * are `IUnknown` plus one `Invoke`, so one type covers them. */
typedef struct Handler Handler;
typedef HRESULT (*HandlerFn)(Handler *self, void *a, void *b);

typedef struct HandlerVtbl {
    HRESULT (STDMETHODCALLTYPE *QueryInterface)(Handler *self, REFIID riid, void **out);
    ULONG (STDMETHODCALLTYPE *AddRef)(Handler *self);
    ULONG (STDMETHODCALLTYPE *Release)(Handler *self);
    HRESULT (STDMETHODCALLTYPE *Invoke)(Handler *self, void *a, void *b);
} HandlerVtbl;

struct Handler {
    const HandlerVtbl *lpVtbl;
    LONG refs;
    const IID *iid;    /* the handler interface QueryInterface answers for */
    HandlerFn fn;
    int64_t handle;    /* the window/child handle, resolved through the table */
    void *call;        /* per-call data (pending record, eval ctx), or NULL */
    void (*drop_call)(void *call); /* on the final release: the rule-6 backstop */
    int32_t is_snapshot;           /* the rule-6 backstop's text: snapshot, not eval */
    int32_t call_kind;             /* 1 when `call` is a PaneCall, 0 when it is a Pending */
    int answered;      /* eval/snapshot: set only where `done` is called */
};

static void handler_finish(Handler *self);

/* The rule-6 backstop on the final Release: an unanswered handler answers
 * here rather than never. A handler carries either a `Pending` (an
 * environment/controller/script creation, whose drop_call is `pending_drop`)
 * or a `PaneCall` (eval/snapshot, built by `handler_new_call`). `call_kind`
 * keeps the two from ever being confused. */

static HRESULT STDMETHODCALLTYPE h_query(Handler *self, REFIID riid, void **out) {
    if (out == NULL) {
        return E_POINTER;
    }
    if (IsEqualIID(riid, &IID_IUnknown) || (self->iid != NULL && IsEqualIID(riid, self->iid))) {
        *out = self;
        InterlockedIncrement(&self->refs);
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG STDMETHODCALLTYPE h_addref(Handler *self) {
    return (ULONG)InterlockedIncrement(&self->refs);
}

static ULONG STDMETHODCALLTYPE h_release(Handler *self) {
    LONG n = InterlockedDecrement(&self->refs);
    if (n == 0) {
        handler_finish(self);
        free(self);
    }
    return (ULONG)n;
}

static HRESULT STDMETHODCALLTYPE h_invoke(Handler *self, void *a, void *b) {
    if (self->fn != NULL) {
        return self->fn(self, a, b);
    }
    return S_OK;
}

static const HandlerVtbl handler_vtbl = {h_query, h_addref, h_release, h_invoke};

static Handler *handler_new(const IID *iid, HandlerFn fn, int64_t handle, void *call,
                            void (*drop_call)(void *)) {
    Handler *made = calloc(1, sizeof(Handler));
    if (made == NULL) {
        return NULL;
    }
    made->lpVtbl = &handler_vtbl;
    made->refs = 1;
    made->iid = iid;
    made->fn = fn;
    made->handle = handle;
    made->call = call;
    made->drop_call = drop_call;
    return made;
}

/* A handler whose `call` is a `PaneCall` (eval/snapshot): its drop_call is
 * NULL and `call_kind` marks it, so `handler_finish` runs the PaneCall
 * backstop (rule 6) rather than `pending_drop`. */
static Handler *handler_new_call(const IID *iid, HandlerFn fn, int64_t handle, void *call) {
    Handler *made = handler_new(iid, fn, handle, call, NULL);
    if (made != NULL) {
        made->call_kind = 1;
    }
    return made;
}

/* ---- the application --------------------------------------------------- */

#define SHIBA_WV_KICK (WM_APP + 1)
#define SHIBA_WV_QUIT (WM_APP + 2)
#define SHIBA_WV_WINDOW_CLASS L"ShibaWebviewWindow"
#define SHIBA_WV_PANE_CLASS L"ShibaWebviewPane"
#define SHIBA_WV_MSG_CLASS L"ShibaWebviewMessage"

typedef struct AppState {
    char name[64];
    HWND msg_hwnd;
    ICoreWebView2Environment *env;
    /* Set once `run` has returned: nothing drains the FIFO after that, so a
     * job posted then would sit in it forever. Atomic because the main thread
     * writes it and a worker thread reads it. */
    _Atomic int32_t run_finished;
    /* Whether `app_run` is driving the message loop right now: a quit is only
     * posted while it is, so a stray `WM_QUIT` cannot end a later run. */
    _Atomic int32_t running;
    void *menu_ctx;
    void (*menu_run)(void *, const char *);
} AppState;

/* The one application this process has. */
static AppState g_app;
static AppState *app_state(int64_t handle) { return (AppState *)(intptr_t)handle; }

/* ---- the dispatch FIFO ------------------------------------------------- */

/* Jobs, in the order they were dispatched: `app_dispatch` appends and posts a
 * kick; the kick handler drains the FIFO only when no wait is in progress, so
 * jobs keep their order and always run from the top-level loop. */
typedef struct Job {
    void *ctx;
    void (*run)(void *);
    struct Job *next;
} Job;

static CRITICAL_SECTION g_lock;
static int g_lock_ready;
static Job *g_head;
static Job *g_tail;
/* Depth of waits in progress: while it is non-zero the kick handler leaves
 * the jobs queued, because a job could see a half-built window. */
static int g_waiting;
/* Depth of user callbacks running from inside a COM handler (rule 5). */
static int g_in_handler;

static void kick(void);

/* ---- waiting for an async result -------------------------------------- */

/* The plan's wait: pump messages until `done` is set, a `WM_QUIT` arrives or
 * 30 s pass. A quit seen here is re-posted after the loop so the run loop
 * still ends; while `g_waiting` is non-zero the kick handler leaves queued
 * jobs alone, because a job could see a half-built window. */
static int wait_done(volatile LONG *done, int32_t *quit_code) {
    ULONGLONG start = GetTickCount64();
    int quit_seen = 0;
    int timed_out = 0;
    g_waiting += 1;
    while (InterlockedCompareExchange(done, 1, 1) == 0) {
        MsgWaitForMultipleObjectsEx(0, NULL, 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        MSG message;
        while (PeekMessageW(&message, NULL, 0, 0, PM_REMOVE)) {
            if (message.message == WM_QUIT) {
                quit_seen = 1;
                if (quit_code != NULL) {
                    *quit_code = (int32_t)message.wParam;
                }
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if (quit_seen || GetTickCount64() - start > 30000) {
            timed_out = 1;
            break;
        }
    }
    g_waiting -= 1;
    /* The outermost wait ending posts one more kick: jobs queued during the
     * wait ran nowhere, and they must keep their order. */
    if (g_waiting == 0) {
        kick();
    }
    if (quit_seen) {
        PostQuitMessage(quit_code == NULL ? 0 : *quit_code);
    }
    return (!quit_seen && !timed_out) ? 1 : 0;
}

/* One async creation in flight: the environment, a controller, an init
 * script. Refcounted because two parties hold it -- the waiter and the
 * completion handler -- and both run on the main thread. */
typedef struct Pending {
    LONG refs;
    volatile LONG done;
    int32_t abandoned; /* the wait gave up: a late answer is discarded */
    HRESULT hr;
    void *result;      /* the object the completion got, owned by us */
    void (*release_result)(void *result); /* the abandoned path's clean-up */
    int32_t ok;        /* a script-added completion's success */
} Pending;

static Pending *pending_new(void) {
    Pending *p = calloc(1, sizeof(Pending));
    if (p != NULL) {
        p->refs = 1;
    }
    return p;
}

static void pending_ref(Pending *p) { InterlockedIncrement(&p->refs); }

static void pending_unref(Pending *p) {
    if (p == NULL) {
        return;
    }
    if (InterlockedDecrement(&p->refs) == 0) {
        free(p);
    }
}

/* The handler's own release of a pending it carried (rule 3 and the backstop
 * in rule 6): the waiter still holds its reference, so nothing is freed under
 * it. */
static void pending_drop(void *call) { pending_unref((Pending *)call); }

/* The abandoned-creation clean-up: a controller a late completion handed over
 * is closed and released. */
static void controller_release(void *result) {
    ICoreWebView2Controller *controller = (ICoreWebView2Controller *)result;
    controller->lpVtbl->Close(controller);
    controller->lpVtbl->Release(controller);
}

static void environment_release(void *result) {
    ICoreWebView2Environment *env = (ICoreWebView2Environment *)result;
    env->lpVtbl->Release(env);
}

/* `AddScriptToExecuteOnDocumentCreated`'s completion is `(HRESULT, LPCWSTR)`:
 * the second argument is the script's id, a string, not a COM object -- so
 * `pending_complete`'s AddRef of it would be a dereference of a wchar_t. */
static HRESULT STDMETHODCALLTYPE script_complete(Handler *self, void *a, void *b) {
    (void)b;
    Pending *p = (Pending *)self->call;
    if (p == NULL) {
        return S_OK;
    }
    p->hr = (HRESULT)(intptr_t)a;
    p->ok = SUCCEEDED(p->hr) ? 1 : 0;
    InterlockedExchange(&p->done, 1);
    return S_OK;
}

/* Wait for `p`, answering 1 when it was answered in time. On 0 the record is
 * marked abandoned, so a late completion closes and releases what it got. */
static int pending_wait(Pending *p, int32_t *quit_code) {
    int ok = wait_done(&p->done, quit_code);
    if (!ok) {
        p->abandoned = 1;
    }
    return ok;
}

/* The one completion shape the environment, controller and script creations
 * share: `(HRESULT, IFoo *result)`. The result is borrowed (rule 2), so it is
 * AddRef'd before it is stored. */
static HRESULT STDMETHODCALLTYPE pending_complete(Handler *self, void *a, void *b) {
    Pending *p = (Pending *)self->call;
    if (p == NULL) {
        return S_OK;
    }
    p->hr = (HRESULT)(intptr_t)a;
    p->ok = SUCCEEDED(p->hr) ? 1 : 0;
    if (SUCCEEDED(p->hr) && b != NULL) {
        IUnknown *unknown = (IUnknown *)b;
        unknown->lpVtbl->AddRef(unknown);
        p->result = b;
    }
    if (p->abandoned) {
        /* The wait gave up (a quit or the 30 s bound): close and release what
         * this got and touch nothing else. */
        if (p->result != NULL && p->release_result != NULL) {
            p->release_result(p->result);
        }
        p->result = NULL;
    }
    InterlockedExchange(&p->done, 1);
    return S_OK;
}

static void lock_init(void) {
    if (!g_lock_ready) {
        InitializeCriticalSection(&g_lock);
        g_lock_ready = 1;
    }
}

static void job_enqueue(void *ctx, void (*run)(void *)) {
    Job *job = malloc(sizeof(Job));
    if (job == NULL) {
        return;
    }
    job->ctx = ctx;
    job->run = run;
    job->next = NULL;
    lock_init();
    EnterCriticalSection(&g_lock);
    if (g_tail != NULL) {
        g_tail->next = job;
    } else {
        g_head = job;
    }
    g_tail = job;
    LeaveCriticalSection(&g_lock);
}

static Job *job_pop(void) {
    Job *job;
    lock_init();
    EnterCriticalSection(&g_lock);
    job = g_head;
    if (job != NULL) {
        g_head = job->next;
        if (g_head == NULL) {
            g_tail = NULL;
        }
    }
    LeaveCriticalSection(&g_lock);
    return job;
}

/* Run every queued job, in order, until the FIFO is empty. Never called with
 * a wait in progress. */
static void jobs_drain(void) {
    for (;;) {
        Job *job = job_pop();
        if (job == NULL) {
            return;
        }
        job->run(job->ctx);
        free(job);
    }
}

static void kick(void) {
    HWND hwnd = g_app.msg_hwnd;
    if (hwnd != NULL) {
        PostMessageW(hwnd, SHIBA_WV_KICK, 0, 0);
    }
}

static LRESULT CALLBACK msg_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    (void)lparam;
    switch (message) {
    case SHIBA_WV_KICK:
        if (g_waiting == 0) {
            jobs_drain();
        }
        return 0;
    case SHIBA_WV_QUIT:
        /* Only while a run is driving the loop: a watchdog's quit arriving up
         * to 60 s late must not end a later run. */
        if (atomic_load(&g_app.running)) {
            PostQuitMessage(0);
        }
        return 0;
    default:
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
}

/* The window class of the app's windows; the proc is installed by step 4. */
static LRESULT CALLBACK app_window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam);
static LRESULT CALLBACK pane_window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam);

/* The program's own icon (`icon` under `[windows]` in shiba.toml has the number
 * of IDI_APPLICATION), in the size the title bar or the taskbar wants; else the
 * system's. */
static HICON app_icon(HINSTANCE instance, int width, int height) {
    HICON own = (HICON)LoadImageW(instance, (LPCWSTR)IDI_APPLICATION, IMAGE_ICON,
                                  GetSystemMetrics(width), GetSystemMetrics(height), 0);
    return own != NULL ? own : LoadIconW(NULL, (LPCWSTR)IDI_APPLICATION);
}

static int class_register(HINSTANCE instance, const wchar_t *name, WNDPROC proc) {
    WNDCLASSEXW info;
    memset(&info, 0, sizeof(info));
    info.cbSize = sizeof(info);
    info.style = CS_HREDRAW | CS_VREDRAW;
    info.lpfnWndProc = proc;
    info.hInstance = instance;
    info.hIcon = app_icon(instance, SM_CXICON, SM_CYICON);
    info.hIconSm = app_icon(instance, SM_CXSMICON, SM_CYSMICON);
    info.hCursor = LoadCursorW(NULL, (LPCWSTR)IDC_ARROW);
    info.lpszClassName = name;
    if (RegisterClassExW(&info) != 0) {
        return 1;
    }
    /* A second `app_new` after the class exists is not an error. */
    return GetLastError() == ERROR_CLASS_ALREADY_EXISTS ? 1 : 0;
}

int64_t shiba_wv_app_new(const char *name, char *err, int32_t err_cap) {
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; call App::new there");
        return 0;
    }
    if (g_app.msg_hwnd != NULL) {
        return (int64_t)(intptr_t)&g_app;
    }
    /* A single-threaded apartment: WebView2 is COM and the UI is one thread. */
    HRESULT hr = OleInitialize(NULL);
    if (FAILED(hr)) {
        fail(err, err_cap, "COM could not be initialised in this process");
        return 0;
    }
    /* Best effort: a process that already set its awareness keeps it. */
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    HINSTANCE instance = GetModuleHandleW(NULL);
    if (!class_register(instance, SHIBA_WV_WINDOW_CLASS, app_window_proc) ||
        !class_register(instance, SHIBA_WV_PANE_CLASS, pane_window_proc) ||
        !class_register(instance, SHIBA_WV_MSG_CLASS, msg_proc)) {
        fail(err, err_cap, "the window class could not be registered");
        return 0;
    }
    /* A message-only window for the dispatch kick and the quit: it has no
     * screen presence and takes no focus. */
    HWND message_window = CreateWindowExW(0, SHIBA_WV_MSG_CLASS, L"", 0, 0, 0, 0, 0,
                                          HWND_MESSAGE, NULL, instance, NULL);
    if (message_window == NULL) {
        fail(err, err_cap, "the message window could not be created");
        return 0;
    }
    g_app.msg_hwnd = message_window;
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

/* A no-op on Windows: Cut/Copy/Paste/Undo/Select All work in WebView2 with no
 * menu, and there is no Ctrl+Q -- it is a real key in a terminal pane
 * (XON, emacs quoted-insert, nano), and Alt+F4 / the close button already quit. */
void shiba_wv_app_menu_edit_quit(int64_t app) { (void)app; }

void shiba_wv_app_set_menu_handler(int64_t app, void *ctx,
                                   void (*run)(void *, const char *)) {
    AppState *state = app_state(app);
    if (state == NULL) {
        return;
    }
    state->menu_ctx = ctx;
    state->menu_run = run;
}

int32_t shiba_wv_app_set_menu(int64_t app, const char *spec, char *err,
                              int32_t err_cap) {
    (void)app;
    (void)spec;
    fail(err, err_cap, "menus are not available on Windows yet");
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

int32_t shiba_wv_app_dispatch(int64_t app, void *ctx, void (*run)(void *)) {
    if (run == NULL) {
        return 0;
    }
    AppState *state = app_state(app);
    lock_init();
    EnterCriticalSection(&g_lock);
    if (state != NULL && atomic_load(&state->run_finished)) {
        /* Nothing will ever drain this, so say so and let the caller free it. */
        LeaveCriticalSection(&g_lock);
        return 0;
    }
    LeaveCriticalSection(&g_lock);
    job_enqueue(ctx, run);
    kick();
    return 1;
}

void shiba_wv_app_quit(int64_t app) {
    AppState *state = app_state(app);
    if (state == NULL || state->msg_hwnd == NULL) {
        return;
    }
    if (on_main()) {
        if (atomic_load(&g_app.running)) {
            PostQuitMessage(0);
        }
        return;
    }
    /* The same gate as `dispatch`: a quit after the run has ended is refused
     * rather than posted into a loop that is not there. */
    lock_init();
    EnterCriticalSection(&g_lock);
    int32_t finished = atomic_load(&state->run_finished);
    LeaveCriticalSection(&g_lock);
    if (finished) {
        return;
    }
    PostMessageW(state->msg_hwnd, SHIBA_WV_QUIT, 0, 0);
}

void shiba_wv_app_run(int64_t app) {
    AppState *state = app_state(app);
    if (state == NULL || state->msg_hwnd == NULL || !on_main()) {
        return;
    }
    atomic_store(&g_app.running, 1);
    MSG message;
    while (GetMessageW(&message, NULL, 0, 0) > 0) {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    atomic_store(&g_app.running, 0);
    /* Close the queue first -- every `dispatch` that answered 1 enqueued
     * before this -- then run what the last turn left behind. */
    lock_init();
    EnterCriticalSection(&g_lock);
    atomic_store(&state->run_finished, 1);
    LeaveCriticalSection(&g_lock);
    jobs_drain();
    /* Leftover kicks and quits are discarded rather than dispatched: a stale
     * `WM_QUIT` would end the next run at once. */
    while (PeekMessageW(&message, state->msg_hwnd, SHIBA_WV_KICK, SHIBA_WV_QUIT, PM_REMOVE)) {
    }
}

/* ---- screens ----------------------------------------------------------- */

/* One `MONITORINFOEXW` per monitor, in the order the system enumerates. */
typedef struct ScreenList {
    int32_t rects[64 * 4];
    int32_t count;
} ScreenList;

static BOOL CALLBACK screen_visit(HMONITOR monitor, HDC dc, RECT *rect, LPARAM param) {
    (void)dc;
    (void)rect;
    ScreenList *list = (ScreenList *)param;
    if (list->count >= 64) {
        return FALSE;
    }
    MONITORINFO info;
    info.cbSize = sizeof(info);
    if (!GetMonitorInfoW(monitor, &info)) {
        return TRUE;
    }
    int32_t at = list->count * 4;
    list->rects[at + 0] = info.rcWork.left;
    list->rects[at + 1] = info.rcWork.top;
    list->rects[at + 2] = info.rcWork.right - info.rcWork.left;
    list->rects[at + 3] = info.rcWork.bottom - info.rcWork.top;
    list->count += 1;
    return TRUE;
}

/* Every screen's work area as x, y, w, h in physical pixels of the virtual
 * screen with a top-left origin, the primary monitor's first. */
int32_t shiba_wv_screens(int32_t *out, int32_t cap) {
    if (out == NULL || cap < 4 || !on_main()) {
        return 0;
    }
    ScreenList list;
    memset(&list, 0, sizeof(list));
    EnumDisplayMonitors(NULL, NULL, screen_visit, (LPARAM)&list);
    /* The primary monitor goes first, as macOS orders its screens: the one
     * whose work area holds the virtual screen's origin. */
    int32_t primary_at = -1;
    for (int32_t at = 0; at < list.count; at += 1) {
        int32_t x = list.rects[at * 4 + 0];
        int32_t y = list.rects[at * 4 + 1];
        int32_t w = list.rects[at * 4 + 2];
        int32_t h = list.rects[at * 4 + 3];
        if (x <= 0 && y <= 0 && x + w > 0 && y + h > 0) {
            primary_at = at;
            break;
        }
    }
    int32_t groups = 0;
    for (int32_t pass = 0; pass < list.count; pass += 1) {
        int32_t at = pass;
        if (primary_at >= 0) {
            at = (pass == 0) ? primary_at : (pass <= primary_at ? pass - 1 : pass);
        }
        if ((groups + 1) * 4 > cap) {
            break;
        }
        for (int32_t field = 0; field < 4; field += 1) {
            out[groups * 4 + field] = list.rects[at * 4 + field];
        }
        groups += 1;
    }
    return groups;
}

/* ---- the WebView2 environment (lazy) ---------------------------------- */

/* The user data folder: `%LOCALAPPDATA%\<name>\WebView2`, unless
 * SHIBA_WEBVIEW_DATA_DIR names one (which wins, so tests never touch the
 * real app's profile). */
static wchar_t *data_folder(void) {
    char chosen[MAX_PATH * 3];
    const char *override = getenv("SHIBA_WEBVIEW_DATA_DIR");
    if (override != NULL && override[0] != '\0') {
        snprintf(chosen, sizeof(chosen), "%s", override);
    } else {
        char base[MAX_PATH * 2];
        DWORD len = GetEnvironmentVariableA("LOCALAPPDATA", base, (DWORD)sizeof(base));
        if (len == 0 || len >= sizeof(base)) {
            snprintf(base, sizeof(base), ".");
        }
        snprintf(chosen, sizeof(chosen), "%s\\%s\\WebView2", base,
                 g_app.name[0] == '\0' ? "ShibaCode" : g_app.name);
    }
    wchar_t *wide = utf8_to_wide(chosen);
    if (wide != NULL) {
        SHCreateDirectoryExW(NULL, wide, NULL);
    }
    return wide;
}

/* The one environment this process uses, created on the first window or pane
 * and kept for the process (as macOS's shared process pool is). */
static HRESULT environment_ensure(char *err, int32_t cap) {
    if (g_app.env != NULL) {
        return S_OK;
    }
    wchar_t *folder = data_folder();
    if (folder == NULL) {
        fail(err, cap, "out of memory");
        return E_OUTOFMEMORY;
    }
    Pending *pending = pending_new();
    if (pending == NULL) {
        free(folder);
        fail(err, cap, "out of memory");
        return E_OUTOFMEMORY;
    }
    Handler *handler = handler_new(&IID_ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler,
                                   pending_complete, 0, pending, pending_drop);
    if (handler == NULL) {
        pending_unref(pending);
        free(folder);
        fail(err, cap, "out of memory");
        return E_OUTOFMEMORY;
    }
    pending->release_result = environment_release;
    pending_ref(pending);
    HRESULT hr = CreateCoreWebView2EnvironmentWithOptions(
        NULL, folder,
        NULL,
        (ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler *)handler);
    /* The handler's reference is the one `add_`-style call keeps; ours is
     * released whether or not the call took it. */
    handler->lpVtbl->Release(handler);
    free(folder);
    if (FAILED(hr)) {
        pending->abandoned = 1;
        pending_unref(pending);
        if (hr == HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND) || hr == REGDB_E_CLASSNOTREG) {
            fail(err, cap, "the Microsoft Edge WebView2 Runtime is not installed");
        } else {
            if (err != NULL && cap > 0) {
                snprintf(err, (size_t)cap,
                         "the WebView2 environment could not be created (0x%08lX)",
                         (unsigned long)hr);
            }
        }
        return hr;
    }
    /* Only on S_OK is there anything to wait for: a missing runtime comes
     * back right here, and blocking on a handler that never runs would hang. */
    int32_t quit_code = 0;
    int answered = pending_wait(pending, &quit_code);
    if (!answered || pending->result == NULL) {
        if (pending->result != NULL) {
            environment_release(pending->result);
        }
        pending_unref(pending);
        fail(err, cap, "the WebView2 environment did not start");
        return E_FAIL;
    }
    g_app.env = (ICoreWebView2Environment *)pending->result;
    pending->result = NULL;
    pending_unref(pending);
    return S_OK;
}

/* ---- per-window state -------------------------------------------------- */

/* What one window owns: the Win32 window, the WebView2 controller and view,
 * and every callback the app installed. */
typedef struct WindowState {
    uint64_t id;
    HWND hwnd;
    ICoreWebView2Controller *controller;
    ICoreWebView2 *webview;
    void *nav_ctx;
    int32_t (*nav_allow)(void *, const char *);
    void *new_ctx;
    void (*new_open)(void *, const char *);
    void *drop_ctx;
    void (*drop_event)(void *, const uint8_t *, int32_t);
    void *close_ctx;
    void (*close_run)(void *);
    void *veto_ctx;
    int32_t (*veto_allow)(void *);
    void *frame_ctx;
    void (*frame_changed)(void *, int32_t, int32_t, int32_t, int32_t, int32_t);
    /* The last frame worth persisting: the unzoomed rect in physical pixels
     * of the virtual screen (top-left origin) plus whether it is maximized. */
    int32_t unzoom_x;
    int32_t unzoom_y;
    int32_t unzoom_w;
    int32_t unzoom_h;
    int32_t has_unzoom;
    int32_t last_maximized;
    int32_t closed;
    int32_t freeing;
    /* The page's origin (`scheme://host[:port]`) the drop channel answers to;
     * empty until the first navigation. */
    char origin[512];
    /* 1 when the current document came from `load_html` (`NavigateToString`),
     * which has no origin of its own: the drop channel accepts an empty
     * Source only then, never for an arbitrary `data:`/`about:` document. */
    int32_t html_loaded;
    EventRegistrationToken tok_nav;
    EventRegistrationToken tok_new;
    EventRegistrationToken tok_message;
    int32_t nav_wired;
    int32_t new_wired;
    int32_t message_wired;
    int32_t content_cleared;
} WindowState;

#define MAX_WINDOWS 256
static _Atomic(WindowState *) g_windows[MAX_WINDOWS];
static _Atomic(uint64_t) g_next_window_id = 1;
#define WINDOW_SLOT_BITS 32u

static int64_t window_handle_of(uint64_t id, int32_t slot) {
    return (int64_t)((id << WINDOW_SLOT_BITS) | (uint64_t)(slot + 1));
}

static int32_t window_slot(WindowState *state) {
    for (int32_t at = 0; at < MAX_WINDOWS; at += 1) {
        if (atomic_load(&g_windows[at]) == state) {
            return at;
        }
    }
    return -1;
}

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

static void window_forget(WindowState *state) {
    int32_t slot = window_slot(state);
    if (slot >= 0) {
        atomic_store(&g_windows[slot], (WindowState *)NULL);
    }
}

static WindowState *window_state(int64_t handle) {
    if (handle == 0) {
        return NULL;
    }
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

/* Remember the window's frame and maximized state, and tell the frame-changed
 * hook. The hook receives the frame a caller should persist: the unzoomed
 * rect in physical pixels of the virtual screen, plus the maximized flag. */
static void capture_frame(WindowState *state) {
    if (state == NULL || state->hwnd == NULL) {
        return;
    }
    int32_t zoomed = IsZoomed(state->hwnd) ? 1 : 0;
    RECT live;
    int32_t have_live = GetWindowRect(state->hwnd, &live) ? 1 : 0;
    /* A minimized window reports -32000,-32000: never store that. */
    if (!zoomed && !IsIconic(state->hwnd) && have_live) {
        state->unzoom_x = live.left;
        state->unzoom_y = live.top;
        state->unzoom_w = live.right - live.left;
        state->unzoom_h = live.bottom - live.top;
        state->has_unzoom = 1;
    }
    state->last_maximized = zoomed;
    if (state->frame_changed != NULL) {
        int32_t x = state->has_unzoom ? state->unzoom_x : (have_live ? live.left : 0);
        int32_t y = state->has_unzoom ? state->unzoom_y : (have_live ? live.top : 0);
        int32_t w = state->has_unzoom ? state->unzoom_w : (have_live ? live.right - live.left : 0);
        int32_t h = state->has_unzoom ? state->unzoom_h : (have_live ? live.bottom - live.top : 0);
        void (*changed)(void *, int32_t, int32_t, int32_t, int32_t, int32_t) = state->frame_changed;
        void *ctx = state->frame_ctx;
        g_in_handler += 1;
        changed(ctx, x, y, w, h, zoomed);
        g_in_handler -= 1;
    }
}

/* The origin of `url` (`scheme://host[:port]`). Only the shape matters: the
 * drop channel compares it with the page's source. A URL with no `://`
 * (`about:blank`, a `data:` document, `NavigateToString`) leaves the
 * remembered origin alone: it is not a real navigation, and clearing it would
 * permanently disable the drop channel on a `load_html` page. */
static void remember_origin(WindowState *state, const char *url) {
    if (state == NULL || url == NULL) {
        return;
    }
    const char *mark = strstr(url, "://");
    if (mark == NULL) {
        return;
    }
    size_t at = (size_t)(mark - url) + 3;
    while (url[at] != '\0' && url[at] != '/' && url[at] != '?' && url[at] != '#' &&
           at + 1 < sizeof(state->origin)) {
        at += 1;
    }
    if (at >= sizeof(state->origin)) {
        at = sizeof(state->origin) - 1;
    }
    memcpy(state->origin, url, at);
    state->origin[at] = '\0';
}

/* ---- file drops (step 4b) ---------------------------------------------- */

/* WebView2 gives a page's HTML5 drop no file paths and its own child window
 * registers the OLE drop target, so a target on our HWND sees nothing. The
 * documented route: an injected script posts the dropped `File` objects with
 * `chrome.webview.postMessageWithAdditionalObjects`, and the host reads
 * `ICoreWebView2File::get_Path`. `AllowExternalDrop` is TRUE by default. */
static const wchar_t k_drop_script[] =
    L"(() => {\n"
    L"  const wv = window.chrome && window.chrome.webview;\n"
    L"  if (!wv) return;\n"
    L"  const files = (e) => !!e.dataTransfer && Array.from(e.dataTransfer.types || []).includes(\"Files\");\n"
    L"  const send = (kind, e) => wv.postMessage(`shiba-drop:${kind}:${Math.round(e.clientX)}:${Math.round(e.clientY)}`);\n"
    L"  let depth = 0, last = 0;\n"
    L"  addEventListener(\"dragenter\", (e) => { if (!files(e)) return; e.preventDefault(); if (depth++ === 0) send(\"enter\", e); }, true);\n"
    L"  addEventListener(\"dragover\", (e) => {\n"
    L"    if (!files(e)) return;\n"
    L"    e.preventDefault(); e.dataTransfer.dropEffect = \"copy\";\n"
    L"    const now = performance.now(); if (now - last > 30) { last = now; send(\"over\", e); }\n"
    L"  }, true);\n"
    L"  addEventListener(\"dragleave\", (e) => { if (files(e) && --depth <= 0) { depth = 0; send(\"leave\", e); } }, true);\n"
    L"  addEventListener(\"drop\", (e) => {\n"
    L"    if (!files(e)) return;\n"
    L"    depth = 0;\n"
    L"    e.preventDefault(); e.stopImmediatePropagation();\n"
    L"    wv.postMessageWithAdditionalObjects(`shiba-drop:drop:${Math.round(e.clientX)}:${Math.round(e.clientY)}`, e.dataTransfer.files);\n"
    L"  }, true);\n"
    L"})();\n";

/* Emit one drag event through the shared encoder, the same function the tests
 * drive. `paths` is an array of UTF-8 paths (borrowed) or NULL. */
static void emit_drop(WindowState *state, int32_t kind, const char *const *paths,
                      int32_t count, int32_t x, int32_t y) {
    if (state == NULL || state->drop_event == NULL) {
        return;
    }
    size_t need = shiba_wv_drop_encoded_len(kind, paths, count);
    /* `SIZE_MAX`: the paths are past what one payload can hold, so the event is
     * dropped rather than encoded into a wrapped length. */
    if (need == SIZE_MAX) {
        return;
    }
    uint8_t *payload = malloc(need);
    if (payload == NULL) {
        return;
    }
    size_t len = shiba_wv_drop_encode(kind, paths, count, x, y, payload, need);
    void (*event)(void *, const uint8_t *, int32_t) = state->drop_event;
    void *ctx = state->drop_ctx;
    g_in_handler += 1;
    event(ctx, payload, (int32_t)len);
    g_in_handler -= 1;
    free(payload);
}

/* `source` is the page the message came from: it must be the remembered
 * origin itself or start with it followed by `/`, so port 1234 never matches
 * 12345. A document from `load_html` (`NavigateToString`) has no origin and
 * reports an empty Source: that is accepted only while `html_loaded` is set
 * (a real navigation clears it), so a page that navigated itself to a
 * `data:`/`about:` document cannot use the drop channel. */
static int origin_matches(const char *origin, int32_t html_loaded, const char *source) {
    if (origin == NULL || source == NULL) {
        return 0;
    }
    if (source[0] == '\0') {
        return html_loaded ? 1 : 0;
    }
    if (origin[0] == '\0') {
        return 0;
    }
    size_t len = strlen(origin);
    if (strncmp(source, origin, len) != 0) {
        return 0;
    }
    return source[len] == '\0' || source[len] == '/' ? 1 : 0;
}

/* Parse `shiba-drop:<kind>:<x>:<y>` into a drop kind and a point. */
static int parse_drop_message(const char *text, int32_t *kind, int32_t *x, int32_t *y) {
    static const char prefix[] = "shiba-drop:";
    if (text == NULL || strncmp(text, prefix, sizeof(prefix) - 1) != 0) {
        return 0;
    }
    const char *at = text + sizeof(prefix) - 1;
    if (strncmp(at, "enter:", 6) == 0) {
        *kind = SHIBA_WV_DROP_ENTER;
        at += 6;
    } else if (strncmp(at, "over:", 5) == 0) {
        *kind = SHIBA_WV_DROP_OVER;
        at += 5;
    } else if (strncmp(at, "leave:", 6) == 0) {
        *kind = SHIBA_WV_DROP_LEAVE;
        at += 6;
    } else if (strncmp(at, "drop:", 5) == 0) {
        *kind = SHIBA_WV_DROP_DROP;
        at += 5;
    } else {
        return 0;
    }
    *x = (int32_t)strtol(at, (char **)&at, 10);
    if (*at != ':') {
        return 0;
    }
    at += 1;
    *y = (int32_t)strtol(at, (char **)&at, 10);
    return 1;
}

static HRESULT STDMETHODCALLTYPE h_web_message(Handler *self, void *a, void *b) {
    (void)a;
    ICoreWebView2WebMessageReceivedEventArgs *args =
        (ICoreWebView2WebMessageReceivedEventArgs *)b;
    WindowState *state = window_state(self->handle);
    if (state == NULL || state->closed || args == NULL) {
        return S_OK;
    }
    LPWSTR wide_source = NULL;
    if (FAILED(args->lpVtbl->get_Source(args, &wide_source)) || wide_source == NULL) {
        return S_OK;
    }
    char *source = wide_to_utf8(wide_source);
    CoTaskMemFree(wide_source);
    if (source == NULL) {
        return S_OK;
    }
    if (!origin_matches(state->origin, state->html_loaded, source)) {
        free(source);
        return S_OK;
    }
    free(source);
    LPWSTR wide_text = NULL;
    if (FAILED(args->lpVtbl->TryGetWebMessageAsString(args, &wide_text)) || wide_text == NULL) {
        return S_OK;
    }
    char *text = wide_to_utf8(wide_text);
    CoTaskMemFree(wide_text);
    if (text == NULL) {
        return S_OK;
    }
    int32_t kind = 0;
    int32_t x = 0;
    int32_t y = 0;
    if (!parse_drop_message(text, &kind, &x, &y)) {
        free(text);
        return S_OK;
    }
    free(text);
    if (kind != SHIBA_WV_DROP_DROP) {
        /* Enter carries zero paths on Windows: `dataTransfer.files` is empty
         * until the drop. The decoder accepts it; `over` follows, and a
         * page can highlight from its own DOM dragenter. */
        emit_drop(state, kind, NULL, 0, x, y);
        return S_OK;
    }
    ICoreWebView2WebMessageReceivedEventArgs2 *later = NULL;
    if (FAILED(args->lpVtbl->QueryInterface(
                   args, &IID_ICoreWebView2WebMessageReceivedEventArgs2, (void **)&later)) ||
        later == NULL) {
        emit_drop(state, kind, NULL, 0, x, y);
        return S_OK;
    }
    ICoreWebView2ObjectCollectionView *objects = NULL;
    if (SUCCEEDED(later->lpVtbl->get_AdditionalObjects(later, &objects)) && objects != NULL) {
        UINT32 count = 0;
        if (SUCCEEDED(objects->lpVtbl->get_Count(objects, &count))) {
            const char **paths = calloc(count > 0 ? count : 1, sizeof(char *));
            int32_t kept = 0;
            if (paths != NULL) {
                for (UINT32 at = 0; at < count; at += 1) {
                    IUnknown *item = NULL;
                    if (FAILED(objects->lpVtbl->GetValueAtIndex(objects, at, &item)) ||
                        item == NULL) {
                        continue;
                    }
                    ICoreWebView2File *file = NULL;
                    if (SUCCEEDED(item->lpVtbl->QueryInterface(item, &IID_ICoreWebView2File,
                                                              (void **)&file)) &&
                        file != NULL) {
                        LPWSTR wide_path = NULL;
                        if (SUCCEEDED(file->lpVtbl->get_Path(file, &wide_path)) &&
                            wide_path != NULL) {
                            char *path = wide_to_utf8(wide_path);
                            CoTaskMemFree(wide_path);
                            if (path != NULL) {
                                paths[kept] = path;
                                kept += 1;
                            }
                        }
                        file->lpVtbl->Release(file);
                    }
                    item->lpVtbl->Release(item);
                }
                emit_drop(state, kind, paths, kept, x, y);
                for (int32_t at = 0; at < kept; at += 1) {
                    free((void *)paths[at]);
                }
                free(paths);
            }
        }
        objects->lpVtbl->Release(objects);
    }
    later->lpVtbl->Release(later);
    return S_OK;
}

/* ---- window events ----------------------------------------------------- */

static HRESULT STDMETHODCALLTYPE h_nav_starting(Handler *self, void *a, void *b) {
    (void)a;
    ICoreWebView2NavigationStartingEventArgs *args = (ICoreWebView2NavigationStartingEventArgs *)b;
    WindowState *state = window_state(self->handle);
    if (state == NULL || state->closed || args == NULL) {
        return S_OK;
    }
    LPWSTR wide = NULL;
    if (FAILED(args->lpVtbl->get_Uri(args, &wide)) || wide == NULL) {
        return S_OK;
    }
    char *url = wide_to_utf8(wide);
    CoTaskMemFree(wide);
    if (url == NULL) {
        return S_OK;
    }
    remember_origin(state, url);
    int32_t (*allow)(void *, const char *) = state->nav_allow;
    void *ctx = state->nav_ctx;
    if (allow != NULL) {
        g_in_handler += 1;
        int32_t yes = allow(ctx, url);
        g_in_handler -= 1;
        /* The callback may have closed or freed the window; the args object is
         * still ours, but the state is looked up again before use. */
        if (yes == 0) {
            args->lpVtbl->put_Cancel(args, TRUE);
        }
    }
    free(url);
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE h_new_window(Handler *self, void *a, void *b) {
    (void)a;
    ICoreWebView2NewWindowRequestedEventArgs *args =
        (ICoreWebView2NewWindowRequestedEventArgs *)b;
    WindowState *state = window_state(self->handle);
    if (state == NULL || state->closed || args == NULL) {
        return S_OK;
    }
    /* Nothing opens: this window never makes a second WebView. */
    args->lpVtbl->put_Handled(args, TRUE);
    BOOL user = FALSE;
    if (FAILED(args->lpVtbl->get_IsUserInitiated(args, &user)) || !user) {
        /* WebKit blocks a script popup without a gesture too; only a real
         * click on a target=_blank link reaches the callback. */
        return S_OK;
    }
    LPWSTR wide = NULL;
    if (FAILED(args->lpVtbl->get_Uri(args, &wide)) || wide == NULL) {
        return S_OK;
    }
    char *url = wide_to_utf8(wide);
    CoTaskMemFree(wide);
    if (url == NULL) {
        return S_OK;
    }
    void (*open)(void *, const char *) = state->new_open;
    void *ctx = state->new_ctx;
    if (open != NULL) {
        g_in_handler += 1;
        open(ctx, url);
        g_in_handler -= 1;
    }
    free(url);
    return S_OK;
}

/* ---- window ------------------------------------------------------------ */

static LRESULT CALLBACK app_window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam);

/* The state a window's own HWND carries. */
static WindowState *window_of_hwnd(HWND hwnd) {
    return (WindowState *)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
}

/* The client rect as controller bounds: the WebView2 view fills the client
 * area, and `put_Bounds` takes physical pixels of that client area. */
static void window_fit_webview(WindowState *state) {
    if (state == NULL || state->controller == NULL || state->hwnd == NULL) {
        return;
    }
    RECT client;
    if (!GetClientRect(state->hwnd, &client)) {
        return;
    }
    state->controller->lpVtbl->put_Bounds(state->controller, client);
}

static int64_t window_new(int64_t app_handle, const char *title, int32_t width,
                          int32_t height, char *err, int32_t err_cap) {
    AppState *application = app_state(app_handle);
    if (application == NULL || application->msg_hwnd == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; create the window there");
        return 0;
    }
    if (g_in_handler > 0) {
        /* Rule 5: WebView2 does not support a re-entrant wait. */
        fail(err, err_cap, "cannot create a window from inside a web view callback; dispatch it");
        return 0;
    }
    if (width <= 0 || height <= 0) {
        fail(err, err_cap, "a window needs a positive width and height");
        return 0;
    }
    if (environment_ensure(err, err_cap) != S_OK) {
        return 0;
    }
    WindowState *state = calloc(1, sizeof(WindowState));
    if (state == NULL) {
        fail(err, err_cap, "out of memory");
        return 0;
    }
    int32_t slot = window_admit(state);
    if (slot < 0) {
        free(state);
        fail(err, err_cap,
             "too many windows: free one (drop it) before opening another");
        return 0;
    }
    int64_t handle = window_handle_of(state->id, slot);
    wchar_t *wide_title = utf8_to_wide(title == NULL ? "" : title);
    state->hwnd = CreateWindowExW(0, SHIBA_WV_WINDOW_CLASS, wide_title == NULL ? L"" : wide_title,
                                  WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT,
                                  CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, NULL, NULL,
                                  GetModuleHandleW(NULL), state);
    free(wide_title);
    if (state->hwnd == NULL) {
        window_forget(state);
        free(state);
        fail(err, err_cap, "the window could not be created");
        return 0;
    }
    /* `width` x `height` is the CONTENT size in DIPs, as macOS's
     * initWithContentRect: is: scale to pixels at the window's DPI, then add
     * the frame's own size. */
    UINT dpi = GetDpiForWindow(state->hwnd);
    if (dpi == 0) {
        dpi = 96;
    }
    double scale = (double)dpi / 96.0;
    RECT frame = {0, 0, (LONG)((double)width * scale + 0.5),
                  (LONG)((double)height * scale + 0.5)};
    DWORD style = (DWORD)GetWindowLongPtrW(state->hwnd, GWL_STYLE);
    AdjustWindowRectExForDpi(&frame, style, FALSE, 0, dpi);
    SetWindowPos(state->hwnd, NULL, 100, 100, frame.right - frame.left,
                 frame.bottom - frame.top, SWP_NOZORDER | SWP_NOACTIVATE);

    Pending *pending = pending_new();
    if (pending == NULL) {
        window_forget(state);
        DestroyWindow(state->hwnd);
        free(state);
        fail(err, err_cap, "out of memory");
        return 0;
    }
    Handler *handler = handler_new(&IID_ICoreWebView2CreateCoreWebView2ControllerCompletedHandler,
                                   pending_complete, handle, pending, pending_drop);
    if (handler == NULL) {
        pending_unref(pending);
        window_forget(state);
        DestroyWindow(state->hwnd);
        free(state);
        fail(err, err_cap, "out of memory");
        return 0;
    }
    pending->release_result = controller_release;
    pending_ref(pending);
    HRESULT hr = application->env->lpVtbl->CreateCoreWebView2Controller(
        application->env, state->hwnd,
        (ICoreWebView2CreateCoreWebView2ControllerCompletedHandler *)handler);
    handler->lpVtbl->Release(handler);
    if (FAILED(hr)) {
        pending->abandoned = 1;
        pending_unref(pending);
        window_forget(state);
        DestroyWindow(state->hwnd);
        free(state);
        fail(err, err_cap, "the WebView2 controller could not be created");
        return 0;
    }
    int32_t quit_code = 0;
    int answered = pending_wait(pending, &quit_code);
    /* Rule 5: a nested message during the wait may have freed the window,
     * so re-resolve the handle before touching `state` again. */
    if (window_state(handle) != state) {
        if (pending->result != NULL) {
            controller_release(pending->result);
            pending->result = NULL;
        }
        pending_unref(pending);
        fail(err, err_cap, "the window was freed while it was being created");
        return 0;
    }
    if (!answered || pending->result == NULL) {
        if (pending->result != NULL) {
            controller_release(pending->result);
        }
        pending_unref(pending);
        window_forget(state);
        if (IsWindow(state->hwnd)) {
            state->freeing = 1;
            SetWindowLongPtrW(state->hwnd, GWLP_USERDATA, 0);
            DestroyWindow(state->hwnd);
        }
        free(state);
        fail(err, err_cap, "the WebView2 controller did not start");
        return 0;
    }
    state->controller = (ICoreWebView2Controller *)pending->result;
    pending->result = NULL;
    pending_unref(pending);
    /* An event during the wait may have closed the window under us. */
    if (state->closed) {
        state->controller->lpVtbl->Release(state->controller);
        window_forget(state);
        free(state);
        fail(err, err_cap, "the window closed while it was being created");
        return 0;
    }
    ICoreWebView2 *webview = NULL;
    if (FAILED(state->controller->lpVtbl->get_CoreWebView2(state->controller, &webview)) ||
        webview == NULL) {
        state->controller->lpVtbl->Close(state->controller);
        state->controller->lpVtbl->Release(state->controller);
        window_forget(state);
        DestroyWindow(state->hwnd);
        free(state);
        fail(err, err_cap, "the WebView2 view is unavailable");
        return 0;
    }
    state->webview = webview;
    window_fit_webview(state);

    ICoreWebView2Settings *settings = NULL;
    if (SUCCEEDED(webview->lpVtbl->get_Settings(webview, &settings)) && settings != NULL) {
        settings->lpVtbl->put_IsStatusBarEnabled(settings, FALSE);
        const char *devtools = getenv("SHIBA_WEBVIEW_DEVTOOLS");
        settings->lpVtbl->put_AreDevToolsEnabled(
            settings, (devtools != NULL && strcmp(devtools, "1") == 0) ? TRUE : FALSE);
        /* Copy and paste live in the context menu. */
        settings->lpVtbl->put_AreDefaultContextMenusEnabled(settings, TRUE);
        ICoreWebView2Settings3 *later = NULL;
        if (SUCCEEDED(settings->lpVtbl->QueryInterface(
                          settings, &IID_ICoreWebView2Settings3, (void **)&later)) &&
            later != NULL) {
            /* Ctrl+W/N/T/F5/Ctrl+P reach the page; the editing keys still
             * work, so a copy in the composer is unaffected. */
            later->lpVtbl->put_AreBrowserAcceleratorKeysEnabled(later, FALSE);
            later->lpVtbl->Release(later);
        }
        settings->lpVtbl->Release(settings);
    }

    Handler *nav = handler_new(&IID_ICoreWebView2NavigationStartingEventHandler, h_nav_starting,
                               handle, NULL, NULL);
    if (nav != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_NavigationStarting(webview, (void *)nav,
                                                             &state->tok_nav))) {
            state->nav_wired = 1;
        }
        nav->lpVtbl->Release(nav);
    }
    Handler *opened = handler_new(&IID_ICoreWebView2NewWindowRequestedEventHandler, h_new_window,
                                  handle, NULL, NULL);
    if (opened != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_NewWindowRequested(webview, (void *)opened,
                                                              &state->tok_new))) {
            state->new_wired = 1;
        }
        opened->lpVtbl->Release(opened);
    }
    Handler *messages = handler_new(&IID_ICoreWebView2WebMessageReceivedEventHandler, h_web_message,
                                    handle, NULL, NULL);
    if (messages != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_WebMessageReceived(webview, (void *)messages,
                                                             &state->tok_message))) {
            state->message_wired = 1;
        }
        messages->lpVtbl->Release(messages);
    }
    /* The drop script goes in before the first navigation, so a drag works on
     * the very first page. Its completion is waited for: an unanswered script
     * means a drop that silently never arrives. */
    Pending *script = pending_new();
    Handler *script_handler = NULL;
    if (script != NULL) {
        script_handler = handler_new(
            &IID_ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler,
            script_complete, handle, script, pending_drop);
    }
    if (script != NULL && script_handler != NULL) {
        pending_ref(script);
        HRESULT added = webview->lpVtbl->AddScriptToExecuteOnDocumentCreated(webview, k_drop_script,
                                                                           (void *)script_handler);
        script_handler->lpVtbl->Release(script_handler);
        if (SUCCEEDED(added)) {
            int32_t script_quit = 0;
            pending_wait(script, &script_quit);
        }
    } else if (script_handler != NULL) {
        script_handler->lpVtbl->Release(script_handler);
    }
    pending_unref(script);
    ShowWindow(state->hwnd, SW_SHOWNORMAL);
    /* The controller was created on a still-hidden parent, so WebView2 starts
     * it invisible (the page's visibilityState is "hidden") and does not
     * follow the parent's ShowWindow: without this the window paints only its
     * white class background over a fully loaded page. */
    state->controller->lpVtbl->put_IsVisible(state->controller, TRUE);
    window_fit_webview(state);
    capture_frame(state);
    return handle;
}

int64_t shiba_wv_window_new(int64_t app, const char *title, int32_t width,
                            int32_t height, char *err, int32_t err_cap) {
    return window_new(app, title, width, height, err, err_cap);
}

int32_t shiba_wv_app_schemes(int64_t app, const char *schemes, char *err,
                             int32_t cap) {
    (void)app;
    (void)schemes;
    fail(err, cap, "own schemes are not supported on Windows yet");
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
    fail(err, cap, "own schemes are not supported on Windows yet");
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
                                 int32_t err_cap) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed) {
        fail(err, err_cap, "this window is closed; navigate refused");
        return -1;
    }
    if (!on_main()) {
        fail(err, err_cap, "AppKit runs on the main thread; navigate there");
        return -1;
    }
    if (url == NULL || state->webview == NULL) {
        fail(err, err_cap, "navigate needs a URL");
        return -1;
    }
    wchar_t *wide = utf8_to_wide(url);
    if (wide == NULL) {
        fail(err, err_cap, "not a URL WebKit accepts");
        return -1;
    }
    remember_origin(state, url);
    /* A real navigation leaves the load_html state. */
    state->html_loaded = 0;
    HRESULT hr = state->webview->lpVtbl->Navigate(state->webview, wide);
    free(wide);
    if (FAILED(hr)) {
        fail(err, err_cap, "not a URL WebKit accepts");
        return -1;
    }
    return 0;
}

/* `base` is ignored: WebView2's NavigateToString has no base URL to give. */
void shiba_wv_window_load_html(int64_t win, const char *html, const char *base) {
    (void)base;
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || html == NULL || state->webview == NULL || !on_main()) {
        return;
    }
    wchar_t *wide = utf8_to_wide(html);
    if (wide == NULL) {
        return;
    }
    state->webview->lpVtbl->NavigateToString(state->webview, wide);
    /* `NavigateToString` has no origin of its own: the drop channel accepts an
     * empty Source only while this flag is set (a real navigation clears it). */
    state->html_loaded = 1;
    free(wide);
}

void shiba_wv_window_set_navigation(int64_t win, void *ctx,
                                    int32_t (*allow)(void *, const char *)) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return;
    }
    state->nav_ctx = ctx;
    state->nav_allow = allow;
}

void shiba_wv_window_set_new_window(int64_t win, void *ctx,
                                    void (*open)(void *, const char *)) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return;
    }
    state->new_ctx = ctx;
    state->new_open = open;
}

void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t)) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return;
    }
    state->drop_ctx = ctx;
    state->drop_event = event;
}

void shiba_wv_window_set_close(int64_t win, void *ctx, void (*closed)(void *)) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return;
    }
    state->close_ctx = ctx;
    state->close_run = closed;
}

void shiba_wv_window_set_close_veto(int64_t win, void *ctx,
                                    int32_t (*allow)(void *)) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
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
    wchar_t *wide = utf8_to_wide(title);
    if (wide == NULL) {
        fail(err, err_cap, "set_title needs a title");
        return -1;
    }
    SetWindowTextW(state->hwnd, wide);
    free(wide);
    return 0;
}

void shiba_wv_window_set_frame_changed(int64_t win, void *ctx,
                                       void (*changed)(void *, int32_t, int32_t,
                                                       int32_t, int32_t,
                                                       int32_t)) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main()) {
        return;
    }
    state->frame_ctx = ctx;
    state->frame_changed = changed;
    /* Report the current frame at once, so a caller persisting geometry has
     * the creation frame before any move. */
    capture_frame(state);
}

int32_t shiba_wv_window_focus(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main() || state->hwnd == NULL) {
        return 0;
    }
    if (IsIconic(state->hwnd)) {
        ShowWindow(state->hwnd, SW_RESTORE);
    } else if (!IsWindowVisible(state->hwnd)) {
        ShowWindow(state->hwnd, SW_SHOW);
    }
    if (!SetForegroundWindow(state->hwnd)) {
        FLASHWINFO flash;
        memset(&flash, 0, sizeof(flash));
        flash.cbSize = sizeof(flash);
        flash.hwnd = state->hwnd;
        flash.dwFlags = FLASHW_TRAY | FLASHW_TIMERNOFG;
        flash.uCount = 3;
        FlashWindowEx(&flash);
    }
    if (state->controller != NULL) {
        state->controller->lpVtbl->MoveFocus(state->controller,
                                            COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
    return 1;
}

int32_t shiba_wv_window_hide(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main() || state->hwnd == NULL) {
        return 0;
    }
    ShowWindow(state->hwnd, SW_HIDE);
    return 1;
}

int32_t shiba_wv_window_frame(int64_t win, int32_t *x, int32_t *y,
                              int32_t *width, int32_t *height) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main() || state->hwnd == NULL) {
        return 0;
    }
    RECT frame;
    if (!GetWindowRect(state->hwnd, &frame)) {
        return 0;
    }
    if (x != NULL) {
        *x = frame.left;
    }
    if (y != NULL) {
        *y = frame.top;
    }
    if (width != NULL) {
        *width = frame.right - frame.left;
    }
    if (height != NULL) {
        *height = frame.bottom - frame.top;
    }
    return 1;
}

int32_t shiba_wv_window_content_size(int64_t win, int32_t *width,
                                     int32_t *height) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || !on_main() || state->hwnd == NULL) {
        return 0;
    }
    RECT client;
    if (!GetClientRect(state->hwnd, &client)) {
        return 0;
    }
    /* DIPs, as the page's CSS px: the client rect is physical pixels. */
    UINT dpi = GetDpiForWindow(state->hwnd);
    double scale = dpi > 0 ? (double)dpi / 96.0 : 1.0;
    if (width != NULL) {
        *width = (int32_t)((double)(client.right - client.left) / scale);
    }
    if (height != NULL) {
        *height = (int32_t)((double)(client.bottom - client.top) / scale);
    }
    return 1;
}

void shiba_wv_window_set_frame(int64_t win, int32_t x, int32_t y, int32_t width,
                               int32_t height) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || state->hwnd == NULL || !on_main()) {
        return;
    }
    SetWindowPos(state->hwnd, NULL, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
    /* A programmatic move is still the window's frame: capture it so a later
     * close or kill persists the restored rect, not the creation rect. */
    capture_frame(state);
}

int32_t shiba_wv_window_is_maximized(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || state->hwnd == NULL || !on_main()) {
        return 0;
    }
    return IsZoomed(state->hwnd) ? 1 : 0;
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
    if (state == NULL || state->closed || state->hwnd == NULL || !on_main()) {
        return;
    }
    int32_t zoomed = IsZoomed(state->hwnd) ? 1 : 0;
    if ((maximized != 0) == zoomed) {
        return;
    }
    ShowWindow(state->hwnd, maximized != 0 ? SW_MAXIMIZE : SW_RESTORE);
    capture_frame(state);
}

void shiba_wv_window_close(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->closed || state->hwnd == NULL || !on_main()) {
        return;
    }
    /* Synchronous, as macOS's performClose: is: a test calls this with no
     * message loop running and checks the result at once. */
    SendMessageW(state->hwnd, WM_CLOSE, 0, 0);
}

int32_t shiba_wv_window_visible_probe(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->controller == NULL || state->closed || !on_main()) {
        return 0;
    }
    BOOL visible = FALSE;
    if (FAILED(state->controller->lpVtbl->get_IsVisible(state->controller, &visible))) {
        return 0;
    }
    return (visible && IsWindowVisible(state->hwnd)) ? 1 : 0;
}

int32_t shiba_wv_window_new_window_probe(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || state->webview == NULL || !on_main()) {
        return 0;
    }
    /* The proof that a window.open reaches the callback is that the event is
     * registered and the handler resolves to this window's state; a real
     * popup needs a user gesture a test cannot give. */
    return (state->new_wired && window_state(win) == state && state->new_open != NULL) ? 1 : 0;
}

int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y) {
    WindowState *state = window_state(win);
    if (state == NULL || state->webview == NULL || !on_main()) {
        return 0;
    }
    if (state->drop_event == NULL) {
        return 0;
    }
    emit_drop(state, SHIBA_WV_DROP_OVER, NULL, 0, x, y);
    return 1;
}

/* Take the window's content away, the case a pane must answer by opening
 * detached. There is no content view to remove on Windows, so this marks the
 * window as having none: a pane created under it then opens detached, and the
 * WebView2 view stops filling it. */
int32_t shiba_wv_window_clear_content(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL || !on_main()) {
        return 0;
    }
    state->content_cleared = 1;
    if (state->controller != NULL) {
        RECT empty = {0, 0, 0, 0};
        state->controller->lpVtbl->put_Bounds(state->controller, empty);
    }
    return 1;
}

int32_t shiba_wv_window_free(int64_t win) {
    WindowState *state = window_state(win);
    if (state == NULL) {
        /* Already freed, or never a window: nothing to do, nothing leaked. */
        return 1;
    }
    if (!on_main()) {
        /* The state is still live and its handlers still call the caller's
         * closures, so it must keep them: 0 is how it learns that. */
        return 0;
    }
    /* The handle stops naming this state before anything is freed, so no
     * later call can reach it -- nor alias a new window at the same address. */
    window_forget(state);
    /* Clearing every callback first means nothing below runs user code: no
     * veto, no close callback, no frame capture (macOS detaches its delegates
     * before closing for the same reason). */
    state->freeing = 1;
    state->closed = 1;
    state->nav_allow = NULL;
    state->new_open = NULL;
    state->drop_event = NULL;
    state->close_run = NULL;
    state->veto_allow = NULL;
    state->frame_changed = NULL;
    if (state->webview != NULL) {
        if (state->nav_wired) {
            state->webview->lpVtbl->remove_NavigationStarting(state->webview, state->tok_nav);
        }
        if (state->new_wired) {
            state->webview->lpVtbl->remove_NewWindowRequested(state->webview, state->tok_new);
        }
        if (state->message_wired) {
            state->webview->lpVtbl->remove_WebMessageReceived(state->webview, state->tok_message);
        }
        state->webview->lpVtbl->Release(state->webview);
        state->webview = NULL;
    }
    if (state->controller != NULL) {
        state->controller->lpVtbl->Close(state->controller);
        state->controller->lpVtbl->Release(state->controller);
        state->controller = NULL;
    }
    if (state->hwnd != NULL && IsWindow(state->hwnd)) {
        /* The HWND's own state pointer goes first, so a message the destroy
         * sends cannot reach the state this call is about to free. */
        SetWindowLongPtrW(state->hwnd, GWLP_USERDATA, 0);
        DestroyWindow(state->hwnd);
    }
    state->hwnd = NULL;
    free(state);
    return 1;
}

/* ---- child web view ---------------------------------------------------- */

/* A frame that is finite and non-negative, as macOS's `frame_ok` refuses
 * anything else before a view exists. */
static int32_t frame_ok(double x, double y, double w, double h) {
    /* `x == x` is false for NaN; the bounds reject infinities. */
    return x == x && y == y && w == w && h == h && x > -1e9 && x < 1e9 && y > -1e9 &&
                   y < 1e9 && w >= 0 && w < 1e9 && h >= 0 && h < 1e9
               ? 1
               : 0;
}

/* One browser pane. `container` is the embedded child window or the detached
 * pane's own top-level window; WebView2 fills it. */
typedef struct ChildState {
    HWND container;
    ICoreWebView2Controller *controller;
    ICoreWebView2 *webview;
    int64_t parent_win;
    /* The DIP frame last set: the round trip `child_frame` answers, and what
     * a DPI change re-places the container from. */
    double fx, fy, fw, fh;
    void *closed_ctx;
    void (*closed_run)(void *);
    void *load_ctx;
    void (*load_run)(void *, int32_t);
    int32_t store_kind;
    int32_t slot;
    /* The URL last asked for. WebView2's `get_Source` answers an EMPTY string
     * for a `data:` document, so the live URL falls back to this
     * when the source is empty; `pushState` on a real URL still comes from
     * `get_Source`. */
    char *last_url;
    int32_t detached;
    int32_t hidden;
    int32_t closed;
    int32_t freeing;
    EventRegistrationToken tok_content;
    EventRegistrationToken tok_completed;
    EventRegistrationToken tok_failed;
    EventRegistrationToken tok_new;
    EventRegistrationToken tok_cert;
    int32_t content_wired;
    int32_t completed_wired;
    int32_t failed_wired;
    int32_t new_wired;
    int32_t cert_wired;
    /* Eval and snapshot calls in flight (step 6). */
    struct PaneCall *calls;
} ChildState;

/* The panes this process owns. A handle is `generation << 8 | (slot + 1)`, so
 * a freed handle never names a later pane in the same slot (no ABA). */
#define MAX_CHILDREN 64
#define CHILD_SLOT_BITS 8
static _Atomic(ChildState *) g_children[MAX_CHILDREN];
static _Atomic int64_t g_child_gens[MAX_CHILDREN];
static _Atomic int64_t g_child_next_gen = 1;
static _Atomic int64_t g_pending_calls;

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

static void child_forget(ChildState *state) {
    atomic_store(&g_child_gens[state->slot], (int64_t)0);
    atomic_store(&g_children[state->slot], (ChildState *)NULL);
}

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

/* The pane a container HWND carries in its GWLP_USERDATA. */
static ChildState *child_of_hwnd(HWND hwnd) {
    return (ChildState *)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
}

/* WebKit's `dataStoreForIdentifier:` throws on the all-zero id and on ...01:
 * such an id takes the default store. */
static int store_id_usable(const uint8_t *id) {
    for (int32_t at = 0; at < 15; at += 1) {
        if (id[at] != 0) {
            return 1;
        }
    }
    return id[15] > 1 ? 1 : 0;
}

/* Where a hidden detached pane sits: off-screen, left of the virtual screen.
 * Never SW_HIDE: WebView2 may stop rendering a hidden window, and the tests
 * and the agent's browser tool snapshot hidden panes. */
static void pane_place_offscreen(ChildState *state) {
    if (state == NULL || state->container == NULL) {
        return;
    }
    RECT frame;
    if (!GetWindowRect(state->container, &frame)) {
        return;
    }
    int32_t width = frame.right - frame.left;
    int32_t height = frame.bottom - frame.top;
    int32_t left = GetSystemMetrics(SM_XVIRTUALSCREEN);
    SetWindowPos(state->container, NULL, left - width - 100, 100, width, height,
                 SWP_NOZORDER | SWP_NOACTIVATE);
}

/* ---- pane events ------------------------------------------------------- */

/* Step 6 answers every eval/snapshot call still pending on `state`. */
static void pane_process_gone(ChildState *state);
static void pane_answer_pending(ChildState *state, const char *text, int32_t from_process);

/* A main-frame load: phase 1 on ContentLoading (only when the page is not an
 * error page), 2 on NavigationCompleted with IsSuccess. The hook is read into
 * locals first because it may free this pane. */
static void pane_load_event(ChildState *state, int32_t phase) {
    if (state == NULL || state->closed || state->load_run == NULL) {
        return;
    }
    void (*run)(void *, int32_t) = state->load_run;
    void *ctx = state->load_ctx;
    g_in_handler += 1;
    run(ctx, phase);
    g_in_handler -= 1;
}

static HRESULT STDMETHODCALLTYPE h_content_loading(Handler *self, void *a, void *b) {
    (void)a;
    ICoreWebView2ContentLoadingEventArgs *args = (ICoreWebView2ContentLoadingEventArgs *)b;
    ChildState *state = child_state(self->handle);
    if (state == NULL || state->closed || args == NULL) {
        return S_OK;
    }
    BOOL error_page = FALSE;
    if (SUCCEEDED(args->lpVtbl->get_IsErrorPage(args, &error_page)) && error_page) {
        /* A failed load shows an error page and must fire neither phase. */
        return S_OK;
    }
    pane_load_event(state, 1);
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE h_nav_completed(Handler *self, void *a, void *b) {
    (void)a;
    ICoreWebView2NavigationCompletedEventArgs *args =
        (ICoreWebView2NavigationCompletedEventArgs *)b;
    ChildState *state = child_state(self->handle);
    if (state == NULL || state->closed || args == NULL) {
        return S_OK;
    }
    BOOL success = FALSE;
    if (FAILED(args->lpVtbl->get_IsSuccess(args, &success)) || !success) {
        return S_OK;
    }
    pane_load_event(state, 2);
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE h_process_failed(Handler *self, void *a, void *b) {
    (void)a;
    (void)b;
    ChildState *state = child_state(self->handle);
    if (state == NULL) {
        return S_OK;
    }
    /* Step 6 answers every unanswered eval/snapshot from here: the browser
     * process that would have answered is gone. */
    pane_process_gone(state);
    return S_OK;
}

/* No popup: a pane answers Deny to every `window.open`, as macOS returns nil. */
static HRESULT STDMETHODCALLTYPE h_pane_new_window(Handler *self, void *a, void *b) {
    (void)self;
    (void)a;
    ICoreWebView2NewWindowRequestedEventArgs *args =
        (ICoreWebView2NewWindowRequestedEventArgs *)b;
    if (args != NULL) {
        args->lpVtbl->put_Handled(args, TRUE);
    }
    return S_OK;
}

/* Loopback TLS: a self-signed certificate on exactly 127.0.0.1, localhost,
 * ::1 or [::1] is accepted; every other host keeps the default (cancel). */
static HRESULT STDMETHODCALLTYPE h_cert_error(Handler *self, void *a, void *b) {
    (void)self;
    (void)a;
    ICoreWebView2ServerCertificateErrorDetectedEventArgs *args =
        (ICoreWebView2ServerCertificateErrorDetectedEventArgs *)b;
    if (args == NULL) {
        return S_OK;
    }
    LPWSTR wide = NULL;
    if (FAILED(args->lpVtbl->get_RequestUri(args, &wide)) || wide == NULL) {
        return S_OK;
    }
    char *uri = wide_to_utf8(wide);
    CoTaskMemFree(wide);
    if (uri == NULL) {
        return S_OK;
    }
    /* The host is between `://` and the next `/`, `:` or end. */
    const char *mark = strstr(uri, "://");
    if (mark != NULL) {
        const char *host = mark + 3;
        size_t len = 0;
        while (host[len] != '\0' && host[len] != '/' && host[len] != ':' &&
               host[len] != '?' && host[len] != '#') {
            len += 1;
        }
        char name[256];
        if (len < sizeof(name)) {
            memcpy(name, host, len);
            name[len] = '\0';
            if (shiba_wv_is_loopback_host(name)) {
                args->lpVtbl->put_Action(
                    args, COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW);
            }
        }
    }
    free(uri);
    return S_OK;
}

/* ---- pane windows ------------------------------------------------------ */

static void child_release(ChildState *state);

/* A pane's container window: the user's close, unless `free` is the one
 * closing it. */
static void pane_close(ChildState *state) {
    if (state == NULL || state->freeing) {
        return;
    }
    if (state->closed) {
        if (state->container != NULL) {
            DestroyWindow(state->container);
        }
        return;
    }
    state->closed = 1;
    if (state->controller != NULL) {
        state->controller->lpVtbl->Close(state->controller);
    }
    int32_t slot = state->slot;
    int64_t gen = slot >= 0 ? atomic_load(&g_child_gens[slot]) : 0;
    if (state->closed_run != NULL) {
        void (*run)(void *) = state->closed_run;
        void *ctx = state->closed_ctx;
        g_in_handler += 1;
        run(ctx);
        g_in_handler -= 1;
    }
    /* The callback may have freed the pane: check the slot table (never
     * `state`, which may be freed) and touch nothing when it is gone. The
     * generation catches a new pane admitted into the same slot at the same
     * address. */
    if (slot < 0 || atomic_load(&g_children[slot]) != state ||
        atomic_load(&g_child_gens[slot]) != gen) {
        return;
    }
    if (state->container != NULL && IsWindow(state->container)) {
        DestroyWindow(state->container);
    }
}

static LRESULT CALLBACK pane_window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    ChildState *state = child_of_hwnd(hwnd);
    switch (message) {
    case WM_NCCREATE: {
        CREATESTRUCTW *create = (CREATESTRUCTW *)lparam;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)create->lpCreateParams);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    case WM_CLOSE:
        if (state == NULL || state->freeing || !state->detached) {
            DestroyWindow(hwnd);
            return 0;
        }
        pane_close(state);
        return 0;
    case WM_NCDESTROY: {
        /* Closing or freeing the parent destroys an embedded container: the
         * pane must stop thinking it has one (HWND values are reused). */
        if (state != NULL && state->container == hwnd) {
            state->container = NULL;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    default:
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
}

/* The client rect as controller bounds. */
static void pane_fit_webview(ChildState *state) {
    if (state == NULL || state->controller == NULL || state->container == NULL) {
        return;
    }
    RECT client;
    if (!GetClientRect(state->container, &client)) {
        return;
    }
    state->controller->lpVtbl->put_Bounds(state->controller, client);
}

/* Size a detached pane's window so its CONTENT is `w` x `h` DIPs. */
static void pane_size_detached(ChildState *state, double w, double h) {
    if (state == NULL || state->container == NULL) {
        return;
    }
    UINT dpi = GetDpiForWindow(state->container);
    if (dpi == 0) {
        dpi = 96;
    }
    double scale = (double)dpi / 96.0;
    RECT frame = {0, 0, (LONG)(w * scale + 0.5), (LONG)(h * scale + 0.5)};
    DWORD style = (DWORD)GetWindowLongPtrW(state->container, GWL_STYLE);
    DWORD ex_style = (DWORD)GetWindowLongPtrW(state->container, GWL_EXSTYLE);
    AdjustWindowRectExForDpi(&frame, style, FALSE, ex_style, dpi);
    SetWindowPos(state->container, NULL, 0, 0, frame.right - frame.left,
                 frame.bottom - frame.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
}

/* The profile name for a store id: its 32 lowercase hex digits. */
static void store_profile_name(const uint8_t *id, wchar_t out[33]) {
    static const wchar_t hex[] = L"0123456789abcdef";
    for (int32_t at = 0; at < 16; at += 1) {
        out[at * 2] = hex[(id[at] >> 4) & 0xF];
        out[at * 2 + 1] = hex[id[at] & 0xF];
    }
    out[32] = L'\0';
}

/* Create the controller for `state->container`, with the store options the
 * pane asked for. 1 on success. */
static int32_t pane_create_controller(ChildState *state, int64_t handle,
                                      const uint8_t *store_id, int32_t ephemeral,
                                      char *err, int32_t err_cap) {
    ICoreWebView2Environment *env = g_app.env;
    ICoreWebView2ControllerOptions *options = NULL;
    ICoreWebView2Environment10 *later = NULL;
    if (ephemeral || (store_id != NULL && store_id_usable(store_id))) {
        if (SUCCEEDED(env->lpVtbl->QueryInterface(
                          env, &IID_ICoreWebView2Environment10, (void **)&later)) &&
            later != NULL) {
            if (FAILED(later->lpVtbl->CreateCoreWebView2ControllerOptions(later, &options)) ||
                options == NULL) {
                options = NULL;
            }
        }
    }
    if (options != NULL) {
        if (ephemeral) {
            /* Ephemeral wins over a store id. */
            options->lpVtbl->put_IsInPrivateModeEnabled(options, TRUE);
            state->store_kind = 2;
        } else if (store_id != NULL && store_id_usable(store_id)) {
            wchar_t name[33];
            store_profile_name(store_id, name);
            if (SUCCEEDED(options->lpVtbl->put_ProfileName(options, name))) {
                state->store_kind = 1;
            }
        }
    } else {
        /* The default profile, shared with the app window, as on macOS. */
        state->store_kind = 0;
    }
    Pending *pending = pending_new();
    Handler *handler = NULL;
    if (pending != NULL) {
        handler = handler_new(&IID_ICoreWebView2CreateCoreWebView2ControllerCompletedHandler,
                              pending_complete, handle, pending, pending_drop);
    }
    if (pending == NULL || handler == NULL) {
        pending_unref(pending);
        if (handler != NULL) {
            handler->lpVtbl->Release(handler);
        }
        if (options != NULL) {
            options->lpVtbl->Release(options);
        }
        if (later != NULL) {
            later->lpVtbl->Release(later);
        }
        fail(err, err_cap, "out of memory");
        return 0;
    }
    pending->release_result = controller_release;
    pending_ref(pending);
    HRESULT hr;
    if (options != NULL && later != NULL) {
        hr = later->lpVtbl->CreateCoreWebView2ControllerWithOptions(
            later, state->container, options,
            (ICoreWebView2CreateCoreWebView2ControllerCompletedHandler *)handler);
    } else {
        hr = env->lpVtbl->CreateCoreWebView2Controller(
            env, state->container,
            (ICoreWebView2CreateCoreWebView2ControllerCompletedHandler *)handler);
    }
    handler->lpVtbl->Release(handler);
    if (options != NULL) {
        options->lpVtbl->Release(options);
    }
    if (later != NULL) {
        later->lpVtbl->Release(later);
    }
    if (FAILED(hr)) {
        pending->abandoned = 1;
        pending_unref(pending);
        fail(err, err_cap, "the WebView2 controller could not be created");
        return 0;
    }
    int32_t quit_code = 0;
    int answered = pending_wait(pending, &quit_code);
    if (!answered || pending->result == NULL) {
        if (pending->result != NULL) {
            controller_release(pending->result);
        }
        pending_unref(pending);
        fail(err, err_cap, "the WebView2 controller did not start");
        return 0;
    }
    state->controller = (ICoreWebView2Controller *)pending->result;
    pending->result = NULL;
    pending_unref(pending);
    return 1;
}

static int64_t child_new(int64_t app, int64_t parent_win, double x, double y,
                         double w, double h, const char *init_script,
                         const uint8_t *store_id, int32_t ephemeral,
                         int32_t hidden, char *err, int32_t err_cap) {
    AppState *application = app_state(app);
    if (application == NULL || application->msg_hwnd == NULL) {
        fail(err, err_cap, "no application: call App::new first");
        return 0;
    }
    /* Before the parent is read: its state is the main thread's. */
    if (!on_main()) {
        fail(err, err_cap, "off the main thread: AppKit runs there; create the pane there");
        return 0;
    }
    if (g_in_handler > 0) {
        fail(err, err_cap,
             "cannot create a browser pane from inside a web view callback; dispatch it");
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
    if (environment_ensure(err, err_cap) != S_OK) {
        return 0;
    }
    ChildState *state = calloc(1, sizeof(ChildState));
    if (state == NULL) {
        fail(err, err_cap, "out of memory");
        return 0;
    }
    int64_t handle = child_admit(state);
    if (handle == 0) {
        free(state);
        fail(err, err_cap, "too many browser panes: free one before opening another");
        return 0;
    }
    state->fx = x;
    state->fy = y;
    state->fw = w;
    state->fh = h;
    state->hidden = hidden != 0 ? 1 : 0;
    HINSTANCE instance = GetModuleHandleW(NULL);
    /* Embedded when the parent is live and still has its content; a window
     * whose content was cleared gives a detached pane. */
    int32_t embedded = parent != NULL && !parent->content_cleared;
    if (embedded) {
        UINT dpi = GetDpiForWindow(parent->hwnd);
        if (dpi == 0) {
            dpi = 96;
        }
        double scale = (double)dpi / 96.0;
        state->container = CreateWindowExW(
            0, SHIBA_WV_PANE_CLASS, L"", WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            (int32_t)(x * scale + 0.5), (int32_t)(y * scale + 0.5),
            (int32_t)(w * scale + 0.5), (int32_t)(h * scale + 0.5), parent->hwnd, NULL,
            instance, state);
        if (state->container != NULL) {
            /* Above the app window's own view. */
            SetWindowPos(state->container, HWND_TOP, 0, 0, 0, 0,
                         SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            state->parent_win = parent_win;
        } else {
            embedded = 0;
        }
    }
    if (!embedded) {
        state->detached = 1;
        DWORD ex_style = state->hidden ? (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) : 0;
        state->container = CreateWindowExW(ex_style, SHIBA_WV_PANE_CLASS, L"Browser",
                                           WS_OVERLAPPEDWINDOW, 100, 100, 320, 240, NULL,
                                           NULL, instance, state);
        if (state->container == NULL) {
            child_forget(state);
            free(state);
            fail(err, err_cap, "the pane's window could not be created");
            return 0;
        }
        pane_size_detached(state, w, h);
        if (state->hidden) {
            /* Never SW_HIDE: WebView2 may stop rendering a hidden window, and
             * hidden panes are snapshotted. Off-screen instead. */
            pane_place_offscreen(state);
            ShowWindow(state->container, SW_SHOWNOACTIVATE);
        } else {
            ShowWindow(state->container, SW_SHOWNORMAL);
        }
    }
    if (!pane_create_controller(state, handle, store_id, ephemeral, err, err_cap)) {
        child_forget(state);
        if (state->container != NULL && IsWindow(state->container)) {
            state->freeing = 1;
            SetWindowLongPtrW(state->container, GWLP_USERDATA, 0);
            DestroyWindow(state->container);
        }
        free(state);
        return 0;
    }
    ICoreWebView2 *webview = NULL;
    if (FAILED(state->controller->lpVtbl->get_CoreWebView2(state->controller, &webview)) ||
        webview == NULL) {
        child_forget(state);
        child_release(state);
        fail(err, err_cap, "the WebView2 view is unavailable");
        return 0;
    }
    state->webview = webview;
    /* Keep the view visible even for a hidden pane: a snapshot needs it. */
    state->controller->lpVtbl->put_IsVisible(state->controller, TRUE);
    pane_fit_webview(state);

    ICoreWebView2Settings *settings = NULL;
    if (SUCCEEDED(webview->lpVtbl->get_Settings(webview, &settings)) && settings != NULL) {
        settings->lpVtbl->put_IsStatusBarEnabled(settings, FALSE);
        const char *devtools = getenv("SHIBA_WEBVIEW_DEVTOOLS");
        settings->lpVtbl->put_AreDevToolsEnabled(
            settings, (devtools != NULL && strcmp(devtools, "1") == 0) ? TRUE : FALSE);
        /* A pane has no context menu. */
        settings->lpVtbl->put_AreDefaultContextMenusEnabled(settings, FALSE);
        ICoreWebView2Settings3 *newer = NULL;
        if (SUCCEEDED(settings->lpVtbl->QueryInterface(
                          settings, &IID_ICoreWebView2Settings3, (void **)&newer)) &&
            newer != NULL) {
            newer->lpVtbl->put_AreBrowserAcceleratorKeysEnabled(newer, FALSE);
            newer->lpVtbl->Release(newer);
        }
        settings->lpVtbl->Release(settings);
    }

    Handler *content = handler_new(&IID_ICoreWebView2ContentLoadingEventHandler, h_content_loading,
                                   handle, NULL, NULL);
    if (content != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_ContentLoading(webview, (void *)content,
                                                         &state->tok_content))) {
            state->content_wired = 1;
        }
        content->lpVtbl->Release(content);
    }
    Handler *completed = handler_new(&IID_ICoreWebView2NavigationCompletedEventHandler,
                                     h_nav_completed, handle, NULL, NULL);
    if (completed != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_NavigationCompleted(webview, (void *)completed,
                                                              &state->tok_completed))) {
            state->completed_wired = 1;
        }
        completed->lpVtbl->Release(completed);
    }
    Handler *failed = handler_new(&IID_ICoreWebView2ProcessFailedEventHandler, h_process_failed,
                                  handle, NULL, NULL);
    if (failed != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_ProcessFailed(webview, (void *)failed,
                                                        &state->tok_failed))) {
            state->failed_wired = 1;
        }
        failed->lpVtbl->Release(failed);
    }
    Handler *opened = handler_new(&IID_ICoreWebView2NewWindowRequestedEventHandler,
                                  h_pane_new_window, handle, NULL, NULL);
    if (opened != NULL) {
        if (SUCCEEDED(webview->lpVtbl->add_NewWindowRequested(webview, (void *)opened,
                                                              &state->tok_new))) {
            state->new_wired = 1;
        }
        opened->lpVtbl->Release(opened);
    }
    ICoreWebView2_14 *fourteen = NULL;
    if (SUCCEEDED(webview->lpVtbl->QueryInterface(webview, &IID_ICoreWebView2_14,
                                                 (void **)&fourteen)) &&
        fourteen != NULL) {
        Handler *cert = handler_new(&IID_ICoreWebView2ServerCertificateErrorDetectedEventHandler,
                                    h_cert_error, handle, NULL, NULL);
        if (cert != NULL) {
            if (SUCCEEDED(fourteen->lpVtbl->add_ServerCertificateErrorDetected(
                    fourteen, (void *)cert, &state->tok_cert))) {
                state->cert_wired = 1;
            }
            cert->lpVtbl->Release(cert);
        }
        fourteen->lpVtbl->Release(fourteen);
    }
    if (init_script != NULL && init_script[0] != '\0') {
        wchar_t *wide = utf8_to_wide(init_script);
        if (wide != NULL) {
            Pending *script = pending_new();
            Handler *script_handler = NULL;
            if (script != NULL) {
                script_handler = handler_new(
                    &IID_ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler,
                    script_complete, handle, script, pending_drop);
            }
            if (script != NULL && script_handler != NULL) {
                pending_ref(script);
                if (SUCCEEDED(webview->lpVtbl->AddScriptToExecuteOnDocumentCreated(
                        webview, wide, (void *)script_handler))) {
                    int32_t script_quit = 0;
                    pending_wait(script, &script_quit);
                }
                script_handler->lpVtbl->Release(script_handler);
            } else if (script_handler != NULL) {
                script_handler->lpVtbl->Release(script_handler);
            }
            pending_unref(script);
            free(wide);
        }
    }
    /* Rust starts the pane at about:blank. */
    free(state->last_url);
    state->last_url = malloc(sizeof("about:blank"));
    if (state->last_url != NULL) {
        memcpy(state->last_url, "about:blank", sizeof("about:blank"));
    }
    webview->lpVtbl->Navigate(webview, L"about:blank");
    return handle;
}

int64_t shiba_wv_child_new(int64_t app, int64_t parent_win, double x, double y,
                           double w, double h, const char *init_script,
                           const uint8_t *store_id, int32_t ephemeral,
                           int32_t hidden, char *err, int32_t cap) {
    return child_new(app, parent_win, x, y, w, h, init_script, store_id, ephemeral,
                     hidden, err, cap);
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
        state->fx = 0;
        state->fy = 0;
        state->fw = w;
        state->fh = h;
        pane_size_detached(state, w, h);
        if (state->hidden) {
            pane_place_offscreen(state);
        }
        pane_fit_webview(state);
        return 0;
    }
    /* A pane whose container is gone (its parent was closed or freed) has no
     * page to sit over. */
    WindowState *parent = window_state(state->parent_win);
    if (parent == NULL || parent->closed || state->container == NULL ||
        !IsWindow(state->container)) {
        return -1;
    }
    state->fx = x;
    state->fy = y;
    state->fw = w;
    state->fh = h;
    UINT dpi = GetDpiForWindow(parent->hwnd);
    if (dpi == 0) {
        dpi = 96;
    }
    double scale = (double)dpi / 96.0;
    SetWindowPos(state->container, HWND_TOP, (int32_t)(x * scale + 0.5),
                 (int32_t)(y * scale + 0.5), (int32_t)(w * scale + 0.5),
                 (int32_t)(h * scale + 0.5), SWP_NOACTIVATE);
    pane_fit_webview(state);
    return 0;
}

void shiba_wv_child_set_visible(int64_t child, int32_t visible) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->detached || state->container == NULL ||
        !IsWindow(state->container)) {
        return;
    }
    /* The controller's IsVisible stays TRUE so a hidden pane can still be
     * snapshotted. */
    ShowWindow(state->container, visible != 0 ? SW_SHOWNA : SW_HIDE);
}

void shiba_wv_child_set_closed(int64_t child, void *ctx, void (*closed)(void *)) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return;
    }
    state->closed_ctx = ctx;
    state->closed_run = closed;
}

int32_t shiba_wv_child_new_window_probe(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->webview == NULL) {
        return 0;
    }
    /* The proof that a popup is denied is that the event is registered: the
     * handler answers `put_Handled(TRUE)` to every request. */
    return state->new_wired ? 1 : 0;
}

/* Detach and release everything `state` owns, then free it. The handle must
 * already be forgotten. */
static void child_release(ChildState *state) {
    /* Set first, so a destroy below does not run the user-close callback. */
    state->closed = 1;
    state->freeing = 1;
    state->closed_run = NULL;
    state->load_run = NULL;
    if (state->webview != NULL) {
        if (state->content_wired) {
            state->webview->lpVtbl->remove_ContentLoading(state->webview, state->tok_content);
        }
        if (state->completed_wired) {
            state->webview->lpVtbl->remove_NavigationCompleted(state->webview,
                                                             state->tok_completed);
        }
        if (state->failed_wired) {
            state->webview->lpVtbl->remove_ProcessFailed(state->webview, state->tok_failed);
        }
        if (state->new_wired) {
            state->webview->lpVtbl->remove_NewWindowRequested(state->webview, state->tok_new);
        }
        if (state->cert_wired) {
            ICoreWebView2_14 *fourteen = NULL;
            if (SUCCEEDED(state->webview->lpVtbl->QueryInterface(
                              state->webview, &IID_ICoreWebView2_14, (void **)&fourteen)) &&
                fourteen != NULL) {
                fourteen->lpVtbl->remove_ServerCertificateErrorDetected(fourteen,
                                                                        state->tok_cert);
                fourteen->lpVtbl->Release(fourteen);
            }
        }
        state->webview->lpVtbl->Release(state->webview);
        state->webview = NULL;
    }
    free(state->last_url);
    state->last_url = NULL;
    if (state->controller != NULL) {
        state->controller->lpVtbl->Close(state->controller);
        state->controller->lpVtbl->Release(state->controller);
        state->controller = NULL;
    }
    if (state->container != NULL && IsWindow(state->container)) {
        /* The HWND's state pointer goes first, so the destroy cannot reach the
         * state this call is about to free. */
        SetWindowLongPtrW(state->container, GWLP_USERDATA, 0);
        DestroyWindow(state->container);
    }
    state->container = NULL;
    /* Step 6 answers every call still pending here. */
    pane_answer_pending(state, "the browser pane is not open", 0);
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
    child_forget(state);
    child_release(state);
    return 1;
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

/* Load `url` in `state`. A `file:` URL whose host is not empty, `localhost` or
 * a drive letter `X:` names no local path and is refused. */
static int32_t pane_load(ChildState *state, const char *url, char *err, int32_t err_cap) {
    if (url == NULL || url[0] == '\0') {
        fail(err, err_cap, "not a valid URL");
        return -1;
    }
    /* A URL needs a scheme: `foo/bar.html` has none. */
    const char *colon = strchr(url, ':');
    if (colon == NULL || colon == url) {
        fail(err, err_cap, "not a valid URL");
        return -1;
    }
    for (const char *at = url; at < colon; at += 1) {
        int ok = (*at >= 'a' && *at <= 'z') || (*at >= 'A' && *at <= 'Z') ||
                 (*at >= '0' && *at <= '9') || *at == '+' || *at == '-' || *at == '.';
        if (!ok) {
            fail(err, err_cap, "not a valid URL");
            return -1;
        }
    }
    if ((colon - url) == 4 && (url[0] == 'f' || url[0] == 'F') &&
        (url[1] == 'i' || url[1] == 'I') && (url[2] == 'l' || url[2] == 'L') &&
        (url[3] == 'e' || url[3] == 'E')) {
        /* `file://<host>/x`: only an empty host, `localhost` or a drive letter
         * names a local path. */
        const char *rest = url + 5;
        if (rest[0] == '/' && rest[1] == '/') {
            rest += 2;
            const char *host = rest;
            size_t len = 0;
            while (host[len] != '\0' && host[len] != '/') {
                len += 1;
            }
            char name[256];
            if (len >= sizeof(name)) {
                len = sizeof(name) - 1;
            }
            memcpy(name, host, len);
            name[len] = '\0';
            int local = name[0] == '\0' || strcmp(name, "localhost") == 0 ||
                        (len == 2 && name[1] == ':' &&
                         ((name[0] >= 'a' && name[0] <= 'z') ||
                          (name[0] >= 'A' && name[0] <= 'Z')));
            if (!local) {
                fail(err, err_cap, "a file: URL on another host names no local path");
                return -1;
            }
        }
    }
    wchar_t *wide = utf8_to_wide(url);
    if (wide == NULL) {
        fail(err, err_cap, "not a valid URL");
        return -1;
    }
    free(state->last_url);
    state->last_url = malloc(strlen(url) + 1);
    if (state->last_url != NULL) {
        memcpy(state->last_url, url, strlen(url) + 1);
    }
    HRESULT hr = state->webview->lpVtbl->Navigate(state->webview, wide);
    free(wide);
    if (FAILED(hr)) {
        fail(err, err_cap, "not a valid URL");
        return -1;
    }
    return 0;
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
    if (state->webview == NULL) {
        fail(err, err_cap, "this browser pane is closed");
        return -1;
    }
    return pane_load(state, url, err, err_cap);
}

int32_t shiba_wv_child_reload(int64_t child, char *err, int32_t err_cap) {
    ChildState *state = live_child(child, err, err_cap);
    if (state == NULL) {
        return -1;
    }
    if (state->webview == NULL) {
        fail(err, err_cap, "this browser pane is closed");
        return -1;
    }
    state->webview->lpVtbl->Reload(state->webview);
    return 0;
}

int32_t shiba_wv_child_url(int64_t child, char *out, int32_t cap) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    if (state->webview == NULL) {
        return 0;
    }
    LPWSTR wide = NULL;
    if (FAILED(state->webview->lpVtbl->get_Source(state->webview, &wide)) || wide == NULL) {
        return text_out(state->last_url, out, cap);
    }
    char *text = wide_to_utf8(wide);
    CoTaskMemFree(wide);
    if (text == NULL || text[0] == '\0') {
        /* A `data:` document: WebView2 answers an empty source, so the URL
         * asked for is the honest answer. */
        free(text);
        return text_out(state->last_url, out, cap);
    }
    int32_t need = text_out(text, out, cap);
    free(text);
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
/* ---- eval and snapshot (step 6) ---------------------------------------- */

/* One eval or snapshot in flight. Exactly one of the two `done`s is set, and
 * `answered` is set only where `done` is called (rule 6). */
typedef struct PaneCall {
    int64_t child;
    void *ctx;
    void (*eval_done)(void *, int32_t, const char *, int32_t);
    void (*snap_done)(void *, const uint8_t *, int32_t, const char *);
    int32_t answered;
    /* Two owners: the pane's pending list and the WebView2 handler. */
    LONG refs;
    IStream *stream; /* a snapshot's stream, released when the call is freed */
    struct PaneCall *next;
} PaneCall;

static void call_release(PaneCall *call);

static void call_free(PaneCall *call) {
    if (call->stream != NULL) {
        call->stream->lpVtbl->Release(call->stream);
        call->stream = NULL;
    }
    free(call);
    atomic_fetch_sub(&g_pending_calls, 1);
}

/* A call has two owners: the pane's pending list and the WebView2 handler.
 * The pane's free path answers a call that has not been answered yet and
 * drops its reference; the handler keeps its own until it runs or is
 * released, so a late `Invoke` never reaches freed heap. */
static void call_release(PaneCall *call) {
    if (call != NULL && InterlockedDecrement(&call->refs) == 0) {
        call_free(call);
    }
}

/* The eval/snapshot answer helpers: bump `g_in_handler` around the user
 * closure, so a `done` that tries to create a window is refused (rule 5)
 * rather than starting a nested wait inside a COM completion. */
static void eval_answer(PaneCall *call, int32_t kind, const char *text, int32_t len) {
    call->answered = 1;
    g_in_handler += 1;
    call->eval_done(call->ctx, kind, text, len);
    g_in_handler -= 1;
}

static void snap_answer(PaneCall *call, const uint8_t *png, int32_t len,
                        const char *err) {
    call->answered = 1;
    g_in_handler += 1;
    call->snap_done(call->ctx, png, len, err);
    g_in_handler -= 1;
}

/* Answer `call` with an error text, once. `g_in_handler` is bumped around the
 * user closure, so a `done` that tries to create a window is refused (rule 5)
 * rather than starting a nested wait inside a COM completion. */
static void call_fail(PaneCall *call, const char *text) {
    call->answered = 1;
    g_in_handler += 1;
    if (call->eval_done != NULL) {
        call->eval_done(call->ctx, 3, text, (int32_t)strlen(text));
    } else {
        call->snap_done(call->ctx, NULL, 0, text);
    }
    g_in_handler -= 1;
}

/* Remove `call` from `state`'s pending list. No reference is dropped.
 * Answers 1 when it really unlinked (the pane's reference is then this path's
 * to drop), 0 when it was already gone (a `GoneJob` owns the pane's
 * reference, so this path must not drop it again). */
static int32_t call_unlink(ChildState *state, PaneCall *call) {
    int32_t unlinked = 0;
    if (state != NULL) {
        PaneCall **at = &state->calls;
        while (*at != NULL) {
            if (*at == call) {
                *at = call->next;
                unlinked = 1;
                break;
            }
            at = &(*at)->next;
        }
    }
    call->next = NULL;
    return unlinked;
}

/* A completion that has answered: unlink it and drop the handler's reference
 * (which the completion path has taken over). The pane's reference is dropped
 * only when this path unlinked the call: a `GoneJob` that already took the
 * pending list owns it otherwise, and dropping it here would free the call
 * under the job. Only called from a path that owns the handler's reference
 * (Invoke) or the pane's (the synchronous start-failure path).
 *
 * `state` is looked up HERE, after the user closure has run: the closure may
 * have freed the pane (`ChildView::drop` -> `child_free`), and a cached
 * `ChildState *` would then be a use-after-free. */
static void call_finish(ChildState *state, PaneCall *call) {
    (void)state;
    ChildState *live = child_state(call->child);
    int32_t unlinked = call_unlink(live, call);
    call_release(call);
    if (unlinked) {
        call_release(call);
    }
}

/* The rule-6 backstop on the final Release: an unanswered handler answers
 * here rather than never. `done` is called only through `call_fail`. A
 * handler whose `call` is a `Pending` (an environment/controller/script
 * creation) drops it through its own `drop_call` and never touches it as a
 * `PaneCall`. */
static void handler_finish(Handler *self) {
    void *call = self->call;
    if (call == NULL) {
        return;
    }
    self->call = NULL;
    if (!self->call_kind) {
        if (self->drop_call != NULL) {
            self->drop_call(call);
        }
        return;
    }
    {
        PaneCall *pane = (PaneCall *)call;
        /* The backstop: an unanswered eval/snapshot answers here rather than
         * never. `call_kind` already says this is a PaneCall, so the gate is
         * `answered`, not `drop_call`. */
        if (!pane->answered) {
            call_fail(pane, self->is_snapshot
                                ? "snapshot failed: browser process exited"
                                : "the browser pane went away before the call finished");
        }
        call_release(pane);
    }
}

/* Answer every call still pending on `state` (its free, or the browser
 * process exiting) and drop them. `from_process` picks the texts. Runs as an
 * internal job on the dispatch FIFO, never inline (rule 6: `child_free` runs
 * from `ChildView::drop` and must not call user closures). */
typedef struct GoneJob {
    int64_t child;
    PaneCall *calls;
    int32_t from_process;
} GoneJob;

static void gone_job_run(void *ctx) {
    GoneJob *job = (GoneJob *)ctx;
    PaneCall *call = job->calls;
    while (call != NULL) {
        PaneCall *next = call->next;
        call->next = NULL;
        if (!call->answered) {
            if (call->eval_done != NULL) {
                call_fail(call, job->from_process
                                    ? "the browser pane went away before the call finished"
                                    : "the browser pane is not open");
            } else {
                call_fail(call, job->from_process
                                    ? "snapshot failed: browser process exited"
                                    : "the browser pane is not open");
            }
        }
        /* Only the pane's reference is dropped here: the handler's is its own
         * to release when it runs or is released. */
        call_release(call);
        call = next;
    }
    free(job);
}

/* Take `state`'s pending list and answer it through the dispatch FIFO. */
static void pane_answer_pending(ChildState *state, const char *text, int32_t from_process) {
    (void)text;
    if (state == NULL || state->calls == NULL) {
        return;
    }
    GoneJob *job = calloc(1, sizeof(GoneJob));
    if (job == NULL) {
        /* Out of memory: answer inline rather than lose the calls. */
        PaneCall *call = state->calls;
        state->calls = NULL;
        while (call != NULL) {
            PaneCall *next = call->next;
            call->next = NULL;
            if (!call->answered) {
                call_fail(call, from_process
                                    ? (call->eval_done != NULL
                                           ? "the browser pane went away before the call finished"
                                           : "snapshot failed: browser process exited")
                                    : "the browser pane is not open");
            }
            call_release(call);
            call = next;
        }
        return;
    }
    job->child = 0;
    job->calls = state->calls;
    job->from_process = from_process;
    state->calls = NULL;
    if (shiba_wv_app_dispatch((int64_t)(intptr_t)&g_app, job, gone_job_run) == 0) {
        /* Nothing will drain it: answer inline, so a closure is never lost. */
        gone_job_run(job);
    }
}

static void pane_process_gone(ChildState *state) { pane_answer_pending(state, NULL, 1); }

/* One `\uXXXX` escape's value, and whether it is a high surrogate. */
static int32_t hex4(const wchar_t *at, uint32_t *value) {
    uint32_t out = 0;
    for (int32_t step = 0; step < 4; step += 1) {
        wchar_t c = at[step];
        out <<= 4;
        if (c >= L'0' && c <= L'9') {
            out |= (uint32_t)(c - L'0');
        } else if (c >= L'a' && c <= L'f') {
            out |= (uint32_t)(c - L'a' + 10);
        } else if (c >= L'A' && c <= L'F') {
            out |= (uint32_t)(c - L'A' + 10);
        } else {
            return 0;
        }
    }
    *value = out;
    return 1;
}

/* Append `c` as UTF-8 to `out` at `*at`. */
static void put_utf8(char *out, size_t *at, uint32_t c) {
    if (c < 0x80) {
        out[(*at)++] = (char)c;
    } else if (c < 0x800) {
        out[(*at)++] = (char)(0xC0 | (c >> 6));
        out[(*at)++] = (char)(0x80 | (c & 0x3F));
    } else if (c < 0x10000) {
        out[(*at)++] = (char)(0xE0 | (c >> 12));
        out[(*at)++] = (char)(0x80 | ((c >> 6) & 0x3F));
        out[(*at)++] = (char)(0x80 | (c & 0x3F));
    } else {
        out[(*at)++] = (char)(0xF0 | (c >> 18));
        out[(*at)++] = (char)(0x80 | ((c >> 12) & 0x3F));
        out[(*at)++] = (char)(0x80 | ((c >> 6) & 0x3F));
        out[(*at)++] = (char)(0x80 | (c & 0x3F));
    }
}

/* Decode a JSON string (the quotes included) into UTF-8 with an explicit
 * length, so a U+0000 survives. NULL when `json` is not a string. The JSON
 * holds both escaped and raw surrogate pairs, and a lone surrogate of either
 * kind becomes U+FFFD. */
static char *json_string_decode(const wchar_t *json, int32_t *len) {
    *len = 0;
    if (json == NULL || json[0] != L'"') {
        return NULL;
    }
    size_t units = wcslen(json);
    if (units < 2 || json[units - 1] != L'"') {
        return NULL;
    }
    /* At most 3 bytes per UTF-16 unit (a surrogate pair is 4 bytes for 2). */
    char *out = malloc(units * 3 + 4);
    if (out == NULL) {
        return NULL;
    }
    size_t at = 0;
    size_t i = 1;
    size_t end = units - 1;
    while (i < end) {
        wchar_t c = json[i];
        if (c == L'\\' && i + 1 < end) {
            wchar_t esc = json[i + 1];
            i += 2;
            switch (esc) {
            case L'"': put_utf8(out, &at, '"'); break;
            case L'\\': put_utf8(out, &at, '\\'); break;
            case L'/': put_utf8(out, &at, '/'); break;
            case L'b': put_utf8(out, &at, '\b'); break;
            case L'f': put_utf8(out, &at, '\f'); break;
            case L'n': put_utf8(out, &at, '\n'); break;
            case L'r': put_utf8(out, &at, '\r'); break;
            case L't': put_utf8(out, &at, '\t'); break;
            case L'u': {
                uint32_t value = 0;
                if (i + 4 > end || !hex4(json + i, &value)) {
                    put_utf8(out, &at, 0xFFFD);
                    break;
                }
                i += 4;
                if (value >= 0xD800 && value <= 0xDBFF) {
                    /* An escaped high surrogate pairs with an escaped low
                     * one; alone it is U+FFFD. */
                    uint32_t low = 0;
                    if (i + 6 <= end && json[i] == L'\\' && json[i + 1] == L'u' &&
                        hex4(json + i + 2, &low) && low >= 0xDC00 && low <= 0xDFFF) {
                        i += 6;
                        value = 0x10000 + ((value - 0xD800) << 10) + (low - 0xDC00);
                    } else {
                        value = 0xFFFD;
                    }
                } else if (value >= 0xDC00 && value <= 0xDFFF) {
                    value = 0xFFFD;
                }
                put_utf8(out, &at, value);
                break;
            }
            default:
                put_utf8(out, &at, 0xFFFD);
                break;
            }
            continue;
        }
        uint32_t value = (uint32_t)c;
        i += 1;
        if (value >= 0xD800 && value <= 0xDBFF) {
            /* A raw high surrogate pairs with a raw low one. */
            if (i < end && json[i] >= 0xDC00 && json[i] <= 0xDFFF) {
                value = 0x10000 + ((value - 0xD800) << 10) + ((uint32_t)json[i] - 0xDC00);
                i += 1;
            } else {
                value = 0xFFFD;
            }
        } else if (value >= 0xDC00 && value <= 0xDFFF) {
            value = 0xFFFD;
        }
        put_utf8(out, &at, value);
    }
    out[at] = '\0';
    *len = (int32_t)at;
    return out;
}

/* `ExecuteScriptWithResult`'s completion: `(HRESULT, ICoreWebView2ExecuteScriptResult *)`. */
static HRESULT STDMETHODCALLTYPE h_eval(Handler *self, void *a, void *b) {
    PaneCall *call = (PaneCall *)self->call;
    /* Invoke owns the handler's reference from here. */
    self->call = NULL;
    if (call == NULL) {
        return S_OK;
    }
    if (call->answered) {
        call_release(call);
        return S_OK;
    }
    HRESULT hr = (HRESULT)(intptr_t)a;
    ICoreWebView2ExecuteScriptResult *result = (ICoreWebView2ExecuteScriptResult *)b;
    ChildState *state = child_state(call->child);
    if (state == NULL) {
        call_fail(call, "the browser pane is not open");
        call_finish(NULL, call);
        return S_OK;
    }
    if (FAILED(hr) || result == NULL) {
        call_fail(call, "the browser pane went away before the call finished");
        call_finish(state, call);
        return S_OK;
    }
    BOOL succeeded = FALSE;
    result->lpVtbl->get_Succeeded(result, &succeeded);
    if (!succeeded) {
        const char *message = "the script failed";
        char *owned = NULL;
        ICoreWebView2ScriptException *error = NULL;
        if (SUCCEEDED(result->lpVtbl->get_Exception(result, &error)) && error != NULL) {
            LPWSTR wide = NULL;
            if (SUCCEEDED(error->lpVtbl->get_Message(error, &wide)) && wide != NULL) {
                owned = wide_to_utf8(wide);
                CoTaskMemFree(wide);
                if (owned != NULL) {
                    message = owned;
                }
            }
            error->lpVtbl->Release(error);
        }
        call->answered = 1;
        eval_answer(call, 3, message, (int32_t)strlen(message));
        free(owned);
        call_finish(state, call);
        return S_OK;
    }
    LPWSTR wide_json = NULL;
    if (FAILED(result->lpVtbl->get_ResultAsJson(result, &wide_json)) || wide_json == NULL) {
        eval_answer(call, 0, NULL, 0);
        call_finish(state, call);
        return S_OK;
    }
    if (wcscmp(wide_json, L"null") == 0) {
        CoTaskMemFree(wide_json);
        eval_answer(call, 0, NULL, 0);
        call_finish(state, call);
        return S_OK;
    }
    if (wide_json[0] == L'"') {
        int32_t len = 0;
        char *text = json_string_decode(wide_json, &len);
        CoTaskMemFree(wide_json);
        if (text == NULL) {
            call_fail(call, "the script's result could not be read");
            call_finish(state, call);
            return S_OK;
        }
        eval_answer(call, 1, text, len);
        free(text);
        call_finish(state, call);
        return S_OK;
    }
    char *text = wide_to_utf8(wide_json);
    CoTaskMemFree(wide_json);
    if (text == NULL) {
        eval_answer(call, 0, NULL, 0);
    } else {
        eval_answer(call, 2, text, (int32_t)strlen(text));
    }
    free(text);
    call_finish(state, call);
    return S_OK;
}

/* `CapturePreview`'s completion: `(HRESULT)` -- the second argument is not an
 * object and is ignored. */
static HRESULT STDMETHODCALLTYPE h_snapshot(Handler *self, void *a, void *b) {
    (void)b;
    PaneCall *call = (PaneCall *)self->call;
    self->call = NULL; /* as in h_eval: Invoke owns the handler's reference now */
    if (call == NULL) {
        return S_OK;
    }
    if (call->answered) {
        call_release(call);
        return S_OK;
    }
    HRESULT hr = (HRESULT)(intptr_t)a;
    ChildState *state = child_state(call->child);
    if (state == NULL) {
        call_fail(call, "the browser pane is not open");
        call_finish(NULL, call);
        return S_OK;
    }
    if (FAILED(hr)) {
        char text[64];
        snprintf(text, sizeof(text), "snapshot failed: 0x%08lX", (unsigned long)hr);
        call_fail(call, text);
        call_finish(state, call);
        return S_OK;
    }
    IStream *stream = (IStream *)self->handle; /* the stream, kept for the read */
    if (stream == NULL) {
        call_fail(call, "snapshot image had no representation");
        call_finish(state, call);
        return S_OK;
    }
    STATSTG stat;
    memset(&stat, 0, sizeof(stat));
    if (FAILED(IStream_Stat(stream, &stat, STATFLAG_NONAME))) {
        call_fail(call, "snapshot image had no representation");
        call_finish(state, call);
        return S_OK;
    }
    /* `cbSize`, not `GlobalSize`: the global block can be larger than the
     * stream it holds. */
    LONGLONG length = stat.cbSize.QuadPart;
    if (length <= 0 || length > (LONGLONG)INT32_MAX) {
        call_fail(call, "snapshot image had no representation");
        call_finish(state, call);
        return S_OK;
    }
    HGLOBAL global = NULL;
    if (FAILED(GetHGlobalFromStream(stream, &global)) || global == NULL) {
        call_fail(call, "snapshot image had no representation");
        call_finish(state, call);
        return S_OK;
    }
    void *bytes = GlobalLock(global);
    if (bytes == NULL) {
        call_fail(call, "snapshot image had no representation");
        call_finish(state, call);
        return S_OK;
    }
    call->answered = 1;
    snap_answer(call, (const uint8_t *)bytes, (int32_t)length, NULL);
    GlobalUnlock(global);
    call_finish(state, call);
    return S_OK;
}

/* Answer a zero-size pane's snapshot through the dispatch FIFO (rule 6),
 * without calling `CapturePreview` at all. */
typedef struct EmptyJob {
    PaneCall *call;
} EmptyJob;

static void empty_job_run(void *ctx) {
    EmptyJob *job = (EmptyJob *)ctx;
    job->call->answered = 1;
    g_in_handler += 1;
    job->call->snap_done(job->call->ctx, NULL, 0, "snapshot image had no representation");
    g_in_handler -= 1;
    call_release(job->call);
    free(job);
}

/* `js` as a single-quoted JS string literal, so the wrapper below can hand it
 * to `(0,eval)`. Backslashes, quotes, newlines and line separators are
 * escaped; every other byte is UTF-8 and passes through (the whole wrapper is
 * converted to UTF-16 by `utf8_to_wide`). */
static char *js_quote(const char *js) {
    size_t len = strlen(js);
    char *out = malloc(len * 6 + 4);
    if (out == NULL) {
        return NULL;
    }
    size_t at = 0;
    out[at++] = '\'';
    for (size_t i = 0; i < len; i += 1) {
        unsigned char c = (unsigned char)js[i];
        if (c == '\\' || c == '\'') {
            out[at++] = '\\';
            out[at++] = (char)c;
        } else if (c == '\n') {
            out[at++] = '\\';
            out[at++] = 'n';
        } else if (c == '\r') {
            out[at++] = '\\';
            out[at++] = 'r';
        } else if (c == '\t') {
            out[at++] = '\\';
            out[at++] = 't';
        } else if (c < 0x20) {
            at += (size_t)snprintf(out + at, 8, "\\u%04X", (unsigned)c);
        } else {
            out[at++] = (char)c;
        }
    }
    out[at++] = '\'';
    out[at] = '\0';
    return out;
}

/* The eval wrapper. WebView2's `ExecuteScriptWithResult` never completes its
 * handler when the result holds a LONE surrogate (`'x\ud800y'`
 * hangs forever, while `'\ud83d\ude00'` answers), and macOS turns one into
 * U+FFFD. So the script runs under `(0,eval)` -- global scope, exactly what
 * ExecuteScriptWithResult does -- and a string result has its unpaired
 * surrogates replaced with U+FFFD before it leaves the engine. Everything
 * else (a number, an object, undefined) passes through untouched, and a
 * syntax error still throws, which is the Error reply. */
static const wchar_t k_eval_prefix[] =
    L"(()=>{const v=(0,eval)(";
static const wchar_t k_eval_suffix[] =
    L");if(typeof v!=='string')return v;let o='';for(let i=0;i<v.length;i++){const c=v.charCodeAt(i);if(c>=0xD800&&c<=0xDBFF){const n=v.charCodeAt(i+1);if(n>=0xDC00&&n<=0xDFFF){o+=v[i]+v[i+1];i++;}else{o+='\\uFFFD';}}else if(c>=0xDC00&&c<=0xDFFF){o+='\\uFFFD';}else{o+=v[i];}}return o;})()";

/* The wrapped script for `js`, malloc'd; NULL when it cannot be built. */
static wchar_t *eval_wrap(const char *js) {
    char *quoted = js_quote(js);
    if (quoted == NULL) {
        return NULL;
    }
    wchar_t *wide_quoted = utf8_to_wide(quoted);
    free(quoted);
    if (wide_quoted == NULL) {
        return NULL;
    }
    size_t units = wcslen(k_eval_prefix) + wcslen(wide_quoted) + wcslen(k_eval_suffix) + 1;
    wchar_t *source = malloc(units * sizeof(wchar_t));
    if (source != NULL) {
        wcscpy(source, k_eval_prefix);
        wcscat(source, wide_quoted);
        wcscat(source, k_eval_suffix);
    }
    free(wide_quoted);
    return source;
}

int32_t shiba_wv_child_eval(int64_t child, const char *js, void *ctx,
                            void (*done)(void *, int32_t kind, const char *text,
                                         int32_t len)) {
    ChildState *state = live_child(child, NULL, 0);
    if (state == NULL || js == NULL || done == NULL || state->webview == NULL) {
        return 0;
    }
    ICoreWebView2_21 *later = NULL;
    if (FAILED(state->webview->lpVtbl->QueryInterface(state->webview, &IID_ICoreWebView2_21,
                                                     (void **)&later)) ||
        later == NULL) {
        /* Without ICoreWebView2_21 there is no ExecuteScriptWithResult: the
         * caller is told the call never runs, and frees its closure. */
        return 0;
    }
    wchar_t *wide = eval_wrap(js);
    if (wide == NULL) {
        later->lpVtbl->Release(later);
        return 0;
    }
    PaneCall *call = calloc(1, sizeof(PaneCall));
    if (call == NULL) {
        free(wide);
        later->lpVtbl->Release(later);
        return 0;
    }
    call->child = child;
    call->ctx = ctx;
    call->eval_done = done;
    call->refs = 1; /* the pane's pending list; the handler takes a second */
    Handler *handler = handler_new_call(
        &IID_ICoreWebView2ExecuteScriptWithResultCompletedHandler, h_eval, child, call);
    if (handler == NULL) {
        free(call);
        free(wide);
        later->lpVtbl->Release(later);
        return 0;
    }
    call->refs = 2; /* the handler's reference, now that it exists */
    atomic_fetch_add(&g_pending_calls, 1);
    call->next = state->calls;
    state->calls = call;
    HRESULT hr = later->lpVtbl->ExecuteScriptWithResult(
        later, wide, (ICoreWebView2ExecuteScriptWithResultCompletedHandler *)handler);
    free(wide);
    later->lpVtbl->Release(later);
    if (FAILED(hr)) {
        /* A synchronous failure: `done` is never called, and the caller frees
         * its ctx (rule 6). The handler's reference is dropped first with
         * `call` detached, so `handler_finish` cannot answer or release it;
         * `call_finish` then drops both of the call's own references. */
        call->answered = 1;
        handler->call = NULL;
        handler->lpVtbl->Release(handler);
        call_finish(state, call);
        return 0;
    }
    handler->lpVtbl->Release(handler);
    return 1;
}

int32_t shiba_wv_child_snapshot(int64_t child, void *ctx,
                                void (*done)(void *, const uint8_t *png,
                                             int32_t len, const char *err)) {
    ChildState *state = live_child(child, NULL, 0);
    if (state == NULL || done == NULL || state->webview == NULL) {
        return 0;
    }
    PaneCall *call = calloc(1, sizeof(PaneCall));
    if (call == NULL) {
        return 0;
    }
    call->child = child;
    call->ctx = ctx;
    call->snap_done = done;
    call->refs = 1; /* the pane's pending list; the handler takes a second */
    if (state->fw <= 0.0 || state->fh <= 0.0) {
        /* No pane size: there is no image to take. Answered through the FIFO,
         * never inline in the caller (rule 6). */
        EmptyJob *job = calloc(1, sizeof(EmptyJob));
        if (job == NULL) {
            free(call);
            return 0;
        }
        job->call = call;
        atomic_fetch_add(&g_pending_calls, 1);
        if (shiba_wv_app_dispatch((int64_t)(intptr_t)&g_app, job, empty_job_run) == 0) {
            empty_job_run(job);
        }
        return 1;
    }
    if (FAILED(CreateStreamOnHGlobal(NULL, TRUE, &call->stream)) || call->stream == NULL) {
        free(call);
        return 0;
    }
    Handler *handler = handler_new_call(
        &IID_ICoreWebView2CapturePreviewCompletedHandler, h_snapshot, child, call);
    if (handler == NULL) {
        /* Not `call_free`: the pending-calls counter is incremented below, so
         * decrementing it here would drive it negative. */
        if (call->stream != NULL) {
            call->stream->lpVtbl->Release(call->stream);
            call->stream = NULL;
        }
        free(call);
        return 0;
    }
    handler->is_snapshot = 1;
    call->refs = 2; /* the handler's reference, now that it exists */
    /* The stream travels in the handler's `handle` slot, which the snapshot
     * completion reads: the handler is per-call, so this is safe. */
    handler->handle = (int64_t)(intptr_t)call->stream;
    atomic_fetch_add(&g_pending_calls, 1);
    call->next = state->calls;
    state->calls = call;
    HRESULT hr = state->webview->lpVtbl->CapturePreview(
        state->webview, COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, call->stream,
        (ICoreWebView2CapturePreviewCompletedHandler *)handler);
    if (FAILED(hr)) {
        call->answered = 1;
        handler->call = NULL;
        handler->lpVtbl->Release(handler);
        call_finish(state, call);
        return 0;
    }
    handler->lpVtbl->Release(handler);
    return 1;
}

int64_t shiba_wv_child_pending_calls(void) { return atomic_load(&g_pending_calls); }

/* SecTrust-specific (macOS): no Windows equivalent, and the tests are macOS
 * only. */
int32_t shiba_wv_child_test_challenge(const char *method, const uint8_t *host,
                                      int32_t host_len, int32_t with_trust,
                                      int32_t *calls, int64_t *disposition) {
    (void)method;
    (void)host;
    (void)host_len;
    (void)with_trust;
    (void)calls;
    (void)disposition;
    return 0;
}

double shiba_wv_child_backing_scale(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->container == NULL) {
        return 0;
    }
    UINT dpi = GetDpiForWindow(state->container);
    return dpi == 0 ? 0.0 : (double)dpi / 96.0;
}

int32_t shiba_wv_child_title(int64_t child, char *out, int32_t cap) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main()) {
        return -1;
    }
    if (state->webview == NULL) {
        return 0;
    }
    LPWSTR wide = NULL;
    if (FAILED(state->webview->lpVtbl->get_DocumentTitle(state->webview, &wide)) ||
        wide == NULL) {
        return 0;
    }
    char *text = wide_to_utf8(wide);
    CoTaskMemFree(wide);
    if (text == NULL) {
        return 0;
    }
    int32_t need = text_out(text, out, cap);
    free(text);
    return need;
}

int32_t shiba_wv_child_frame(int64_t child, double *x, double *y, double *w,
                             double *h) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || x == NULL || y == NULL || w == NULL || h == NULL) {
        return 0;
    }
    if (state->closed) {
        return 0;
    }
    if (state->detached) {
        *x = 0;
        *y = 0;
        *w = state->fw;
        *h = state->fh;
        return 1;
    }
    /* The stored DIP frame, so the round trip is exact rather than pixels
     * divided by the scale. */
    *x = state->fx;
    *y = state->fy;
    *w = state->fw;
    *h = state->fh;
    return 1;
}

int32_t shiba_wv_child_is_topmost(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || state->detached || state->container == NULL ||
        !IsWindow(state->container)) {
        return 0;
    }
    WindowState *parent = window_state(state->parent_win);
    if (parent == NULL || parent->hwnd == NULL) {
        return 0;
    }
    return GetWindow(parent->hwnd, GW_CHILD) == state->container ? 1 : 0;
}

int32_t shiba_wv_child_close_window(int64_t child) {
    ChildState *state = child_state(child);
    if (state == NULL || !on_main() || !state->detached || state->closed ||
        state->container == NULL) {
        return 0;
    }
    /* Synchronous, so the closed callback has run by the time this returns. */
    SendMessageW(state->container, WM_CLOSE, 0, 0);
    return 1;
}

/* ---- dialogs ----------------------------------------------------------- */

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
    fail(err, err_cap, "dialogs are not available on Windows yet");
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
    fail(err, err_cap, "dialogs are not available on Windows yet");
    return -1;
}
int32_t shiba_wv_dialog_message(const char *title, const char *message,
                                const char *buttons, int32_t def, char *err,
                                int32_t err_cap) {
    (void)title;
    (void)message;
    (void)buttons;
    (void)def;
    fail(err, err_cap, "dialogs are not available on Windows yet");
    return -2;
}
int32_t shiba_wv_dialog_last_answer(char *out, int32_t cap) {
    (void)out;
    (void)cap;
    return -1;
}

/* ---- pasteboard -------------------------------------------------------- */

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

/* ---- window procedures (step 4 replaces these) ------------------------- */

/* `WM_SETFOCUS` and `WM_ACTIVATE` hand the keyboard to the WebView2 view:
 * otherwise keystrokes go to the empty parent window after Alt+Tab. */
static void window_hand_focus(WindowState *state) {
    if (state != NULL && state->controller != NULL) {
        state->controller->lpVtbl->MoveFocus(state->controller,
                                            COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
}

/* Re-place every embedded pane from its stored DIP frame at the parent's new
 * DPI, and re-fit its view: a DPI change moves the physical pixels the frame
 * means. Called from the window's `WM_DPICHANGED`. */
static void panes_on_dpi_changed(WindowState *parent, int64_t parent_handle) {
    for (int32_t at = 0; at < MAX_CHILDREN; at += 1) {
        ChildState *child = atomic_load(&g_children[at]);
        if (child == NULL || child->detached || child->closed || child->parent_win != parent_handle) {
            continue;
        }
        if (child->container == NULL || !IsWindow(child->container) || parent->hwnd == NULL) {
            continue;
        }
        UINT dpi = GetDpiForWindow(parent->hwnd);
        if (dpi == 0) {
            dpi = 96;
        }
        double scale = (double)dpi / 96.0;
        SetWindowPos(child->container, HWND_TOP, (int32_t)(child->fx * scale + 0.5),
                     (int32_t)(child->fy * scale + 0.5), (int32_t)(child->fw * scale + 0.5),
                     (int32_t)(child->fh * scale + 0.5), SWP_NOACTIVATE);
        pane_fit_webview(child);
    }
}

/* A move, resize or zoom: the WebView2 view follows the client area and the
 * controller is told its parent moved (a popup-less view has no child HWND of
 * its own to follow), then the frame is captured for the persistence hook. */
static void window_moved(WindowState *state) {
    if (state == NULL || state->hwnd == NULL) {
        return;
    }
    window_fit_webview(state);
    if (state->controller != NULL) {
        state->controller->lpVtbl->NotifyParentWindowPositionChanged(state->controller);
    }
    capture_frame(state);
}

static LRESULT CALLBACK app_window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    WindowState *state = window_of_hwnd(hwnd);
    switch (message) {
    case WM_NCCREATE: {
        /* The state is handed to CreateWindowExW as the creation parameter,
         * before the first message: without this the early ones see NULL. */
        CREATESTRUCTW *create = (CREATESTRUCTW *)lparam;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)create->lpCreateParams);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    case WM_SETFOCUS:
        window_hand_focus(state);
        return 0;
    case WM_ACTIVATE:
        if (LOWORD(wparam) != WA_INACTIVE) {
            window_hand_focus(state);
        }
        return 0;
    case WM_MOVE:
    case WM_SIZE:
        window_moved(state);
        return 0;
    case WM_EXITSIZEMOVE:
        window_moved(state);
        return 0;
    case WM_DPICHANGED: {
        /* The system's suggested rect already carries the new DPI; taking it
         * is what keeps the frame the same physical size on the new monitor. */
        const RECT *suggested = (const RECT *)lparam;
        if (suggested != NULL) {
            SetWindowPos(hwnd, NULL, suggested->left, suggested->top,
                         suggested->right - suggested->left,
                         suggested->bottom - suggested->top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        window_moved(state);
        if (state != NULL) {
            int32_t slot = window_slot(state);
            panes_on_dpi_changed(state, slot >= 0 ? window_handle_of(state->id, slot) : 0);
        }
        return 0;
    }
    case WM_CLOSE:
        if (state == NULL || state->freeing) {
            DestroyWindow(hwnd);
            return 0;
        }
        if (state->veto_allow != NULL) {
            int32_t (*allow)(void *) = state->veto_allow;
            void *ctx = state->veto_ctx;
            g_in_handler += 1;
            int32_t yes = allow(ctx);
            g_in_handler -= 1;
            /* The veto may have freed the window; nothing below touches it
             * unless the answer was yes and it is still ours. */
            if (yes == 0) {
                return 0;
            }
            if (window_of_hwnd(hwnd) == NULL) {
                return 0;
            }
            state = window_of_hwnd(hwnd);
            if (state == NULL || state->freeing) {
                DestroyWindow(hwnd);
                return 0;
            }
        }
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY: {
        if (state == NULL) {
            return 0;
        }
        if (!state->freeing) {
            capture_frame(state);
            state->closed = 1;
            if (state->controller != NULL) {
                state->controller->lpVtbl->Close(state->controller);
            }
            if (state->close_run != NULL) {
                void (*closed)(void *) = state->close_run;
                void *ctx = state->close_ctx;
                /* The close callback may drop the `Window`, which frees
                 * `state`: re-look-up before touching it again (rule 5). Only
                 * clear `hwnd` on the SAME window: a callback that created a
                 * new window may have been handed the same HWND value. */
                g_in_handler += 1;
                closed(ctx);
                g_in_handler -= 1;
                WindowState *again = window_of_hwnd(hwnd);
                if (again == state) {
                    again->hwnd = NULL;
                }
                return 0;
            }
        }
        state->hwnd = NULL;
        return 0;
    }
    default:
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
}

#endif /* _WIN32 */