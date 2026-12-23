#include "shiba_keyring.h"

#ifdef _WIN32
#include <windows.h>
#include <wincred.h>
#pragma comment(lib, "advapi32.lib")
#else
#include <dlfcn.h>
#include <pthread.h>
#endif
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { OK = 0, NO_ENTRY = 1, DENIED = 2, UNAVAILABLE = 3, OTHER = 4, INVALID = 5 };

static void set_err(char *err, int32_t cap, const char *format, ...) {
    va_list args;
    if (err == NULL || cap <= 0) {
        return;
    }
    va_start(args, format);
    vsnprintf(err, (size_t)cap, format, args);
    va_end(args);
}

#ifndef _WIN32
// The system headers are not included, so both backends compile on every host and
// the one that does not apply simply fails to load.
typedef const void *ref;

// ---- macOS: Security.framework generic passwords ---------------------------------
// The item is what keyring-rs 3.x writes: class genericpw, service = name, account =
// user, in the default (login) keychain, label = service.

static struct {
    ref (*string_new)(ref alloc, const uint8_t *bytes, long n, uint32_t encoding, uint8_t ext);
    ref (*data_new)(ref alloc, const uint8_t *bytes, long n);
    ref (*dict_new)(ref alloc, const ref *keys, const ref *values, long n, const void *kcb,
                    const void *vcb);
    void (*release)(ref);
    long (*data_len)(ref);
    const uint8_t *(*data_ptr)(ref);
    int32_t (*copy_matching)(ref query, ref *result);
    int32_t (*add)(ref attrs, ref *result);
    int32_t (*update)(ref query, ref attrs);
    int32_t (*del)(ref query);
    int32_t (*interaction)(uint8_t allowed);
    ref k_class, k_generic, k_service, k_account, k_label, k_data, k_return_data, k_limit,
        k_limit_one, k_true;
    const void *key_cb, *value_cb;
} mac;

static int mac_ok;
static pthread_once_t mac_once = PTHREAD_ONCE_INIT;

#define MAC_SYM(handle, field, name) \
    do { \
        *(void **)&mac.field = dlsym(handle, name); \
        if (mac.field == NULL) return; \
    } while (0)

// A CFStringRef constant is a variable holding the reference.
#define MAC_CONST(handle, field, name) \
    do { \
        const ref *slot = (const ref *)dlsym(handle, name); \
        if (slot == NULL) return; \
        mac.field = *slot; \
    } while (0)

static void mac_load(void) {
#ifdef __APPLE__
    void *cf = dlopen("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
                      RTLD_LAZY | RTLD_LOCAL);
    void *sec = dlopen("/System/Library/Frameworks/Security.framework/Security",
                       RTLD_LAZY | RTLD_LOCAL);
    if (cf == NULL || sec == NULL) {
        return;
    }
    MAC_SYM(cf, string_new, "CFStringCreateWithBytes");
    MAC_SYM(cf, data_new, "CFDataCreate");
    MAC_SYM(cf, dict_new, "CFDictionaryCreate");
    MAC_SYM(cf, release, "CFRelease");
    MAC_SYM(cf, data_len, "CFDataGetLength");
    MAC_SYM(cf, data_ptr, "CFDataGetBytePtr");
    MAC_CONST(cf, k_true, "kCFBooleanTrue");
    mac.key_cb = dlsym(cf, "kCFTypeDictionaryKeyCallBacks");
    mac.value_cb = dlsym(cf, "kCFTypeDictionaryValueCallBacks");
    if (mac.key_cb == NULL || mac.value_cb == NULL) {
        return;
    }
    MAC_SYM(sec, copy_matching, "SecItemCopyMatching");
    MAC_SYM(sec, add, "SecItemAdd");
    MAC_SYM(sec, update, "SecItemUpdate");
    MAC_SYM(sec, del, "SecItemDelete");
    MAC_SYM(sec, interaction, "SecKeychainSetUserInteractionAllowed");
    MAC_CONST(sec, k_class, "kSecClass");
    MAC_CONST(sec, k_generic, "kSecClassGenericPassword");
    MAC_CONST(sec, k_service, "kSecAttrService");
    MAC_CONST(sec, k_account, "kSecAttrAccount");
    MAC_CONST(sec, k_label, "kSecAttrLabel");
    MAC_CONST(sec, k_data, "kSecValueData");
    MAC_CONST(sec, k_return_data, "kSecReturnData");
    MAC_CONST(sec, k_limit, "kSecMatchLimit");
    MAC_CONST(sec, k_limit_one, "kSecMatchLimitOne");
    mac_ok = 1;
#endif
}

