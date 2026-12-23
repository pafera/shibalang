#include "shiba_tls.h"

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
// Before OpenSSL's headers, which undo wincrypt.h's X509_NAME and friends.
#include <windows.h>
#include <wincrypt.h>
#pragma comment(lib, "crypt32.lib")
#else
#include <arpa/inet.h>
#endif
#include <errno.h>
#include <openssl/bn.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/opensslv.h>
#include <openssl/pem.h>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#ifdef __APPLE__
#include <dlfcn.h>
#include <pthread.h>
#endif
#ifndef S_ISREG
#define S_ISREG(m) (((m) & S_IFMT) == S_IFREG)
#endif

// The socket error of the call that just failed: `errno` on Unix, Winsock's
// own on Windows (where a socket call leaves `errno` alone).
#ifdef _WIN32
static int sock_would_block(void) {
    int error = WSAGetLastError();
    // A blocking socket's timeout is WSAETIMEDOUT here, EAGAIN on Unix.
    return error == WSAEWOULDBLOCK || error == WSAETIMEDOUT;
}
static int sock_quiet(void) { return WSAGetLastError() == 0; }
static void sock_clear(void) { WSASetLastError(0); }

// OpenSSL's own socket BIO calls Winsock's `recv` directly, which a `shutdown`
// of a clone in another thread neither wakes nor times out (docs/windows.md); the
// runtime's `shiba_rt_net_recv` does both. So on Windows a session reads and
// writes through a BIO that calls the runtime, and its errors are set as
// Winsock's own, which `sock_would_block` and `sock_quiet` read.
extern intptr_t shiba_rt_net_recv(int fd, unsigned char *buf, size_t len);
extern intptr_t shiba_rt_net_send(int fd, const unsigned char *buf, size_t len);

static void sock_fail(intptr_t code) {
    WSASetLastError(code == -EAGAIN ? WSAETIMEDOUT : WSAECONNRESET);
}

static int shiba_bread(BIO *bio, char *out, int len) {
    intptr_t got;
    if (out == NULL || len <= 0) {
        return 0;
    }
    BIO_clear_retry_flags(bio);
    got = shiba_rt_net_recv((int)(intptr_t)BIO_get_data(bio), (unsigned char *)out, (size_t)len);
    if (got > 0) {
        return (int)got;
    }
    if (got == 0) {
        WSASetLastError(0);
        BIO_set_flags(bio, BIO_FLAGS_IN_EOF);
        return 0;
    }
    sock_fail(got);
    if (got == -EAGAIN) {
        /* A timeout is a retry, not the end of the session: a read that
           stopped in the middle of a record picks it up on the next call. */
        BIO_set_retry_read(bio);
    }
    return -1;
}

static int shiba_bwrite(BIO *bio, const char *in, int len) {
    intptr_t put;
    if (in == NULL || len <= 0) {
        return 0;
    }
    BIO_clear_retry_flags(bio);
    put = shiba_rt_net_send((int)(intptr_t)BIO_get_data(bio), (const unsigned char *)in,
                            (size_t)len);
    if (put >= 0) {
        return (int)put;
    }
    sock_fail(put);
    if (put == -EAGAIN) {
        BIO_set_retry_write(bio);
    }
    return -1;
}

static long shiba_bctrl(BIO *bio, int cmd, long num, void *ptr) {
    if (cmd == BIO_CTRL_EOF) {
        /* OpenSSL 3 asks this to tell a closed connection from a failed read. */
        return BIO_test_flags(bio, BIO_FLAGS_IN_EOF) != 0;
    }
    (void)num;
    (void)ptr;
    return cmd == BIO_CTRL_FLUSH ? 1 : 0;
}

static BIO_METHOD *shiba_bio_method = NULL;
static INIT_ONCE shiba_bio_once = INIT_ONCE_STATIC_INIT;

static BOOL CALLBACK make_bio_method(PINIT_ONCE once, PVOID parameter, PVOID *context) {
    (void)once;
    (void)parameter;
    (void)context;
    shiba_bio_method = BIO_meth_new(BIO_get_new_index() | BIO_TYPE_SOURCE_SINK, "shiba socket");
    if (shiba_bio_method != NULL) {
        BIO_meth_set_read(shiba_bio_method, shiba_bread);
        BIO_meth_set_write(shiba_bio_method, shiba_bwrite);
        BIO_meth_set_ctrl(shiba_bio_method, shiba_bctrl);
    }
    return TRUE;
}

/* `SSL_set_fd` for socket `fd`: 1, or 0 when no BIO could be made. */
static int set_socket(SSL *ssl, int fd) {
    BIO *bio;
    InitOnceExecuteOnce(&shiba_bio_once, make_bio_method, NULL, NULL);
    if (shiba_bio_method == NULL) {
        return 0;
    }
    bio = BIO_new(shiba_bio_method);
    if (bio == NULL) {
        return 0;
    }
    BIO_set_data(bio, (void *)(intptr_t)fd);
    BIO_set_init(bio, 1);
    SSL_set_bio(ssl, bio, bio);
    return 1;
}
#else
static int sock_would_block(void) { return errno == EAGAIN || errno == EWOULDBLOCK; }
static int sock_quiet(void) { return errno == 0; }
static void sock_clear(void) { errno = 0; }
static int set_socket(SSL *ssl, int fd) { return SSL_set_fd(ssl, fd) == 1; }
#endif

// A context owns the SSL_CTX a server's sessions are made from; a session owns
// its SSL and, on the client side, the SSL_CTX that SSL was made from, so one
// free closes both.
typedef struct {
    SSL_CTX *ctx;
} shiba_context;

typedef struct {
    SSL *ssl;
    SSL_CTX *ctx;
    // For a session whose transport the caller drives: SSL reads `rbio`, which
    // the caller fills with the bytes it received, and writes `wbio`, which
    // the caller drains into its transport. NULL for a socket session.
    BIO *rbio;
    BIO *wbio;
} shiba_session;

/// A memory BIO that reports "no data yet" instead of end of stream.
static BIO *mem_bio(void) {
    BIO *bio = BIO_new(BIO_s_mem());
    if (bio != NULL) {
        BIO_set_mem_eof_return(bio, -1);
    }
    return bio;
}

static void set_err(char *err, int32_t cap, const char *format, ...) {
    va_list args;
    if (err == NULL || cap <= 0) {
        return;
    }
    va_start(args, format);
    vsnprintf(err, (size_t)cap, format, args);
    va_end(args);
}

/// The queued OpenSSL error as text, or `fallback` when the queue is empty.
static void set_ssl_err(char *err, int32_t cap, const char *fallback) {
    unsigned long code = ERR_get_error();
    char text[256];
    if (code == 0) {
        set_err(err, cap, "%s", fallback);
        return;
    }
    ERR_error_string_n(code, text, sizeof(text));
    set_err(err, cap, "%s: %s", fallback, text);
}

