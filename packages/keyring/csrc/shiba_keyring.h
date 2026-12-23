#ifndef SHIBA_KEYRING_H
#define SHIBA_KEYRING_H

#include <stdint.h>

// No system header is needed and nothing is linked but libdl (advapi32 on Windows, where Credential Manager is called directly): Security.framework,
// CoreFoundation and libsecret are dlopen'ed on first use, so a program that never
// touches the keyring pays nothing at startup.
//
// Strings are pointer plus length (not NUL-terminated). A call that can fail takes
// `err`/`err_cap`: on a non-zero status the buffer holds a NUL-terminated message.
//
// Status: 0 ok, 1 no entry, 2 denied (locked, prompt refused), 3 unavailable
// (no keychain, no secret service, library missing), 4 other, 5 invalid argument.

/// The backend this build talks to: 1 macOS Keychain, 2 libsecret, 3 Windows Credential Manager.
int32_t shiba_keyring_platform(void);

/// Reads the secret into `out` (at most `cap` bytes) and sets `*out_len` to its full
/// length; nothing is copied when it is larger than `cap`.
int32_t shiba_keyring_get(const char *service, int32_t service_len, const char *account,
                          int32_t account_len, uint8_t *out, int32_t cap, int32_t *out_len,
                          char *err, int32_t err_cap);

/// Updates the item, or creates it when there is none.
int32_t shiba_keyring_set(const char *service, int32_t service_len, const char *account,
                          int32_t account_len, const uint8_t *data, int32_t len, char *err,
                          int32_t err_cap);

/// Deletes the item (status 1 when there was none).
int32_t shiba_keyring_delete(const char *service, int32_t service_len, const char *account,
                             int32_t account_len, char *err, int32_t err_cap);

/// macOS only: `0` makes a locked keychain fail with status 2 instead of showing the
/// unlock dialog (for tests and CI). Returns 3 where there is no such facility.
int32_t shiba_keyring_interaction(int32_t allowed);

#endif