static int mac_ready(void) {
    pthread_once(&mac_once, mac_load);
    return mac_ok;
}

static int mac_status(int32_t st) {
    switch (st) {
    case 0:
        return OK;
    case -25300: // errSecItemNotFound
        return NO_ENTRY;
    case -25293: // errSecAuthFailed
    case -25308: // errSecInteractionNotAllowed
    case -128:   // userCanceled
    case -25315: // errSecInteractionRequired
        return DENIED;
    case -25291: // errSecNotAvailable
    case -25292: // errSecReadOnly
    case -25294: // errSecNoSuchKeychain
    case -25295: // errSecInvalidKeychain
    case -25307: // errSecNoDefaultKeychain
        return UNAVAILABLE;
    default:
        return OTHER;
    }
}

static int mac_fail(int32_t st, const char *what, char *err, int32_t cap) {
    int code = mac_status(st);
    if (code != OK && code != NO_ENTRY) {
        set_err(err, cap, "keychain %s failed (OSStatus %d)", what, (int)st);
    }
    return code;
}

// Releases whatever of the first `n` refs is set.
static void mac_release_all(ref *items, int n) {
    for (int i = 0; i < n; i++) {
        if (items[i] != NULL) {
            mac.release(items[i]);
        }
    }
}

// Builds {class: generic, service, account} plus up to three more pairs, and frees the
// temporaries. Returns NULL when allocation fails.
static ref mac_dict(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                    int with_ids, const ref *extra_keys, const ref *extra_values, int extra) {
    ref keys[8], values[8], temps[2] = {NULL, NULL};
    int n = 0;
    if (with_ids) {
        temps[0] = mac.string_new(NULL, (const uint8_t *)svc, svc_len, 0x08000100, 0);
        temps[1] = mac.string_new(NULL, (const uint8_t *)acct, acct_len, 0x08000100, 0);
        if (temps[0] == NULL || temps[1] == NULL) {
            mac_release_all(temps, 2);
            return NULL;
        }
        keys[n] = mac.k_class;
        values[n++] = mac.k_generic;
        keys[n] = mac.k_service;
        values[n++] = temps[0];
        keys[n] = mac.k_account;
        values[n++] = temps[1];
    }
    for (int i = 0; i < extra; i++) {
        keys[n] = extra_keys[i];
        values[n++] = extra_values[i];
    }
    ref dict = mac.dict_new(NULL, keys, values, n, mac.key_cb, mac.value_cb);
    mac_release_all(temps, 2);
    return dict;
}

static int mac_get(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                   uint8_t *out, int32_t cap, int32_t *out_len, char *err, int32_t err_cap) {
    ref xk[2] = {mac.k_return_data, mac.k_limit};
    ref xv[2] = {mac.k_true, mac.k_limit_one};
    ref query = mac_dict(svc, svc_len, acct, acct_len, 1, xk, xv, 2);
    ref result = NULL;
    if (query == NULL) {
        return OTHER;
    }
    int32_t st = mac.copy_matching(query, &result);
    mac.release(query);
    if (st != 0) {
        return mac_fail(st, "read", err, err_cap);
    }
    long len = result == NULL ? 0 : mac.data_len(result);
    if (len > INT32_MAX) {
        set_err(err, err_cap, "secret too large");
        return OTHER;
    }
    *out_len = (int32_t)len;
    if (len <= cap && len > 0) {
        memcpy(out, mac.data_ptr(result), (size_t)len);
    }
    if (result != NULL) {
        mac.release(result);
    }
    return OK;
}

static int mac_set(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                   const uint8_t *data, int32_t len, char *err, int32_t err_cap) {
    ref blob = mac.data_new(NULL, data, len);
    if (blob == NULL) {
        return OTHER;
    }
    ref uk[1] = {mac.k_data};
    ref uv[1] = {blob};
    ref query = mac_dict(svc, svc_len, acct, acct_len, 1, NULL, NULL, 0);
    ref update = mac_dict(NULL, 0, NULL, 0, 0, uk, uv, 1);
    int code = OTHER;
    if (query != NULL && update != NULL) {
        int32_t st = mac.update(query, update);
        if (st == -25300) {
            ref label = mac.string_new(NULL, (const uint8_t *)svc, svc_len, 0x08000100, 0);
            ref xk[2] = {mac.k_label, mac.k_data};
            ref xv[2] = {label, blob};
            ref attrs = label == NULL ? NULL : mac_dict(svc, svc_len, acct, acct_len, 1, xk, xv, 2);
            if (attrs != NULL) {
                st = mac.add(attrs, NULL);
                mac.release(attrs);
            }
            if (label != NULL) {
                mac.release(label);
            }
            if (attrs == NULL) {
                st = -1;
            }
        }
        code = mac_fail(st, "write", err, err_cap);
    }
    if (query != NULL) {
        mac.release(query);
    }
    if (update != NULL) {
        mac.release(update);
    }
    mac.release(blob);
    return code;
}