static X509 *read_cert(const char *pem, int32_t len) {
    X509 *cert;
    BIO *bio;
    if (pem == NULL || len <= 0) {
        return NULL;
    }
    bio = BIO_new_mem_buf(pem, len);
    if (bio == NULL) {
        return NULL;
    }
    cert = PEM_read_bio_X509(bio, NULL, NULL, NULL);
    BIO_free(bio);
    return cert;
}

static EVP_PKEY *read_key(const char *pem, int32_t len) {
    EVP_PKEY *key;
    BIO *bio;
    if (pem == NULL || len <= 0) {
        return NULL;
    }
    bio = BIO_new_mem_buf(pem, len);
    if (bio == NULL) {
        return NULL;
    }
    key = PEM_read_bio_PrivateKey(bio, NULL, NULL, NULL);
    BIO_free(bio);
    return key;
}

/// Writes the SHA-256 of a certificate's DER into `out32`.
static int32_t digest_of(X509 *cert, uint8_t *out32) {
    unsigned int len = 0;
    if (X509_digest(cert, EVP_sha256(), out32, &len) != 1 || len != 32) {
        return -1;
    }
    return 0;
}

int32_t shiba_tls_version(char *out, int32_t cap) {
    const char *text = OPENSSL_VERSION_TEXT;
    size_t len = strlen(text);
    if (cap <= 0 || (size_t)cap <= len) {
        return -1;
    }
    memcpy(out, text, len);
    out[len] = '\0';
    return (int32_t)len;
}

int64_t shiba_tls_context(const char *cert_pem, int32_t cert_len,
                        const char *key_pem, int32_t key_len,
                        char *err, int32_t err_cap) {
    X509 *cert = read_cert(cert_pem, cert_len);
    EVP_PKEY *key;
    SSL_CTX *ctx;
    shiba_context *holder;

    if (cert == NULL) {
        set_err(err, err_cap, "the certificate is not a PEM certificate");
        return 0;
    }
    key = read_key(key_pem, key_len);
    if (key == NULL) {
        X509_free(cert);
        set_err(err, err_cap, "the key is not a PEM private key");
        return 0;
    }
    if (X509_check_private_key(cert, key) != 1) {
        X509_free(cert);
        EVP_PKEY_free(key);
        set_err(err, err_cap, "the certificate and the key do not belong together");
        return 0;
    }
    ctx = SSL_CTX_new(TLS_server_method());
    if (ctx == NULL) {
        X509_free(cert);
        EVP_PKEY_free(key);
        set_ssl_err(err, err_cap, "cannot create a TLS context");
        return 0;
    }
    if (SSL_CTX_use_certificate(ctx, cert) != 1 || SSL_CTX_use_PrivateKey(ctx, key) != 1) {
        SSL_CTX_free(ctx);
        X509_free(cert);
        EVP_PKEY_free(key);
        set_ssl_err(err, err_cap, "the TLS context refused the certificate or key");
        return 0;
    }
    X509_free(cert);
    EVP_PKEY_free(key);
    // TLS 1.2 is the floor.
    SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION);
    SSL_CTX_set_options(ctx, SSL_OP_NO_RENEGOTIATION);
    SSL_CTX_set_mode(ctx, SSL_MODE_AUTO_RETRY);
    holder = (shiba_context *)calloc(1, sizeof(shiba_context));
    if (holder == NULL) {
        SSL_CTX_free(ctx);
        set_err(err, err_cap, "out of memory");
        return 0;
    }
    holder->ctx = ctx;
    return (int64_t)(intptr_t)holder;
}

void shiba_tls_context_free(int64_t context) {
    shiba_context *holder = (shiba_context *)(intptr_t)context;
    if (holder == NULL) {
        return;
    }
    SSL_CTX_free(holder->ctx);
    free(holder);
}

int64_t shiba_tls_accept(int64_t context, int32_t fd, char *err, int32_t err_cap) {
    shiba_context *holder = (shiba_context *)(intptr_t)context;
    shiba_session *session;
    SSL *ssl;

    if (holder == NULL) {
        set_err(err, err_cap, "the TLS context is not open");
        return 0;
    }
    ssl = SSL_new(holder->ctx);
    if (ssl == NULL) {
        set_ssl_err(err, err_cap, "cannot create a TLS session");
        return 0;
    }
    if (!set_socket(ssl, fd) || SSL_accept(ssl) != 1) {
        set_ssl_err(err, err_cap, "the TLS handshake failed");
        SSL_free(ssl);
        return 0;
    }
    session = (shiba_session *)calloc(1, sizeof(shiba_session));
    if (session == NULL) {
        SSL_free(ssl);
        set_err(err, err_cap, "out of memory");
        return 0;
    }
    session->ssl = ssl;
    session->ctx = NULL;
    return (int64_t)(intptr_t)session;
}

/// A server session over a memory BIO pair instead of a socket: the caller
/// drives the record layer, as `shiba_tls_client_mem` does for a client.
int64_t shiba_tls_accept_mem(int64_t context, char *err, int32_t err_cap) {
    shiba_context *holder = (shiba_context *)(intptr_t)context;
    shiba_session *session;
    SSL *ssl;
    BIO *rbio = NULL;
    BIO *wbio = NULL;

    if (holder == NULL) {
        set_err(err, err_cap, "the TLS context is not open");
        return 0;
    }
    ssl = SSL_new(holder->ctx);
    if (ssl == NULL) {
        set_ssl_err(err, err_cap, "cannot create a TLS session");
        return 0;
    }
    rbio = mem_bio();
    wbio = mem_bio();
    if (rbio == NULL || wbio == NULL) {
        BIO_free(rbio);
        BIO_free(wbio);
        SSL_free(ssl);
        set_err(err, err_cap, "cannot create the transport buffers");
        return 0;
    }    SSL_set_bio(ssl, rbio, wbio);
    SSL_set_accept_state(ssl);
    session = (shiba_session *)calloc(1, sizeof(shiba_session));
    if (session == NULL) {
        SSL_free(ssl);
        set_err(err, err_cap, "out of memory");
        return 0;
    }
    session->ssl = ssl;
    session->ctx = NULL;
    session->rbio = rbio;
    session->wbio = wbio;
    return (int64_t)(intptr_t)session;
}

// The system trust roots beside OpenSSL's default paths, which a
// static build carries from the build machine.

/// Index of the first of `paths` that is a regular file, or -1.
static int first_file(const char *const *paths, int count) {
    for (int at = 0; at < count; at++) {
        struct stat info;
        if (stat(paths[at], &info) == 0 && S_ISREG(info.st_mode)) {
            return at;
        }
    }
    return -1;
}

