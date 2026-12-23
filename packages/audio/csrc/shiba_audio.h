/* MP3 playback and decoding through vendored miniaudio (with its bundled
 * dr_mp3), for `packages/audio`.
 *
 * Handles are int64_t so shiba never sees a pointer type: 0 is null. Every
 * function that can fail returns 0 or a positive count on success and a
 * negative `-ma_result` otherwise, so the shiba layer can name the failure.
 */
#ifndef SHIBA_AUDIO_H
#define SHIBA_AUDIO_H

#include <stdint.h>

/* miniaudio's ma_result values are small positive ints; negate them. */
#define SHIBA_AUDIO_ERR_DEVICE (-1)

/* ---- decoding ---------------------------------------------------------- */

/* The stream's shape, without decoding it: sample rate, channels and the
 * total frame count. Returns 0, or a negative -ma_result. */
int32_t shiba_audio_mp3_info(const uint8_t *data, int64_t len, int32_t *rate,
                             int32_t *channels, int64_t *frames);

/* Decode up to `cap` frames of `data` into `out` as interleaved s16.
 * `written` receives how many frames were written. Returns 0, or a negative
 * -ma_result. */
int32_t shiba_audio_mp3_decode(const uint8_t *data, int64_t len, int16_t *out,
                               int64_t cap, int64_t *written);

/* ---- playback ---------------------------------------------------------- */

/* Open an output device. Returns 0 when the host has no usable audio device
 * (or miniaudio refuses one), which the caller reports as `None`. */
int64_t shiba_audio_open(void);

/* Free the device and every voice still playing. 0 is a no-op. */
void shiba_audio_close(int64_t player);

/* Start `data` at `volume` (0.0-1.0, clamped). The bytes are copied by the
 * decoder, so the caller may free them as soon as this returns. Returns 0, or
 * a negative -ma_result. */
int32_t shiba_audio_play(int64_t player, const uint8_t *data, int64_t len,
                         float volume);

/* How many voices are still playing; finished ones are reaped first. */
int32_t shiba_audio_active(int64_t player);

/* Block until every voice finishes, or `timeout_ms` passes. Returns the number
 * still playing (0 when all finished). */
int32_t shiba_audio_wait(int64_t player, int32_t timeout_ms);

/* ---- capture ---- */

/* Default capture device as mono f32 at `rate` Hz (miniaudio converts rate and channels). `ring_ms` of audio is
 * buffered; when full, new frames are dropped and counted. `null_backend` != 0 uses ma_backend_null (silence at the
 * requested rate; tests). Returns 0 with err filled when there is no device or it refuses ("no input device
 * available" when there is none). The ring is single-producer (the device thread) single-consumer: call `read` from
 * one thread at a time. Only handle 0 is checked; a freed handle is the caller's bug (the shiba `Capture` owns it
 * and cannot reuse it). */
int64_t shiba_audio_capture_open(int32_t rate, int32_t ring_ms, int32_t null_backend, char *err, int32_t err_cap);
int32_t shiba_audio_capture_start(int64_t cap, char *err, int32_t err_cap);           /* 0, or a negative ma_result (as miniaudio gives it) */
/* Move up to `max_frames` buffered frames to `out`; waits up to `timeout_ms` for the first. Frames, 0 on timeout,
 * <0 on error. */
int32_t shiba_audio_capture_read(int64_t cap, float *out, int32_t max_frames, int32_t timeout_ms);
int64_t shiba_audio_capture_dropped(int64_t cap);
int32_t shiba_audio_capture_device_rate(int64_t cap);                                  /* the device's native rate */
int32_t shiba_audio_capture_device_name(int64_t cap, char *out, int32_t cap_bytes);    /* bytes needed incl. NUL */
void    shiba_audio_capture_close(int64_t cap);                                        /* stop, uninit, free; 0 no-op */

#endif
