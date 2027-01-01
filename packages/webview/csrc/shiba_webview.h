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
#ifndef SHIBA_WEBVIEW_H
#define SHIBA_WEBVIEW_H

#include <stddef.h>
#include <stdint.h>

/* ---- application ------------------------------------------------------- */

/* The process's NSApplication, made Regular so it shows a Dock icon and takes
 * keyboard focus. `name` titles the application menu. Returns a handle, or 0
 * with `err` filled. A second call returns the same handle. */
int64_t shiba_wv_app_new(const char *name, char *err, int32_t err_cap);

/* Install the application menu: the app submenu with Quit (Cmd+Q, which routes
 * through the item's terminate: action), and Edit with Undo, Redo, a
 * separator, Cut, Copy, Paste and Select All. The Edit items are load-bearing:
 * Cmd+C/V dispatch through them into the responder chain, which is how a
 * terminal pane's hidden textarea sees a copy. */
void shiba_wv_app_menu_edit_quit(int64_t app);

/* The custom-menu handler: `run(ctx, id)` gets a clicked custom item's id.
 * One per process (AppKit has one menu bar), installed by
 * `shiba_wv_app_set_menu_handler`; the C side keeps a retained target object
 * whose action forwards here, so a menu built before the handler is set still
 * delivers once it is. Neither call needs the main thread for the handler
 * slot itself, but building the menu does (see below). */
void shiba_wv_app_set_menu_handler(int64_t app, void *ctx,
                                   void (*run)(void *, const char *));

/* Build and install a custom main menu from a line spec the shiba side
 * encodes (see `menu` in lib.shiba): one submenu per line, tab-separated
 * entries, each `s` (separator), `p<code>` (predefined, 0 About, 1 Undo,
 * 2 Redo, 3 Cut, 4 Copy, 5 Paste, 6 SelectAll, 7 Minimize, 8 Zoom, 9 Close,
 * 10 Quit; C owns the title, action and key) or
 * `c<id>|<title>|<key>|<modifier mask>|<enabled>` for a custom item whose
 * click reaches the handler above. Predefined items get a nil target, so
 * their action walks the responder chain; custom items target the retained
 * handler object and carry their id as the representedObject. `<key>` is one
 * character or `F1`..`F12`, or empty for no accelerator at all (the mask is
 * then ignored). On Linux every window shows a bar of its own, and Cmd in the
 * mask is the Ctrl key. Main thread only. Returns 1 when installed, 0
 * with `err` filled and the previous menu left in place. */
int32_t shiba_wv_app_set_menu(int64_t app, const char *spec, char *err,
                              int32_t err_cap);

/* Test-only probe of the installed main menu: `*count` the top-level item
 * count, `title` the title of the item at `index` (cut to `cap`). 1 when
 * asked, 0 when `index` is out of range, -1 off the main thread or with no
 * menu. */
int32_t shiba_wv_app_menu_probe(int64_t app, int32_t *count, char *title,
                                int32_t index, int32_t cap);

/* 1 when the caller runs on the main thread (pthread_main_np), else 0. */
int32_t shiba_wv_is_main_thread(void);

/* Run the application loop. Blocks the main thread until `shiba_wv_app_quit`,
 * and only a main-thread call returns. Jobs still queued when the loop exits
 * run before it returns: the queue is drained once, after the last turn. */
void shiba_wv_app_run(int64_t app);

/* Stop the run loop, so `shiba_wv_app_run` returns. Safe from any thread. */
void shiba_wv_app_quit(int64_t app);

/* Run `run(ctx)` on the main thread. Safe from any thread; the call is queued,
 * so it runs on the next turn of the main run loop, which only
 * `shiba_wv_app_run` drives.
 *
 * Returns 1 when the job was queued and will run -- including a job the loop's
 * last turn queues, which the drain after `run` picks up -- and 0 when it never
 * will (the loop has returned), so the caller frees its closure instead of
 * leaking it. */
int32_t shiba_wv_app_dispatch(int64_t app, void *ctx, void (*run)(void *));

/* ---- window ------------------------------------------------------------ */

