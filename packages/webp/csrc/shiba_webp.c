#include "shiba_webp.h"
#include "src/webp/encode.h"

int shiba_webp_encode_rgba(const uint8_t *rgba, int w, int h, float quality, uint8_t **out, size_t *out_len) {
  WebPConfig config;
  WebPPicture pic;
  WebPMemoryWriter ww;
  int ok, rc;
  *out = NULL;
  *out_len = 0;
  if (!WebPConfigInit(&config)) return -1;
  config.lossless = 0;
  config.alpha_compression = 1;
  config.quality = quality;
  if (!WebPPictureInit(&pic)) return -1;
  pic.use_argb = 1;
  pic.width = w;
  pic.height = h;
  if (!WebPPictureImportRGBA(&pic, rgba, w * 4)) {
    rc = (int)pic.error_code;
    WebPPictureFree(&pic);
    return rc ? rc : 1;
  }
  if (!WebPValidateConfig(&config)) {
    WebPPictureFree(&pic);
    return -1;
  }
  WebPMemoryWriterInit(&ww);
  pic.writer = WebPMemoryWrite;
  pic.custom_ptr = &ww;
  ok = WebPEncode(&config, &pic);
  rc = ok ? 0 : (int)pic.error_code;
  WebPPictureFree(&pic);
  if (!ok) {
    WebPMemoryWriterClear(&ww);
    return rc ? rc : 1;
  }
  *out = ww.mem;
  *out_len = ww.size;
  return 0;
}

void shiba_webp_free(uint8_t *p) { WebPFree(p); }