static int mac_delete(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                      char *err, int32_t err_cap) {
    ref query = mac_dict(svc, svc_len, acct, acct_len, 1, NULL, NULL, 0);
    if (query == NULL) {
        return OTHER;
    }
    int32_t st = mac.del(query);
    mac.release(query);
    return mac_fail(st, "delete", err, err_cap);
}

// ---- Linux: libsecret (the Secret Service) ---------------------------------------
// UNTESTED: written against the libsecret 0.20 API and compile-checked on macOS only.
// The item is what keyring-rs 3.x writes through dbus-secret-service: attributes
// service, username, target=default, application=rust-keyring; label
// "<user>@<service>:default (keyring v3.6.3)"; stored in the default collection.
// libsecret adds an `xdg:schema` attribute that keyring-rs ignores when searching.

typedef struct {
    const char *name;
    int type;
} ss_attr;

typedef struct {
    const char *name;
    int flags;
    ss_attr attributes[32];
    int reserved;
    void *reserved1, *reserved2, *reserved3, *reserved4, *reserved5, *reserved6, *reserved7;
} ss_schema;

typedef struct {
    uint32_t domain;
    int code;
    char *message;
} ss_gerror;

static struct {
    ref (*attributes_build)(const ss_schema *schema, ...);
    ref (*lookup)(ref service, const ss_schema *schema, ref attrs, ref cancel, ss_gerror **error);
    int (*store)(ref service, const ss_schema *schema, ref attrs, const char *collection,
                 const char *label, ref value, ref cancel, ss_gerror **error);
    int (*clear)(ref service, const ss_schema *schema, ref attrs, ref cancel, ss_gerror **error);
    ref (*value_new)(const char *secret, long length, const char *content_type);
    const char *(*value_get)(ref value, size_t *length);
    void (*value_unref)(ref value);
    void (*table_unref)(ref table);
    void (*error_free)(ss_gerror *error);
} ss;

static int ss_ok;
static pthread_once_t ss_once = PTHREAD_ONCE_INIT;

// SECRET_SCHEMA_DONT_MATCH_NAME (1 << 1): lookups match on the attributes alone, as
// keyring-rs searches; every attribute is a string.
static const ss_schema SS_SCHEMA = {
    "org.freedesktop.Secret.Generic",
    2,
    {{"service", 0}, {"username", 0}, {"target", 0}, {"application", 0}},
    0, NULL, NULL, NULL, NULL, NULL, NULL, NULL};

#define SS_SYM(handle, field, name) \
    do { \
        *(void **)&ss.field = dlsym(handle, name); \
        if (ss.field == NULL) return; \
    } while (0)

static void ss_load(void) {
    void *glib = dlopen("libglib-2.0.so.0", RTLD_LAZY | RTLD_GLOBAL);
    void *sec = dlopen("libsecret-1.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (glib == NULL || sec == NULL) {
        return;
    }
    SS_SYM(sec, attributes_build, "secret_attributes_build");
    SS_SYM(sec, lookup, "secret_service_lookup_sync");
    SS_SYM(sec, store, "secret_service_store_sync");
    SS_SYM(sec, clear, "secret_service_clear_sync");
    SS_SYM(sec, value_new, "secret_value_new");
    SS_SYM(sec, value_get, "secret_value_get");
    SS_SYM(sec, value_unref, "secret_value_unref");
    SS_SYM(glib, table_unref, "g_hash_table_unref");
    SS_SYM(glib, error_free, "g_error_free");
    ss_ok = 1;
}

static int ss_ready(void) {
    pthread_once(&ss_once, ss_load);
    return ss_ok;
}

// Any failure of the service is "unavailable": there is no dependable way to tell a
// missing session bus from a refused unlock, and callers fall back either way.
static int ss_fail(ss_gerror *error, const char *what, char *err, int32_t cap) {
    set_err(err, cap, "secret service %s failed: %s", what,
            error != NULL && error->message != NULL ? error->message : "unknown error");
    if (error != NULL) {
        ss.error_free(error);
    }
    return UNAVAILABLE;
}