/* UNITS (Windows). A window frame -- `shiba_wv_screens`,
 * `shiba_wv_window_frame`, `shiba_wv_window_set_frame`,
 * `shiba_wv_window_last_frame` and the frame-changed callback -- is in
 * PHYSICAL PIXELS of the virtual screen, with a top-left origin. A size a caller gives as a
 * default (`shiba_wv_window_new`'s width and height, which is the CONTENT
 * size) or a pane's frame (`shiba_wv_child_new`, `shiba_wv_child_set_frame`,
 * `shiba_wv_child_frame`) is in DIPs, scaled by `GetDpiForWindow(hwnd) / 96.0`.
 * macOS reports points for both. Do not read window frames as CSS px.
 */

/* A titled, closable, resizable window of `width` by `height` with a WKWebView
 * filling it, ordered front. Returns the handle, or 0 with `err` filled. */
int64_t shiba_wv_window_new(int64_t app, const char *title, int32_t width,
                            int32_t height, char *err, int32_t err_cap);

/* ---- the program's own schemes ------------------------------------------ */

/* The URL schemes this program answers itself, separated by ' ': lower-case
 * names that the engine does not already handle. Once per process, before the
 * first window, since WebKit fixes them when a view is made. 1, or 0 with `err`
 * filled. Main thread only. */
int32_t shiba_wv_app_schemes(int64_t app, const char *schemes, char *err,
                             int32_t err_cap);

/* Like `shiba_wv_window_new`, for a page of the program's own. `init_script`
 * runs before the scripts of every page in the main frame, a foreign one too;
 * NULL for none.
 *
 * `body_origin` is the one origin whose requests' bodies are read, such as
 * "app://localhost"; NULL or "" for none. A request with another origin, or
 * without one, gets to `on_request` with no body.
 *
 * `on_request` gets each request for one of the program's schemes, on the main
 * thread. `headers` is a "name: value\n" line for each, the names in lower
 * case. `origin` among them is the asking page's, set by the engine: a page
 * cannot choose it, but a FOREIGN page can send a request without one, as the
 * program's own page does to its own origin. A foreign page cannot read the
 * answer unless a CORS header allows it, but what the program did is done: act
 * only on the exact `origin` of its own page, on a scheme other than the
 * page's. The pointers live until the callback returns;
 * `request` until it is answered, or its page or window is gone.
 *
 * A body is read only when `origin` is exactly `body_origin`; for any other, for
 * none, and for a `body_origin` of NULL or "", `body_len` is 0 and `body` may be
 * NULL. A body over 64 MiB is answered with 413 and never gets here. One made of
 * a Blob or a File is empty on macOS, and crashes WebKitGTK (seen with 2.54):
 * have the page send text or an ArrayBuffer. */
int64_t shiba_wv_window_new_own(int64_t app, const char *title, int32_t width,
                                int32_t height, const char *init_script,
                                const char *body_origin, void *ctx,
                                void (*on_request)(void *ctx, int64_t request,
                                                   const char *method,
                                                   const char *url,
                                                   const char *headers,
                                                   const uint8_t *body,
                                                   size_t body_len),
                                char *err, int32_t err_cap);

/* Answer `request`, from any thread. The bytes are copied before this returns
 * and sent on the main thread. `headers` as above, each name once; NULL for
 * none. 1 when
 * accepted, which is not yet delivered: the page may go first. 0 when it was
 * answered already, is gone, `status` is not in 200..599, or the application's
 * loop has ended. */
int32_t shiba_wv_request_answer(int64_t request, int32_t status,
                                const char *headers, const uint8_t *body,
                                size_t body_len);

/* Requests not answered yet, for tests. */
int64_t shiba_wv_request_pending(void);

/* Run `js` in the window's main frame, as `shiba_wv_child_eval` does in a
 * pane's. On Linux the text of kind 2 is the value's JavaScript string. */
int32_t shiba_wv_window_eval(int64_t win, const char *js, void *ctx,
                             void (*done)(void *, int32_t kind, const char *text,
                                          int32_t len));

/* Load `url`, which may be any scheme WKWebView accepts (http, https, file,
 * about). A caller with inline HTML uses `shiba_wv_window_load_html`.
 *
 * Returns 0, or -1 with `err` filled: a window the user has closed, one
 * `shiba_wv_window_free` has taken, and a call from a thread that is not the
 * main one are all refused rather than ignored. */
