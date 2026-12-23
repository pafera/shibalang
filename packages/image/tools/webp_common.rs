//! Shared by the generator bins: xorshift64 and the WebP fuzz mutations
//! (identical to the shiba test's `mutate_webp`).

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

fn flip(rng: &mut Rng, data: &mut Vec<u8>, lo: usize) {
    let pos = lo + rng.below(data.len() - lo);
    let bit = rng.below(8);
    data[pos] ^= 1u8 << bit;
}

/// One mutation of a valid lossy WebP (`len >= 30`).
pub fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let len = data.len();
    match rng.below(8) {
        0 => {
            let k = 1 + rng.below(3);
            for _ in 0..k {
                flip(rng, &mut data, 0);
            }
        }
        1 => {
            let n = 1 + rng.below(len - 1);
            data.truncate(n);
        }
        2 => {
            let field = rng.below(3);
            if field < 2 {
                let off = if field == 0 { 4 } else { 16 };
                let val = if rng.below(2) == 0 { (rng.next() & 0xFFFF_FFFF) as u32 } else { rng.below(2 * len) as u32 };
                data[off..off + 4].copy_from_slice(&val.to_le_bytes());
            } else {
                let p = rng.below(len) as u32;
                let tag = (data[20] as u32 | (data[21] as u32) << 8 | (data[22] as u32) << 16) & 31 | (p << 5);
                data[20] = tag as u8;
                data[21] = (tag >> 8) as u8;
                data[22] = (tag >> 16) as u8;
            }
        }
        3 => {
            let k = 1 + rng.below(4);
            for _ in 0..k {
                let pos = rng.below(data.len());
                data[pos] = (rng.next() & 255) as u8;
            }
        }
        4 => flip(rng, &mut data, 30),
        5 => {
            let k = 1 + rng.below(2);
            for _ in 0..k {
                flip(rng, &mut data, 20);
            }
        }
        6 => {
            // random bytes over a stretch of the VP8 data
            let start = 23 + rng.below(len - 23);
            let n = (1 + rng.below(40)).min(len - start);
            for i in 0..n {
                data[start + i] = (rng.next() & 255) as u8;
            }
        }
        _ => {
            // random bytes over the start of the first partition (the frame header fields)
            let n = (1 + rng.below(24)).min(len - 23);
            for i in 0..n {
                data[23 + i] = (rng.next() & 255) as u8;
            }
        }
    }
    data
}

/// Random bytes over the whole first partition: random frame headers and modes.
pub fn randomize_first_partition(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let tag = data[20] as usize | (data[21] as usize) << 8 | (data[22] as usize) << 16;
    let end = (30 + (tag >> 5)).min(data.len());
    for i in 30..end {
        data[i] = (rng.next() & 255) as u8;
    }
    data
}

/// Byte offsets of the chunk headers of a RIFF file (as the decoder's chunk walk finds them).
pub fn chunk_offsets(d: &[u8]) -> Vec<usize> {
    let mut v = vec![];
    let mut p = 12usize;
    while p + 8 <= d.len() {
        v.push(p);
        let s = u32::from_le_bytes([d[p + 4], d[p + 5], d[p + 6], d[p + 7]]) as usize;
        p += 8 + s + (s & 1);
    }
    v
}

fn put32(data: &mut [u8], off: usize, val: u32) {
    data[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

/// One mutation of a valid lossless / extended WebP (`len >= 30`).
pub fn mutate_ll(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let len = data.len();
    match rng.below(9) {
        0 => {
            let k = 1 + rng.below(3);
            for _ in 0..k {
                flip(rng, &mut data, 0);
            }
        }
        1 => {
            let n = 1 + rng.below(len - 1);
            data.truncate(n);
        }
        2 => {
            let off = if rng.below(2) == 0 { 4 } else { 16 };
            let val = if rng.below(2) == 0 { (rng.next() & 0xFFFF_FFFF) as u32 } else { rng.below(2 * len) as u32 };
            put32(&mut data, off, val);
        }
        3 => {
            let k = 1 + rng.below(4);
            for _ in 0..k {
                let pos = rng.below(data.len());
                data[pos] = (rng.next() & 255) as u8;
            }
        }
        4 => {
            let hi = len.min(84);
            let pos = 20 + rng.below(hi - 20);
            let bit = rng.below(8);
            data[pos] ^= 1u8 << bit;
        }
        5 => {
            let start = 20 + rng.below(len - 20);
            let n = (1 + rng.below(40)).min(len - start);
            for i in 0..n {
                data[start + i] = (rng.next() & 255) as u8;
            }
        }
        6 => {
            let n = (1 + rng.below(24)).min(len - 20);
            for i in 0..n {
                data[20 + i] = (rng.next() & 255) as u8;
            }
        }
        7 => flip(rng, &mut data, 84.min(len - 1)),
        _ => {
            let offs = chunk_offsets(&data);
            let c = offs[rng.below(offs.len())];
            let val = if rng.below(2) == 0 { (rng.next() & 0xFFFF_FFFF) as u32 } else { rng.below(2 * len) as u32 };
            put32(&mut data, c + 4, val);
        }
    }
    data
}

/// Random bytes over the entropy setup of a plain VP8L file (after its 5 header bytes).
pub fn randomize_ll_header(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let n = (1 + rng.below(32)).min(data.len() - 25);
    for i in 0..n {
        data[25 + i] = (rng.next() & 255) as u8;
    }
    data
}
