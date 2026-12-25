#include "shiba_ring.h"

#include <openssl/bn.h>
#include <openssl/core_names.h>
#include <openssl/ec.h>
#include <openssl/ecdsa.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/obj_mac.h>
#include <openssl/param_build.h>

enum { FIELD = 32, POINT = 65, TAG = 16 };

/* A failed call leaves its reason in the thread's queue, which a TLS connection
 * of the same thread would take for its own. */
static int32_t done(int ok) {
    ERR_clear_error();
    return ok ? 1 : 0;
}

int32_t shiba_ring_p256_public(const uint8_t *private_key, uint8_t *public_key) {
    int ok = 0;
    BN_CTX *ctx = BN_CTX_secure_new();
    BIGNUM *d = BN_secure_new();
    EC_GROUP *group = EC_GROUP_new_by_curve_name(NID_X9_62_prime256v1);
    EC_POINT *point = group ? EC_POINT_new(group) : NULL;
    if (ctx && d && point && BN_bin2bn(private_key, FIELD, d)) {
        BN_set_flags(d, BN_FLG_CONSTTIME);
        ok = !BN_is_zero(d) && BN_cmp(d, EC_GROUP_get0_order(group)) < 0 &&
             EC_POINT_mul(group, point, d, NULL, NULL, ctx) == 1 &&
             EC_POINT_point2oct(group, point, POINT_CONVERSION_UNCOMPRESSED,
                                public_key, POINT, ctx) == POINT;
    }
    EC_POINT_free(point);
    EC_GROUP_free(group);
    BN_clear_free(d);
    BN_CTX_free(ctx);
    return done(ok);
}

/* Whether `point` is uncompressed and on the curve. */
static int on_curve(const uint8_t *bytes) {
    int ok = 0;
    EC_GROUP *group = EC_GROUP_new_by_curve_name(NID_X9_62_prime256v1);
    EC_POINT *point = group ? EC_POINT_new(group) : NULL;
    if (point && bytes[0] == POINT_CONVERSION_UNCOMPRESSED)
        ok = EC_POINT_oct2point(group, point, bytes, POINT, NULL) == 1 &&
             EC_POINT_is_on_curve(group, point, NULL) == 1;
    EC_POINT_free(point);
    EC_GROUP_free(group);
    return ok;
}

/* A key of the public half and, unless it is NULL, the private one. */
static EVP_PKEY *key_of(const uint8_t *private_key, const uint8_t *public_key) {
    EVP_PKEY *key = NULL;
    BIGNUM *d = NULL;
    OSSL_PARAM *params = NULL;
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new_from_name(NULL, "EC", NULL);
    OSSL_PARAM_BLD *build = OSSL_PARAM_BLD_new();
    if (!ctx || !build || !on_curve(public_key) ||
        !OSSL_PARAM_BLD_push_utf8_string(build, OSSL_PKEY_PARAM_GROUP_NAME,
                                         "prime256v1", 0) ||
        !OSSL_PARAM_BLD_push_octet_string(build, OSSL_PKEY_PARAM_PUB_KEY,
                                          public_key, POINT))
        goto end;
    if (private_key) {
        d = BN_secure_new();
        if (!d || !BN_bin2bn(private_key, FIELD, d) ||
            !OSSL_PARAM_BLD_push_BN_pad(build, OSSL_PKEY_PARAM_PRIV_KEY, d, FIELD))
            goto end;
    }
    params = OSSL_PARAM_BLD_to_param(build);
    if (!params || EVP_PKEY_fromdata_init(ctx) <= 0 ||
        EVP_PKEY_fromdata(ctx, &key, private_key ? EVP_PKEY_KEYPAIR : EVP_PKEY_PUBLIC_KEY,
                          params) <= 0)
        key = NULL;
end:
    OSSL_PARAM_free(params);
    OSSL_PARAM_BLD_free(build);
    BN_clear_free(d);
    EVP_PKEY_CTX_free(ctx);
    return key;
}

int32_t shiba_ring_p256_agree(const uint8_t *private_key, const uint8_t *peer,
                              uint8_t *shared) {
    int ok = 0;
    size_t len = FIELD;
    uint8_t own[POINT];
    EVP_PKEY *mine = NULL;
    EVP_PKEY *theirs = NULL;
    EVP_PKEY_CTX *ctx = NULL;
    if (shiba_ring_p256_public(private_key, own)) {
        mine = key_of(private_key, own);
        theirs = key_of(NULL, peer);
    }
    if (mine && theirs) ctx = EVP_PKEY_CTX_new_from_pkey(NULL, mine, NULL);
    if (ctx)
        ok = EVP_PKEY_derive_init(ctx) > 0 && EVP_PKEY_derive_set_peer(ctx, theirs) > 0 &&
             EVP_PKEY_derive(ctx, shared, &len) > 0 && len == FIELD;
    EVP_PKEY_CTX_free(ctx);
    EVP_PKEY_free(theirs);
    EVP_PKEY_free(mine);
    return done(ok);
}