// `full` adds the target attribute; the legacy search omits it.
static ref ss_attrs(char *service, char *account, int full) {
    if (full) {
        return ss.attributes_build(&SS_SCHEMA, "service", service, "username", account, "target",
                                   "default", (char *)NULL);
    }
    return ss.attributes_build(&SS_SCHEMA, "service", service, "username", account, (char *)NULL);
}

static char *dup_n(const char *s, int32_t n) {
    char *p = (char *)malloc((size_t)n + 1);
    if (p != NULL) {
        memcpy(p, s, (size_t)n);
        p[n] = 0;
    }
    return p;
}

static int ss_get(char *svc, char *acct, uint8_t *out, int32_t cap, int32_t *out_len, char *err,
                  int32_t err_cap) {
    for (int full = 1; full >= 0; full--) {
        ss_gerror *error = NULL;
        ref attrs = ss_attrs(svc, acct, full);
        if (attrs == NULL) {
            return OTHER;
        }
        ref value = ss.lookup(NULL, &SS_SCHEMA, attrs, NULL, &error);
        ss.table_unref(attrs);
        if (error != NULL) {
            return ss_fail(error, "read", err, err_cap);
        }
        if (value != NULL) {
            size_t len = 0;
            const char *bytes = ss.value_get(value, &len);
            if (len > INT32_MAX) {
                ss.value_unref(value);
                set_err(err, err_cap, "secret too large");
                return OTHER;
            }
            *out_len = (int32_t)len;
            if (len <= (size_t)cap && len > 0) {
                memcpy(out, bytes, len);
            }
            ss.value_unref(value);
            return OK;
        }
    }
    return NO_ENTRY;
}

static int ss_set(char *svc, char *acct, const uint8_t *data, int32_t len, char *err,
                  int32_t err_cap) {
    char label[1024];
    ss_gerror *error = NULL;
    snprintf(label, sizeof(label), "%s@%s:default (keyring v3.6.3)", acct, svc);
    ref attrs;
    // The application attribute is stored with the item but never searched on.
    ref value = ss.value_new((const char *)data, len, "text/plain");
    if (value == NULL) {
        return OTHER;
    }
    attrs = ss.attributes_build(&SS_SCHEMA, "service", svc, "username", acct, "target", "default",
                                "application", "rust-keyring", (char *)NULL);
    int ok = attrs != NULL &&
             ss.store(NULL, &SS_SCHEMA, attrs, "default", label, value, NULL, &error);
    if (attrs != NULL) {
        ss.table_unref(attrs);
    }
    ss.value_unref(value);
    if (!ok) {
        return ss_fail(error, "write", err, err_cap);
    }
    return OK;
}

static int ss_delete(char *svc, char *acct, char *err, int32_t err_cap) {
    for (int full = 1; full >= 0; full--) {
        ss_gerror *error = NULL;
        ref attrs = ss_attrs(svc, acct, full);
        if (attrs == NULL) {
            return OTHER;
        }
        int removed = ss.clear(NULL, &SS_SCHEMA, attrs, NULL, &error);
        ss.table_unref(attrs);
        if (error != NULL) {
            return ss_fail(error, "delete", err, err_cap);
        }
        if (removed) {
            return OK;
        }
    }
    return NO_ENTRY;
}

#endif // !_WIN32

// ---- Windows: Credential Manager generic credentials -----------------------------
// keyring-rs 3.x's Windows backend writes a CRED_TYPE_GENERIC credential whose target
// name is "<account>.<service>" (its default target is "{user}.{service}"), with
// UserName = account, Comment "keyring-rs", persistence CRED_PERSIST_ENTERPRISE and
// the password as UTF-8 bytes in CredentialBlob. This backend does the same, so the
// two read each other's items. Credential Manager caps the blob at 2560 bytes
// (CRED_MAX_CREDENTIAL_BLOB_SIZE); a larger secret is status 5 (invalid).
// Advapi32 is linked on every Windows build, so there is nothing to load lazily.
#ifdef _WIN32

