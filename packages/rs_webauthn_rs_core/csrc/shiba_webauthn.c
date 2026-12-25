#include "shiba_webauthn.h"

#include <limits.h>
#include <openssl/bn.h>
#include <openssl/core_names.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/param_build.h>
#include <openssl/rsa.h>
#include <openssl/x509.h>
#include <string.h>

enum { COORDINATE = 66 };

static const char *const CURVES[] = {"", "prime256v1", "secp384r1", "secp521r1"};
static const int SIZES[] = {0, 32, 48, COORDINATE};

static BIGNUM *number(const uint8_t *bytes, int64_t len) {
    return len >= 0 && len <= INT_MAX ? BN_bin2bn(bytes, (int)len, NULL) : NULL;
}

static int is_public(EVP_PKEY *key) {
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new_from_pkey(NULL, key, NULL);
    int ok = ctx && EVP_PKEY_public_check(ctx) == 1;
    EVP_PKEY_CTX_free(ctx);
    return ok;
}

static EVP_PKEY *from_params(const char *type, OSSL_PARAM_BLD *build) {
    EVP_PKEY *key = NULL;
    OSSL_PARAM *params = OSSL_PARAM_BLD_to_param(build);
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new_from_name(NULL, type, NULL);
    if (!params || !ctx || EVP_PKEY_fromdata_init(ctx) <= 0 ||
        EVP_PKEY_fromdata(ctx, &key, EVP_PKEY_PUBLIC_KEY, params) <= 0) {
        EVP_PKEY_free(key);
        key = NULL;
    }
    EVP_PKEY_CTX_free(ctx);
    OSSL_PARAM_free(params);
    return key;
}

static EVP_PKEY *ec_key(int32_t kind, const BIGNUM *x, const BIGNUM *y) {
    uint8_t point[1 + 2 * COORDINATE];
    int size = SIZES[kind];
    EVP_PKEY *key = NULL;
    OSSL_PARAM_BLD *build = OSSL_PARAM_BLD_new();
    point[0] = 4; /* uncompressed */
    if (build && BN_bn2binpad(x, point + 1, size) == size &&
        BN_bn2binpad(y, point + 1 + size, size) == size &&
        OSSL_PARAM_BLD_push_utf8_string(build, OSSL_PKEY_PARAM_GROUP_NAME, CURVES[kind], 0) &&
        OSSL_PARAM_BLD_push_octet_string(build, OSSL_PKEY_PARAM_PUB_KEY, point,
                                         (size_t)(1 + 2 * size)))
        key = from_params("EC", build);
    OSSL_PARAM_BLD_free(build);
    if (key && !is_public(key)) {
        EVP_PKEY_free(key);
        key = NULL;
    }
    return key;
}

static EVP_PKEY *rsa_key(const BIGNUM *n, const BIGNUM *e) {
    EVP_PKEY *key = NULL;
    OSSL_PARAM_BLD *build = OSSL_PARAM_BLD_new();
    if (build && OSSL_PARAM_BLD_push_BN(build, OSSL_PKEY_PARAM_RSA_N, n) &&
        OSSL_PARAM_BLD_push_BN(build, OSSL_PKEY_PARAM_RSA_E, e))
        key = from_params("RSA", build);
    OSSL_PARAM_BLD_free(build);
    return key;
}

static EVP_PKEY *key_of(int32_t kind, const uint8_t *a, int64_t a_len, const uint8_t *b,
                        int64_t b_len) {
    EVP_PKEY *key = NULL;
    BIGNUM *first, *second;
    if (kind == 5 || kind == 6)
        return EVP_PKEY_new_raw_public_key(kind == 5 ? EVP_PKEY_ED25519 : EVP_PKEY_ED448, NULL,
                                           a, (size_t)a_len);
    first = number(a, a_len);
    second = number(b, b_len);
    if (first && second) {
        if (kind >= 1 && kind <= 3) key = ec_key(kind, first, second);
        if (kind == 4) key = rsa_key(first, second);
    }
    BN_free(second);
    BN_free(first);
    return key;
}