int32_t shiba_wv_window_navigate(int64_t win, const char *url, char *err,
                                 int32_t err_cap);

/* Show `html` as the page, with `base` as its base URL ("" for none). */
void shiba_wv_window_load_html(int64_t win, const char *html, const char *base);

/* Ask `allow(ctx, url)` before every main-frame navigation: a non-zero answer
 * proceeds, 0 cancels. A subframe navigation asks only on
 * Linux, where WebKitGTK does not say which frame it is for. */
void shiba_wv_window_set_navigation(int64_t win, void *ctx,
                                    int32_t (*allow)(void *, const char *));

/* Hand `open(ctx, url)` the URL of a `window.open` or `target=_blank`
 * navigation. This window never opens a second WebView; the callback decides. */
void shiba_wv_window_set_new_window(int64_t win, void *ctx,
                                    void (*open)(void *, const char *));

/* Hand `event(ctx, bytes, len)` a file drag over the web view, in the encoding
 * `shiba_wv_drop_encode` writes. On Windows the drop comes from an injected
 * page script posting the dropped `File` objects (`chrome.webview
 * .postMessageWithAdditionalObjects`) and the host reading
 * `ICoreWebView2File::get_Path`: an Enter therefore carries ZERO paths
 * (`dataTransfer.files` is empty until the drop). The decoder accepts that;
 * `Over` follows, and a page can highlight from its own DOM dragenter. */
void shiba_wv_window_set_drop(int64_t win, void *ctx,
                              void (*event)(void *, const uint8_t *, int32_t));

/* Run `closed(ctx)` when the user closes the window. */
void shiba_wv_window_set_close(int64_t win, void *ctx, void (*closed)(void *));

/* Ask `allow(ctx)` in `windowShouldClose:` before the window closes: 0 keeps
 * it open (no close callback, no frame capture), non-zero lets it close. It
 * covers the close button and `shiba_wv_window_close` alike (that call sends
 * `performClose:`, the only path AppKit asks on); freeing the window never
 * asks. One veto per window, replacing any earlier one. */
void shiba_wv_window_set_close_veto(int64_t win, void *ctx,
                                    int32_t (*allow)(void *));

/* Retitle the window. 0, or -1 with `err` filled: a closed window, a NULL
 * title, or a call off the main thread. */
int32_t shiba_wv_window_set_title(int64_t win, const char *title, char *err,
                                  int32_t err_cap);

/* Unminimize, order front and activate the application. Returns 1 when it ran,
 * 0 when the window is closed or this is not the main thread. */
int32_t shiba_wv_window_focus(int64_t win);

/* Take the window off the screen; it stays open, and `focus` shows it again.
 * Returns 1 when it ran, 0 when the window is closed or this is not the main
 * thread. */
int32_t shiba_wv_window_hide(int64_t win);

/* The window's frame in screen coordinates, and its size. Returns 1 when the
 * pointers were filled, 0 when the window is closed (they are left alone). */
int32_t shiba_wv_window_frame(int64_t win, int32_t *x, int32_t *y, int32_t *width,
                              int32_t *height);

/* The window's content size in DIPs (macOS: points, the content view's bounds;
 * Windows: the client rect divided by the window's DPI scale). Returns 1 when
 * the pointers were filled, 0 when the window is closed. */
int32_t shiba_wv_window_content_size(int64_t win, int32_t *width, int32_t *height);

/* Move and resize the window. */
void shiba_wv_window_set_frame(int64_t win, int32_t x, int32_t y, int32_t width,
                               int32_t height);

/* Whether the window is zoomed (what the green button does). */
int32_t shiba_wv_window_is_maximized(int64_t win);

/* The last frame and zoomed state captured while the window was live: every
 * move, resize and zoom updates it, and closing captures one final time
 * before the window is marked closed. `shiba_wv_window_frame` refuses a
 * closed window, so a caller persisting a frame after its run loop ends
 * (the usual close-button exit) reads it here instead. Same fill contract
 * as `shiba_wv_window_frame`, plus `maximized` (1 zoomed, 0 not); 0 when the
 * handle names no window at all. */
