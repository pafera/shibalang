/* macOS user notifications for `packages/usernotify`.
 *
 * Plain C over the Objective-C runtime, as `packages/webview/csrc` does, so a
 * program using this package compiles no `.m` file. Apple's own
 * `+[UNUserNotificationCenter currentNotificationCenter]` *throws*
 * NSInternalInconsistencyException in a process with no bundle to name, so
 * every entry point asks `[[NSBundle mainBundle] bundleIdentifier]` first and
 * answers SHIBA_UN_UNAVAILABLE instead of touching the centre. A bare test
 * binary therefore gets an `Err` from every call and never crashes.
 *
 * Completion handlers are Clang Block ABI literals built by hand (no
 * `-fblocks`), the same shape `shiba_webview.c` builds for WebKit: a
 * stack-shaped literal with copy/dispose helpers and a signature, made a heap
 * block by `_Block_copy`. The block captures one small record; the centre
 * releases the block when it is done, and dispose frees the record, so a
 * completion the system never calls still leaves nothing behind.
 */
#include "shiba_usernotify.h"

/* `src/lib.shiba` calls nothing here on another system. */
#ifdef __APPLE__

#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <objc/message.h>
#include <objc/runtime.h>

/* ---- the runtime, typed ---------------------------------------------- */

static id cls(const char *name) { return (id)objc_getClass(name); }
static SEL sel(const char *name) { return sel_registerName(name); }

