//! GIF and BMP inputs for the goldens: `mkgb <dir>` (deterministic).
#[path = "../common.rs"]
mod common;
use common::Rng;

type Pal = Vec<[u8; 3]>;

fn pal(n: usize, rng: &mut Rng) -> Pal {
    (0..n).map(|_| [rng.next() as u8, rng.next() as u8, rng.next() as u8]).collect()
}

fn subblocks(d: &[u8]) -> Vec<u8> {
    let mut v = vec![];
    for c in d.chunks(255) {
        v.push(c.len() as u8);
        v.extend_from_slice(c);
    }
    v.push(0);
    v
}

fn lzw(min: u8, idx: &[u8]) -> Vec<u8> {
    if min < 2 {
        let mut b = Bits::new();
        let mut size = min as u32 + 1;
        let mut next = (1u32 << min) + 2;
        b.put(1 << min, size);
        for (i, &p) in idx.iter().enumerate() {
            b.put(p as u32, size);
            if i > 0 {
                if next >= (1 << size) - 1 && size < 12 {
                    size += 1;
                }
                next += 1;
            }
        }
        b.put((1 << min) + 1, size);
        return b.finish();
    }
    weezl::encode::Encoder::new(weezl::BitOrder::Lsb, min).encode(idx).unwrap()
}

/// LSB code writer for hand-made (even invalid) streams.
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}
impl Bits {
    fn new() -> Bits {
        Bits { out: vec![], acc: 0, n: 0 }
    }
    fn put(&mut self, code: u32, size: u32) {
        self.acc |= (code as u64) << self.n;
        self.n += size;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

fn ceil_log2(n: usize) -> usize {
    let mut k = 1;
    while (1usize << k) < n {
        k += 1;
    }
    k
}

fn table(p: &Pal) -> (u8, Vec<u8>) {
    let k = ceil_log2(p.len().max(2));
    let mut v = vec![];
    for i in 0..(1usize << k) {
        v.extend_from_slice(&p.get(i).copied().unwrap_or([0, 0, 0]));
    }
    ((k - 1) as u8, v)
}

fn header(ver: &str, w: u16, h: u16, gct: Option<&Pal>, bg: u8) -> Vec<u8> {
    let mut v = format!("GIF{ver}").into_bytes();
    v.extend_from_slice(&w.to_le_bytes());
    v.extend_from_slice(&h.to_le_bytes());
    match gct {
        Some(p) => {
            let (f, t) = table(p);
            v.push(0x80 | 0x70 | f);
            v.push(bg);
            v.push(0);
            v.extend_from_slice(&t);
        }
        None => {
            v.push(0x70);
            v.push(bg);
            v.push(0);
        }
    }
    v
}

fn gce(transp: Option<u8>, disp: u8, delay: u16) -> Vec<u8> {
    let flags = (disp << 2) | transp.is_some() as u8;
    let mut v = vec![0x21, 0xF9, 4, flags];
    v.extend_from_slice(&delay.to_le_bytes());
    v.push(transp.unwrap_or(0));
    v.push(0);
    v
}

fn img(left: u16, top: u16, w: u16, h: u16, il: bool, local: Option<&Pal>, min: u8, data: &[u8]) -> Vec<u8> {
    let mut v = vec![0x2C];
    for x in [left, top, w, h] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    let mut flags = if il { 0x40 } else { 0 };
    let mut t = vec![];
    if let Some(p) = local {
        let (f, tt) = table(p);
        flags |= 0x80 | f;
        t = tt;
    }
    v.push(flags);
    v.extend_from_slice(&t);
    v.push(min);
    v.extend_from_slice(&subblocks(data));
    v
}

fn pixels(w: usize, h: usize, n: usize, kind: u32, rng: &mut Rng) -> Vec<u8> {
    let mut v = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let p = match kind {
                0 => (rng.next() as usize) % n,
                1 => (x + y) % n,
                2 => (x / 7 + y / 5) % n,
                3 => 0,
                4 => ((x * n) / w.max(1) + (y & 1)) % n,
                _ => {
                    if rng.next() % 5 == 0 { (rng.next() as usize) % n } else { (x / 3) % n }
                }
            };
            v.push(p as u8);
        }
    }
    v
}

struct Out {
    dir: String,
    n: usize,
}
impl Out {
    fn put(&mut self, name: &str, b: Vec<u8>) {
        std::fs::write(format!("{}/{}", self.dir, name), b).unwrap();
        self.n += 1;
    }
}

fn simple(ver: &str, w: u16, h: u16, n: usize, min: u8, il: bool, kind: u32, rng: &mut Rng) -> Vec<u8> {
    let p = pal(n, rng);
    let px = pixels(w as usize, h as usize, n, kind, rng);
    let mut v = header(ver, w, h, Some(&p), 0);
    v.extend_from_slice(&img(0, 0, w, h, il, None, min, &lzw(min, &px)));
    v.push(0x3B);
    v
}

