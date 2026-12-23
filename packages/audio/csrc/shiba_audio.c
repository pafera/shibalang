/* MP3 decoding and playback over miniaudio's high-level engine. */
#include "shiba_audio.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#include <windows.h>
#else
#include <pthread.h>
#include <time.h>
#endif

#include "miniaudio.h"

/* 10 ms: the reaping interval `shiba_audio_wait` polls at. `ma_sleep` is
 * internal to miniaudio, so the public surface has no portable sleep. */
static void shiba_sleep_10ms(void) {
#if defined(_WIN32)
  Sleep(10);
#else
  struct timespec pause;
  pause.tv_sec = 0;
  pause.tv_nsec = 10 * 1000 * 1000;
  nanosleep(&pause, NULL);
#endif
}

/* A decoder config that always hands back s16, keeping the stream's own rate
 * and channel count. */
static ma_decoder_config shiba_decoder_config(void) {
  ma_decoder_config config = ma_decoder_config_init(ma_format_s16, 0, 0);
  config.encodingFormat = ma_encoding_format_mp3;
  return config;
}

int32_t shiba_audio_mp3_info(const uint8_t *data, int64_t len, int32_t *rate,
                             int32_t *channels, int64_t *frames) {
  if (data == NULL || len <= 0 || rate == NULL || channels == NULL || frames == NULL) {
    return -MA_INVALID_ARGS;
  }
  ma_decoder decoder;
  ma_decoder_config config = shiba_decoder_config();
  ma_result result =
      ma_decoder_init_memory(data, (size_t)len, &config, &decoder);
  if (result != MA_SUCCESS) {
    return -result;
  }
  ma_uint32 actual_rate = 0;
  ma_uint32 actual_channels = 0;
  if (ma_decoder_get_data_format(&decoder, NULL, &actual_channels, &actual_rate, NULL, 0) ==
      MA_SUCCESS) {
    *rate = (int32_t)actual_rate;
    *channels = (int32_t)actual_channels;
  } else {
    *rate = (int32_t)decoder.outputSampleRate;
    *channels = (int32_t)decoder.outputChannels;
  }
  ma_uint64 length = 0;
  result = ma_decoder_get_length_in_pcm_frames(&decoder, &length);
  if (result != MA_SUCCESS) {
    ma_decoder_uninit(&decoder);
    return -result;
  }
  *frames = (int64_t)length;
  ma_decoder_uninit(&decoder);
  return 0;
}

int32_t shiba_audio_mp3_decode(const uint8_t *data, int64_t len, int16_t *out,
                               int64_t cap, int64_t *written) {
  if (data == NULL || len <= 0 || out == NULL || cap < 0 || written == NULL) {
    return -MA_INVALID_ARGS;
  }
  *written = 0;
  ma_decoder decoder;
  ma_decoder_config config = shiba_decoder_config();
  ma_result result =
      ma_decoder_init_memory(data, (size_t)len, &config, &decoder);
  if (result != MA_SUCCESS) {
    return -result;
  }
  ma_uint64 got = 0;
  result = ma_decoder_read_pcm_frames(&decoder, out, (ma_uint64)cap, &got);
  ma_decoder_uninit(&decoder);
  if (result != MA_SUCCESS) {
    return -result;
  }
  *written = (int64_t)got;
  return 0;
}

/* ---- playback ---------------------------------------------------------- */

typedef struct shiba_voice {
  ma_decoder decoder;
  ma_sound sound;
  struct shiba_voice *next;
} shiba_voice;

typedef struct shiba_player {
  ma_engine engine;
  shiba_voice *active;
} shiba_player;

/* Free every voice that has reached its end. Called before anything reports a
 * count, so a finished sound does not leak or linger. */
static void shiba_audio_reap(shiba_player *player) {
  shiba_voice **link = &player->active;
  while (*link != NULL) {
    shiba_voice *voice = *link;
    if (ma_sound_at_end(&voice->sound)) {
      *link = voice->next;
      ma_sound_uninit(&voice->sound);
      ma_decoder_uninit(&voice->decoder);
      free(voice);
    } else {
      link = &voice->next;
    }
  }
}

static void shiba_audio_free_all(shiba_player *player) {
  shiba_voice *voice = player->active;
  while (voice != NULL) {
    shiba_voice *next = voice->next;
    ma_sound_uninit(&voice->sound);
    ma_decoder_uninit(&voice->decoder);
    free(voice);
    voice = next;
  }
  player->active = NULL;
}

