#ifndef SHIBA_DIRECTORIES_H
#define SHIBA_DIRECTORIES_H

#include <stdint.h>

// Writes the path of a known folder of Windows as UTF-8 to `out`, and returns its
// length; -1 when there is none, it does not fit in `cap` or this is not Windows.
// The four numbers are the folder's GUID, 32 bits each, as it is written.
int32_t shiba_known_folder(uint32_t id1, uint32_t id2, uint32_t id3, uint32_t id4,
                           uint8_t *out, int32_t cap);

// Writes the home directory of the user's account to `out`, and returns its length; -1 when
// there is none, it does not fit in `cap` or this is not a Unix.
int32_t shiba_account_home(uint8_t *out, int32_t cap);

#endif