fn gifs(o: &mut Out, rng: &mut Rng) {
    o.put("g87_1x1_p2.gif", simple("87a", 1, 1, 2, 2, false, 0, rng));
    o.put("g89_1x1_p2.gif", simple("89a", 1, 1, 2, 2, false, 0, rng));
    o.put("g87_3x3_p4.gif", simple("87a", 3, 3, 4, 2, false, 1, rng));
    o.put("g89_16x16_p16.gif", simple("89a", 16, 16, 16, 4, false, 0, rng));
    o.put("g89_33x17_p256.gif", simple("89a", 33, 17, 256, 8, false, 0, rng));
    o.put("g89_64x64_flat.gif", simple("89a", 64, 64, 4, 2, false, 3, rng));
    o.put("g89_100x80_grad.gif", simple("89a", 100, 80, 256, 8, false, 4, rng));
    o.put("g89_50x50_stripes.gif", simple("89a", 50, 50, 8, 3, false, 2, rng));
    o.put("g89_120x40_mixed.gif", simple("89a", 120, 40, 32, 5, false, 5, rng));
    for (i, &(w, h)) in [(1u16, 1u16), (5, 3), (8, 8), (16, 16), (33, 17), (100, 80), (7, 1), (1, 9)].iter().enumerate() {
        o.put(&format!("g89_il_{w}x{h}.gif"), simple("89a", w, h, 16 + i * 8, 8, true, 0, rng));
    }
    for min in 1u8..=11 {
        let n = (1usize << min.min(8)).min(256);
        o.put(&format!("g89_min{min}_30x20.gif"), simple("89a", 30, 20, n, min, false, 0, rng));
    }
    // index beyond the palette (min code size larger than palette)
    o.put("g89_idx_beyond_pal.gif", simple("89a", 20, 10, 16, 8, false, 0, rng).iter().copied().collect());
    {
        let p = pal(4, rng);
        let px = pixels(20, 10, 200, 0, rng);
        let mut v = header("89a", 20, 10, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, 20, 10, false, None, 8, &lzw(8, &px)));
        v.push(0x3B);
        o.put("g89_idx_beyond_pal2.gif", v);
    }
    // LZW stress: table full, clears
    o.put("g89_noise_100x70_p256.gif", simple("89a", 100, 70, 256, 8, false, 0, rng));
    o.put("g89_noise_200x200_p4.gif", simple("89a", 200, 200, 4, 2, false, 0, rng));
    o.put("g89_noise_100x100_p16_il.gif", simple("89a", 100, 100, 16, 4, true, 0, rng));
    o.put("g89_flat_400x300.gif", simple("89a", 400, 300, 256, 8, false, 3, rng));
    o.put("g89_stripes_250x150.gif", simple("89a", 250, 150, 64, 6, false, 2, rng));
    // local palettes
    {
        let lp = pal(16, rng);
        let px = pixels(12, 9, 16, 0, rng);
        let mut v = header("89a", 12, 9, None, 0);
        v.extend_from_slice(&img(0, 0, 12, 9, false, Some(&lp), 4, &lzw(4, &px)));
        v.push(0x3B);
        o.put("g89_local_only.gif", v);
        let gp = pal(8, rng);
        let mut v = header("89a", 12, 9, Some(&gp), 3);
        v.extend_from_slice(&img(0, 0, 12, 9, false, Some(&lp), 4, &lzw(4, &px)));
        v.push(0x3B);
        o.put("g89_local_and_global.gif", v);
        let mut v = header("89a", 12, 9, None, 0);
        v.extend_from_slice(&img(0, 0, 12, 9, false, None, 4, &lzw(4, &px)));
        v.push(0x3B);
        o.put("g89_no_palette.gif", v);
    }
    // transparency
    for (name, t, ver) in [("g89_transp_0", Some(0u8), "89a"), ("g89_transp_5", Some(5), "89a"), ("g89_transp_none", None, "89a")] {
        let p = pal(16, rng);
        let px = pixels(20, 12, 16, 0, rng);
        let mut v = header(ver, 20, 12, Some(&p), 0);
        v.extend_from_slice(&gce(t, 1, 10));
        v.extend_from_slice(&img(0, 0, 20, 12, false, None, 4, &lzw(4, &px)));
        v.push(0x3B);
        o.put(&format!("{name}.gif"), v);
    }
    // frame placement
    for (name, l, t, fw, fh, sw, sh, il) in [
        ("g89_off_3_2", 3u16, 2u16, 5u16, 4u16, 20u16, 10u16, false),
        ("g89_off_top_full", 0, 3, 20, 4, 20, 10, false),
        ("g89_off_top_full_il", 0, 3, 20, 7, 20, 10, true),
        ("g89_off_left_only", 4, 0, 6, 10, 20, 10, false),
        ("g89_left0_narrow", 0, 0, 7, 10, 20, 10, false),
        ("g89_big_frame", 0, 0, 12, 12, 8, 8, false),
        ("g89_big_frame_off", 2, 2, 12, 12, 8, 8, true),
        ("g89_partly_out", 6, 5, 5, 5, 8, 8, false),
        ("g89_top_out", 0, 6, 8, 5, 8, 8, false),
        ("g89_off_il", 5, 1, 9, 8, 20, 10, true),
    ] {
        let p = pal(16, rng);
        let px = pixels(fw as usize, fh as usize, 16, 0, rng);
        let mut v = header("89a", sw, sh, Some(&p), 0);
        v.extend_from_slice(&gce(Some(2), 0, 0));
        v.extend_from_slice(&img(l, t, fw, fh, il, None, 4, &lzw(4, &px)));
        v.push(0x3B);
        o.put(&format!("{name}.gif"), v);
    }
    // zero sizes
    for (name, sw, sh, fw, fh) in [("g89_screen0x0_frame0x0", 0u16, 0u16, 0u16, 0u16), ("g89_screen0_frame4", 0, 4, 0, 4), ("g89_screen4x0", 4, 0, 4, 0), ("g89_screen4x4_frame0", 4, 4, 0, 0), ("g89_screen4_frame_w0", 4, 4, 0, 4), ("g89_screen0x3_il", 0, 3, 0, 3)] {
        let p = pal(4, rng);
        let mut v = header("89a", sw, sh, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, fw, fh, name.ends_with("il"), None, 2, &lzw(2, &[])));
        v.push(0x3B);
        o.put(&format!("{name}.gif"), v);
    }
    // huge screens: Memory limit
    {
        let p = pal(4, rng);
        let mut v = header("89a", 60000, 60000, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, 2, 2, false, None, 2, &lzw(2, &[0, 1, 2, 3])));
        v.push(0x3B);
        o.put("g89_huge_screen.gif", v);
        let mut v = header("89a", 1, 1, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, 20000, 20000, false, None, 2, &lzw(2, &[0, 1, 2, 3])));
        v.push(0x3B);
        o.put("g89_huge_frame.gif", v);
        let mut v = header("89a", 16000, 8000, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, 2, 2, false, None, 2, &lzw(2, &[0, 1, 2, 3])));
        v.push(0x3B);
        o.put("g89_screen_over_512m.gif", v);
    }
    // animation, extensions
    {
        let p = pal(16, rng);
        let px1 = pixels(10, 10, 16, 0, rng);
        let px2 = pixels(10, 10, 16, 0, rng);
        let mut v = header("89a", 10, 10, Some(&p), 0);
        v.extend_from_slice(&[0x21, 0xFF, 11]);
        v.extend_from_slice(b"NETSCAPE2.0");
        v.extend_from_slice(&[3, 1, 0, 0, 0]);
        v.extend_from_slice(&[0x21, 0xFE, 5]);
        v.extend_from_slice(b"hello");
        v.push(0);
        v.extend_from_slice(&[0x21, 0x01, 12, 0, 0, 0, 0, 8, 0, 8, 0, 1, 1, 0, 0]);
        v.extend_from_slice(&subblocks(b"text"));
        v.extend_from_slice(&gce(Some(3), 2, 5));
        v.extend_from_slice(&img(0, 0, 10, 10, false, None, 4, &lzw(4, &px1)));
        v.extend_from_slice(&gce(None, 1, 7));
        v.extend_from_slice(&img(2, 2, 5, 5, true, None, 4, &lzw(4, &px2[..25])));
        v.push(0x3B);
        o.put("g89_anim_ext.gif", v.clone());
        let mut w = v.clone();
        w.pop();
        o.put("g89_anim_no_trailer.gif", w);
        // trailing garbage
        let mut w = v;
        w.extend_from_slice(&[1, 2, 3, 4]);
        o.put("g89_trailing_garbage.gif", w);
        // application ext XMP/ICC-like
        let mut v = header("89a", 10, 10, Some(&p), 0);
        v.extend_from_slice(&[0x21, 0xFF, 11]);
        v.extend_from_slice(b"ICCRGBG1012");
        v.extend_from_slice(&subblocks(&[9u8; 40]));
        v.extend_from_slice(&img(0, 0, 10, 10, false, None, 4, &lzw(4, &px1)));
        v.push(0x3B);
        o.put("g89_app_icc.gif", v);
    }
    // sub-block layouts
    {
        let p = pal(8, rng);
        let px = pixels(30, 30, 8, 0, rng);
        let data = lzw(3, &px);
        let mut v = header("89a", 30, 30, Some(&p), 0);
        v.push(0x2C);
        v.extend_from_slice(&[0, 0, 0, 0, 30, 0, 30, 0, 0, 3]);
        for c in data.chunks(1) {
            v.push(1);
            v.extend_from_slice(c);
        }
        v.push(0);
        v.push(0x3B);
        o.put("g89_subblocks_1byte.gif", v);
        let mut v = header("89a", 30, 30, Some(&p), 0);
        v.push(0x2C);
        v.extend_from_slice(&[0, 0, 0, 0, 30, 0, 30, 0, 0, 3]);
        for c in data.chunks(7) {
            v.push(c.len() as u8);
            v.extend_from_slice(c);
        }
        v.push(0);
        v.push(0x3B);
        o.put("g89_subblocks_7byte.gif", v);
        // data ends early: sub-block terminator in the middle
        let mut v = header("89a", 30, 30, Some(&p), 0);
        v.push(0x2C);
        v.extend_from_slice(&[0, 0, 0, 0, 30, 0, 30, 0, 0, 3]);
        v.push(10);
        v.extend_from_slice(&data[..10]);
        v.push(0);
        v.push(0x3B);
        o.put("g89_data_short.gif", v);
    }
    // hand-made LZW streams
    {
        let p = pal(4, rng);
        let mk = |codes: &[(u32, u32)], w: u16, h: u16| {
            let mut b = Bits::new();
            for &(c, s) in codes {
                b.put(c, s);
            }
            let mut v = header("89a", w, h, Some(&p), 0);
            v.extend_from_slice(&img(0, 0, w, h, false, None, 2, &b.finish()));
            v.push(0x3B);
            v
        };
        // min 2: clear 4 end 5 next 6, size 3
        o.put("g89_lzw_no_clear.gif", mk(&[(0, 3), (1, 3), (2, 3), (3, 3), (5, 3)], 4, 1));
        o.put("g89_lzw_invalid_first.gif", mk(&[(4, 3), (7, 3), (1, 3)], 2, 1));
        o.put("g89_lzw_first_eq_next.gif", mk(&[(4, 3), (6, 3), (1, 3)], 2, 1));
        o.put("g89_lzw_first_end.gif", mk(&[(4, 3), (5, 3)], 2, 1));
        o.put("g89_lzw_invalid_mid.gif", mk(&[(4, 3), (1, 3), (2, 3), (7, 3), (0, 3)], 4, 1));
        o.put("g89_lzw_cscsc.gif", mk(&[(4, 3), (1, 3), (6, 3), (7, 3), (5, 3)], 8, 1));
        o.put("g89_lzw_clear_mid.gif", mk(&[(4, 3), (1, 3), (2, 3), (4, 3), (3, 3), (0, 3), (5, 3)], 5, 1));
        o.put("g89_lzw_early_end.gif", mk(&[(4, 3), (1, 3), (2, 3), (5, 3)], 6, 1));
        o.put("g89_lzw_end_exact.gif", mk(&[(4, 3), (1, 3), (2, 3), (3, 3), (5, 3)], 3, 1));
        // invalid code right after the code that fills the image
        for n in 1..=9u16 {
            let mut codes = vec![(4u32, 3u32)];
            for i in 0..n as u32 {
                codes.push((i % 4, 3));
            }
            codes.push((7, 3));
            codes.push((0, 3));
            o.put(&format!("g89_lzw_tail_invalid_{n}.gif"), mk(&codes, n, 1));
        }
        // invalid code later, behind a wide window
        for n in [2u16, 6, 12] {
            let mut codes = vec![(4u32, 3u32)];
            for i in 0..n as u32 {
                codes.push((i % 4, 3));
            }
            for _ in 0..8 {
                codes.push((1, 3));
            }
            codes.push((7, 3));
            o.put(&format!("g89_lzw_tail_late_invalid_{n}.gif"), mk(&codes, n, 1));
        }
    }
    // malformed
    {
        let base = simple("89a", 16, 16, 16, 4, false, 0, rng);
        let mut v = base.clone();
        v[6 + 7 + 48 + 10] = 0; // min code size
        let off = 13 + 48 + 10;
        for (name, m) in [("min0", 0u8), ("min12", 12), ("min255", 255), ("min1", 1)] {
            let mut v = base.clone();
            v[off] = m;
            o.put(&format!("g89_bad_{name}.gif"), v);
        }
        let _ = v;
        let marks = [6usize, 7, 9, 12, 13, 14, 20, 13 + 48, 13 + 48 + 1, 13 + 48 + 5, 13 + 48 + 9, 13 + 48 + 10, 13 + 48 + 11, 13 + 48 + 12, base.len() / 2, base.len() - 3, base.len() - 2, base.len() - 1];
        for &m in &marks {
            o.put(&format!("g89_trunc_{m}.gif"), base[..m].to_vec());
        }
        let hdr = header("89a", 16, 16, Some(&pal(16, rng)), 0);
        let mut v = hdr.clone();
        v.push(0x3B);
        o.put("g89_no_image.gif", v);
        o.put("g89_header_only.gif", hdr.clone());
        let mut v = hdr.clone();
        v.extend_from_slice(&[0x21, 0x42, 1, 0, 0]);
        v.extend_from_slice(&img(0, 0, 16, 16, false, None, 4, &lzw(4, &[0; 256])));
        v.push(0x3B);
        o.put("g89_unknown_ext.gif", v);
        let mut v = hdr.clone();
        v.push(0x99);
        v.extend_from_slice(&[0; 20]);
        o.put("g89_unknown_block.gif", v);
        for len in [3u8, 5, 0] {
            let mut v = hdr.clone();
            v.extend_from_slice(&[0x21, 0xF9, len]);
            v.extend_from_slice(&vec![0u8; len as usize]);
            v.push(0);
            v.extend_from_slice(&img(0, 0, 16, 16, false, None, 4, &lzw(4, &[1; 256])));
            v.push(0x3B);
            o.put(&format!("g89_gce_len{len}.gif"), v);
        }
        let mut v = hdr.clone();
        v.extend_from_slice(&[0x21, 0xF9, 2, 0, 0, 2, 0, 0, 4, 0, 0, 0]);
        v.extend_from_slice(&img(0, 0, 16, 16, false, None, 4, &lzw(4, &[1; 256])));
        v.push(0x3B);
        o.put("g89_gce_two_subblocks.gif", v);
        let mut v = hdr.clone();
        v.push(0x21);
        v.push(0xFE);
        v.push(0);
        v.extend_from_slice(&img(0, 0, 16, 16, false, None, 4, &lzw(4, &[1; 256])));
        v.push(0x3B);
        o.put("g89_empty_comment.gif", v);
        // ends exactly after trailer's predecessor
        let mut v = hdr.clone();
        v.extend_from_slice(&img(0, 0, 16, 16, false, None, 4, &lzw(4, &[1; 256])));
        o.put("g89_no_trailer.gif", v);
        // frame inside, second image only: no color table in frame 1? (global missing)
        let mut v = header("89a", 4, 4, None, 0);
        v.extend_from_slice(&gce(None, 0, 0));
        v.extend_from_slice(&img(0, 0, 4, 4, false, None, 2, &lzw(2, &[0; 16])));
        v.push(0x3B);
        o.put("g89_no_table_gce.gif", v);
    }
    // sniffing
    {
        let mut v = simple("89a", 4, 4, 4, 2, false, 0, rng);
        v[4] = b'8';
        o.put("g88_bad_version.gif", v.clone());
        o.put("g87_trailer_after_pal.gif", {
            let mut w = header("87a", 4, 4, Some(&pal(4, rng)), 0);
            w.push(0x3B);
            w.push(0);
            w
        });
    }
    // bench: 1000x700 smooth-ish 256 colors
    o.put("g89_bench_640x480.gif", {
        let p = pal(256, rng);
        let mut px = Vec::with_capacity(307_200);
        for y in 0..480usize {
            for x in 0..640usize {
                px.push(((x / 4 + y / 3 + (rng.next() % 3000 / 2999) as usize) & 255) as u8);
            }
        }
        let mut v = header("89a", 640, 480, Some(&p), 0);
        v.extend_from_slice(&img(0, 0, 640, 480, false, None, 8, &lzw(8, &px)));
        v.push(0x3B);
        v
    });
}

