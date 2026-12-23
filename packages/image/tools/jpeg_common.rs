//! Shared by the JPEG generator bins: xorshift64, the JPEG fuzz mutation
//! (identical to `mutate_jpeg` in the shiba test) and a direct zune-jpeg
//! decode with `image`'s options (for the neon-vs-scalar comparison).
#![allow(dead_code)]
use sha2::{Digest, Sha256};

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

pub fn hex(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    h.finalize().iter().map(|x| format!("{x:02x}")).collect()
}

/// (offset of the length field, length) of each marker segment up to and
/// including the first SOS, and the offset where that SOS's scan data starts.
pub fn segments(d: &[u8]) -> (Vec<(usize, usize)>, Option<usize>) {
    let mut out = Vec::new();
    let mut pos = 2;
    while pos + 4 <= d.len() && d[pos] == 0xFF {
        let m = d[pos + 1];
        if m == 0xFF {
            pos += 1;
            continue;
        }
        if (0xD0..=0xD9).contains(&m) || m == 0x01 {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[pos + 2], d[pos + 3]]) as usize;
        out.push((pos + 2, len));
        if m == 0xDA {
            return (out, Some(pos + 2 + len));
        }
        pos += 2 + len;
    }
    (out, None)
}

fn flip(rng: &mut Rng, data: &mut [u8]) {
    let pos = rng.below(data.len());
    let bit = rng.below(8);
    data[pos] ^= 1 << bit;
}

/// The fuzz mutation (call order of `rng` is the spec).
pub fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let len = data.len();
    match rng.below(5) {
        0 => {
            let k = 1 + rng.below(3);
            for _ in 0..k {
                flip(rng, &mut data);
            }
        }
        1 => {
            let n = 1 + rng.below(len - 1);
            data.truncate(n);
        }
        2 => {
            let (segs, _) = segments(&data);
            if segs.is_empty() {
                flip(rng, &mut data);
            } else {
                let c = rng.below(segs.len());
                let val = (rng.next() & 0xFFFF) as u16;
                let off = segs[c].0;
                data[off..off + 2].copy_from_slice(&val.to_be_bytes());
            }
        }
        3 => {
            let k = 1 + rng.below(4);
            for _ in 0..k {
                let pos = rng.below(data.len());
                data[pos] = (rng.next() & 255) as u8;
            }
        }
        _ => {
            let (_, scan) = segments(&data);
            match scan {
                Some(s) if s < len => {
                    let pos = s + rng.below(len - s);
                    let bit = rng.below(8);
                    data[pos] ^= 1 << bit;
                }
                _ => flip(rng, &mut data),
            }
        }
    }
    data
}

/// zune-jpeg as `image`'s wrapper drives it: `err:<Debug>` or `ok:<w>x<h> <sha256>`.
pub fn zune_direct(bytes: &[u8]) -> String {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;
    let r = std::panic::catch_unwind(|| {
        let opts = DecoderOptions::default()
            .set_strict_mode(false)
            .set_max_width(usize::MAX)
            .set_max_height(usize::MAX);
        let mut d = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
        if let Err(e) = d.decode_headers() {
            return format!("err:{e:?}");
        }
        let cs = d.input_colorspace().unwrap();
        let out = match cs {
            ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => cs,
            _ => ColorSpace::RGB,
        };
        let (w, h) = d.dimensions().unwrap();
        let n = w * h * out.num_components();
        if n > 512 << 20 {
            return "limit".to_string();
        }
        let mut d = JpegDecoder::new_with_options(ZCursor::new(bytes), opts.jpeg_set_out_colorspace(out));
        let mut buf = vec![0; n];
        match d.decode_into(&mut buf) {
            Ok(()) => format!("ok:{w}x{h} {}", hex(&buf)),
            Err(e) => format!("err:{e:?}"),
        }
    });
    r.unwrap_or_else(|_| "panic".to_string())
}

/// The sorted `*.jpg` names of `dir`.
pub fn names(dir: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".jpg"))
        .collect();
    v.sort();
    v
}

/// Fuzz bases: inputs of at most 20000 bytes that decode.
pub fn is_base(name: &str, bytes: &[u8]) -> bool {
    bytes.len() <= 20000
        && !name.starts_with("bad_")
        && !name.starts_with("trunc_")
        && zune_direct(bytes).starts_with("ok:")
}