int32_t shiba_tls_first_file(const char *paths_nl, int32_t len) {
    char *copy = malloc((size_t)len + 1);
    if (copy == NULL) {
        return -1;
    }
    memcpy(copy, paths_nl, (size_t)len);
    copy[len] = 0;
    int32_t found = -1;
    int32_t at = 0;
    for (char *path = copy; found < 0; at++) {
        char *end = strchr(path, '\n');
        if (end != NULL) {
            *end = 0;
        }
        const char *one[1] = {path};
        if (first_file(one, 1) == 0) {
            found = at;
        }
        if (end == NULL) {
            break;
        }
        path = end + 1;
    }
    free(copy);
    return found;
}

#ifdef __linux__
/// The certificates `store` holds now.
static int store_size(X509_STORE *store) {
#if OPENSSL_VERSION_NUMBER >= 0x30300000L
    STACK_OF(X509_OBJECT) *objects = X509_STORE_get1_objects(store);
    int size = objects == NULL ? 0 : sk_X509_OBJECT_num(objects);
    sk_X509_OBJECT_pop_free(objects, X509_OBJECT_free);
    return size;
#else
    return sk_X509_OBJECT_num(X509_STORE_get0_objects(store));
#endif
}
#endif

// How the trust settings of one certificate decide. A domain's
// settings array is read entry by entry, stricter than rustls-native-certs
// (which admits on Unspecified-only settings, a failed lookup, or the user
// domain overriding a Deny): fail closed. An empty
// array is a trusted root; an entry whose policy is not SSL is skipped; its
// result (TrustRoot when absent) decides unless it is Unspecified or Invalid.
// A constrained entry (an application, policy string, key usage or allowed
// error) cannot make a global anchor, so its trust is skipped; its Deny
// still excludes.
enum { TRUST_NONE = 0, TRUST_YES = 1, TRUST_DENY = 2 };
enum { POLICY_NONE = 0, POLICY_SSL = 1, POLICY_OTHER = 2 };
enum { RESULT_TRUST_ROOT = 1, RESULT_TRUST_AS_ROOT = 2, RESULT_DENY = 3 };

/// One domain's verdict from its `n` entries (`policy`, `result` -1 = absent,
/// `constrained`).
static int settings_verdict(const int32_t *policy, const int32_t *result,
                            const int32_t *constrained, int32_t n) {
    if (n == 0) {
        return TRUST_YES;
    }
    // Every entry is read: a Deny anywhere excludes (fail closed).
    int verdict = TRUST_NONE;
    for (int32_t at = 0; at < n; at++) {
        if (policy[at] == POLICY_OTHER) {
            continue;
        }
        int32_t got = result[at] < 0 ? RESULT_TRUST_ROOT : result[at];
        if (got == RESULT_DENY) {
            return TRUST_DENY;
        }
        if ((got == RESULT_TRUST_ROOT || got == RESULT_TRUST_AS_ROOT) && !constrained[at]) {
            verdict = TRUST_YES;
        }
    }
    return verdict;
}

/// Whether the verdicts of every domain, or-ed together, admit the cert: a
/// Deny in any domain wins over a trust in another.
static int verdicts_admit(int verdicts) {
    return verdicts == TRUST_YES;
}

int32_t shiba_tls_trust_verdict(const int32_t *spec, int32_t len) {
    int verdicts = 0;
    int32_t at = 0;
    while (at < len) {
        int32_t n = spec[at++];
        if (n < 0) {
            continue;
        }
        if (n > (len - at) / 3) {
            return -1;
        }
        int32_t policy[64], result[64], constrained[64];
        if (n > 64) {
            return -1;
        }
        for (int32_t i = 0; i < n; i++) {
            policy[i] = spec[at++];
            result[i] = spec[at++];
            constrained[i] = spec[at++];
        }
        verdicts |= settings_verdict(policy, result, constrained, n);
    }
    return verdicts_admit(verdicts);
}

#ifdef __APPLE__
typedef const void *cf_ref;

/// Security.framework and CoreFoundation, opened on first use (startup budget).
struct sec_api {
    int32_t (*copy_certs)(uint32_t, cf_ref *);
    int32_t (*copy_settings)(cf_ref, uint32_t, cf_ref *);
    cf_ref (*copy_data)(cf_ref);
    cf_ref (*policy_props)(cf_ref);
    long (*array_count)(cf_ref);
    cf_ref (*array_at)(cf_ref, long);
    cf_ref (*dict_get)(cf_ref, cf_ref);
    uint8_t (*equal)(cf_ref, cf_ref);
    uint8_t (*number)(cf_ref, long, void *);
    const uint8_t *(*data_bytes)(cf_ref);
    long (*data_len)(cf_ref);
    cf_ref (*string)(cf_ref, const char *, uint32_t);
    void (*release)(cf_ref);
    cf_ref policy_oid, apple_ssl, key_policy, key_result;
    cf_ref key_constraints[4];
};

/// Releases the key strings `sec_api_open` made.
static void sec_api_close(struct sec_api *api) {
    cf_ref keys[6] = {api->key_policy, api->key_result, api->key_constraints[0],
                      api->key_constraints[1], api->key_constraints[2], api->key_constraints[3]};
    for (int i = 0; i < 6; i++) {
        if (keys[i] != NULL) {
            api->release(keys[i]);
        }
    }
}

static int sec_api_open(struct sec_api *api) {
    memset(api, 0, sizeof *api);
    void *sec = dlopen("/System/Library/Frameworks/Security.framework/Security",
                       RTLD_LAZY | RTLD_LOCAL);
    void *cf = dlopen("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
                      RTLD_LAZY | RTLD_LOCAL);
    if (sec == NULL || cf == NULL) {
        return 0;
    }
    *(void **)&api->copy_certs = dlsym(sec, "SecTrustSettingsCopyCertificates");
    *(void **)&api->copy_settings = dlsym(sec, "SecTrustSettingsCopyTrustSettings");
    *(void **)&api->copy_data = dlsym(sec, "SecCertificateCopyData");
    *(void **)&api->policy_props = dlsym(sec, "SecPolicyCopyProperties");
    *(void **)&api->array_count = dlsym(cf, "CFArrayGetCount");
    *(void **)&api->array_at = dlsym(cf, "CFArrayGetValueAtIndex");
    *(void **)&api->dict_get = dlsym(cf, "CFDictionaryGetValue");
    *(void **)&api->equal = dlsym(cf, "CFEqual");
    *(void **)&api->number = dlsym(cf, "CFNumberGetValue");
    *(void **)&api->data_bytes = dlsym(cf, "CFDataGetBytePtr");
    *(void **)&api->data_len = dlsym(cf, "CFDataGetLength");
    *(void **)&api->string = dlsym(cf, "CFStringCreateWithCString");
    *(void **)&api->release = dlsym(cf, "CFRelease");
    cf_ref *oid = dlsym(sec, "kSecPolicyOid");
    cf_ref *ssl = dlsym(sec, "kSecPolicyAppleSSL");
    if (!api->copy_certs || !api->copy_settings || !api->copy_data || !api->policy_props ||
        !api->array_count || !api->array_at || !api->dict_get || !api->equal ||
        !api->number || !api->data_bytes || !api->data_len || !api->string ||
        !api->release || !oid || !ssl) {
        return 0;
    }
    api->policy_oid = *oid;
    api->apple_ssl = *ssl;
    // kCFStringEncodingUTF8; the keys are CFSTR macros, not symbols.
    api->key_policy = api->string(NULL, "kSecTrustSettingsPolicy", 0x08000100);
    api->key_result = api->string(NULL, "kSecTrustSettingsResult", 0x08000100);
    static const char *const constraints[4] = {
        "kSecTrustSettingsApplication", "kSecTrustSettingsPolicyString",
        "kSecTrustSettingsKeyUsage", "kSecTrustSettingsAllowedError"};
    int made = api->key_policy != NULL && api->key_result != NULL;
    for (int i = 0; i < 4; i++) {
        api->key_constraints[i] = api->string(NULL, constraints[i], 0x08000100);
        made = made && api->key_constraints[i] != NULL;
    }
    if (!made) {
        sec_api_close(api);
    }
    return made;
}

