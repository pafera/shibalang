#ifndef SHIBA_WINCRED_H
#define SHIBA_WINCRED_H

#include <stdint.h>

// Generic credentials of the Windows Credential Manager. Text is UTF-16 with a zero at
// its end. Each function returns a Windows error code, 0 when it worked.

/// Whether this system has the Credential Manager.
int32_t shiba_wincred_present(void);

/// Copies the secret of `target` to `out` if it is not longer than `cap`, and sets `len`
/// to its length.
uint32_t shiba_wincred_read(const uint16_t *target, uint8_t *out, uint32_t cap, uint32_t *len);

/// Saves a secret. A credential that exists keeps its user name, alias and comment.
uint32_t shiba_wincred_write(const uint16_t *target, const uint16_t *user, uint32_t persist,
                             const uint8_t *secret, uint32_t len);

uint32_t shiba_wincred_delete(const uint16_t *target);

#endif
