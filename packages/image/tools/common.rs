//! Shared by the generator bins: xorshift64, CRC-32, a small PNG chunk model,
//! and the fuzz mutations (identical to the shiba test's `mutate`).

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

pub fn crc32(data: &[u8]) -> u32 {
    let mut c: u32 = !0;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB88320 } else { c >> 1 };
        }
    }
    !c
}

pub const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Clone)]
pub struct Chunk {
    pub ty: [u8; 4],
    pub data: Vec<u8>,
}

pub fn parse_png(bytes: &[u8]) -> Vec<Chunk> {
    let mut out = Vec::new();
    let mut pos = 8;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        if pos + 12 + len > bytes.len() {
            break;
        }
        out.push(Chunk { ty: bytes[pos + 4..pos + 8].try_into().unwrap(), data: bytes[pos + 8..pos + 8 + len].to_vec() });
        pos += 12 + len;
    }
    out
}

pub fn chunk_bytes(ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&(data.len() as u32).to_be_bytes());
    v.extend_from_slice(ty);
    v.extend_from_slice(data);
    let mut c = ty.to_vec();
    c.extend_from_slice(data);
    v.extend_from_slice(&crc32(&c).to_be_bytes());
    v
}

pub fn build_png(chunks: &[Chunk]) -> Vec<u8> {
    let mut v = SIG.to_vec();
    for c in chunks {
        v.extend_from_slice(&chunk_bytes(&c.ty, &c.data));
    }
    v
}

/// (offset, data length) of each whole chunk of `data`, from offset 8.
pub fn chunk_spans(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 8;
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        if pos + 12 + len > data.len() {
            break;
        }
        out.push((pos, len));
        pos += 12 + len;
    }
    out
}

/// The fuzz mutation of case `kind` (call order of `rng` is the spec).
pub fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let len = data.len();
    let kind = rng.below(5);
    let flip = |rng: &mut Rng, data: &mut Vec<u8>| {
        let pos = rng.below(data.len());
        let bit = rng.below(8);
        data[pos] ^= 1 << bit;
    };
    match kind {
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
            let spans = chunk_spans(&data);
            if spans.is_empty() {
                flip(rng, &mut data);
            } else {
                let c = rng.below(spans.len());
                let val = (rng.next() & 0xFFFF_FFFF) as u32;
                let off = spans[c].0;
                data[off..off + 4].copy_from_slice(&val.to_be_bytes());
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
            let spans = chunk_spans(&data);
            if spans.is_empty() {
                flip(rng, &mut data);
            } else {
                let c = rng.below(spans.len());
                let (off, clen) = spans[c];
                if clen > 0 {
                    let pos = off + 8 + rng.below(clen);
                    let bit = rng.below(8);
                    data[pos] ^= 1 << bit;
                    let crc = crc32(&data[off + 4..off + 8 + clen]);
                    data[off + 8 + clen..off + 12 + clen].copy_from_slice(&crc.to_be_bytes());
                }
            }
        }
    }
    data
}

/// Fuzz mutation for GIF/BMP bases (header bytes get most hits).
pub fn mutate2(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let len = data.len();
    let kind = rng.below(5);
    match kind {
        0 => {
            let k = 1 + rng.below(3);
            for _ in 0..k {
                let pos = rng.below(data.len());
                let bit = rng.below(8);
                data[pos] ^= 1 << bit;
            }
        }
        1 => {
            let n = 1 + rng.below(len - 1);
            data.truncate(n);
        }
        2 => {
            let k = 1 + rng.below(3);
            let lim = data.len().min(64);
            for _ in 0..k {
                let pos = rng.below(lim);
                data[pos] = (rng.next() & 255) as u8;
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
            let lim = data.len().min(64);
            let pos = rng.below(lim);
            let bit = rng.below(8);
            data[pos] ^= 1 << bit;
        }
    }
    data
}