int64_t shiba_audio_open(void) {
  shiba_player *player = (shiba_player *)calloc(1, sizeof(shiba_player));
  if (player == NULL) {
    return 0;
  }
  /* No log callback: a host without an audio device is an ordinary answer
   * here, not something to print on the user's terminal. */
  if (ma_engine_init(NULL, &player->engine) != MA_SUCCESS) {
    free(player);
    return 0;
  }
  player->active = NULL;
  return (int64_t)(intptr_t)player;
}

void shiba_audio_close(int64_t handle) {
  if (handle == 0) {
    return;
  }
  shiba_player *player = (shiba_player *)(intptr_t)handle;
  shiba_audio_free_all(player);
  ma_engine_uninit(&player->engine);
  free(player);
}

int32_t shiba_audio_play(int64_t handle, const uint8_t *data, int64_t len,
                         float volume) {
  if (handle == 0 || data == NULL || len <= 0) {
    return -MA_INVALID_ARGS;
  }
  shiba_player *player = (shiba_player *)(intptr_t)handle;
  shiba_audio_reap(player);
  shiba_voice *voice = (shiba_voice *)calloc(1, sizeof(shiba_voice));
  if (voice == NULL) {
    return -MA_OUT_OF_MEMORY;
  }
  ma_decoder_config config = shiba_decoder_config();
  ma_result result =
      ma_decoder_init_memory(data, (size_t)len, &config, &voice->decoder);
  if (result != MA_SUCCESS) {
    free(voice);
    return -result;
  }
  /* MA_SOUND_FLAG_DECODE copies the whole stream into memory now, so the
   * caller's bytes are not needed after this returns. */
  result = ma_sound_init_from_data_source(&player->engine, &voice->decoder,
                                          MA_SOUND_FLAG_DECODE, NULL,
                                          &voice->sound);
  if (result != MA_SUCCESS) {
    ma_decoder_uninit(&voice->decoder);
    free(voice);
    return -result;
  }
  if (volume < 0.0f) {
    volume = 0.0f;
  }
  if (volume > 1.0f) {
    volume = 1.0f;
  }
  ma_sound_set_volume(&voice->sound, volume);
  result = ma_sound_start(&voice->sound);
  if (result != MA_SUCCESS) {
    ma_sound_uninit(&voice->sound);
    ma_decoder_uninit(&voice->decoder);
    free(voice);
    return -result;
  }
  voice->next = player->active;
  player->active = voice;
  return 0;
}

int32_t shiba_audio_active(int64_t handle) {
  if (handle == 0) {
    return 0;
  }
  shiba_player *player = (shiba_player *)(intptr_t)handle;
  shiba_audio_reap(player);
  int32_t count = 0;
  shiba_voice *voice = player->active;
  while (voice != NULL) {
    count++;
    voice = voice->next;
  }
  return count;
}

int32_t shiba_audio_wait(int64_t handle, int32_t timeout_ms) {
  if (handle == 0) {
    return 0;
  }
  shiba_player *player = (shiba_player *)(intptr_t)handle;
  int32_t waited = 0;
  for (;;) {
    shiba_audio_reap(player);
    int32_t count = 0;
    shiba_voice *voice = player->active;
    while (voice != NULL) {
      count++;
      voice = voice->next;
    }
    if (count == 0) {
      return 0;
    }
    if (timeout_ms >= 0 && waited >= timeout_ms) {
      return count;
    }
    shiba_sleep_10ms();
    waited += 10;
  }
}

/* ---- capture ------------------------------------------------------------ */

#if defined(_MSC_VER)
#define SHIBA_ADD64(p, v) InterlockedExchangeAdd64((volatile LONG64 *)(p), (LONG64)(v))
#define SHIBA_LOAD64(p) InterlockedCompareExchange64((volatile LONG64 *)(p), 0, 0)
#else
#define SHIBA_ADD64(p, v) __atomic_fetch_add((p), (v), __ATOMIC_RELAXED)
#define SHIBA_LOAD64(p) __atomic_load_n((p), __ATOMIC_RELAXED)
#endif

typedef struct shiba_capture {
  ma_context context;
  int has_context;
  ma_device device;
  ma_pcm_rb ring;
  ma_uint64 dropped; /* atomic: SHIBA_ADD64/SHIBA_LOAD64 */
  /* The callback signals `ready` after each write; `read` waits on it. */
#if defined(_WIN32)
  CRITICAL_SECTION lock;
  CONDITION_VARIABLE ready;
#else
  pthread_mutex_t lock;
  pthread_cond_t ready;
#endif
} shiba_capture;