int32_t shiba_wv_window_last_frame(int64_t win, int32_t *x, int32_t *y,
                                   int32_t *width, int32_t *height,
                                   int32_t *maximized);

/* Zoom the window (what the green button does) when `maximized` is 1 and it
 * is not already zoomed, or unzoom when 0 and it is zoomed; a call already in
 * the wanted state does nothing, so restoring a saved state is idempotent.
 * No-op for a closed window or off the main thread. */
void shiba_wv_window_set_maximized(int64_t win, int32_t maximized);

/* Run `changed(ctx, x, y, width, height, maximized)` on the main thread when
 * the window moves, resizes or zooms, once with the current frame as soon as
 * the hook is set, and once more with the final frame as it closes. A caller
 * persisting window geometry hooks this so a kill does not lose the last
 * move -- not even the creation frame, before any move. */
void shiba_wv_window_set_frame_changed(int64_t win, void *ctx,
                                       void (*changed)(void *, int32_t, int32_t,
                                                       int32_t, int32_t,
                                                       int32_t));

/* Every screen's visible frame (`visibleFrame`: the frame minus the menu bar
 * and Dock), as x, y, width, height groups written into `out`, which holds
 * `cap` int32s. Returns how many groups were written, so a caller with a
 * buffer for a few screens gets a prefix, never a cut-off group. 0 off the
 * main thread when there is no window server to ask. */
int32_t shiba_wv_screens(int32_t *out, int32_t cap);

/* Close the window the way its close button does (`performClose:`), so a
 * veto registered with `shiba_wv_window_set_close_veto` is asked; a refused
 * close leaves the window open and runs no close callback. Without a veto
 * this is exactly a user close. */
void shiba_wv_window_close(int64_t win);

/* Emit one synthetic Over event at `(x, y)` through the same path a real drag
 * takes, and return 1 when the web view's delegate ivar is wired (so a real drag
 * would reach the callback too), 0 when it is not. A smoke test uses it: AppKit's
 * drag manager cannot be driven from a test, but a web view whose ivar is zero
 * is exactly the bug this catches. */
int32_t shiba_wv_window_drop_probe(int64_t win, int32_t x, int32_t y);

/* Return 1 when the web view's `UIDelegate` slot holds the class that carries
 * `createWebViewWithConfiguration:`, with this window's state in its ivar -- the
 * slot WebKit actually consults for a `window.open` or `target=_blank`. A smoke
 * test uses it: a real popup needs a user gesture the test cannot give. */
int32_t shiba_wv_window_new_window_probe(int64_t win);

/* Return 1 when the window's web view is shown to the user: on Windows the
 * WebView2 controller's IsVisible (a controller made on a hidden parent starts
 * invisible, and the window then paints blank white over a loaded page); on
 * macOS the window is visible and the web view not hidden. */
int32_t shiba_wv_window_visible_probe(int64_t win);

/* Free the window's state, and poison the handle: it names no window after
 * this, so a later call on it answers an error rather than reaching whatever
 * window the allocator put at the same address. Returns 1 when it ran, 0 when
 * it did not (this is not the main thread), in which case the state is still
 * live and the caller must keep its closures alive with it. */
int32_t shiba_wv_window_free(int64_t win);

/* ---- child web view ---------------------------------------------------- */

/* A WKWebView for the browser pane. parent_win != 0: a subview of that window's
 * content view, above every other subview, at (x, y, w, h) in content
 * coordinates with a TOP-LEFT origin. parent_win == 0, or an embed WebKit
 * refused: a separate titled, closable, resizable window of w x h holding only
 * the pane ("detached"); hidden != 0 keeps that window ordered out (tests,
 * the replay). init_script, store_id (16 bytes or NULL) and ephemeral are described
 * with `ChildOptions` in lib.shiba.
 *
 * The pane has its own navigation delegate with no policy method, so the app
 * window's navigation guard never sees it, and its UI delegate answers nil to
 * every popup. Returns a handle, or 0 with `err` filled: a stale parent, a
 * frame that is not finite and non-negative, and a call off the main thread
 * are refused. */
int64_t shiba_wv_child_new(int64_t app, int64_t parent_win, double x, double y,
                           double w, double h, const char *init_script,
                           const uint8_t *store_id, int32_t ephemeral,
                           int32_t hidden, char *err, int32_t err_cap);