// ---------------- BMP ----------------

#[derive(Clone, Copy, PartialEq)]
enum H {
    Core,
    Info,
    V2,
    V3,
    V4,
    V5,
}

struct B {
    h: H,
    w: i32,
    ht: i32,
    planes: u16,
    bpp: u16,
    comp: u32,
    used: u32,
    masks: [u32; 4],
    pal: Vec<[u8; 4]>,
    data: Vec<u8>,
    off_adj: i64,
    hsize_override: Option<u32>,
}

fn bmp(b: &B) -> Vec<u8> {
    let mut dib = vec![];
    let hs: u32 = match b.h {
        H::Core => 12,
        H::Info => 40,
        H::V2 => 52,
        H::V3 => 56,
        H::V4 => 108,
        H::V5 => 124,
    };
    dib.extend_from_slice(&b.hsize_override.unwrap_or(hs).to_le_bytes());
    if b.h == H::Core {
        dib.extend_from_slice(&(b.w as u16).to_le_bytes());
        dib.extend_from_slice(&(b.ht as u16).to_le_bytes());
        dib.extend_from_slice(&b.planes.to_le_bytes());
        dib.extend_from_slice(&b.bpp.to_le_bytes());
    } else {
        dib.extend_from_slice(&b.w.to_le_bytes());
        dib.extend_from_slice(&b.ht.to_le_bytes());
        dib.extend_from_slice(&b.planes.to_le_bytes());
        dib.extend_from_slice(&b.bpp.to_le_bytes());
        dib.extend_from_slice(&b.comp.to_le_bytes());
        for x in [0u32, 2835, 2835, b.used, 0] {
            dib.extend_from_slice(&x.to_le_bytes());
        }
        let nm = match b.h {
            H::V2 => 3,
            H::V3 | H::V4 | H::V5 => 4,
            _ => 0,
        };
        for i in 0..nm {
            dib.extend_from_slice(&b.masks[i].to_le_bytes());
        }
        if matches!(b.h, H::V4 | H::V5) {
            dib.extend_from_slice(&[0u8; 52]);
        }
        if b.h == H::V5 {
            dib.extend_from_slice(&[0u8; 16]);
        }
        if b.h == H::Info && b.comp == 3 {
            for i in 0..3 {
                dib.extend_from_slice(&b.masks[i].to_le_bytes());
            }
        }
    }
    let mut pal = vec![];
    for c in &b.pal {
        if b.h == H::Core {
            pal.extend_from_slice(&c[..3]);
        } else {
            pal.extend_from_slice(c);
        }
    }
    let off = 14 + dib.len() + pal.len();
    let mut v = b"BM".to_vec();
    v.extend_from_slice(&((off + b.data.len()) as u32).to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&((off as i64 + b.off_adj) as u32).to_le_bytes());
    v.extend_from_slice(&dib);
    v.extend_from_slice(&pal);
    v.extend_from_slice(&b.data);
    v
}

