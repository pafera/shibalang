#ifndef SHIBA_WEBAUTHN_H
#define SHIBA_WEBAUTHN_H

#include <stdint.h>

/* A public key is a kind and two byte strings:
 * 1 P-256, 2 P-384, 3 P-521: x and y
 * 4 RSA: n and e
 * 5 Ed25519, 6 Ed448: the key, and nothing
 *
 * An algorithm is 1 for ES256, 2 for RS256 and 3 for EdDSA. */

/* 1 if OpenSSL takes the key, else 0. */
int32_t shiba_webauthn_key_check(int32_t kind, const uint8_t *a, int64_t a_len,
                                 const uint8_t *b, int64_t b_len);

/* 1 for a valid signature, 0 for one that is not, -1 when OpenSSL failed. */
int32_t shiba_webauthn_key_verify(int32_t kind, const uint8_t *a, int64_t a_len,
                                  const uint8_t *b, int64_t b_len, int32_t algorithm,
                                  const uint8_t *signature, int64_t signature_len,
                                  const uint8_t *data, int64_t data_len);

/* The same with the key of a certificate. */
int32_t shiba_webauthn_cert_verify(const uint8_t *der, int64_t der_len, int32_t algorithm,
                                   const uint8_t *signature, int64_t signature_len,
                                   const uint8_t *data, int64_t data_len);

/* 1 if the certificate has a key that OpenSSL reads, else 0. */
int32_t shiba_webauthn_cert_key(const uint8_t *der, int64_t der_len);

/* Writes the certificate at the start of `der` as OpenSSL encodes it to `out`, if
 * it fits, and returns its length; -1 if there is none. */
int64_t shiba_webauthn_cert(const uint8_t *der, int64_t der_len, uint8_t *out, int64_t cap);

/* The coordinates of a certificate's EC key, without leading zeros, to `x` and `y`
 * of 66 bytes, and their lengths. Returns the kind, 0 for another curve and -1
 * when there is no valid EC key. */
int32_t shiba_webauthn_cert_ec(const uint8_t *der, int64_t der_len, uint8_t *x,
                               int32_t *x_len, uint8_t *y, int32_t *y_len);

#endif