static id msg(id object, const char *name) {
    return ((id (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static id msg_id_id(id object, const char *name, id argument) {
    return ((id (*)(id, SEL, id))objc_msgSend)(object, sel(name), argument);
}
static id msg_id_cstr(id object, const char *name, const char *argument) {
    return ((id (*)(id, SEL, const char *))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_id(id object, const char *name, id argument) {
    ((void (*)(id, SEL, id))objc_msgSend)(object, sel(name), argument);
}
static void msg_void_id_id(id object, const char *name, id first, id second) {
    ((void (*)(id, SEL, id, id))objc_msgSend)(object, sel(name), first, second);
}
static uint64_t msg_u64(id object, const char *name) {
    return ((uint64_t (*)(id, SEL))objc_msgSend)(object, sel(name));
}
static bool msg_bool_class(id object, const char *name, Class argument) {
    return ((bool (*)(id, SEL, Class))objc_msgSend)(object, sel(name), argument);
}
static const char *msg_cstr(id object, const char *name) {
    return ((const char *(*)(id, SEL))objc_msgSend)(object, sel(name));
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

static int32_t fail_with(char *err, int32_t cap, int32_t status, const char *message) {
    fail(err, cap, message);
    return status;
}

/* `error`'s description, or `fallback` for a nil one, in `err`. */
static int32_t fail_error(char *err, int32_t cap, int32_t status, id error,
                          const char *fallback) {
    const char *text = error == NULL ? NULL : msg_cstr(error, "localizedDescription");
    return fail_with(err, cap, status, text == NULL ? fallback : text);
}

/* ---- pools and strings ------------------------------------------------- */

/* A pool for the autoreleased temporaries one call makes, drained as the call
 * returns (webview's `pool_open`/`pool_close`). */
static id pool_open(void) { return msg(cls("NSAutoreleasePool"), "new"); }

static void pool_close(id pool) {
    if (pool != NULL) {
        msg_void_id(pool, "release", (id)0);
    }
}

static id nsstring(const char *text) {
    return text == NULL ? NULL : msg_id_cstr(cls("NSString"), "stringWithUTF8String:", text);
}

/* `string` as a NUL-terminated C string in a malloc'd buffer the caller frees;
 * NULL for nil. `NSString`'s UTF-8 is well-formed, so the bytes copy as-is. */
static char *cstr_of(id string) {
    if (string == NULL) {
        return NULL;
    }
    const char *bytes = msg_cstr(string, "UTF8String");
    if (bytes == NULL) {
        return NULL;
    }
    size_t len = strlen(bytes);
    char *copy = malloc(len + 1);
    if (copy != NULL) {
        memcpy(copy, bytes, len + 1);
    }
    return copy;
}

/* ---- availability: the bundle guard ------------------------------------ */

static const char k_no_bundle[] =
    "user notifications need a bundled app: this process has no bundle "
    "identifier, so UNUserNotificationCenter is unavailable";

/* The guard every call makes before the centre is touched. `bundleIdentifier`
 * is nil (and the path is the executable's directory) in a bare binary, and
 * `currentNotificationCenter` throws there; an empty identifier is refused
 * too, as it names no app to authorize. */
int32_t shiba_un_available(void) {
    id pool = pool_open();
    id bundle = msg(cls("NSBundle"), "mainBundle");
    id identifier = bundle == NULL ? NULL : msg(bundle, "bundleIdentifier");
    int32_t available = identifier != NULL && msg_u64(identifier, "length") > 0 ? 1 : 0;
    pool_close(pool);
    return available;
}

/* The centre, or NULL with `*status`/`err` set. Only ever called behind the
 * guard above. */
static id center(char *err, int32_t err_cap, int32_t *status) {
    if (!shiba_un_available()) {
        *status = fail_with(err, err_cap, SHIBA_UN_UNAVAILABLE, k_no_bundle);
        return NULL;
    }
    return msg(cls("UNUserNotificationCenter"), "currentNotificationCenter");
}

/* ---- completion blocks ------------------------------------------------- */

/* The Clang Block ABI without -fblocks (as in `packages/webview`). */
extern void *_NSConcreteStackBlock[32];
extern void *_Block_copy(const void *block);
extern void _Block_release(const void *block);

#define SHIBA_BLOCK_HAS_COPY_DISPOSE (1 << 25)
#define SHIBA_BLOCK_HAS_SIGNATURE (1 << 30)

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
    void *record;
} ShibaBlock;

/* The memmove the copy helper is handed has already carried the record. */
static void block_copy_helper(void *dst, const void *src) {
    (void)dst;
    (void)src;
}

static ShibaBlock *block_new(void *record, void *invoke, const ShibaBlockDesc *desc) {
    ShibaBlock literal = {_NSConcreteStackBlock,
                          SHIBA_BLOCK_HAS_COPY_DISPOSE | SHIBA_BLOCK_HAS_SIGNATURE,
                          0,
                          invoke,
                          desc,
                          record};
    return (ShibaBlock *)_Block_copy(&literal);
}

/* One synchronous wait on a completion handler. The centre answers from its
 * own queue, so the calling thread parks on the gate until it does; every wait
 * is bounded (10 s) -- a timeout answers an error to the caller, and the
 * block, when the centre eventually releases it, frees the record unrun. The
 * record is heap-owned by the block from the moment the block is copied; the
 * invoke fills it and signals before it returns, and dispose frees it, so the
 * waiter reads it only on the signalled path, while the block the centre
 * still holds keeps it alive. */
#define WAIT_TIMEOUT_SEC 10

typedef struct Wait {
    pthread_mutex_t gate;
    pthread_cond_t done;
    int32_t signalled;
    int32_t granted; /* requestAuthorization */
    int32_t timed_out;
    id error;        /* retained by the invoke, released by dispose */
} Wait;

static Wait *wait_new(void) {
    Wait *wait = calloc(1, sizeof(Wait));
    if (wait == NULL) {
        return NULL;
    }
    pthread_mutex_init(&wait->gate, NULL);
    pthread_cond_init(&wait->done, NULL);
    return wait;
}

static void wait_signal(Wait *wait) {
    pthread_mutex_lock(&wait->gate);
    wait->signalled = 1;
    pthread_cond_signal(&wait->done);
    pthread_mutex_unlock(&wait->gate);
}

/* Park until the handler signals or the timeout passes. */
static void wait_block(Wait *wait) {
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += WAIT_TIMEOUT_SEC;
    pthread_mutex_lock(&wait->gate);
    while (!wait->signalled) {
        if (pthread_cond_timedwait(&wait->done, &wait->gate, &deadline) != 0) {
            wait->timed_out = 1;
            break;
        }
    }
    pthread_mutex_unlock(&wait->gate);
}

/* The record's last release: the block is gone, so nothing can invoke again.
 * `error` was retained by the invoke; releasing it here, where the block's
 * own reference ends, keeps the waiter's error alive exactly as long as the
 * waiter can read it and no longer. */
static void wait_dispose(const void *block) {
    Wait *wait = ((const ShibaBlock *)block)->record;
    if (wait->error != NULL) {
        msg_void_id(wait->error, "release", (id)0);
    }
    pthread_mutex_destroy(&wait->gate);
    pthread_cond_destroy(&wait->done);
    free(wait);
}

static void wait_retain_error(Wait *wait, id error) {
    wait->error = error;
    if (error != NULL) {
        msg(error, "retain");
    }
}

/* `void (^)(BOOL, NSError *)` and `void (^)(NSError *)`, as clang encodes
 * them. */
static void auth_invoke(ShibaBlock *block, bool granted, id error) {
    Wait *wait = block->record;
    wait->granted = granted ? 1 : 0;
    wait_retain_error(wait, error);
    wait_signal(wait);
}

static const ShibaBlockDesc g_auth_desc = {0, sizeof(ShibaBlock), block_copy_helper,
                                           wait_dispose, "v24@?0c8@\"NSError\"16"};

static void add_invoke(ShibaBlock *block, id error) {
    Wait *wait = block->record;
    wait_retain_error(wait, error);
    wait_signal(wait);
}

static const ShibaBlockDesc g_add_desc = {0, sizeof(ShibaBlock), block_copy_helper,
                                          wait_dispose, "v16@?0@\"NSError\"8"};

/* ---- authorization ----------------------------------------------------- */

int32_t shiba_un_request_authorization(int32_t *granted, char *err, int32_t err_cap) {
    *granted = 0;
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        return status;
    }
    Wait *wait = wait_new();
    ShibaBlock *block = wait == NULL ? NULL : block_new(wait, (void *)auth_invoke, &g_auth_desc);
    if (block == NULL) {
        free(wait);
        pool_close(pool);
        return fail_with(err, err_cap, SHIBA_UN_OTHER, "could not build the authorization handler");
    }
    /* Alert | Sound: the two options asked for. */
    ((void (*)(id, SEL, uint64_t, id))objc_msgSend)(
        centre, sel("requestAuthorizationWithOptions:completionHandler:"), (uint64_t)(4 | 2),
        (id)block);
    _Block_release(block);
    wait_block(wait);
    /* The block's dispose frees the record when the centre releases it; the
     * values above are read while this reference keeps it alive, because the
     * centre cannot release a block it has not finished with, and signalling
     * happens before the invoke returns. After a timeout the release may
     * race this read, so the timeout path touches nothing but the flag. */
    int32_t result;
    if (wait->timed_out) {
        result = fail_with(err, err_cap, SHIBA_UN_OTHER,
                           "the notification centre did not answer the authorization request");
    } else if (wait->error != NULL) {
        result = fail_error(err, err_cap, SHIBA_UN_OTHER, wait->error,
                            "the notification centre refused the authorization request");
    } else {
        *granted = wait->granted;
        result = SHIBA_UN_OK;
    }
    pool_close(pool);
    return result;
}

/* `UNAuthorizationStatus` arrives only through the asynchronous
 * `getNotificationSettingsWithCompletionHandler:` getter -- there is no
 * synchronous property to read -- so the call below parks on the same bounded
 * wait as the other completions, and the block fills the status (in the
 * waiter's `granted` slot) and signals. */
static void status_invoke(ShibaBlock *block, id settings) {
    Wait *wait = block->record;
    /* `UNNotificationSettings.authorizationStatus` (notDetermined 0, denied
     * 1, authorized 2, provisional 3 -- possibly a later value on a newer
     * OS, which the caller refuses rather than guesses at). */
    wait->granted = settings == NULL
                        ? -1
                        : (int32_t)((uint64_t (*)(id, SEL))objc_msgSend)(
                              settings, sel("authorizationStatus"));
    wait_signal(wait);
}

static const ShibaBlockDesc g_status_desc = {0, sizeof(ShibaBlock), block_copy_helper,
                                             wait_dispose,
                                             "v16@?0@\"UNNotificationSettings\"8"};

int32_t shiba_un_authorization_status(char *err, int32_t err_cap) {
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        /* Distinct from the generic -1 failure: the caller classifies on
         * this code, not on the error text. */
        return SHIBA_UN_AUTH_UNAVAILABLE;
    }
    Wait *wait = wait_new();
    ShibaBlock *block =
        wait == NULL ? NULL : block_new(wait, (void *)status_invoke, &g_status_desc);
    if (block == NULL) {
        free(wait);
        pool_close(pool);
        fail(err, err_cap, "could not build the settings handler");
        return -1;
    }
    msg_void_id(centre, "getNotificationSettingsWithCompletionHandler:", (id)block);
    _Block_release(block);
    wait_block(wait);
    int32_t result;
    if (wait->timed_out) {
        fail(err, err_cap, "the notification centre did not answer the settings request");
        result = -1;
    } else if (wait->granted < 0 || wait->granted > 3) {
        fail(err, err_cap, "the notification centre answered an unknown authorization status");
        result = -1;
    } else {
        result = wait->granted;
    }
    pool_close(pool);
    return result;
}

/* ---- categories -------------------------------------------------------- */

/* A text-input action is a `UNTextInputNotificationAction`; the
 * five-argument selector is not on `UNNotificationAction`. */
static id make_action(const char *aid, const char *title, int32_t text_input,
                      const char *button, const char *placeholder) {
    if (text_input) {
        return ((id (*)(id, SEL, id, id, uint64_t, id, id))objc_msgSend)(
            cls("UNTextInputNotificationAction"),
            sel("actionWithIdentifier:title:options:textInputButtonTitle:"
                "textInputPlaceholder:"),
            nsstring(aid), nsstring(title), (uint64_t)0, nsstring(button),
            nsstring(placeholder));
    }
    return ((id (*)(id, SEL, id, id, uint64_t))objc_msgSend)(
        cls("UNNotificationAction"), sel("actionWithIdentifier:title:options:"),
        nsstring(aid), nsstring(title), (uint64_t)0);
}

int32_t shiba_un_probe_action(int32_t text_input) {
    id pool = pool_open();
    id action = make_action("probe", "Probe", text_input, "Send", "Reply");
    int32_t ok = action != NULL &&
                 msg_bool_class(action, "isKindOfClass:",
                                (Class)cls(text_input ? "UNTextInputNotificationAction"
                                                      : "UNNotificationAction"));
    pool_close(pool);
    return ok;
}

int32_t shiba_un_set_categories(const char *const *specs, int32_t count, char *err,
                                int32_t err_cap) {
    if (count < 0 || (count > 0 && specs == NULL)) {
        return fail_with(err, err_cap, SHIBA_UN_OTHER, "category specs are missing");
    }
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        return status;
    }
    id categories = msg(cls("NSMutableSet"), "set");
    int32_t at = 0;
    while (at < count) {
        const char *identifier = specs[at++];
        int32_t actions = (int32_t)strtol(specs[at++], NULL, 10);
        id list = msg(cls("NSMutableArray"), "array");
        int32_t i = 0;
        while (i < actions) {
            const char *aid = specs[at++];
            const char *title = specs[at++];
            int32_t text_input = (int32_t)strtol(specs[at++], NULL, 10);
            const char *button = NULL;
            const char *placeholder = NULL;
            if (text_input) {
                button = specs[at++];
                placeholder = specs[at++];
            }
            id action = make_action(aid, title, text_input, button, placeholder);
            if (action != NULL) {
                msg_id_id(list, "addObject:", action);
            }
            i += 1;
        }
        id category = ((id (*)(id, SEL, id, id, id, id))objc_msgSend)(
            cls("UNNotificationCategory"),
            sel("categoryWithIdentifier:actions:intentIdentifiers:options:"), nsstring(identifier),
            list, msg(cls("NSArray"), "array"), (id)0);
        if (category != NULL) {
            msg_id_id(categories, "addObject:", category);
        }
    }
    msg_void_id(centre, "setNotificationCategories:", categories);
    pool_close(pool);
    return SHIBA_UN_OK;
}

/* ---- scheduling -------------------------------------------------------- */

/* UNAuthorizationStatusAuthorized (2) and Provisional (3) may schedule. */
static bool authorized_now(void) {
    int32_t value = shiba_un_authorization_status(NULL, 0);
    return value == SHIBA_UN_AUTH_AUTHORIZED || value == SHIBA_UN_AUTH_PROVISIONAL;
}

int32_t shiba_un_add(const char *identifier, const char *title, const char *body,
                     const char *category, int32_t sound, char *err, int32_t err_cap) {
    if (identifier == NULL || identifier[0] == '\0' || title == NULL || body == NULL) {
        return fail_with(err, err_cap, SHIBA_UN_OTHER,
                         "a notification needs an identifier, a title and a body");
    }
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        return status;
    }
    if (!authorized_now()) {
        pool_close(pool);
        return fail_with(err, err_cap, SHIBA_UN_NOT_AUTHORIZED,
                         "notifications are not authorized for this app");
    }
    id content = msg(cls("UNMutableNotificationContent"), "alloc");
    content = msg(content, "init");
    msg_void_id(content, "setTitle:", nsstring(title));
    msg_void_id(content, "setBody:", nsstring(body));
    /* The default sound, when asked for: `UNNotificationSound defaultSound`. */
    if (sound) {
        msg_void_id(content, "setSound:", msg(cls("UNNotificationSound"), "defaultSound"));
    }
    if (category != NULL && category[0] != '\0') {
        msg_void_id(content, "setCategoryIdentifier:", nsstring(category));
    }
    id request = ((id (*)(id, SEL, id, id, id))objc_msgSend)(
        cls("UNNotificationRequest"), sel("requestWithIdentifier:content:trigger:"),
        nsstring(identifier), content, (id)0);
    Wait *wait = wait_new();
    ShibaBlock *block = wait == NULL ? NULL : block_new(wait, (void *)add_invoke, &g_add_desc);
    if (block == NULL) {
        free(wait);
        pool_close(pool);
        return fail_with(err, err_cap, SHIBA_UN_OTHER, "could not build the add handler");
    }
    msg_void_id_id(centre, "addNotificationRequest:withCompletionHandler:", request, (id)block);
    _Block_release(block);
    wait_block(wait);
    int32_t result;
    if (wait->timed_out) {
        result = fail_with(err, err_cap, SHIBA_UN_OTHER,
                           "the notification centre did not answer the add request");
    } else if (wait->error != NULL) {
        result = fail_error(err, err_cap, SHIBA_UN_OTHER, wait->error,
                            "the notification centre refused the notification");
    } else {
        result = SHIBA_UN_OK;
    }
    pool_close(pool);
    return result;
}

int32_t shiba_un_remove_pending(const char *identifier, char *err, int32_t err_cap) {
    if (identifier == NULL || identifier[0] == '\0') {
        return fail_with(err, err_cap, SHIBA_UN_OTHER, "a notification identifier is needed");
    }
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        return status;
    }
    id list = msg_id_id(cls("NSArray"), "arrayWithObject:", nsstring(identifier));
    msg_void_id(centre, "removePendingNotificationRequestsWithIdentifiers:", list);
    pool_close(pool);
    return SHIBA_UN_OK;
}

int32_t shiba_un_remove_delivered(const char *identifier, char *err, int32_t err_cap) {
    if (identifier == NULL || identifier[0] == '\0') {
        return fail_with(err, err_cap, SHIBA_UN_OTHER, "a notification identifier is needed");
    }
    int32_t status = SHIBA_UN_OK;
    id pool = pool_open();
    id centre = center(err, err_cap, &status);
    if (centre == NULL) {
        pool_close(pool);
        return status;
    }
    id list = msg_id_id(cls("NSArray"), "arrayWithObject:", nsstring(identifier));
    msg_void_id(centre, "removeDeliveredNotificationsWithIdentifiers:", list);
    pool_close(pool);
    return SHIBA_UN_OK;
}

/* ---- the response payload ---------------------------------------------- */

static void put_u32(uint8_t *out, size_t at, uint32_t value) {
    out[at] = (uint8_t)(value & 0xFF);
    out[at + 1] = (uint8_t)((value >> 8) & 0xFF);
    out[at + 2] = (uint8_t)((value >> 16) & 0xFF);
    out[at + 3] = (uint8_t)((value >> 24) & 0xFF);
}

static uint32_t text_len(const char *text) {
    return text == NULL ? 0 : (uint32_t)strlen(text);
}

size_t shiba_un_response_encoded_len(const char *identifier, const char *action,
                                     const char *user_text, int32_t has_text) {
    size_t len = 4 + text_len(identifier) + 4 + text_len(action) + 1;
    if (has_text == 1) {
        len += 4 + text_len(user_text);
    }
    return len;
}

size_t shiba_un_response_encode(const char *identifier, const char *action,
                                const char *user_text, int32_t has_text, uint8_t *out,
                                size_t cap) {
    size_t need = shiba_un_response_encoded_len(identifier, action, user_text, has_text);
    if (out == NULL || cap < need) {
        return 0;
    }
    size_t at = 0;
    uint32_t len = text_len(identifier);
    put_u32(out, at, len);
    at += 4;
    if (len > 0) {
        memcpy(out + at, identifier, len);
        at += len;
    }
    len = text_len(action);
    put_u32(out, at, len);
    at += 4;
    if (len > 0) {
        memcpy(out + at, action, len);
        at += len;
    }
    out[at++] = (uint8_t)(has_text == 1 || has_text == 2 ? has_text : 0);
    if (has_text == 1) {
        len = text_len(user_text);
        put_u32(out, at, len);
        at += 4;
        if (len > 0) {
            memcpy(out + at, user_text, len);
            at += len;
        }
    }
    return at;
}

/* ---- the delegate ------------------------------------------------------ */

typedef struct ShibaBlockHead {
    void *isa;
    int32_t flags;
    int32_t reserved;
    void *invoke;
} ShibaBlockHead;

static void block_invoke1(void *block, uint64_t value) {
    void (*invoke)(void *, uint64_t) = (void (*)(void *, uint64_t))((ShibaBlockHead *)block)->invoke;
    invoke(block, value);
}

static void block_invoke0(void *block) {
    void (*invoke)(void *) = (void (*)(void *))((ShibaBlockHead *)block)->invoke;
    invoke(block);
}

/* The installed callback and its shiba-side context. The centre's `delegate`
 * property is weak, so the delegate object itself is retained for the
 * process's life by `g_delegate` below; the closure box it points at is the
 * caller's and is never freed here (webview leaks its callback boxes the same
 * way -- a delegate may run one any number of times). */
static void *g_respond_ctx;
static void (*g_respond)(void *, const uint8_t *, int32_t);
static id g_delegate;
static _Atomic int32_t g_installed;

/* Hand `response` to the callback in the packed payload. A text-input
 * response is a `UNTextInputNotificationResponse`: its `userText` is read
 * only there, so a plain response carries no text member at all. */
static void deliver_response(id response) {
    if (g_respond == NULL || response == NULL) {
        return;
    }
    id notification = msg(response, "notification");
    id request = notification == NULL ? NULL : msg(notification, "request");
    char *identifier = cstr_of(request == NULL ? NULL : msg(request, "identifier"));
    char *action = cstr_of(msg(response, "actionIdentifier"));
    int32_t has_text = 0;
    char *text = NULL;
    if (msg_bool_class(response, "isKindOfClass:",
                       (Class)cls("UNTextInputNotificationResponse"))) {
        id raw_text = msg(response, "userText");
        /* Flag 2: a text-input submission whose `userText` is nil, kept
         * apart from a plain action's no-text flag 0 (and from flag 1's
         * carried text, empty or not). */
        has_text = raw_text == NULL ? 2 : 1;
        text = cstr_of(raw_text);
    }
    size_t need = shiba_un_response_encoded_len(identifier, action, text, has_text);
    uint8_t *bytes = malloc(need == 0 ? 1 : need);
    if (bytes != NULL) {
        size_t written =
            shiba_un_response_encode(identifier, action, text, has_text, bytes, need);
        if (written > 0) {
            g_respond(g_respond_ctx, bytes, (int32_t)written);
        }
        free(bytes);
    }
    free(identifier);
    free(action);
    free(text);
}

/* `userNotificationCenter:willPresentNotification:withCompletionHandler:` --
 * present a foreground notification with Banner|Sound|List, as if it had
 * arrived while the app was backgrounded. The handler is a block of one
 * `UNNotificationPresentationOptions` argument (an NSUInteger). */
static void delegate_will_present(id self, SEL sel_, id centre, id notification, id handler) {
    (void)self;
    (void)sel_;
    (void)centre;
    (void)notification;
    id pool = pool_open();
    /* Banner (1<<4) | Sound (1<<1) | List (1<<3), per `UNUserNotificationCenter.h`.
     * Alert (1<<2) is deprecated since macOS 11 in favour of List|Banner and
     * is not answered here: foreground presentation with only Alert may
     * land in the Notification Center list without banner-ing. */
    if (handler != NULL) {
        block_invoke1(handler, (uint64_t)((1 << 4) | (1 << 1) | (1 << 3)));
    }
    pool_close(pool);
}

/* `userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:`
 * -- hand the response to the callback, then answer the empty handler. */
static void delegate_did_receive(id self, SEL sel_, id centre, id response, id handler) {
    (void)self;
    (void)sel_;
    (void)centre;
    (void)handler;
    id pool = pool_open();
    deliver_response(response);
    if (handler != NULL) {
        block_invoke0(handler);
    }
    pool_close(pool);
}

static Class g_delegate_class;

static void make_delegate_class(void) {
    g_delegate_class = objc_allocateClassPair((Class)cls("NSObject"), "ShibaUNDelegate", 0);
    /* `v@:@@@`: self, _cmd, centre, notification/response, handler. */
    class_addMethod(g_delegate_class,
                    sel("userNotificationCenter:willPresentNotification:"
                        "withCompletionHandler:"),
                    (IMP)delegate_will_present, "v@:@@@");
    class_addMethod(g_delegate_class,
                    sel("userNotificationCenter:didReceiveNotificationResponse:"
                        "withCompletionHandler:"),
                    (IMP)delegate_did_receive, "v@:@@@");
    objc_registerClassPair(g_delegate_class);
}

/* Made exactly once, from any thread: `pthread_once` replaces the unguarded
 * lazy `static Class`, which two racing callers could both allocate. */
static Class delegate_class(void) {
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, make_delegate_class);
    return g_delegate_class;
}

