# audio

MP3 decoding, playback and microphone capture. The C side is a vendored copy of
[miniaudio](https://miniaud.io) 0.11.25, so there is no library to install.

```toml
[dependencies]
audio = "0.1"
```

```shiba
use audio::Player
use std::time::Duration

fn main() {
    let sound = std::fs::read("done.mp3").unwrap()
    if let Some(mut player) = Player::open() {
        player.play_mp3(&sound, 0.6).unwrap()
        player.wait(Duration::from_secs(5))
    }
}
```

## Decoding

| function | what it does |
|---|---|
| `mp3_info(&[u8]) -> Result<Mp3Info, AudioError>` | sample rate, channels and frame count |
| `decode_mp3(&[u8], max_frames) -> Result<Vec<i16>, AudioError>` | interleaved samples, up to `max_frames` |
| `decode_mp3_all(&[u8]) -> Result<Vec<i16>, AudioError>` | the whole stream |

## Playback

| method | what it does |
|---|---|
| `Player::open() -> Option<Player>` | the default output device; `None` if there is none |
| `is_open()` | whether the device is open |
| `play_mp3(&[u8], volume) -> Result<(), AudioError>` | starts a sound and returns at once |
| `active() -> u32` | how many sounds are playing |
| `wait(limit) -> bool` | waits for all sounds; `true` if they finished in time |

Sounds can overlap. The data is copied, so you can drop it after the call.
`volume` is clamped to `0.0..=1.0`.

## Capture

| method | what it does |
|---|---|
| `Capture::open(rate) -> Result<Capture, AudioError>` | the default microphone, as mono `f32` at `rate` Hz |
| `Capture::open_null(rate)` | a silent device, for tests |
| `start()` | starts recording |
| `read(&mut out, max, timeout) -> Result<usize, AudioError>` | appends up to `max` frames; `Ok(0)` means the time ran out |
| `dropped() -> u64` | frames lost because they were not read in time |
| `device_rate()`, `device_name()` | the device's own rate and name |

The buffer holds two seconds of sound. If you read too slowly, new frames are
dropped and counted. Call `read` from one thread at a time. One call returns at
most 65536 frames. macOS asks for microphone permission on first use.

## Development

The microphone test does not run by default. To run it:

```sh
SHIBA_TEST_FORK=0 shibac test --ignored the_default_microphone
```

miniaudio has its own licence. See [NOTICE](NOTICE).