/* Uses up `key`. */
static int32_t verify(EVP_PKEY *key, int32_t algorithm, const uint8_t *signature,
                      int64_t signature_len, const uint8_t *data, int64_t data_len) {
    int32_t result = -1;
    EVP_PKEY_CTX *options = NULL;
    const EVP_MD *hash = algorithm == 3 ? NULL : EVP_sha256();
    EVP_MD_CTX *ctx = EVP_MD_CTX_new();
    if (key && ctx && algorithm >= 1 && algorithm <= 3 &&
        EVP_DigestVerifyInit(ctx, &options, hash, NULL, key) == 1 &&
        (algorithm != 2 || EVP_PKEY_CTX_set_rsa_padding(options, RSA_PKCS1_PADDING) > 0)) {
        /* An empty signature is a wrong one, which OpenSSL 3 cannot read for ES256. */
        int answer = signature_len <= 0 ? 0
                                        : EVP_DigestVerify(ctx, signature, (size_t)signature_len,
                                                           data, (size_t)data_len);
        result = answer == 1 ? 1 : answer == 0 ? 0 : -1;
    }
    EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(key);
    /* A TLS connection of this thread would take what is left for its own error. */
    ERR_clear_error();
    return result;
}

static X509 *cert_of(const uint8_t *der, int64_t len) {
    return len >= 0 && len <= LONG_MAX ? d2i_X509(NULL, &der, (long)len) : NULL;
}

/* The key of a certificate, which the caller frees. */
static EVP_PKEY *cert_key(const uint8_t *der, int64_t len) {
    X509 *cert = cert_of(der, len);
    EVP_PKEY *key = cert ? X509_get_pubkey(cert) : NULL;
    X509_free(cert);
    return key;
}

int32_t shiba_webauthn_key_check(int32_t kind, const uint8_t *a, int64_t a_len,
                                 const uint8_t *b, int64_t b_len) {
    EVP_PKEY *key = key_of(kind, a, a_len, b, b_len);
    int32_t ok = key != NULL;
    EVP_PKEY_free(key);
    ERR_clear_error();
    return ok;
}

int32_t shiba_webauthn_key_verify(int32_t kind, const uint8_t *a, int64_t a_len,
                                  const uint8_t *b, int64_t b_len, int32_t algorithm,
                                  const uint8_t *signature, int64_t signature_len,
                                  const uint8_t *data, int64_t data_len) {
    return verify(key_of(kind, a, a_len, b, b_len), algorithm, signature, signature_len, data,
                  data_len);
}

int32_t shiba_webauthn_cert_verify(const uint8_t *der, int64_t der_len, int32_t algorithm,
                                   const uint8_t *signature, int64_t signature_len,
                                   const uint8_t *data, int64_t data_len) {
    return verify(cert_key(der, der_len), algorithm, signature, signature_len, data, data_len);
}

int32_t shiba_webauthn_cert_key(const uint8_t *der, int64_t der_len) {
    EVP_PKEY *key = cert_key(der, der_len);
    int32_t ok = key != NULL;
    EVP_PKEY_free(key);
    ERR_clear_error();
    return ok;
}

int64_t shiba_webauthn_cert(const uint8_t *der, int64_t der_len, uint8_t *out, int64_t cap) {
    uint8_t *encoded = NULL;
    X509 *cert = cert_of(der, der_len);
    int64_t len = cert ? i2d_X509(cert, &encoded) : -1;
    if (len >= 0 && len <= cap) memcpy(out, encoded, (size_t)len);
    OPENSSL_free(encoded);
    X509_free(cert);
    ERR_clear_error();
    return len;
}

int32_t shiba_webauthn_cert_ec(const uint8_t *der, int64_t der_len, uint8_t *x,
                               int32_t *x_len, uint8_t *y, int32_t *y_len) {
    int32_t kind = -1;
    char group[64];
    size_t group_len = 0;
    BIGNUM *x_number = NULL;
    BIGNUM *y_number = NULL;
    EVP_PKEY *key = cert_key(der, der_len);
    if (key && EVP_PKEY_is_a(key, "EC") && is_public(key) &&
        EVP_PKEY_get_bn_param(key, OSSL_PKEY_PARAM_EC_PUB_X, &x_number) &&
        EVP_PKEY_get_bn_param(key, OSSL_PKEY_PARAM_EC_PUB_Y, &y_number)) {
        kind = 0;
        if (EVP_PKEY_get_utf8_string_param(key, OSSL_PKEY_PARAM_GROUP_NAME, group, sizeof group,
                                           &group_len))
            for (int32_t i = 1; i <= 3; i++)
                if (strcmp(group, CURVES[i]) == 0) kind = i;
        if (kind > 0) {
            if (BN_num_bytes(x_number) > COORDINATE || BN_num_bytes(y_number) > COORDINATE) {
                kind = -1;
            } else {
                *x_len = BN_bn2bin(x_number, x);
                *y_len = BN_bn2bin(y_number, y);
            }
        }
    }
    BN_free(x_number);
    BN_free(y_number);
    EVP_PKEY_free(key);
    ERR_clear_error();
    return kind;
}
