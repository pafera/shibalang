#ifndef SHIBA_RING_H
#define SHIBA_RING_H

#include <stdint.h>

/* Each function returns 1 when it worked and 0 when it did not. A private key
 * is 32 bytes, a public key an uncompressed point of 65. */

/* The public key of a private one, which must be in [1, n-1]. */
int32_t shiba_ring_p256_public(const uint8_t *private_key, uint8_t *public_key);

/* The x coordinate of the shared point. */
int32_t shiba_ring_p256_agree(const uint8_t *private_key, const uint8_t *peer,
                              uint8_t *shared);

/* ECDSA over SHA-256; a signature is r and s, 32 bytes each. */
int32_t shiba_ring_p256_sign(const uint8_t *private_key, const uint8_t *public_key,
                             const uint8_t *message, int64_t len, uint8_t *signature);
int32_t shiba_ring_p256_verify(const uint8_t *public_key, const uint8_t *message,
                               int64_t len, const uint8_t *signature);

/* Encrypts or decrypts `data` where it is. `cipher` is 0 for AES-128-GCM, 1 for
 * AES-256-GCM and 2 for ChaCha20-Poly1305; the nonce has 12 bytes, the tag 16. */
int32_t shiba_ring_seal(int32_t cipher, const uint8_t *key, const uint8_t *nonce,
                        const uint8_t *aad, int64_t aad_len, uint8_t *data,
                        int64_t len, uint8_t *tag);
int32_t shiba_ring_open(int32_t cipher, const uint8_t *key, const uint8_t *nonce,
                        const uint8_t *aad, int64_t aad_len, uint8_t *data,
                        int64_t len, const uint8_t *tag);

#endif