static void shiba_capture_err(char *err, int32_t cap, const char *what, ma_result result) {
  if (err == NULL || cap <= 0) {
    return;
  }
  if (what == NULL) {
    snprintf(err, (size_t)cap, "%s", ma_result_description(result));
  } else {
    snprintf(err, (size_t)cap, "%s: %s", what, ma_result_description(result));
  }
}

/* Runs on miniaudio's realtime thread: copy into the ring, count what does not fit, signal. No shiba calls. */
static void shiba_capture_callback(ma_device *device, void *out, const void *in, ma_uint32 frames) {
  shiba_capture *cap = (shiba_capture *)device->pUserData;
  const float *src = (const float *)in;
  (void)out;
  while (frames > 0) {
    ma_uint32 n = frames;
    void *dst = NULL;
    if (ma_pcm_rb_acquire_write(&cap->ring, &n, &dst) != MA_SUCCESS || n == 0) {
      SHIBA_ADD64(&cap->dropped, frames);
      break;
    }
    memcpy(dst, src, (size_t)n * sizeof(float));
    ma_pcm_rb_commit_write(&cap->ring, n);
    src += n;
    frames -= n;
  }
#if defined(_WIN32)
  EnterCriticalSection(&cap->lock);
  WakeConditionVariable(&cap->ready);
  LeaveCriticalSection(&cap->lock);
#else
  pthread_mutex_lock(&cap->lock);
  pthread_cond_signal(&cap->ready);
  pthread_mutex_unlock(&cap->lock);
#endif
}

int64_t shiba_audio_capture_open(int32_t rate, int32_t ring_ms, int32_t null_backend, char *err, int32_t err_cap) {
  if (rate <= 0 || ring_ms <= 0) {
    shiba_capture_err(err, err_cap, "failed to build input stream", MA_INVALID_ARGS);
    return 0;
  }
  shiba_capture *cap = (shiba_capture *)calloc(1, sizeof(shiba_capture));
  if (cap == NULL) {
    shiba_capture_err(err, err_cap, "failed to build input stream", MA_OUT_OF_MEMORY);
    return 0;
  }
  ma_result result;
  ma_uint32 ring_frames = (ma_uint32)(((int64_t)rate * ring_ms) / 1000);
  if (ring_frames == 0) {
    ring_frames = 1;
  }
  result = ma_pcm_rb_init(ma_format_f32, 1, ring_frames, NULL, NULL, &cap->ring);
  if (result != MA_SUCCESS) {
    shiba_capture_err(err, err_cap, "failed to build input stream", result);
    free(cap);
    return 0;
  }
  ma_context *context = NULL;
  if (null_backend) {
    ma_backend backends[1] = {ma_backend_null};
    result = ma_context_init(backends, 1, NULL, &cap->context);
    if (result != MA_SUCCESS) {
      shiba_capture_err(err, err_cap, "no input device available", result);
      ma_pcm_rb_uninit(&cap->ring);
      free(cap);
      return 0;
    }
    cap->has_context = 1;
    context = &cap->context;
  }
  ma_device_config config = ma_device_config_init(ma_device_type_capture);
  config.capture.format = ma_format_f32;
  config.capture.channels = 1;
  config.sampleRate = (ma_uint32)rate;
  config.periodSizeInMilliseconds = 10;
  config.dataCallback = shiba_capture_callback;
  config.pUserData = cap;
  result = ma_device_init(context, &config, &cap->device);
  if (result != MA_SUCCESS) {
    if (result == MA_NO_DEVICE || result == MA_NO_BACKEND || result == MA_FAILED_TO_INIT_BACKEND) {
      if (err != NULL && err_cap > 0) {
        snprintf(err, (size_t)err_cap, "no input device available");
      }
    } else {
      shiba_capture_err(err, err_cap, "failed to build input stream", result);
    }
    if (cap->has_context) {
      ma_context_uninit(&cap->context);
    }
    ma_pcm_rb_uninit(&cap->ring);
    free(cap);
    return 0;
  }
#if defined(_WIN32)
  InitializeCriticalSection(&cap->lock);
  InitializeConditionVariable(&cap->ready);
#else
  pthread_mutex_init(&cap->lock, NULL);
  pthread_cond_init(&cap->ready, NULL);
#endif
  return (int64_t)(intptr_t)cap;
}

