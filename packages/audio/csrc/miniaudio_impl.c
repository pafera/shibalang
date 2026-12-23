/* The one translation unit that carries miniaudio's implementation.
 *
 * Kept apart from `shiba_audio.c` because MINIAUDIO_IMPLEMENTATION may be
 * defined in exactly one file, and keeping the shim free of it means the shim
 * can be edited without recompiling the whole library.
 */
#define MINIAUDIO_IMPLEMENTATION
#include "miniaudio.h"