/// `cert`'s verdict in `domain`.
static int domain_verdict(struct sec_api *api, cf_ref cert, uint32_t domain) {
    cf_ref settings = NULL;
    if (api->copy_settings(cert, domain, &settings) != 0 || settings == NULL) {
        return TRUST_NONE;
    }
    long n = api->array_count(settings);
    if (n > 64) {
        api->release(settings);
        return TRUST_DENY;  // unread entries could deny: fail closed
    }
    int32_t policy[64], result[64], constrained[64];
    for (long at = 0; at < n; at++) {
        cf_ref entry = api->array_at(settings, at);
        cf_ref pol = api->dict_get(entry, api->key_policy);
        policy[at] = POLICY_NONE;
        if (pol != NULL) {
            policy[at] = POLICY_OTHER;
            cf_ref props = api->policy_props(pol);
            if (props != NULL) {
                cf_ref oid = api->dict_get(props, api->policy_oid);
                if (oid != NULL && api->equal(oid, api->apple_ssl)) {
                    policy[at] = POLICY_SSL;
                }
                api->release(props);
            }
        }
        cf_ref num = api->dict_get(entry, api->key_result);
        int32_t value = -1;
        // kCFNumberSInt32Type
        if (num != NULL && !api->number(num, 3, &value)) {
            value = -1;
        }
        result[at] = value;
        constrained[at] = 0;
        for (int i = 0; i < 4; i++) {
            constrained[at] |= api->dict_get(entry, api->key_constraints[i]) != NULL;
        }
    }
    api->release(settings);
    return settings_verdict(policy, result, constrained, (int32_t)n);
}

struct root { uint8_t *der; long len; int verdicts; };

// The admitted roots, read once per process: racing first connects share it.
static STACK_OF(X509) *macos_roots;
static pthread_once_t macos_roots_once = PTHREAD_ONCE_INIT;

/// Reads the roots the user, admin and system trust settings admit for SSL.
static void load_macos_roots(void) {
    macos_roots = sk_X509_new_null();
    struct sec_api api;
    if (macos_roots == NULL || !sec_api_open(&api)) {
        return;
    }
    struct root *roots = NULL;
    long count = 0, cap = 0;
    for (uint32_t domain = 0; domain < 3; domain++) {  // user, admin, system
        cf_ref certs = NULL;
        if (api.copy_certs(domain, &certs) != 0 || certs == NULL) {
            continue;
        }
        long n = api.array_count(certs);
        for (long at = 0; at < n; at++) {
            cf_ref cert = api.array_at(certs, at);
            cf_ref data = api.copy_data(cert);
            if (data == NULL) {
                continue;
            }
            const uint8_t *der = api.data_bytes(data);
            long len = api.data_len(data);
            long found = -1;
            for (long i = 0; i < count && found < 0; i++) {
                if (roots[i].len == len && memcmp(roots[i].der, der, (size_t)len) == 0) {
                    found = i;
                }
            }
            if (found < 0 && count == cap) {
                long grown = cap ? cap * 2 : 256;
                struct root *more = realloc(roots, (size_t)grown * sizeof *roots);
                if (more != NULL) {
                    roots = more;
                    cap = grown;
                }
            }
            if (found < 0 && count < cap) {
                uint8_t *copy = malloc((size_t)len);
                if (copy != NULL) {
                    memcpy(copy, der, (size_t)len);
                    roots[count] = (struct root){copy, len, 0};
                    found = count++;
                }
            }
            if (found >= 0) {
                roots[found].verdicts |= domain_verdict(&api, cert, domain);
            }
            api.release(data);
        }
        api.release(certs);
    }
    for (long i = 0; i < count; i++) {
        if (verdicts_admit(roots[i].verdicts)) {
            const uint8_t *der = roots[i].der;
            X509 *cert = d2i_X509(NULL, &der, roots[i].len);
            if (cert != NULL && !sk_X509_push(macos_roots, cert)) {
                X509_free(cert);
            }
        }
        free(roots[i].der);
    }
    free(roots);
    sec_api_close(&api);
    ERR_clear_error();
}

/// Adds the admitted macOS roots to `store`; how many it added.
static int add_macos_roots(X509_STORE *store) {
    pthread_once(&macos_roots_once, load_macos_roots);
    if (macos_roots == NULL) {
        return 0;
    }
    int added = 0;
    for (int i = 0; i < sk_X509_num(macos_roots); i++) {
        added += X509_STORE_add_cert(store, sk_X509_value(macos_roots, i)) == 1;
    }
    ERR_clear_error();
    return added;
}
#endif

#ifdef __linux__
// The distributions' bundles, first existing wins.
static const char *const linux_bundles[] = {
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
};

/// Adds the first bundle and the hashed `/etc/ssl/certs` dir.
static int add_linux_bundle(X509_STORE *store) {
    int before = store_size(store);
    int at = first_file(linux_bundles, (int)(sizeof linux_bundles / sizeof *linux_bundles));
    if (at >= 0) {
        X509_STORE_load_file(store, linux_bundles[at]);
    }
    struct stat info;
    if (stat("/etc/ssl/certs", &info) == 0 && S_ISDIR(info.st_mode)) {
        X509_STORE_load_path(store, "/etc/ssl/certs");
    }
    ERR_clear_error();
    return store_size(store) - before;
}
#endif