fn base(h: H, w: i32, ht: i32, bpp: u16) -> B {
    B { h, w, ht, planes: 1, bpp, comp: 0, used: 0, masks: [0; 4], pal: vec![], data: vec![], off_adj: 0, hsize_override: None }
}

fn rand_pal(n: usize, rng: &mut Rng) -> Vec<[u8; 4]> {
    (0..n).map(|_| [rng.next() as u8, rng.next() as u8, rng.next() as u8, (rng.next() % 2 * 255) as u8]).collect()
}

fn rand_bytes(n: usize, rng: &mut Rng) -> Vec<u8> {
    (0..n).map(|_| rng.next() as u8).collect()
}

fn row_bytes(w: i32, bpp: u16) -> usize {
    (((bpp as i32 * w + 31) / 32) * 4) as usize
}

fn rle8(w: usize, h: usize, rng: &mut Rng, errs: bool) -> Vec<u8> {
    let mut v = vec![];
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let left = w - x;
            match rng.next() % 6 {
                0 | 1 | 2 => {
                    let n = 1 + (rng.next() as usize) % left;
                    v.extend_from_slice(&[n as u8, rng.next() as u8]);
                    x += n;
                }
                3 | 4 if left >= 3 => {
                    let n = 3 + (rng.next() as usize) % (left - 2);
                    v.extend_from_slice(&[0, n as u8]);
                    for _ in 0..n {
                        v.push(rng.next() as u8);
                    }
                    if n % 2 == 1 {
                        v.push(0);
                    }
                    x += n;
                }
                _ => {
                    if x > 0 && rng.next() % 3 == 0 {
                        let dx = (rng.next() as usize) % left.min(5);
                        v.extend_from_slice(&[0, 2, dx as u8, 0]);
                        x += dx;
                    } else {
                        let n = left;
                        v.extend_from_slice(&[n as u8, rng.next() as u8]);
                        x += n;
                    }
                }
            }
        }
        if y + 1 < h {
            v.extend_from_slice(&[0, 0]);
        } else if rng.next() % 2 == 0 {
            v.extend_from_slice(&[0, 1]);
        } else {
            v.extend_from_slice(&[0, 0]);
        }
    }
    if errs {
        v.extend_from_slice(&[0, 2, 200, 3]);
    }
    v
}

