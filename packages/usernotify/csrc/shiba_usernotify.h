/* macOS user notifications, for `packages/usernotify`.
 *
 * The Objective-C side is written in plain C over the runtime
 * (`objc/runtime.h`, `objc/message.h`) as in `packages/webview`, so a program
 * that uses this package needs no `.m` compilation: the driver compiles `.c`
 * sources and nothing else, and links `-framework UserNotifications` for an
 * Apple target (see `build.shiba`).
 *
 * Every fallible call returns a status and fills `err`/`err_cap` with a
 * NUL-terminated message on failure. Status:
 *   0 ok
 *   1 unavailable -- no bundle, or no centre: `currentNotificationCenter`
 *     *throws* in an unbundled process, so availability is decided from
 *     `[[NSBundle mainBundle] bundleIdentifier]` before the centre is ever
 *     touched, and an unbundled caller gets this instead of an exception
 *   2 not authorized -- the user denied authorization, or has not granted it
 *   3 other -- an `NSError` from the centre, or a bad argument
 *
 * A response callback is a plain C function pointer plus an opaque context,
 * so the shiba layer keeps its closure on its own side of the boundary. The
 * context is passed back unchanged and is never dereferenced here.
 *
 * The packed response payload `shiba_un_response_encode` writes, and
 * `decode_response` in `src/lib.shiba` reads:
 *
 *   identifier       u32 byte length, then that many UTF-8 bytes
 *   action           u32 byte length, then that many UTF-8 bytes
 *   user_text flag   u8: 1 a text response carried text, 2 a text-input
 *                    submission whose text is nil, 0 no text
 *   [user_text]      present iff the flag is 1: u32 length, then UTF-8 bytes
 *
 * Every number is little-endian, so the decoder is a pure function a test can
 * drive with no bundle and no notification centre.
 */
#ifndef SHIBA_USERNOTIFY_H
#define SHIBA_USERNOTIFY_H

#include <stddef.h>
#include <stdint.h>

/* Statuses every fallible call returns; 0 is ok. */
#define SHIBA_UN_OK 0
#define SHIBA_UN_UNAVAILABLE 1
#define SHIBA_UN_NOT_AUTHORIZED 2
#define SHIBA_UN_OTHER 3

/* Authorization statuses, as `UNAuthorizationStatus` spells them (0 not
 * determined, 1 denied, 2 authorized, 3 provisional). -1 on failure, -2
 * when unavailable (no bundle), so the caller classifies on the code. */
#define SHIBA_UN_AUTH_NOT_DETERMINED 0
#define SHIBA_UN_AUTH_DENIED 1
#define SHIBA_UN_AUTH_AUTHORIZED 2
#define SHIBA_UN_AUTH_PROVISIONAL 3
#define SHIBA_UN_AUTH_UNAVAILABLE (-2)

/* The two system action identifiers the centre itself answers with:
 * `UNNotificationDefaultActionIdentifier` (the user opened the app from the
 * notification) and `UNNotificationDismissActionIdentifier` (the user
 * dismissed it). `csrc/shiba_usernotify.c` reads the live constants and this
 * header spells them so a caller can compare without touching the centre. */
#define SHIBA_UN_DEFAULT_ACTION "com.apple.UNNotificationDefaultActionIdentifier"
#define SHIBA_UN_DISMISS_ACTION "com.apple.UNNotificationDismissActionIdentifier"

/* Whether this process may talk to the centre at all: a bundle with a
 * non-empty identifier. `currentNotificationCenter` throws without one, so
 * this is asked before anything else, on every call. */
int32_t shiba_un_available(void);

/* Ask Alert|Sound authorization, synchronously. Returns SHIBA_UN_OK and sets
 * `*granted` when the system answered, or a failure status with `err` set.
 * A denial the user has already made answers ok with `*granted` 0. */
int32_t shiba_un_request_authorization(int32_t *granted, char *err, int32_t err_cap);

/* The current authorization status (see the SHIBA_UN_AUTH_* values). -1 with
 * `err` set on failure, SHIBA_UN_AUTH_UNAVAILABLE (-2) with `err` set when
 * there is no bundle to ask. */
int32_t shiba_un_authorization_status(char *err, int32_t err_cap);

/* Replace the centre's categories. `count` is the number of rows in the flat
 * table `specs` (not a category count): per category identifier, action count, then that many actions, each
 * identifier, title, text-input flag, button title, placeholder. A
 * text-input action (flag 1) is built with
 * `UNTextInputNotificationAction`'s button title and placeholder; the others
 * carry no options. `specs` is the table `encode_categories` in `src/lib.shiba`
 * writes; NULL strings past the end of a row are not read. */
int32_t shiba_un_set_categories(const char *const *specs, int32_t count, char *err,
                                int32_t err_cap);

/* 1 when an action of the kind `text_input` names builds (no bundle needed). */
int32_t shiba_un_probe_action(int32_t text_input);

/* Schedule `identifier` with no trigger: an immediate notification whose
 * content carries `title`, `body`, `category` (NULL for none) and `sound`
 * (1 asks for the default sound). An existing pending request with the same
 * identifier is replaced, as the centre does. SHIBA_UN_NOT_AUTHORIZED when
 * the user has not authorized this app. */
int32_t shiba_un_add(const char *identifier, const char *title, const char *body,
                     const char *category, int32_t sound, char *err, int32_t err_cap);

/* Remove the pending request / delivered notification named `identifier`. */
int32_t shiba_un_remove_pending(const char *identifier, char *err, int32_t err_cap);
int32_t shiba_un_remove_delivered(const char *identifier, char *err, int32_t err_cap);

/* Install the response delegate, once. `respond(ctx, bytes, len)` runs for
 * every notification response, with a payload `shiba_un_response_encode`
 * writes; a foreground notification is presented with Banner|Sound|List
 * (Alert is deprecated since macOS 11). Returns
 * 1 when the delegate was installed (or was already installed, keeping its
 * first closure), 0 when there is no bundle to install it for -- the caller
 * then keeps its closure for a later call. Safe from any thread: installs
 * are serialised here and the delegate class is made once (`pthread_once`). */
int32_t shiba_un_set_response(void *ctx,
                              void (*respond)(void *, const uint8_t *, int32_t));

/* Whether a response delegate is installed. */
int32_t shiba_un_has_response(void);

/* ---- the response payload ---------------------------------------------- */

/* The length of the payload for the three strings, `has_text` saying whether
 * `user_text` is carried (NULL with `has_text` 0 is an empty payload member,
 * never read). */
size_t shiba_un_response_encoded_len(const char *identifier, const char *action,
                                     const char *user_text, int32_t has_text);

/* Write the payload into `out` (which holds `cap` bytes); returns the bytes
 * written, or 0 when `out` is NULL or too small. */
size_t shiba_un_response_encode(const char *identifier, const char *action,
                                const char *user_text, int32_t has_text, uint8_t *out,
                                size_t cap);

#endif