#ifdef _WIN32
/// Whether the store marks `cert` as usable for TLS server authentication: no
/// enhanced-key-usage restriction at all, or one that lists server auth.
static int usable_for_server_auth(PCCERT_CONTEXT cert) {
    DWORD size = 0;
    if (!CertGetEnhancedKeyUsage(cert, 0, NULL, &size)) {
        return 0;
    }
    PCERT_ENHKEY_USAGE usage = malloc(size);
    if (usage == NULL) {
        return 0;
    }
    int usable = 0;
    if (CertGetEnhancedKeyUsage(cert, 0, usage, &size)) {
        if (usage->cUsageIdentifier == 0) {
            // Empty with CRYPT_E_NOT_FOUND: valid for every use. Empty otherwise: for none.
            usable = GetLastError() == (DWORD)CRYPT_E_NOT_FOUND;
        }
        for (DWORD at = 0; at < usage->cUsageIdentifier && !usable; at++) {
            usable = strcmp(usage->rgpszUsageIdentifier[at], szOID_PKIX_KP_SERVER_AUTH) == 0;
        }
    }
    free(usage);
    return usable;
}

/// Adds the current user's trusted roots (the `ROOT` system store, which includes
/// the machine's and group policy's) that are usable for server authentication.
static int add_windows_roots(X509_STORE *store) {
    HCERTSTORE roots = CertOpenSystemStoreW(0, L"ROOT");
    if (roots == NULL) {
        return 0;
    }
    int added = 0;
    PCCERT_CONTEXT cert = NULL;
    while ((cert = CertEnumCertificatesInStore(roots, cert)) != NULL) {
        if (!usable_for_server_auth(cert)) {
            continue;
        }
        const unsigned char *der = cert->pbCertEncoded;
        X509 *x509 = d2i_X509(NULL, &der, (long)cert->cbCertEncoded);
        if (x509 != NULL) {
            if (X509_STORE_add_cert(store, x509) == 1) {
                added++;
            }
            X509_free(x509);
        }
    }
    CertCloseStore(roots, 0);
    ERR_clear_error();
    return added;
}
#endif

/// Adds the platform's roots to `store`; how many certificates it added.
static int add_system_roots(X509_STORE *store) {
#if defined(__APPLE__)
    return add_macos_roots(store);
#elif defined(_WIN32)
    return add_windows_roots(store);
#elif defined(__linux__)
    return store_size(store) == 0 ? add_linux_bundle(store) : 0;
#else
    (void)store;
    return 0;
#endif
}

/// Whether `SSL_CERT_FILE`/`SSL_CERT_DIR` replace the defaults (OpenSSL's rule).
static int cert_env_set(void) {
    const char *file = getenv(X509_get_default_cert_file_env());
    const char *dir = getenv(X509_get_default_cert_dir_env());
    return (file != NULL && *file) || (dir != NULL && *dir);
}

int32_t shiba_tls_system_roots(void) {
    X509_STORE *store = X509_STORE_new();
    if (store == NULL) {
        return -1;
    }
    int added = add_system_roots(store);
    X509_STORE_free(store);
    return added;
}

// One client SSL_CTX per mode for the process. Loading the trust store
// (`SSL_CTX_set_default_verify_paths`) took ~23 ms per connect.
static SSL_CTX *client_ctxs[2];