int32_t shiba_audio_capture_start(int64_t handle, char *err, int32_t err_cap) {
  if (handle == 0) {
    return MA_INVALID_ARGS;
  }
  shiba_capture *cap = (shiba_capture *)(intptr_t)handle;
  ma_result result = ma_device_start(&cap->device);
  if (result != MA_SUCCESS) {
    shiba_capture_err(err, err_cap, "failed to start stream", result);
    return result;
  }
  return 0;
}

/* Copy what is buffered, up to `max` frames. */
static int32_t shiba_capture_drain(shiba_capture *cap, float *out, int32_t max) {
  int32_t got = 0;
  while (got < max) {
    ma_uint32 n = (ma_uint32)(max - got);
    void *src = NULL;
    if (ma_pcm_rb_acquire_read(&cap->ring, &n, &src) != MA_SUCCESS || n == 0) {
      break;
    }
    memcpy(out + got, src, (size_t)n * sizeof(float));
    ma_pcm_rb_commit_read(&cap->ring, n);
    got += (int32_t)n;
  }
  return got;
}

int32_t shiba_audio_capture_read(int64_t handle, float *out, int32_t max_frames, int32_t timeout_ms) {
  if (handle == 0 || out == NULL || max_frames < 0) {
    return MA_INVALID_ARGS;
  }
  if (max_frames == 0) {
    return 0;
  }
  shiba_capture *cap = (shiba_capture *)(intptr_t)handle;
  int32_t got;
  /* The lock also serializes readers: the ring is single-consumer and `Capture` is `Sync`. */
#if defined(_WIN32)
  EnterCriticalSection(&cap->lock);
  got = shiba_capture_drain(cap, out, max_frames);
  if (got == 0 && timeout_ms > 0) {
    ULONGLONG deadline = GetTickCount64() + (ULONGLONG)timeout_ms;
    for (;;) {
      ULONGLONG now = GetTickCount64();
      if (now >= deadline) {
        break;
      }
      SleepConditionVariableCS(&cap->ready, &cap->lock, (DWORD)(deadline - now));
      got = shiba_capture_drain(cap, out, max_frames);
      if (got > 0) {
        break;
      }
    }
  }
  LeaveCriticalSection(&cap->lock);
#else
  pthread_mutex_lock(&cap->lock);
  got = shiba_capture_drain(cap, out, max_frames);
  if (got == 0 && timeout_ms > 0) {
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += timeout_ms / 1000;
    deadline.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
    if (deadline.tv_nsec >= 1000000000L) {
      deadline.tv_sec += 1;
      deadline.tv_nsec -= 1000000000L;
    }
    while (got == 0 && pthread_cond_timedwait(&cap->ready, &cap->lock, &deadline) == 0) {
      got = shiba_capture_drain(cap, out, max_frames);
    }
    if (got == 0) {
      got = shiba_capture_drain(cap, out, max_frames);
    }
  }
  pthread_mutex_unlock(&cap->lock);
#endif
  return got;
}

int64_t shiba_audio_capture_dropped(int64_t handle) {
  if (handle == 0) {
    return 0;
  }
  return (int64_t)SHIBA_LOAD64(&((shiba_capture *)(intptr_t)handle)->dropped);
}

int32_t shiba_audio_capture_device_rate(int64_t handle) {
  if (handle == 0) {
    return 0;
  }
  return (int32_t)((shiba_capture *)(intptr_t)handle)->device.capture.internalSampleRate;
}

int32_t shiba_audio_capture_device_name(int64_t handle, char *out, int32_t cap_bytes) {
  if (handle == 0) {
    return 0;
  }
  shiba_capture *cap = (shiba_capture *)(intptr_t)handle;
  char name[MA_MAX_DEVICE_NAME_LENGTH + 1];
  name[0] = '\0';
  ma_device_get_name(&cap->device, ma_device_type_capture, name, sizeof(name), NULL);
  int32_t need = (int32_t)strlen(name) + 1;
  if (out != NULL && cap_bytes > 0) {
    snprintf(out, (size_t)cap_bytes, "%s", name);
  }
  return need;
}

void shiba_audio_capture_close(int64_t handle) {
  if (handle == 0) {
    return;
  }
  shiba_capture *cap = (shiba_capture *)(intptr_t)handle;
  ma_device_uninit(&cap->device); /* stops the device and joins its thread */
  if (cap->has_context) {
    ma_context_uninit(&cap->context);
  }
  ma_pcm_rb_uninit(&cap->ring);
#if defined(_WIN32)
  DeleteCriticalSection(&cap->lock);
#else
  pthread_cond_destroy(&cap->ready);
  pthread_mutex_destroy(&cap->lock);
#endif
  free(cap);
}