/* 1 detached, 0 embedded, -1 a bad handle or a call off the main thread. */
int32_t shiba_wv_child_is_detached(int64_t child);

/* Embedded: move and size the pane (top-left content coordinates). Detached:
 * the window's content size only. 0, or -1 for a bad handle, a closed detached
 * window, an embedded pane whose window is closed or freed, a bad frame or a
 * call off the main thread. A handle carries a generation, so a freed one never
 * names a later pane. */
int32_t shiba_wv_child_set_frame(int64_t child, double x, double y, double w,
                                 double h);

/* setHidden: on an embedded pane; a detached one ignores it. */
void shiba_wv_child_set_visible(int64_t child, int32_t visible);

/* Run `closed(ctx)` when the user closes a detached pane's window. */
void shiba_wv_child_set_closed(int64_t child, void *ctx, void (*closed)(void *));

/* 1 when the pane's UIDelegate slot holds the pane class and its
 * createWebViewWithConfiguration: answers nil (a denied popup), else 0. */
int32_t shiba_wv_child_new_window_probe(int64_t child);

/* removeFromSuperview (embedded) or close the detached window, release
 * everything the pane owns, and poison the handle. 1 when it ran, 0 off the
 * main thread (the pane is still live, so its closures must be kept), -1 for a
 * handle that names no pane. */
int32_t shiba_wv_child_free(int64_t child);

/* Load `url` in the pane. 0, or -1 with `err` filled: a bad handle, a closed
 * detached window, text `NSURL` does not parse or that has no scheme ("not a
 * valid URL"), or a call off the main thread. A `file:` URL loads through
 * loadFileURL:allowingReadAccessToURL: with the URL itself as the grant
 * (WebKit widens it to the file's directory and below; wry's
 * plain loadRequest: is wider). */
int32_t shiba_wv_child_navigate(int64_t child, const char *url, char *err,
                                int32_t err_cap);

/* Reload the current page. 0, or -1 with `err` filled (bad handle, closed,
 * off the main thread). */
int32_t shiba_wv_child_reload(int64_t child, char *err, int32_t err_cap);

/* The pane's live URL (`[[pane URL] absoluteString]`, so it follows
 * pushState), written NUL-terminated into `out` and cut to `cap`. Returns the
 * bytes the whole text needs including the NUL (larger than `cap` means it was
 * cut), 0 when there is no URL yet, -1 for a bad handle or a call off the main
 * thread. `out` may be NULL to ask the size alone. */
int32_t shiba_wv_child_url(int64_t child, char *out, int32_t cap);

/* Run `event(ctx, phase)` on the main thread for each main-frame load:
 * phase 1 when the navigation commits (didCommitNavigation:), 2 when it
 * finishes (didFinishNavigation:). A failed load fires neither, as in wry. */
void shiba_wv_child_set_load(int64_t child, void *ctx,
                             void (*event)(void *, int32_t phase));

/* Run `js` in the pane's main frame (evaluateJavaScript:completionHandler:)
 * and call `done(ctx, kind, text, len)` exactly once, on the main thread, once
 * WebKit answers or releases the handler. A script that never returns never
 * calls back, even after the pane is freed (the host must time out).
 * kind: 0 nil or NSNull (text NULL), 1 NSString (its UTF-8), 2 any other
 * object (its -description; never NSJSONSerialization, which raises on a
 * NaN), 3 an error: the NSError's localizedDescription, "the browser pane is
 * not open" when the pane was freed first, or "the browser pane went away
 * before the call finished" when WebKit released the handler unrun. `text`
 * has `len` bytes (a U+0000 survives; a lone surrogate becomes U+FFFD) and
 * lives until `done` returns.
 * 1 when queued; 0 when `done` will never run (bad handle, closed pane, NULL
 * or non-UTF-8 js, off the main thread): then the caller frees `ctx`. */
int32_t shiba_wv_child_eval(int64_t child, const char *js, void *ctx,
                            void (*done)(void *, int32_t kind, const char *text,
                                         int32_t len));