/// The shared client context, verifying (1) or not (0), with a reference
/// the caller frees; NULL with `err` set when it cannot be made.
static SSL_CTX *client_ctx(int verify, char *err, int32_t err_cap) {
    SSL_CTX *ctx = __atomic_load_n(&client_ctxs[verify], __ATOMIC_ACQUIRE);
    if (ctx == NULL) {
        SSL_CTX *made = SSL_CTX_new(TLS_client_method());
        if (made == NULL) {
            set_ssl_err(err, err_cap, "cannot create a TLS context");
            return NULL;
        }
        SSL_CTX_set_min_proto_version(made, TLS1_2_VERSION);
        SSL_CTX_set_mode(made, SSL_MODE_AUTO_RETRY);
        // Unverified only for a pinned peer: the caller compares the
        // fingerprint with its pin before any data moves. Otherwise the chain
        // is checked against the system trust store and the name is matched.
        SSL_CTX_set_verify(made, verify ? SSL_VERIFY_PEER : SSL_VERIFY_NONE, NULL);
        if (verify && SSL_CTX_set_default_verify_paths(made) != 1) {
            SSL_CTX_free(made);
            set_ssl_err(err, err_cap, "the system trust store could not be loaded");
            return NULL;
        }
        if (verify && !cert_env_set()) {
            add_system_roots(SSL_CTX_get_cert_store(made));
        }
        // A racing thread's context wins; this one goes.
        if (__atomic_compare_exchange_n(&client_ctxs[verify], &ctx, made, 0,
                                        __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
            ctx = made;
        } else {
            SSL_CTX_free(made);
        }
    }
    SSL_CTX_up_ref(ctx);
    return ctx;
}

/// Builds both shared client contexts now (the first-use trust-store
/// load sat after a connect deadline was armed). 0 on success, -1 with `err`.
int32_t shiba_tls_warm(char *err, int32_t err_cap) {
    for (int verify = 0; verify < 2; verify++) {
        SSL_CTX *ctx = client_ctx(verify, err, err_cap);
        if (ctx == NULL) {
            return -1;
        }
        SSL_CTX_free(ctx);
    }
    return 0;
}

// A client SSL for `host`: the context that owns its roots, the SNI name and,
// when verifying, the name to match. `*ctx_out` receives the context, which the
// caller frees with the SSL. NULL on failure, with `err` filled.
static SSL *client_ssl(const char *host, int32_t host_len, int32_t verify_peer,
                       SSL_CTX **ctx_out, char *err, int32_t err_cap) {
    SSL_CTX *ctx;
    SSL *ssl;
    char *name = NULL;

    // A verified connect without a name would check the chain but no host.
    if (verify_peer && (host == NULL || host_len <= 0 ||
                        memchr(host, '\0', (size_t)host_len) != NULL)) {
        set_err(err, err_cap, "a verified connect needs a host name without NUL");
        return NULL;
    }
    ctx = client_ctx(verify_peer ? 1 : 0, err, err_cap);
    if (ctx == NULL) {
        return NULL;
    }
    ssl = SSL_new(ctx);
    if (ssl == NULL) {
        SSL_CTX_free(ctx);
        set_ssl_err(err, err_cap, "cannot create a TLS session");
        return NULL;
    }
    if (host != NULL && host_len > 0) {
        name = (char *)malloc((size_t)host_len + 1);
        if (name == NULL) {
            SSL_free(ssl);
            SSL_CTX_free(ctx);
            set_err(err, err_cap, "out of memory");
            return NULL;
        }
        memcpy(name, host, (size_t)host_len);
        name[host_len] = '\0';
        SSL_set_tlsext_host_name(ssl, name);
        if (verify_peer) {
            struct in_addr v4;
            struct in6_addr v6;
            int is_address = inet_pton(AF_INET, name, &v4) == 1 ||
                inet_pton(AF_INET6, name, &v6) == 1;
            int matched = is_address
                ? X509_VERIFY_PARAM_set1_ip_asc(SSL_get0_param(ssl), name)
                : SSL_set1_host(ssl, name);
            if (matched != 1) {
                SSL_free(ssl);
                SSL_CTX_free(ctx);
                free(name);
                set_err(err, err_cap, "the name to verify against could not be set");
                return NULL;
            }
        }
        free(name);
    }
    *ctx_out = ctx;
    return ssl;
}

int64_t shiba_tls_connect(int32_t fd, const char *host, int32_t host_len,
                        uint8_t *fingerprint32, int32_t verify_peer, char *err,
                        int32_t err_cap) {
    SSL_CTX *ctx = NULL;
    SSL *ssl;
    X509 *peer;
    shiba_session *session;

    ssl = client_ssl(host, host_len, verify_peer, &ctx, err, err_cap);
    if (ssl == NULL) {
        return 0;
    }
    if (!set_socket(ssl, fd) || SSL_connect(ssl) != 1) {
        long verify = SSL_get_verify_result(ssl);
        if (verify_peer && verify != X509_V_OK) {
            set_err(err, err_cap, "the certificate could not be verified: %s",
                    X509_verify_cert_error_string(verify));
        } else {
            set_ssl_err(err, err_cap, "the TLS handshake failed");
        }
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        return 0;
    }
    peer = SSL_get1_peer_certificate(ssl);
    if (peer == NULL) {
        set_err(err, err_cap, "the peer presented no certificate");
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        return 0;
    }
    if (digest_of(peer, fingerprint32) != 0) {
        X509_free(peer);
        set_err(err, err_cap, "the peer's certificate cannot be hashed");
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        return 0;
    }
    X509_free(peer);
    session = (shiba_session *)calloc(1, sizeof(shiba_session));
    if (session == NULL) {
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        set_err(err, err_cap, "out of memory");
        return 0;
    }
    session->ssl = ssl;
    session->ctx = ctx;
    return (int64_t)(intptr_t)session;
}

/* ---- TLS over a memory BIO pair ---- */
// A client session whose record layer runs over a memory BIO pair, so its
// transport can be anything the caller reads and writes (TLS over TLS, say).
// The calls return: >0 a count, 0 done, -2 the caller must feed bytes
// (`shiba_tls_mem_in`), -3 it must drain them (`shiba_tls_mem_out`), -4 EOF
// without close_notify, -1 an error.

int64_t shiba_tls_client_mem(const char *host, int32_t host_len, int32_t verify_peer,
                             char *err, int32_t err_cap) {
    SSL_CTX *ctx = NULL;
    SSL *ssl;
    BIO *rbio = NULL;
    BIO *wbio = NULL;
    shiba_session *session;

    ssl = client_ssl(host, host_len, verify_peer, &ctx, err, err_cap);
    if (ssl == NULL) {
        return 0;
    }
    rbio = mem_bio();
    wbio = mem_bio();
    if (rbio == NULL || wbio == NULL) {
        BIO_free(rbio);
        BIO_free(wbio);
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        set_err(err, err_cap, "cannot create the transport buffers");
        return 0;
    }    // The SSL owns both from here, so `SSL_free` frees them.
    SSL_set_bio(ssl, rbio, wbio);
    // With a memory pair nothing else says which side this is.
    SSL_set_connect_state(ssl);
    session = (shiba_session *)calloc(1, sizeof(shiba_session));
    if (session == NULL) {
        SSL_free(ssl);
        SSL_CTX_free(ctx);
        set_err(err, err_cap, "out of memory");
        return 0;
    }
    session->ssl = ssl;
    session->ctx = ctx;
    session->rbio = rbio;
    session->wbio = wbio;
    return (int64_t)(intptr_t)session;
}

int32_t shiba_tls_mem_handshake(int64_t handle, char *err, int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int got;
    int reason;

    if (session == NULL) {
        set_err(err, err_cap, "no TLS session");
        return -1;
    }
    got = SSL_do_handshake(session->ssl);
    if (got == 1) {
        return 0;
    }
    reason = SSL_get_error(session->ssl, got);
    if (reason == SSL_ERROR_WANT_WRITE) {
        return -3;
    }
    if (reason == SSL_ERROR_WANT_READ) {
        return -2;
    }
    if (SSL_get_verify_result(session->ssl) != X509_V_OK) {
        set_err(err, err_cap, "the certificate could not be verified: %s",
                X509_verify_cert_error_string(SSL_get_verify_result(session->ssl)));
    } else {
        set_ssl_err(err, err_cap, "the TLS handshake failed");
    }
    return -1;
}

/// SHA-256 of the peer's leaf into `out32`: 0, or -1 with `err` filled.
int32_t shiba_tls_mem_fingerprint(int64_t handle, uint8_t *out32, char *err,
                                  int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    X509 *peer;

    if (session == NULL || out32 == NULL) {
        set_err(err, err_cap, "no TLS session");
        return -1;
    }
    peer = SSL_get1_peer_certificate(session->ssl);
    if (peer == NULL) {
        set_err(err, err_cap, "the peer presented no certificate");
        return -1;
    }
    if (digest_of(peer, out32) != 0) {
        X509_free(peer);
        set_err(err, err_cap, "the peer's certificate cannot be hashed");
        return -1;
    }
    X509_free(peer);
    return 0;
}

/// Ciphertext waiting to go out, into `buf`: its length, 0 when none.
int32_t shiba_tls_mem_out(int64_t handle, uint8_t *buf, int32_t len) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int got;

    if (session == NULL || buf == NULL || len <= 0) {
        return 0;
    }
    got = BIO_read(session->wbio, buf, len);
    return got > 0 ? got : 0;
}

/// Ciphertext the transport read: how much of it was taken, or -1.
int32_t shiba_tls_mem_in(int64_t handle, const uint8_t *buf, int32_t len) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int put;

    if (session == NULL || buf == NULL || len <= 0) {
        return -1;
    }
    put = BIO_write(session->rbio, buf, len);
    return put > 0 ? put : -1;
}

int32_t shiba_tls_mem_read(int64_t handle, uint8_t *buf, int32_t len, char *err,
                           int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int got;
    int reason;

    if (session == NULL || buf == NULL || len <= 0) {
        return 0;
    }
    got = SSL_read(session->ssl, buf, len);
    if (got > 0) {
        return (int32_t)got;
    }
    reason = SSL_get_error(session->ssl, got);
    if (reason == SSL_ERROR_ZERO_RETURN) {
        return 0;
    }
    if (reason == SSL_ERROR_WANT_WRITE) {
        return -3;
    }
    if (reason == SSL_ERROR_WANT_READ) {
        return -2;
    }
    if (reason == SSL_ERROR_SYSCALL && got == 0 && ERR_peek_error() == 0) {
        return -4;
    }
    if (reason == SSL_ERROR_SSL &&
        ERR_GET_REASON(ERR_peek_error()) == SSL_R_UNEXPECTED_EOF_WHILE_READING) {
        ERR_clear_error();
        return -4;
    }
    set_ssl_err(err, err_cap, "the TLS connection failed");
    return -1;
}