int32_t shiba_ring_p256_sign(const uint8_t *private_key, const uint8_t *public_key,
                             const uint8_t *message, int64_t len, uint8_t *signature) {
    int ok = 0;
    uint8_t der[80];
    size_t der_len = sizeof der;
    ECDSA_SIG *parts = NULL;
    EVP_PKEY *key = key_of(private_key, public_key);
    EVP_MD_CTX *ctx = EVP_MD_CTX_new();
    if (key && ctx &&
        EVP_DigestSignInit_ex(ctx, NULL, "SHA256", NULL, NULL, key, NULL) > 0 &&
        EVP_DigestSign(ctx, der, &der_len, message, (size_t)len) > 0) {
        const uint8_t *at = der;
        parts = d2i_ECDSA_SIG(NULL, &at, (long)der_len);
        ok = parts && BN_bn2binpad(ECDSA_SIG_get0_r(parts), signature, FIELD) == FIELD &&
             BN_bn2binpad(ECDSA_SIG_get0_s(parts), signature + FIELD, FIELD) == FIELD;
    }
    ECDSA_SIG_free(parts);
    EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(key);
    return done(ok);
}

int32_t shiba_ring_p256_verify(const uint8_t *public_key, const uint8_t *message,
                               int64_t len, const uint8_t *signature) {
    int ok = 0;
    uint8_t *der = NULL;
    int der_len = 0;
    ECDSA_SIG *parts = ECDSA_SIG_new();
    BIGNUM *r = BN_bin2bn(signature, FIELD, NULL);
    BIGNUM *s = BN_bin2bn(signature + FIELD, FIELD, NULL);
    EVP_PKEY *key = key_of(NULL, public_key);
    EVP_MD_CTX *ctx = EVP_MD_CTX_new();
    if (parts && r && s && ECDSA_SIG_set0(parts, r, s)) {
        r = s = NULL; /* `parts` has them now. */
        der_len = i2d_ECDSA_SIG(parts, &der);
    }
    if (der_len > 0 && key && ctx)
        ok = EVP_DigestVerifyInit_ex(ctx, NULL, "SHA256", NULL, NULL, key, NULL) > 0 &&
             EVP_DigestVerify(ctx, der, (size_t)der_len, message, (size_t)len) == 1;
    EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(key);
    OPENSSL_free(der);
    BN_free(s);
    BN_free(r);
    ECDSA_SIG_free(parts);
    return done(ok);
}

/* All of `data`, in parts whose length an `int` holds; `out` is NULL for what is
 * only authenticated. */
static int feed(EVP_CIPHER_CTX *ctx, uint8_t *out, const uint8_t *data, int64_t len) {
    while (len > 0) {
        int part = len > (1 << 30) ? (1 << 30) : (int)len;
        int wrote = 0;
        if (EVP_CipherUpdate(ctx, out, &wrote, data, part) != 1 || wrote != part) return 0;
        if (out) out += part;
        data += part;
        len -= part;
    }
    return 1;
}

static int32_t run(int seal, int32_t cipher, const uint8_t *key, const uint8_t *nonce,
                   const uint8_t *aad, int64_t aad_len, uint8_t *data, int64_t len,
                   uint8_t *tag) {
    int ok = 0;
    int last = 0;
    uint8_t rest[TAG];
    const EVP_CIPHER *kind = cipher == 0   ? EVP_aes_128_gcm()
                             : cipher == 1 ? EVP_aes_256_gcm()
                                           : EVP_chacha20_poly1305();
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (ctx && EVP_CipherInit_ex2(ctx, kind, key, nonce, seal, NULL) == 1 &&
        (seal || EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_TAG, TAG, tag) == 1) &&
        feed(ctx, NULL, aad, aad_len) && feed(ctx, data, data, len) &&
        EVP_CipherFinal_ex(ctx, rest, &last) == 1)
        ok = !seal || EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_GET_TAG, TAG, tag) == 1;
    EVP_CIPHER_CTX_free(ctx);
    return done(ok);
}

int32_t shiba_ring_seal(int32_t cipher, const uint8_t *key, const uint8_t *nonce,
                        const uint8_t *aad, int64_t aad_len, uint8_t *data,
                        int64_t len, uint8_t *tag) {
    return run(1, cipher, key, nonce, aad, aad_len, data, len, tag);
}

int32_t shiba_ring_open(int32_t cipher, const uint8_t *key, const uint8_t *nonce,
                        const uint8_t *aad, int64_t aad_len, uint8_t *data,
                        int64_t len, const uint8_t *tag) {
    uint8_t expected[TAG];
    for (int i = 0; i < TAG; i++) expected[i] = tag[i];
    return run(0, cipher, key, nonce, aad, aad_len, data, len, expected);
}