/* Snapshot the pane's visible bounds (takeSnapshotWithConfiguration:nil) as a
 * PNG: `done(ctx, png, len, NULL)`, or `done(ctx, NULL, 0, err)` with Rust's
 * texts ("snapshot failed: <why>", "snapshot returned neither an image nor an
 * error", ...) or eval's two pane-gone texts. The bytes live until `done`
 * returns. Same exactly-once (with eval's caveat) and queued/0 contract. */
int32_t shiba_wv_child_snapshot(int64_t child, void *ctx,
                                void (*done)(void *, const uint8_t *png,
                                             int32_t len, const char *err));

/* Test-only. Eval and snapshot records not yet freed; each is freed when
 * WebKit releases its completion block. */
int64_t shiba_wv_child_pending_calls(void);

/* 1 when `host` is exactly `127.0.0.1`, `localhost`, `::1` or `[::1]`, else 0
 * (NULL too): never a prefix or suffix match. Pure; the pane's TLS challenge
 * method uses it. The pane trusts a self-signed server only for a ServerTrust
 * challenge on such a host; every other challenge gets default handling. */
int32_t shiba_wv_is_loopback_host(const char *host);

/* Test-only. Hand the pane's challenge method a made-up ServerTrust-or-other
 * challenge (`method` is the authentication method's string) on `host`
 * (`host_len` bytes, so a U+0000 survives). `with_trust` 1 gives the space a
 * real SecTrust (a self-signed certificate), 0 gives it none. Sets
 * `*calls` (handler calls) and `*disposition` (its first argument). 1 on
 * success, 0 when the objects could not be built. */
int32_t shiba_wv_child_test_challenge(const char *method, const uint8_t *host,
                                      int32_t host_len, int32_t with_trust,
                                      int32_t *calls, int64_t *disposition);

/* Test-only. The backing scale of the pane's window, 0 with no window. */
double shiba_wv_child_backing_scale(int64_t child);

/* Test-only. Which data store the pane got: 0 the default store, 1 its own
 * (macOS 14+ `dataStoreForIdentifier:`), 2 a non-persistent one; -1 for a bad
 * handle or a call off the main thread. */
int32_t shiba_wv_child_store_kind(int64_t child);

/* Test-only. The page's title (`[pane title]`), same size contract as
 * `shiba_wv_child_url`. */
int32_t shiba_wv_child_title(int64_t child, char *out, int32_t cap);

/* ---- dialogs -------------------------------------------------- */

/* Run an open panel and answer its choice. `title`, `directory` and
 * `extensions` (comma-separated, "" for none) may be NULL. Returns 1 with the
 * chosen paths written newline-separated into `out` (needs `cap` bytes
 * including the NUL; a larger needed length means it was cut), 0 with `out`
 * empty on cancel, -1 with `err` filled. Modal: blocks in a nested run loop,
 * main thread only. Enter confirms. The answer is retained; a later
 * `shiba_wv_dialog_last_answer` re-encodes it without showing a panel again.
 * The retained copy is the FULL answer, built from the panel's URLs: each
 * encode attempt copies from it, so a grown retry answers the whole text,
 * never the first buffer's cut copy. Extensions become UTContentTypes via `setAllowedContentTypes:` (the modern
 * spelling of the deprecated `setAllowedFileTypes:`). */
int32_t shiba_wv_dialog_open(const char *title, const char *directory,
                             int32_t can_files, int32_t can_dirs,
                             int32_t multiple, const char *extensions,
                             char *out, int32_t cap, char *err, int32_t err_cap);

/* Run a save panel. Same answer contract; `default_name` pre-fills the name
 * field ("" for none), `directory` sets the starting folder. */
int32_t shiba_wv_dialog_save(const char *title, const char *directory,
                             const char *default_name, char *out, int32_t cap,
                             char *err, int32_t err_cap);

/* Write the last open/save panel's retained answer into `out` (cut to
 * `cap`), without running a panel again. Same size contract as the dialog
 * calls: the needed length including the NUL, 0 for a cancel. -1 off the
 * main thread. */
int32_t shiba_wv_dialog_last_answer(char *out, int32_t cap);

/* Run an alert with `buttons` (newline-separated labels) and `def` the index
 * of the default button (Enter presses it). Returns the pressed index, -1 on
 * cancel (only when no button is default), -2 with `err` filled (off the main
 * thread, or no buttons). `def` is honoured: that button gets the "\r"
 * key equivalent NSAlert treats as its default, so Enter presses it and
 * every other button gets "". `def` -1 means no button is default.
 */