static int win_status(DWORD e) {
    switch (e) {
    case ERROR_SUCCESS:
        return OK;
    case ERROR_NOT_FOUND:
        return NO_ENTRY;
    case ERROR_ACCESS_DENIED:
    case ERROR_CANCELLED:
        return DENIED;
    case ERROR_NO_SUCH_LOGON_SESSION:
    case ERROR_SERVICE_NOT_ACTIVE:
    case ERROR_NOT_SUPPORTED:
        return UNAVAILABLE;
    case ERROR_INVALID_PARAMETER:
    case ERROR_BAD_USERNAME:
    case ERROR_INVALID_FLAGS:
        return INVALID;
    default:
        return OTHER;
    }
}

static int win_fail(DWORD e, const char *what, char *err, int32_t cap) {
    int code = win_status(e);
    if (code != OK && code != NO_ENTRY) {
        set_err(err, cap, "credential manager %s failed (Win32 error %lu)", what,
                (unsigned long)e);
    }
    return code;
}

static wchar_t *win_wide(const char *s, int32_t n) {
    int w = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s, n, NULL, 0);
    if (w <= 0) {
        return NULL;
    }
    wchar_t *out = (wchar_t *)malloc(((size_t)w + 1) * sizeof(wchar_t));
    if (out == NULL) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s, n, out, w) != w) {
        free(out);
        return NULL;
    }
    out[w] = 0;
    return out;
}

// Fills `*user` and `*target` (caller frees); 0 on success, 1 invalid UTF-8, 2 no memory.
static int win_names(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                     wchar_t **user, wchar_t **target, char *err, int32_t err_cap) {
    wchar_t *s = win_wide(svc, svc_len);
    wchar_t *a = win_wide(acct, acct_len);
    *user = a;
    *target = NULL;
    if (s == NULL || a == NULL) {
        set_err(err, err_cap, "service and account must be valid UTF-8");
        free(s);
        free(a);
        *user = NULL;
        return 1;
    }
    size_t n = wcslen(a) + 1 + wcslen(s) + 1;
    *target = (wchar_t *)malloc(n * sizeof(wchar_t));
    if (*target == NULL) {
        free(s);
        free(a);
        *user = NULL;
        return 2;
    }
    swprintf(*target, n, L"%ls.%ls", a, s);
    free(s);
    return 0;
}

static int win_get(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                   uint8_t *out, int32_t cap, int32_t *out_len, char *err, int32_t err_cap) {
    wchar_t *user, *target;
    int bad = win_names(svc, svc_len, acct, acct_len, &user, &target, err, err_cap);
    if (bad) {
        return bad == 1 ? INVALID : OTHER;
    }
    PCREDENTIALW cred = NULL;
    int code;
    if (CredReadW(target, CRED_TYPE_GENERIC, 0, &cred)) {
        *out_len = (int32_t)cred->CredentialBlobSize;
        if ((int32_t)cred->CredentialBlobSize <= cap && cred->CredentialBlobSize > 0) {
            memcpy(out, cred->CredentialBlob, cred->CredentialBlobSize);
        }
        CredFree(cred);
        code = OK;
    } else {
        code = win_fail(GetLastError(), "read", err, err_cap);
    }
    free(user);
    free(target);
    return code;
}

static int win_set(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                   const uint8_t *data, int32_t len, char *err, int32_t err_cap) {
    if (len < 0 || len > CRED_MAX_CREDENTIAL_BLOB_SIZE) {
        set_err(err, err_cap, "secret larger than %d bytes", CRED_MAX_CREDENTIAL_BLOB_SIZE);
        return INVALID;
    }
    wchar_t *user, *target;
    int bad = win_names(svc, svc_len, acct, acct_len, &user, &target, err, err_cap);
    if (bad) {
        return bad == 1 ? INVALID : OTHER;
    }
    CREDENTIALW cred;
    memset(&cred, 0, sizeof cred);
    cred.Type = CRED_TYPE_GENERIC;
    cred.TargetName = target;
    cred.Comment = L"keyring-rs";
    cred.CredentialBlobSize = (DWORD)len;
    cred.CredentialBlob = (LPBYTE)data;
    cred.Persist = CRED_PERSIST_ENTERPRISE;
    cred.UserName = user;
    int code = CredWriteW(&cred, 0) ? OK : win_fail(GetLastError(), "write", err, err_cap);
    free(user);
    free(target);
    return code;
}

static int win_delete(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                      char *err, int32_t err_cap) {
    wchar_t *user, *target;
    int bad = win_names(svc, svc_len, acct, acct_len, &user, &target, err, err_cap);
    if (bad) {
        return bad == 1 ? INVALID : OTHER;
    }
    int code = CredDeleteW(target, CRED_TYPE_GENERIC, 0)
                   ? OK
                   : win_fail(GetLastError(), "delete", err, err_cap);
    free(user);
    free(target);
    return code;
}

