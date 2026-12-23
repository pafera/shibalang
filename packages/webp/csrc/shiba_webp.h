/* Lossy WebP encode of an RGBA buffer, as webp 0.3.1 Encoder::encode does. */
#ifndef SHIBA_WEBP_H
#define SHIBA_WEBP_H
#include <stddef.h>
#include <stdint.h>

/* 0 ok, -1 invalid config, else a WebPEncodingError. Free *out with shiba_webp_free. */
int shiba_webp_encode_rgba(const uint8_t *rgba, int w, int h, float quality, uint8_t **out, size_t *out_len);
void shiba_webp_free(uint8_t *p);
#endif