int32_t shiba_tls_mem_write(int64_t handle, const uint8_t *buf, int32_t len, char *err,
                            int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int put;
    int reason;

    if (session == NULL || buf == NULL || len <= 0) {
        return 0;
    }
    put = SSL_write(session->ssl, buf, len);
    if (put > 0) {
        return (int32_t)put;
    }
    reason = SSL_get_error(session->ssl, put);
    if (reason == SSL_ERROR_WANT_WRITE) {
        return -3;
    }
    if (reason == SSL_ERROR_WANT_READ) {
        return -2;
    }
    set_ssl_err(err, err_cap, "the TLS connection failed");
    return -1;
}

/// Queues the close_notify: 0 done, -2/-3 as above, -1 an error.
int32_t shiba_tls_mem_shutdown(int64_t handle) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int got;
    int reason;

    if (session == NULL) {
        return -1;
    }
    got = SSL_shutdown(session->ssl);
    if (got >= 0) {
        return 0;
    }
    reason = SSL_get_error(session->ssl, got);
    return reason == SSL_ERROR_WANT_WRITE ? -3 : -2;
}

/// Frees a memory session; the BIO pair goes with the SSL.
void shiba_tls_mem_close(int64_t handle) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;

    if (session == NULL) {
        return;
    }
    SSL_free(session->ssl);
    SSL_CTX_free(session->ctx);
    free(session);
}
/* ---- end ---- */

int32_t shiba_tls_read(int64_t handle, uint8_t *buf, int32_t len, char *err,
                     int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int got;
    int reason;

    if (session == NULL || buf == NULL || len <= 0) {
        return 0;
    }
    got = SSL_read(session->ssl, buf, len);
    if (got > 0) {
        return (int32_t)got;
    }
    reason = SSL_get_error(session->ssl, got);
    if (reason == SSL_ERROR_ZERO_RETURN) {
        return 0;
    }
    if (reason == SSL_ERROR_WANT_READ || reason == SSL_ERROR_WANT_WRITE ||
        reason == SSL_ERROR_SYSCALL) {
        // A socket timeout surfaces here as EAGAIN, which is not a failure of
        // the connection: the caller decides whether to close it.
        if (sock_would_block()) {
            sock_clear();
            return -2;
        }
        if (got == 0 && reason == SSL_ERROR_SYSCALL && sock_quiet()) {
            // EOF without close_notify (OpenSSL 1.1's report): possibly a
            // truncation, not a clean end of stream.
            set_err(err, err_cap, "the peer closed without close_notify");
            return -3;
        }
        set_err(err, err_cap, "the TLS connection failed");
        return -1;
    }
    if (reason == SSL_ERROR_SSL &&
        ERR_GET_REASON(ERR_peek_error()) == SSL_R_UNEXPECTED_EOF_WHILE_READING) {
        // The same, as OpenSSL 3 reports it.
        ERR_clear_error();
        set_err(err, err_cap, "the peer closed without close_notify");
        return -3;
    }
    set_ssl_err(err, err_cap, "the TLS connection failed");
    return -1;
}

int32_t shiba_tls_write(int64_t handle, const uint8_t *buf, int32_t len, char *err,
                      int32_t err_cap) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    int put;
    int reason;

    if (session == NULL || buf == NULL || len <= 0) {
        return 0;
    }
    put = SSL_write(session->ssl, buf, len);
    if (put > 0) {
        return (int32_t)put;
    }
    reason = SSL_get_error(session->ssl, put);
    if (reason == SSL_ERROR_WANT_READ || reason == SSL_ERROR_WANT_WRITE ||
        reason == SSL_ERROR_SYSCALL) {
        if (sock_would_block()) {
            sock_clear();
            return -2;
        }
        set_err(err, err_cap, "the TLS connection failed");
        return -1;
    }
    set_ssl_err(err, err_cap, "the TLS connection failed");
    return -1;
}

int32_t shiba_tls_close(int64_t handle) {
    shiba_session *session = (shiba_session *)(intptr_t)handle;
    if (session == NULL) {
        return 0;
    }
    // One call sends the close_notify; a peer that already left cannot answer
    // it, and that is not an error worth reporting.
    SSL_shutdown(session->ssl);
    SSL_free(session->ssl);
    if (session->ctx != NULL) {
        SSL_CTX_free(session->ctx);
    }
    free(session);
    return 0;
}

int32_t shiba_tls_pem_fingerprint(const char *pem, int32_t pem_len, uint8_t *out32,
                                char *err, int32_t err_cap) {
    X509 *cert = read_cert(pem, pem_len);
    int32_t result;
    if (cert == NULL) {
        set_err(err, err_cap, "the PEM holds no certificate");
        return -1;
    }
    result = digest_of(cert, out32);
    X509_free(cert);
    if (result != 0) {
        set_err(err, err_cap, "the certificate cannot be hashed");
    }
    return result;
}

int32_t shiba_tls_pair_matches(const char *cert_pem, int32_t cert_len,
                             const char *key_pem, int32_t key_len, char *err,
                             int32_t err_cap) {
    X509 *cert = read_cert(cert_pem, cert_len);
    EVP_PKEY *key;
    int32_t result;

    if (cert == NULL) {
        set_err(err, err_cap, "the certificate is not a PEM certificate");
        return -2;
    }
    key = read_key(key_pem, key_len);
    if (key == NULL) {
        X509_free(cert);
        set_err(err, err_cap, "the key is not a PEM private key");
        return -2;
    }
    result = X509_check_private_key(cert, key) == 1 ? 0 : -1;
    if (result == -1) {
        set_err(err, err_cap, "the certificate and the key do not belong together");
    }
    EVP_PKEY_free(key);
    X509_free(cert);
    return result;
}

/// Adds one subjectAltName entry, classifying it by whether it parses as an
/// address. `names` is the comma-separated value X509V3_EXT_conf_nid takes.
static void append_name(char *names, size_t cap, const char *name) {
    struct in_addr v4;
    struct in6_addr v6;
    const char *kind = "DNS";
    size_t used = strlen(names);
    if (inet_pton(AF_INET, name, &v4) == 1 || inet_pton(AF_INET6, name, &v6) == 1) {
        kind = "IP";
    }
    if (used > 0) {
        snprintf(names + used, cap - used, ",%s:%s", kind, name);
    } else {
        snprintf(names, cap, "%s:%s", kind, name);
    }
}