#endif // _WIN32

// ---- dispatch ---------------------------------------------------------------------

#ifdef __APPLE__
#define ON_MAC 1
#else
#define ON_MAC 0
#endif

int32_t shiba_keyring_platform(void) {
#ifdef _WIN32
    return 3;
#else
    return ON_MAC ? 1 : 2;
#endif
}

static int bad_args(const char *svc, int32_t svc_len, const char *acct, int32_t acct_len,
                    char *err, int32_t err_cap) {
    if (svc == NULL || acct == NULL || svc_len <= 0 || acct_len <= 0) {
        set_err(err, err_cap, "service and account must not be empty");
        return 1;
    }
    if (memchr(svc, 0, (size_t)svc_len) != NULL || memchr(acct, 0, (size_t)acct_len) != NULL) {
        set_err(err, err_cap, "service and account must not contain NUL");
        return 1;
    }
    return 0;
}

#ifndef _WIN32
static int unavailable(char *err, int32_t err_cap) {
    set_err(err, err_cap, ON_MAC ? "Security.framework could not be loaded"
                                 : "libsecret-1.so.0 could not be loaded");
    return UNAVAILABLE;
}

#endif

int32_t shiba_keyring_get(const char *service, int32_t service_len, const char *account,
                          int32_t account_len, uint8_t *out, int32_t cap, int32_t *out_len,
                          char *err, int32_t err_cap) {
    *out_len = 0;
    if (bad_args(service, service_len, account, account_len, err, err_cap)) {
        return INVALID;
    }
#ifdef _WIN32
    return win_get(service, service_len, account, account_len, out, cap, out_len, err, err_cap);
#else
    if (ON_MAC) {
        if (!mac_ready()) {
            return unavailable(err, err_cap);
        }
        return mac_get(service, service_len, account, account_len, out, cap, out_len, err,
                       err_cap);
    }
    if (!ss_ready()) {
        return unavailable(err, err_cap);
    }
    char *svc = dup_n(service, service_len);
    char *acct = dup_n(account, account_len);
    int code = svc != NULL && acct != NULL ? ss_get(svc, acct, out, cap, out_len, err, err_cap)
                                           : OTHER;
    free(svc);
    free(acct);
    return code;
#endif
}

int32_t shiba_keyring_set(const char *service, int32_t service_len, const char *account,
                          int32_t account_len, const uint8_t *data, int32_t len, char *err,
                          int32_t err_cap) {
    if (bad_args(service, service_len, account, account_len, err, err_cap)) {
        return INVALID;
    }
#ifdef _WIN32
    return win_set(service, service_len, account, account_len, data, len, err, err_cap);
#else
    if (ON_MAC) {
        if (!mac_ready()) {
            return unavailable(err, err_cap);
        }
        return mac_set(service, service_len, account, account_len, data, len, err, err_cap);
    }
    if (!ss_ready()) {
        return unavailable(err, err_cap);
    }
    char *svc = dup_n(service, service_len);
    char *acct = dup_n(account, account_len);
    int code = svc != NULL && acct != NULL ? ss_set(svc, acct, data, len, err, err_cap) : OTHER;
    free(svc);
    free(acct);
    return code;
#endif
}

int32_t shiba_keyring_delete(const char *service, int32_t service_len, const char *account,
                             int32_t account_len, char *err, int32_t err_cap) {
    if (bad_args(service, service_len, account, account_len, err, err_cap)) {
        return INVALID;
    }
#ifdef _WIN32
    return win_delete(service, service_len, account, account_len, err, err_cap);
#else
    if (ON_MAC) {
        if (!mac_ready()) {
            return unavailable(err, err_cap);
        }
        return mac_delete(service, service_len, account, account_len, err, err_cap);
    }
    if (!ss_ready()) {
        return unavailable(err, err_cap);
    }
    char *svc = dup_n(service, service_len);
    char *acct = dup_n(account, account_len);
    int code = svc != NULL && acct != NULL ? ss_delete(svc, acct, err, err_cap) : OTHER;
    free(svc);
    free(acct);
    return code;
#endif
}

int32_t shiba_keyring_interaction(int32_t allowed) {
#ifdef _WIN32
    (void)allowed;
    return UNAVAILABLE;
#else
    if (!ON_MAC || !mac_ready()) {
        return UNAVAILABLE;
    }
    return mac.interaction(allowed != 0) == 0 ? OK : OTHER;
#endif
}