/* Serialises installs: the availability check, delegate creation and
 * `setDelegate:` run under this lock, so two racing callers cannot both
 * install (the loser leaking its delegate and overwriting the globals). */
static pthread_mutex_t g_install_lock = PTHREAD_MUTEX_INITIALIZER;

int32_t shiba_un_set_response(void *ctx, void (*respond)(void *, const uint8_t *, int32_t)) {
    if (respond == NULL) {
        return 0;
    }
    if (atomic_load(&g_installed)) {
        return 1;
    }
    pthread_mutex_lock(&g_install_lock);
    int32_t result = 0;
    if (atomic_load(&g_installed)) {
        result = 1;
    } else if (shiba_un_available()) {
        /* The delegate must be set before the app finishes launching, and the
         * centre itself throws without a bundle: an unbundled process takes
         * nothing and answers 0, so the caller keeps its closure for a later
         * call. */
        id pool = pool_open();
        id centre = msg(cls("UNUserNotificationCenter"), "currentNotificationCenter");
        id delegate = class_createInstance(delegate_class(), 0);
        if (delegate != NULL) {
            delegate = msg_id_id(delegate, "init", (id)0);
        }
        if (delegate != NULL) {
            /* Retain for the process's life: the centre's delegate is weak. */
            g_delegate = msg(delegate, "retain");
            g_respond_ctx = ctx;
            g_respond = respond;
            atomic_store(&g_installed, 1);
            msg_void_id(centre, "setDelegate:", delegate);
            result = 1;
        }
        pool_close(pool);
    }
    pthread_mutex_unlock(&g_install_lock);
    return result;
}

int32_t shiba_un_has_response(void) { return atomic_load(&g_installed); }

#endif /* __APPLE__ */