int32_t shiba_wv_dialog_message(const char *title, const char *message,
                                const char *buttons, int32_t def, char *err,
                                int32_t err_cap);

/* ---- pasteboard ----------------------------------------------- */

/* The general pasteboard's new-style string (public.utf8-plain-text), written
 * NUL-terminated into `out` and cut to `cap`. Same size contract as
 * `shiba_wv_child_url`: the bytes the whole text needs including the NUL,
 * 0 when there is none. Any-thread safe: pasteboard access is thread-safe
 * and does not need the main thread. */
int32_t shiba_wv_pasteboard_read_text(char *out, int32_t cap);

/* Replace the general pasteboard's contents with `text` (other types are
 * dropped). 0, or -1 for NULL text. Any-thread safe. */
int32_t shiba_wv_pasteboard_write_text(const char *text);

/* The general pasteboard's image as PNG bytes into `out` (cut to `cap`): the
 * length the whole PNG needs, 0 when there is no image. Tries public.png,
 * then public.tiff through NSBitmapImageRep. Any-thread safe, like the text
 * read. */
int32_t shiba_wv_pasteboard_read_png(uint8_t *out, int32_t cap);

/* Replace the general pasteboard's contents with the image `png` decodes to
 * (other types are dropped). 1 when a readable image was stored and verified
 * by reading it back non-empty: the PNG bytes themselves when they survive,
 * else the TIFF representation (which reads back re-encoded as PNG, so it is
 * an honest success, not a silent lossy path). 0 when nothing readable was
 * stored. Any-thread safe, like the text calls. */
int32_t shiba_wv_pasteboard_write_png(const uint8_t *png, int32_t len);

/* Test-only. Replace the general pasteboard's contents with only a
 * public.tiff representation of `tiff` (no public.png), so a read exercises
 * the TIFF-to-PNG fallback. 1, or 0 when the bytes are not an image. */
int32_t shiba_wv_pasteboard_write_tiff(const uint8_t *tiff, int32_t len);

/* Test-only. The pane's frame in top-left content coordinates (detached: its
 * window's content rect at 0, 0). 1 when filled, 0 otherwise. */
int32_t shiba_wv_child_frame(int64_t child, double *x, double *y, double *w,
                             double *h);

/* Test-only. 1 when an embedded pane is its superview's last (topmost)
 * subview. */
int32_t shiba_wv_child_is_topmost(int64_t child);

/* Test-only. Close a detached pane's window the way its close button does, so
 * the closed callback runs. 1 when it ran. */
int32_t shiba_wv_child_close_window(int64_t child);

/* Test-only. Take the window's content view away, the case a pane must answer
 * by opening detached. 1 when it ran. */
int32_t shiba_wv_window_clear_content(int64_t win);

/* ---- drag and drop ----------------------------------------------------- */

/* The event kinds a drop payload starts with: the kind's own letter, so a
 * payload read by hand is legible. */
#define SHIBA_WV_DROP_ENTER 101 /* 'e' */
#define SHIBA_WV_DROP_OVER 111  /* 'o' */
#define SHIBA_WV_DROP_DROP 100  /* 'd' */
#define SHIBA_WV_DROP_LEAVE 108 /* 'l' */

/* A drag event's bytes, which `shiba_wv_window_set_drop` hands over and
 * `webview::drop::decode` reads:
 *
 *   kind        u8, one of the four above
 *   [paths]     Enter and Drop only: u32 count, then per path a u32 byte
 *               length and that many UTF-8 bytes
 *   [x, y]      Enter, Over and Drop: i32 each, from the web view's top-left
 *               corner
 *
 * Every number is little-endian. The encoding is fixed here rather than
 * inherited from AppKit so that the decoder is a pure function a test can
 * drive with no window and no display. */
size_t shiba_wv_drop_encoded_len(int32_t kind, const char *const *paths,
                                int32_t count);
size_t shiba_wv_drop_encode(int32_t kind, const char *const *paths, int32_t count,
                            int32_t x, int32_t y, uint8_t *out, size_t cap);

#endif