fn rle4(w: usize, h: usize, rng: &mut Rng) -> Vec<u8> {
    let mut v = vec![];
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let left = w - x;
            match rng.next() % 5 {
                0 | 1 => {
                    let n = 1 + (rng.next() as usize) % left;
                    v.extend_from_slice(&[n as u8, rng.next() as u8]);
                    x += n;
                }
                2 | 3 if left >= 3 => {
                    let n = 3 + (rng.next() as usize) % (left - 2);
                    v.extend_from_slice(&[0, n as u8]);
                    let nb = (n + 1) / 2;
                    for _ in 0..nb {
                        v.push(rng.next() as u8);
                    }
                    if nb % 2 == 1 {
                        v.push(0);
                    }
                    x += n;
                }
                _ => {
                    let n = left;
                    v.extend_from_slice(&[n as u8, rng.next() as u8]);
                    x += n;
                }
            }
        }
        if y + 1 < h {
            v.extend_from_slice(&[0, 0]);
        } else {
            v.extend_from_slice(&[0, 1]);
        }
    }
    v
}

fn bmps(o: &mut Out, rng: &mut Rng) {
    // palettized, all header kinds
    for (hn, h) in [("core", H::Core), ("info", H::Info), ("v2", H::V2), ("v3", H::V3), ("v4", H::V4), ("v5", H::V5)] {
        for bpp in [1u16, 4, 8] {
            for (w, ht) in [(1i32, 1i32), (7, 5), (33, 17)] {
                let mut b = base(h, w, ht, bpp);
                b.pal = rand_pal(1 << bpp, rng);
                b.data = rand_bytes(row_bytes(w, bpp) * ht as usize, rng);
                o.put(&format!("b_{hn}_pal{bpp}_{w}x{ht}.bmp"), bmp(&b));
            }
        }
    }
    for w in [1i32, 3, 9, 16] {
        let mut b = base(H::Info, w, 4, 2);
        b.pal = rand_pal(4, rng);
        b.data = rand_bytes(row_bytes(w, 2) * 4, rng);
        o.put(&format!("b_info_pal2_{w}x4.bmp"), bmp(&b));
    }
    // fewer colors used, more colors used
    for used in [2u32, 5, 16, 200, 256, 257, 300] {
        let mut b = base(H::Info, 9, 5, 8);
        b.used = used;
        b.pal = rand_pal((used as usize).min(256), rng);
        b.data = rand_bytes(row_bytes(9, 8) * 5, rng);
        o.put(&format!("b_info_pal8_used{used}.bmp"), bmp(&b));
    }
    {
        let mut b = base(H::Info, 9, 5, 4);
        b.used = 17;
        b.pal = rand_pal(16, rng);
        b.data = rand_bytes(row_bytes(9, 4) * 5, rng);
        o.put("b_info_pal4_used17.bmp", bmp(&b));
    }
    // top-down
    for bpp in [1u16, 4, 8, 16, 24, 32] {
        let mut b = base(H::Info, 11, -6, bpp);
        if bpp <= 8 {
            b.pal = rand_pal(1 << bpp, rng);
        }
        b.data = rand_bytes(row_bytes(11, bpp) * 6, rng);
        o.put(&format!("b_info_topdown_{bpp}.bmp"), bmp(&b));
    }
    // true color
    for (w, ht) in [(1i32, 1i32), (2, 3), (3, 2), (4, 4), (5, 5), (17, 9), (64, 48)] {
        for bpp in [16u16, 24, 32] {
            for h in [H::Info, H::V4] {
                let mut b = base(h, w, ht, bpp);
                b.data = rand_bytes(row_bytes(w, bpp) * ht as usize, rng);
                o.put(&format!("b_{}_rgb{bpp}_{w}x{ht}.bmp", if h == H::Info { "info" } else { "v4" }), bmp(&b));
            }
        }
    }
    for (w, ht) in [(5i32, 4i32), (33, 17)] {
        let mut b = base(H::Core, w, ht, 24);
        b.data = rand_bytes(row_bytes(w, 24) * ht as usize, rng);
        o.put(&format!("b_core_rgb24_{w}x{ht}.bmp"), bmp(&b));
    }
    // bitfields
    let masks16: [(&str, [u32; 4]); 6] = [
        ("565", [0xF800, 0x07E0, 0x001F, 0]),
        ("555", [0x7C00, 0x03E0, 0x001F, 0]),
        ("4444", [0x0F00, 0x00F0, 0x000F, 0xF000]),
        ("5551", [0x7C00, 0x03E0, 0x001F, 0x8000]),
        ("332", [0xE0, 0x1C, 0x03, 0]),
        ("1bit", [0x8000, 0x4000, 0x2000, 0]),
    ];
    for (n, m) in masks16 {
        for h in [H::Info, H::V2, H::V3, H::V4, H::V5] {
            let (w, ht) = (7i32, 5i32);
            let mut b = base(h, w, ht, 16);
            b.comp = 3;
            b.masks = m;
            b.data = rand_bytes(row_bytes(w, 16) * ht as usize, rng);
            let hn = match h { H::Info => "info", H::V2 => "v2", H::V3 => "v3", H::V4 => "v4", _ => "v5" };
            o.put(&format!("b_{hn}_bf16_{n}.bmp"), bmp(&b));
        }
    }
    let masks32: [(&str, [u32; 4]); 8] = [
        ("8888", [0x00FF0000, 0x0000FF00, 0x000000FF, 0xFF000000]),
        ("888", [0x00FF0000, 0x0000FF00, 0x000000FF, 0]),
        ("r8g8b8_hi", [0xFF000000, 0x00FF0000, 0x0000FF00, 0]),
        ("r8g8b8a8_hi", [0xFF000000, 0x00FF0000, 0x0000FF00, 0x000000FF]),
        ("101010", [0x3FF00000, 0x000FFC00, 0x000003FF, 0]),
        ("1010102", [0x3FF00000, 0x000FFC00, 0x000003FF, 0xC0000000]),
        ("a_only_hi", [0x0000FF00, 0x00FF0000, 0xFF000000, 0x000000FF]),
        ("1111", [0x80000000, 0x00800000, 0x00008000, 0x00000080]),
    ];
    for (n, m) in masks32 {
        for h in [H::Info, H::V3, H::V4, H::V5] {
            let (w, ht) = (6i32, 4i32);
            let mut b = base(h, w, ht, 32);
            b.comp = 3;
            b.masks = m;
            b.data = rand_bytes(row_bytes(w, 32) * ht as usize, rng);
            let hn = match h { H::Info => "info", H::V3 => "v3", H::V4 => "v4", _ => "v5" };
            o.put(&format!("b_{hn}_bf32_{n}.bmp"), bmp(&b));
        }
    }
    // bad masks
    for (n, bpp, m) in [
        ("noncontig", 32u16, [0x00F0F000u32, 0xFF, 0xFF00, 0]),
        ("zero_r", 32, [0, 0xFF00, 0xFF, 0]),
        ("zero_g", 16, [0xF800, 0, 0x1F, 0]),
        ("zero_all", 16, [0, 0, 0, 0]),
        ("too_wide16", 16, [0xFF0000, 0xFF00, 0xFF, 0]),
        ("long_mask", 32, [0xFFFFFFFC, 0x2, 0x1, 0]),
    ] {
        let mut b = base(H::Info, 5, 3, bpp);
        b.comp = 3;
        b.masks = m;
        b.data = rand_bytes(row_bytes(5, bpp) * 3, rng);
        o.put(&format!("b_bad_mask_{n}.bmp"), bmp(&b));
    }
    // RLE
    for (w, ht) in [(1usize, 1usize), (8, 8), (31, 17), (64, 40), (200, 60)] {
        for h in [H::Info, H::V4] {
            let mut b = base(h, w as i32, ht as i32, 8);
            b.comp = 1;
            b.pal = rand_pal(256, rng);
            b.data = rle8(w, ht, rng, false);
            o.put(&format!("b_{}_rle8_{w}x{ht}.bmp", if h == H::Info { "info" } else { "v4" }), bmp(&b));
            let mut b = base(h, w as i32, ht as i32, 4);
            b.comp = 2;
            b.pal = rand_pal(16, rng);
            b.data = rle4(w, ht, rng);
            o.put(&format!("b_{}_rle4_{w}x{ht}.bmp", if h == H::Info { "info" } else { "v4" }), bmp(&b));
        }
    }
    for k in 0..6 {
        let (w, ht) = (20usize + k, 9usize);
        let mut b = base(H::Info, w as i32, ht as i32, 8);
        b.comp = 1;
        b.pal = rand_pal(256, rng);
        b.data = rle8(w, ht, rng, k % 2 == 1);
        o.put(&format!("b_rle8_err{k}.bmp"), bmp(&b));
    }
    {
        // handmade RLE cases
        let mk8 = |data: Vec<u8>, w: i32, ht: i32, rng: &mut Rng| {
            let mut b = base(H::Info, w, ht, 8);
            b.comp = 1;
            b.pal = rand_pal(256, rng);
            b.data = data;
            bmp(&b)
        };
        o.put("b_rle8_eof_early.bmp", mk8(vec![4, 1, 0, 1], 4, 3, rng));
        o.put("b_rle8_eol_early.bmp", mk8(vec![2, 1, 0, 0, 4, 2, 0, 0, 4, 3, 0, 1], 4, 3, rng));
        o.put("b_rle8_run_overflow.bmp", mk8(vec![9, 1, 0, 0, 9, 2, 0, 0, 9, 3, 0, 1], 4, 3, rng));
        o.put("b_rle8_delta.bmp", mk8(vec![2, 1, 0, 2, 1, 1, 2, 2, 0, 0, 4, 5, 0, 0, 4, 6, 0, 1], 4, 4, rng));
        o.put("b_rle8_delta_rows.bmp", mk8(vec![1, 1, 0, 2, 0, 2, 3, 3, 0, 1], 4, 4, rng));
        o.put("b_rle8_delta_oob_y.bmp", mk8(vec![1, 1, 0, 2, 0, 9, 3, 3, 0, 1], 4, 4, rng));
        o.put("b_rle8_delta_oob_x.bmp", mk8(vec![1, 1, 0, 2, 9, 0, 3, 3, 0, 1], 4, 4, rng));
        o.put("b_rle8_abs_overflow.bmp", mk8(vec![0, 6, 1, 2, 3, 4, 5, 6, 0, 1], 4, 3, rng));
        o.put("b_rle8_abs_odd.bmp", mk8(vec![0, 3, 1, 2, 3, 0, 1, 7, 0, 1], 4, 3, rng));
        o.put("b_rle8_truncated.bmp", mk8(vec![4, 1, 0, 0, 4], 4, 3, rng));
        o.put("b_rle8_abs_trunc.bmp", mk8(vec![0, 5, 1, 2], 8, 3, rng));
        o.put("b_rle8_empty.bmp", mk8(vec![], 4, 3, rng));
        let mk4 = |data: Vec<u8>, w: i32, ht: i32, rng: &mut Rng| {
            let mut b = base(H::Info, w, ht, 4);
            b.comp = 2;
            b.pal = rand_pal(16, rng);
            b.data = data;
            bmp(&b)
        };
        o.put("b_rle4_run_overflow.bmp", mk4(vec![9, 0x12, 0, 0, 9, 0x34, 0, 1], 4, 2, rng));
        o.put("b_rle4_abs_overflow.bmp", mk4(vec![0, 6, 0x12, 0x34, 0x56, 0, 0, 1], 4, 2, rng));
        o.put("b_rle4_abs_odd.bmp", mk4(vec![0, 3, 0x12, 0x30, 0, 0, 4, 0x55, 0, 1], 4, 2, rng));
        o.put("b_rle4_delta.bmp", mk4(vec![2, 0x12, 0, 2, 1, 1, 2, 0x34, 0, 1], 4, 3, rng));
        o.put("b_rle4_eof_early.bmp", mk4(vec![2, 0x12, 0, 1], 4, 3, rng));
        o.put("b_rle4_one_pixel.bmp", mk4(vec![1, 0x12, 0, 0, 1, 0x34, 0, 1], 1, 2, rng));
    }
    // errors in headers
    {
        let mut b = base(H::Info, 4, 4, 8);
        b.pal = rand_pal(256, rng);
        b.data = rand_bytes(16, rng);
        for hs in [0u32, 4, 11, 13, 20, 39, 41, 64, 100, 109, 123, 125, 1000, 0xFFFF_FFFF] {
            let mut c = base(H::Info, 4, 4, 8);
            c.pal = rand_pal(256, rng);
            c.data = rand_bytes(16, rng);
            c.hsize_override = Some(hs);
            o.put(&format!("b_hsize_{hs}.bmp"), bmp(&c));
        }
        let mut c = base(H::Info, 4, 4, 8);
        c.planes = 2;
        c.pal = rand_pal(256, rng);
        c.data = rand_bytes(16, rng);
        o.put("b_two_planes.bmp", bmp(&c));
        let mut c = base(H::Core, 4, 4, 8);
        c.planes = 0;
        c.pal = rand_pal(256, rng);
        c.data = rand_bytes(16, rng);
        o.put("b_core_zero_planes.bmp", bmp(&c));
        for (n, w, ht) in [("neg_w", -4i32, 4i32), ("w65536", 65536, 4), ("h65536", 4, 65536), ("h_min", 4, i32::MIN), ("w0", 0, 4), ("h0", 4, 0), ("both0", 0, 0), ("w65535", 65535, 1), ("h65535", 1, 65535), ("w65535_h65535", 65535, 65535), ("neg_h_65536", 4, -65536), ("neg_h_65535", 2, -65535), ("w_big_h_neg", 60000, -9000)] {
            let mut c = base(H::Info, w, ht, 24);
            c.data = rand_bytes(48, rng);
            o.put(&format!("b_dim_{n}.bmp"), bmp(&c));
        }
        for bpp in [0u16, 3, 5, 7, 9, 12, 15, 17, 31, 33, 64, 65535] {
            let mut c = base(H::Info, 4, 4, bpp);
            c.data = rand_bytes(64, rng);
            o.put(&format!("b_info_bpp{bpp}.bmp"), bmp(&c));
        }
        for bpp in [0u16, 2, 16, 32, 7] {
            let mut c = base(H::Core, 4, 4, bpp);
            c.data = rand_bytes(64, rng);
            o.put(&format!("b_core_bpp{bpp}.bmp"), bmp(&c));
        }
        for comp in [1u32, 2, 3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 100] {
            for bpp in [4u16, 8, 16, 24, 32] {
                let mut c = base(H::Info, 4, 4, bpp);
                c.comp = comp;
                c.masks = [0xF800, 0x07E0, 0x001F, 0];
                if bpp <= 8 {
                    c.pal = rand_pal(1 << bpp, rng);
                }
                c.data = rand_bytes(64, rng);
                o.put(&format!("b_comp{comp}_bpp{bpp}.bmp"), bmp(&c));
            }
        }
        for comp in [1u32, 2, 4, 5] {
            let mut c = base(H::Info, 4, -4, if comp == 2 { 4 } else { 8 });
            c.comp = comp;
            c.pal = rand_pal(256, rng);
            c.data = rand_bytes(32, rng);
            o.put(&format!("b_topdown_comp{comp}.bmp"), bmp(&c));
        }
        let mut c = base(H::Info, 4, -4, 16);
        c.comp = 3;
        c.masks = [0xF800, 0x07E0, 0x001F, 0];
        c.data = rand_bytes(32, rng);
        o.put("b_topdown_bf16.bmp", bmp(&c));
        let mut c = base(H::Info, 4, 4, 2);
        c.pal = rand_pal(4, rng);
        c.data = rand_bytes(16, rng);
        o.put("b_pal2_info.bmp", bmp(&c));
        let mut c = base(H::Core, 4, 4, 1);
        c.pal = rand_pal(2, rng);
        c.data = rand_bytes(16, rng);
        o.put("b_core_pal1_short_pal.bmp", bmp(&c));
        // truncation of pixel data / palette / header
        for (n, bpp, comp) in [("rgb24", 24u16, 0u32), ("pal8", 8, 0), ("pal4", 4, 0), ("rgb16", 16, 0), ("rgb32", 32, 0)] {
            let mut c = base(H::Info, 9, 7, bpp);
            if bpp <= 8 {
                c.pal = rand_pal(1 << bpp, rng);
            }
            c.comp = comp;
            c.data = rand_bytes(row_bytes(9, bpp) * 7, rng);
            let full = bmp(&c);
            for cut in [1usize, 5, 20] {
                o.put(&format!("b_trunc_{n}_{cut}.bmp"), full[..full.len() - cut].to_vec());
            }
            o.put(&format!("b_trunc_{n}_half.bmp"), full[..full.len() / 2].to_vec());
            // padding of the last row missing
            let mut c2 = base(H::Info, 9, 7, bpp);
            if bpp <= 8 {
                c2.pal = rand_pal(1 << bpp, rng);
            }
            c2.data = c.data[..c.data.len() - (row_bytes(9, bpp) - (9 * bpp as usize + 7) / 8)].to_vec();
            o.put(&format!("b_nopad_{n}.bmp"), bmp(&c2));
        }
        for cut in [2usize, 6, 10, 14, 15, 18, 22, 30, 40, 50, 54, 60, 100] {
            let full = bmp(&{
                let mut c = base(H::Info, 3, 3, 8);
                c.pal = rand_pal(256, rng);
                c.data = rand_bytes(12, rng);
                c
            });
            o.put(&format!("b_trunc_hdr_{cut}.bmp"), full[..cut.min(full.len())].to_vec());
        }
        // data offset tweaks
        for adj in [-60i64, -10, -1, 1, 7, 100, 100000] {
            let mut c = base(H::Info, 4, 4, 24);
            c.data = rand_bytes(48 + 120, rng);
            c.off_adj = adj;
            o.put(&format!("b_off_{adj}.bmp"), bmp(&c));
        }
        let mut c = base(H::Info, 4, 4, 8);
        c.pal = rand_pal(256, rng);
        c.data = rand_bytes(16 + 20, rng);
        c.off_adj = 5;
        o.put("b_off_pal8_5.bmp", bmp(&c));
        o.put("b_bm_only.bmp", b"BM".to_vec());
        o.put("b_bm_14.bmp", {
            let mut v = b"BM".to_vec();
            v.extend_from_slice(&[0; 12]);
            v
        });
        let _ = b;
    }
    // bench size: 300x200 24 bit
    {
        let mut b = base(H::Info, 100, 60, 24);
        b.data = rand_bytes(row_bytes(100, 24) * 60, rng);
        o.put("b_info_rgb24_100x60.bmp", bmp(&b));
        let mut b = base(H::Info, 100, 60, 8);
        b.pal = rand_pal(256, rng);
        b.data = rand_bytes(row_bytes(100, 8) * 60, rng);
        o.put("b_info_pal8_100x60.bmp", bmp(&b));
        let mut b = base(H::V4, 100, 50, 32);
        b.comp = 3;
        b.masks = [0x00FF0000, 0x0000FF00, 0x000000FF, 0xFF000000];
        b.data = rand_bytes(row_bytes(100, 32) * 50, rng);
        o.put("b_v4_rgba32_100x50.bmp", bmp(&b));
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("dir");
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut o = Out { dir, n: 0 };
    gifs(&mut o, &mut rng);
    bmps(&mut o, &mut rng);
    eprintln!("{} files", o.n);
}