int32_t shiba_tls_generate(const char *names_nl, int32_t names_len, uint8_t *out,
                         int32_t cap, char *err, int32_t err_cap) {
    EVP_PKEY *key = NULL;
    X509 *cert = NULL;
    X509_NAME *subject = NULL;
    BIGNUM *serial = NULL;
    ASN1_INTEGER *serial_int = NULL;
    ASN1_TIME *not_before = NULL;
    ASN1_TIME *not_after = NULL;
    BIO *cert_bio = NULL;
    BIO *key_bio = NULL;
    BUF_MEM *cert_mem = NULL;
    BUF_MEM *key_mem = NULL;
    char names[2048];
    char first[256];
    size_t total;
    int32_t result = -1;
    int32_t index = 0;

    names[0] = '\0';
    first[0] = '\0';
    while (index < names_len) {
        int32_t start = index;
        char one[256];
        int32_t len;
        while (index < names_len && names_nl[index] != '\n') {
            index++;
        }
        len = index - start;
        index++;
        if (len <= 0 || len >= (int32_t)sizeof(one)) {
            continue;
        }
        memcpy(one, names_nl + start, (size_t)len);
        one[len] = '\0';
        if (first[0] == '\0') {
            memcpy(first, one, (size_t)len + 1);
        }
        append_name(names, sizeof(names), one);
    }
    if (names[0] == '\0') {
        set_err(err, err_cap, "a certificate needs at least one name");
        return -1;
    }

    key = EVP_PKEY_Q_keygen(NULL, NULL, "EC", "P-256");
    if (key == NULL) {
        set_ssl_err(err, err_cap, "cannot generate an ECDSA P-256 key");
        goto done;
    }
    cert = X509_new();
    if (cert == NULL) {
        set_ssl_err(err, err_cap, "cannot create a certificate");
        goto done;
    }
    X509_set_version(cert, 2);
    serial = BN_new();
    serial_int = ASN1_INTEGER_new();
    if (serial == NULL || serial_int == NULL ||
        BN_rand(serial, 64, BN_RAND_TOP_ONE, BN_RAND_BOTTOM_ANY) != 1 ||
        BN_to_ASN1_INTEGER(serial, serial_int) == NULL ||
        X509_set_serialNumber(cert, serial_int) != 1) {
        set_ssl_err(err, err_cap, "cannot number the certificate");
        goto done;
    }
    if (X509_set_pubkey(cert, key) != 1) {
        set_ssl_err(err, err_cap, "cannot store the public key");
        goto done;
    }
    // `X509_get_subject_name` answers a const view of a field this function
    // owns and is about to fill in, which is what the cast says.
    subject = (X509_NAME *)X509_get_subject_name(cert);
    if (X509_NAME_add_entry_by_txt(subject, "CN", MBSTRING_ASC,
                                   (const unsigned char *)first,
                                   -1, -1, 0) != 1 ||
        X509_set_issuer_name(cert, subject) != 1) {
        set_ssl_err(err, err_cap, "cannot name the certificate");
        goto done;
    }
    // A window wide enough that a clock skewed years either way lands inside.
    not_before = ASN1_TIME_new();
    not_after = ASN1_TIME_new();
    if (not_before == NULL || not_after == NULL ||
        ASN1_TIME_set_string(not_before, "19750101000000Z") != 1 ||
        ASN1_TIME_set_string(not_after, "40960101000000Z") != 1 ||
        X509_set1_notBefore(cert, not_before) != 1 ||
        X509_set1_notAfter(cert, not_after) != 1) {
        set_ssl_err(err, err_cap, "cannot set the certificate's validity");
        goto done;
    }
    {
        X509V3_CTX context;
        X509_EXTENSION *ext;
        X509V3_set_ctx_nodb(&context);
        X509V3_set_ctx(&context, cert, cert, NULL, NULL, 0);
        ext = X509V3_EXT_conf_nid(NULL, &context, NID_basic_constraints, "critical,CA:FALSE");
        if (ext == NULL) {
            set_ssl_err(err, err_cap, "cannot add the basic constraints");
            goto done;
        }
        X509_add_ext(cert, ext, -1);
        X509_EXTENSION_free(ext);
        ext = X509V3_EXT_conf_nid(NULL, &context, NID_key_usage, "critical,digitalSignature");
        if (ext != NULL) {
            X509_add_ext(cert, ext, -1);
            X509_EXTENSION_free(ext);
        }
        ext = X509V3_EXT_conf_nid(NULL, &context, NID_ext_key_usage, "serverAuth");
        if (ext != NULL) {
            X509_add_ext(cert, ext, -1);
            X509_EXTENSION_free(ext);
        }
        ext = X509V3_EXT_conf_nid(NULL, &context, NID_subject_alt_name, names);
        if (ext == NULL) {
            set_ssl_err(err, err_cap, "cannot add the subject alternative names");
            goto done;
        }
        X509_add_ext(cert, ext, -1);
        X509_EXTENSION_free(ext);
    }
    if (X509_sign(cert, key, EVP_sha256()) <= 0) {
        set_ssl_err(err, err_cap, "cannot sign the certificate");
        goto done;
    }
    cert_bio = BIO_new(BIO_s_mem());
    key_bio = BIO_new(BIO_s_mem());
    if (cert_bio == NULL || key_bio == NULL ||
        PEM_write_bio_X509(cert_bio, cert) != 1 ||
        PEM_write_bio_PrivateKey(key_bio, key, NULL, NULL, 0, NULL, NULL) != 1) {
        set_ssl_err(err, err_cap, "cannot write the PEM pair");
        goto done;
    }
    BIO_get_mem_ptr(cert_bio, &cert_mem);
    BIO_get_mem_ptr(key_bio, &key_mem);
    total = cert_mem->length + 1 + key_mem->length;
    if ((int64_t)total > (int64_t)cap) {
        set_err(err, err_cap, "the PEM pair does not fit %d bytes", (int)cap);
        goto done;
    }
    memcpy(out, cert_mem->data, cert_mem->length);
    out[cert_mem->length] = '\0';
    memcpy(out + cert_mem->length + 1, key_mem->data, key_mem->length);
    result = (int32_t)total;

done:
    if (cert_bio != NULL) {
        BIO_free(cert_bio);
    }
    if (key_bio != NULL) {
        BIO_free(key_bio);
    }
    if (not_before != NULL) {
        ASN1_TIME_free(not_before);
    }
    if (not_after != NULL) {
        ASN1_TIME_free(not_after);
    }
    if (serial != NULL) {
        BN_free(serial);
    }
    if (serial_int != NULL) {
        ASN1_INTEGER_free(serial_int);
    }
    if (cert != NULL) {
        X509_free(cert);
    }
    if (key != NULL) {
        EVP_PKEY_free(key);
    }
    return result;
}
