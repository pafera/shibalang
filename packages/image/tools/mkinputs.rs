//! Writes the PNG inputs to the directory given as the first argument.
//! `cargo run --release --offline --bin mkinputs -- <dir>` (needs `magick` for the interlaced set).
#[path = "../common.rs"]
mod common;
use common::*;
use std::io::Write;
use std::path::Path;

fn hash(x: u32, y: u32, c: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9E3779B1) ^ y.wrapping_mul(0x85EBCA6B) ^ c.wrapping_mul(0xC2B2AE35);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B3C6D);
    h ^= h >> 12;
    h
}

fn sample(x: u32, y: u32, c: u32, noisy: bool) -> u32 {
    let n = if noisy { hash(x, y, c) & 15 } else if hash(x, y, c) % 16 == 0 { 1 } else { 0 };
    (x * 5 + y * 3 + c * 41 + n) & 255
}

/// Packed raw rows (no filter bytes) of `w` x `h` with `samples` per pixel at `depth` bits.
fn pixels(w: u32, h: u32, samples: u32, depth: u32, noisy: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let maxv = (1u32 << depth) - 1;
    for y in 0..h {
        let mut acc = 0u32;
        let mut nbits = 0;
        for x in 0..w {
            for c in 0..samples {
                let v8 = sample(x, y, c, noisy);
                if depth == 16 {
                    let v = v8 * 257 + (hash(x, y, c + 9) & 15);
                    out.push((v >> 8) as u8);
                    out.push(v as u8);
                } else if depth == 8 {
                    out.push(v8 as u8);
                } else {
                    let v = v8 * maxv / 255;
                    acc = (acc << depth) | v;
                    nbits += depth;
                    if nbits == 8 {
                        out.push(acc as u8);
                        acc = 0;
                        nbits = 0;
                    }
                }
            }
        }
        if nbits > 0 {
            out.push((acc << (8 - nbits)) as u8);
        }
    }
    out
}

fn palette_indices(w: u32, h: u32, depth: u32, entries: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for y in 0..h {
        let mut acc = 0u32;
        let mut nbits = 0;
        for x in 0..w {
            let v = (x + y * 3 + hash(x, y, 1) % 2) % entries;
            if depth == 8 {
                out.push(v as u8);
            } else {
                acc = (acc << depth) | v;
                nbits += depth;
                if nbits == 8 {
                    out.push(acc as u8);
                    acc = 0;
                    nbits = 0;
                }
            }
        }
        if nbits > 0 {
            out.push((acc << (8 - nbits)) as u8);
        }
    }
    out
}

#[derive(Clone)]
struct Opt {
    palette: Option<Vec<u8>>,
    trns: Option<Vec<u8>>,
    filter: Option<png::Filter>,
    idat_size: Option<usize>,
    noisy: bool,
}
impl Default for Opt {
    fn default() -> Self {
        Opt { palette: None, trns: None, filter: None, idat_size: None, noisy: false }
    }
}

fn ct(code: u8) -> png::ColorType {
    match code {
        0 => png::ColorType::Grayscale,
        2 => png::ColorType::Rgb,
        3 => png::ColorType::Indexed,
        4 => png::ColorType::GrayscaleAlpha,
        _ => png::ColorType::Rgba,
    }
}
fn bd(d: u32) -> png::BitDepth {
    match d {
        1 => png::BitDepth::One,
        2 => png::BitDepth::Two,
        4 => png::BitDepth::Four,
        8 => png::BitDepth::Eight,
        _ => png::BitDepth::Sixteen,
    }
}
fn nsamples(code: u8) -> u32 {
    match code {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    }
}

fn make(w: u32, h: u32, code: u8, depth: u32, o: &Opt) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(ct(code));
        enc.set_depth(bd(depth));
        if let Some(f) = o.filter {
            enc.set_filter(f);
        }
        if let Some(p) = &o.palette {
            enc.set_palette(p.clone());
        }
        if let Some(t) = &o.trns {
            enc.set_trns(t.clone());
        }
        let data = if code == 3 {
            palette_indices(w, h, depth, o.palette.as_ref().map(|p| (p.len() / 3) as u32).unwrap_or(1))
        } else {
            pixels(w, h, nsamples(code), depth, o.noisy)
        };
        let mut wr = enc.write_header().unwrap();
        match o.idat_size {
            Some(sz) => {
                let mut sw = wr.stream_writer_with_size(sz).unwrap();
                sw.write_all(&data).unwrap();
                sw.finish().unwrap();
            }
            None => wr.write_image_data(&data).unwrap(),
        }
    }
    buf
}

fn pal(n: usize) -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..n {
        v.push((i * 37 % 256) as u8);
        v.push((i * 91 % 256) as u8);
        v.push((255 - i * 13 % 256) as u8);
    }
    v
}

struct Out<'a> {
    dir: &'a Path,
    count: usize,
}
impl<'a> Out<'a> {
    fn put(&mut self, name: &str, bytes: &[u8]) {
        std::fs::write(self.dir.join(name), bytes).unwrap();
        self.count += 1;
    }
}

fn find(chunks: &[Chunk], ty: &[u8; 4]) -> usize {
    chunks.iter().position(|c| &c.ty == ty).unwrap()
}

fn idat_all(chunks: &[Chunk]) -> Vec<u8> {
    let mut v = Vec::new();
    for c in chunks {
        if &c.ty == b"IDAT" {
            v.extend_from_slice(&c.data);
        }
    }
    v
}

/// `chunks` with every IDAT replaced by one IDAT of `data`.
fn with_idat(chunks: &[Chunk], data: Vec<u8>) -> Vec<Chunk> {
    let mut out = Vec::new();
    let mut placed = false;
    for c in chunks {
        if &c.ty == b"IDAT" {
            if !placed {
                out.push(Chunk { ty: *b"IDAT", data: data.clone() });
                placed = true;
            }
        } else {
            out.push(c.clone());
        }
    }
    out
}

fn main() {
    let dir = std::env::args().nth(1).expect("output dir");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let mut o = Out { dir, count: 0 };
    let plain = Opt::default();

    // Every color type x depth, a few sizes.
    for &(code, depths) in &[(0u8, &[1u32, 2, 4, 8, 16][..]), (2, &[8, 16]), (4, &[8, 16]), (6, &[8, 16])] {
        for &d in depths {
            let nm = match code { 0 => "gray", 2 => "rgb", 4 => "graya", _ => "rgba" };
            for &(w, h) in &[(1u32, 1u32), (7, 5), (33, 17)] {
                o.put(&format!("{nm}{d}_{w}x{h}.png"), &make(w, h, code, d, &Opt { noisy: true, ..plain.clone() }));
            }
        }
    }
    // Palette: full, partial, tRNS short / full / over-long.
    for &d in &[1u32, 2, 4, 8] {
        let n = 1usize << d.min(4);
        o.put(&format!("pal{d}_full_9x7.png"), &make(9, 7, 3, d, &Opt { palette: Some(pal(n)), ..plain.clone() }));
        o.put(&format!("pal{d}_trns_short_9x7.png"), &make(9, 7, 3, d, &Opt { palette: Some(pal(n)), trns: Some(vec![0, 128]), ..plain.clone() }));
        o.put(&format!("pal{d}_trns_full_9x7.png"), &make(9, 7, 3, d, &Opt { palette: Some(pal(n)), trns: Some((0..n).map(|i| (i * 17) as u8).collect()), ..plain.clone() }));
    }
    o.put("pal8_partial_9x7.png", &make(9, 7, 3, 8, &Opt { palette: Some(pal(4)), ..plain.clone() }));
    o.put("pal8_trns_toolong_9x7.png", &make(9, 7, 3, 8, &Opt { palette: Some(pal(4)), trns: Some(vec![9; 10]), ..plain.clone() }));
    // Gray / RGB with tRNS.
    for &d in &[1u32, 2, 4, 8, 16] {
        let key = if d == 16 { vec![0x00, 0x2a] } else { vec![0, ((5 * 255 / ((1u32 << d) - 1)).min((1 << d) - 1)) as u8] };
        o.put(&format!("gray{d}_trns_9x7.png"), &make(9, 7, 0, d, &Opt { trns: Some(key), noisy: true, ..plain.clone() }));
    }
    for &d in &[8u32, 16] {
        o.put(&format!("rgb{d}_trns_hit_9x7.png"), &make(9, 7, 2, d, &Opt { trns: Some(vec![0, 0, 0, 0, 0, 0]), noisy: false, ..plain.clone() }));
    }
    o.put("gray8_trns_hit_4x4.png", &make(4, 4, 0, 8, &Opt { trns: Some(vec![0, 41]), noisy: false, ..plain.clone() }));
    o.put("rgb8_trns_hit_4x4.png", &make(4, 4, 2, 8, &Opt { trns: Some(vec![0, 0, 0, 41, 0, 86]), noisy: false, ..plain.clone() }));

    // Each filter.
    for (nm, f) in [("none", png::Filter::NoFilter), ("sub", png::Filter::Sub), ("up", png::Filter::Up), ("avg", png::Filter::Avg), ("paeth", png::Filter::Paeth), ("adaptive", png::Filter::Adaptive)] {
        o.put(&format!("filter_{nm}_rgb8.png"), &make(40, 30, 2, 8, &Opt { filter: Some(f), noisy: true, ..plain.clone() }));
        o.put(&format!("filter_{nm}_rgba16.png"), &make(21, 13, 6, 16, &Opt { filter: Some(f), noisy: true, ..plain.clone() }));
        o.put(&format!("filter_{nm}_gray4.png"), &make(37, 11, 0, 4, &Opt { filter: Some(f), noisy: true, ..plain.clone() }));
    }
    // Multi-IDAT.
    o.put("multi_idat_rgb8.png", &make(120, 90, 2, 8, &Opt { idat_size: Some(500), noisy: true, ..plain.clone() }));
    o.put("multi_idat_tiny.png", &make(64, 64, 6, 8, &Opt { idat_size: Some(17), noisy: true, ..plain.clone() }));
    // Sizes.
    o.put("size_100x80_rgb8.png", &make(100, 80, 2, 8, &plain));
    o.put("size_256x256_rgba8.png", &make(256, 256, 6, 8, &plain));
    o.put("size_1x2000_rgb8.png", &make(1, 2000, 2, 8, &plain));
    o.put("size_2000x1_gray8.png", &make(2000, 1, 0, 8, &plain));
    o.put("size_2000x1000_rgba8.png", &make(2000, 1000, 6, 8, &plain));
    o.put("size_1568x1000_rgb8.png", &make(1568, 1000, 2, 8, &plain));
    o.put("size_1569x20_rgba16.png", &make(1569, 20, 6, 16, &plain));
    o.put("size_300x200_gray16.png", &make(300, 200, 0, 16, &plain));

    // Ancillary chunks inserted into a base.
    let base = make(12, 9, 2, 8, &Opt { noisy: true, ..plain.clone() });
    let chunks = parse_png(&base);
    let ins = |extra: Vec<Chunk>| -> Vec<u8> {
        let mut v = chunks.clone();
        for (i, c) in extra.into_iter().enumerate() {
            v.insert(1 + i, c);
        }
        build_png(&v)
    };
    let c = |ty: &[u8; 4], d: &[u8]| Chunk { ty: *ty, data: d.to_vec() };
    o.put("anc_text.png", &ins(vec![c(b"tEXt", b"Title\0hello"), c(b"zTXt", b"Comment\0\0x\x9c\x03\x00\x00\x00\x00\x01"), c(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>")]));
    o.put("anc_misc.png", &ins(vec![
        c(b"gAMA", &45455u32.to_be_bytes()),
        c(b"sRGB", &[0]),
        c(b"pHYs", &[0, 0, 11, 19, 0, 0, 11, 19, 1]),
        c(b"tIME", &[7, 232, 5, 6, 7, 8, 9]),
        c(b"sBIT", &[8, 8, 8]),
        c(b"bKGD", &[0, 1, 0, 2, 0, 3]),
        c(b"cHRM", &[0; 32]),
        c(b"eXIf", b"MM\0*\0\0\0\x08\0\0"),
    ]));
    o.put("anc_cicp_ok.png", &ins(vec![c(b"cICP", &[1, 13, 0, 1])]));
    o.put("anc_cicp_badflag.png", &ins(vec![c(b"cICP", &[1, 13, 0, 7])]));
    o.put("anc_cicp_badmatrix.png", &ins(vec![c(b"cICP", &[1, 13, 5, 1])]));
    o.put("anc_cicp_twice_badflag.png", &ins(vec![c(b"cICP", &[1, 13, 0, 1]), c(b"cICP", &[1, 13, 0, 7])]));
    o.put("anc_mdcv_clli.png", &ins(vec![c(b"mDCV", &[0; 24]), c(b"cLLI", &[0; 8])]));
    o.put("anc_unknown_ancillary.png", &ins(vec![c(b"abCd", b"whatever"), c(b"prIv", b"")]));
    o.put("anc_wrong_length_srgb.png", &ins(vec![c(b"sRGB", &[0, 0])]));
    o.put("anc_bkgd_wrong_len.png", &ins(vec![c(b"bKGD", &[0, 1])]));
    o.put("anc_iccp.png", &ins(vec![c(b"iCCP", b"p\0\0x\x9c\x03\x00\x00\x00\x00\x01")]));
    // bad CRC on an ancillary chunk: skipped silently.
    {
        let mut b = ins(vec![c(b"tEXt", b"Title\0hello")]);
        let spans = chunk_spans(&b);
        let (off, len) = spans[1];
        b[off + 8 + len] ^= 0xff;
        o.put("anc_bad_crc_text.png", &b);
    }
    // tRNS on rgb base inserted by hand, twice (second ignored), after IDAT.
    {
        let mut v = chunks.clone();
        v.insert(1, c(b"tRNS", &[0, 1, 0, 2, 0, 3]));
        v.insert(2, c(b"tRNS", &[0, 9, 0, 9, 0, 9]));
        o.put("trns_twice_rgb8.png", &build_png(&v));
        let mut v = chunks.clone();
        let i = find(&v, b"IDAT");
        v.insert(i, c(b"tRNS", &[0, 1, 0, 2, 0, 3]));
        o.put("trns_short_rgb8.png", &build_png(&v));
    }
    // Chunks before/after IDAT and IEND oddities.
    {
        let mut v = chunks.clone();
        v.pop();
        o.put("no_iend.png", &build_png(&v));
        let mut b = build_png(&chunks);
        b.extend_from_slice(b"trailing garbage");
        o.put("trailing_garbage.png", &b);
        let mut v = chunks.clone();
        let n = v.len();
        v.insert(n - 1, c(b"tEXt", b"A\0b"));
        o.put("text_after_idat.png", &build_png(&v));
        let mut v = chunks.clone();
        let n = v.len();
        v.insert(n - 1, c(b"XYZW", b"x"));
        o.put("unknown_critical_after_idat.png", &build_png(&v));
        let mut v = chunks.clone();
        v.insert(1, c(b"XYZW", b"x"));
        o.put("unknown_critical.png", &build_png(&v));
        let mut v = chunks.clone();
        v.insert(1, c(b"IEND", b""));
        o.put("iend_before_idat.png", &build_png(&v));
    }

    // APNG.
    {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 8, 6);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_animated(3, 0).unwrap();
            let mut w = enc.write_header().unwrap();
            for f in 0..3u32 {
                let data: Vec<u8> = (0..8 * 6 * 4).map(|i| (i as u32 * 3 + f * 50) as u8).collect();
                w.write_image_data(&data).unwrap();
            }
        }
        o.put("apng_default_in_anim.png", &buf);
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 8, 6);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_animated(2, 0).unwrap();
            enc.set_sep_def_img(true).unwrap();
            let mut w = enc.write_header().unwrap();
            let data: Vec<u8> = (0..8 * 6 * 4).map(|i| (i as u32 * 7) as u8).collect();
            w.write_image_data(&data).unwrap();
            for f in 0..2u32 {
                let data: Vec<u8> = (0..8 * 6 * 4).map(|i| (i as u32 * 3 + f * 50) as u8).collect();
                w.write_image_data(&data).unwrap();
            }
        }
        o.put("apng_separate_default.png", &buf);
        let ch = parse_png(&buf);
        // fcTL out of order / bad bounds
        let mut v = ch.clone();
        let i = find(&v, b"fcTL");
        v[i].data[3] = 5;
        o.put("apng_fctl_bad_seq.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"fcTL");
        v[i].data[7] = 9;
        o.put("apng_fctl_bad_bounds.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"fcTL");
        v[i].data[24] = 7;
        o.put("apng_fctl_bad_dispose.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"fcTL");
        v[i].data[25] = 7;
        o.put("apng_fctl_bad_blend.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"fcTL");
        v[i].data.truncate(20);
        o.put("apng_fctl_short.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"acTL");
        v[i].data = vec![0; 8];
        o.put("apng_actl_zero_frames.png", &build_png(&v));
        let mut v = ch.clone();
        let i = find(&v, b"IDAT");
        let at = v.iter().position(|c| &c.ty == b"fdAT").unwrap();
        let fd = v.remove(at);
        v.insert(i, fd);
        o.put("apng_fdat_before_idat.png", &build_png(&v));
    }

    // Malformed.
    let valid = make(16, 10, 2, 8, &Opt { noisy: true, ..plain.clone() });
    let vc = parse_png(&valid);
    o.put("valid_base_rgb8_16x10.png", &valid);
    // Truncated at every chunk boundary and at a few interior points.
    {
        let spans = chunk_spans(&valid);
        let mut cuts: Vec<usize> = vec![0, 1, 7, 8, 9, 11, 12, 15, 16, 20, 25, 28, 29, 32, 33, 34];
        for &(off, len) in &spans {
            cuts.push(off);
            cuts.push(off + 8);
            cuts.push(off + 8 + len / 2);
            cuts.push(off + 8 + len);
            cuts.push(off + 12 + len);
        }
        cuts.sort();
        cuts.dedup();
        for cut in cuts {
            if cut < valid.len() {
                o.put(&format!("trunc_{cut:04}.png"), &valid[..cut]);
            }
        }
    }
    // Bad CRC on each chunk.
    {
        for (i, &(off, len)) in chunk_spans(&valid).iter().enumerate() {
            let mut b = valid.clone();
            b[off + 8 + len] ^= 1;
            o.put(&format!("badcrc_chunk{i}.png"), &b);
        }
    }
    // IHDR errors.
    {
        let ihdr = |f: &dyn Fn(&mut Vec<u8>)| -> Vec<u8> {
            let mut v = vc.clone();
            f(&mut v[0].data);
            build_png(&v)
        };
        o.put("ihdr_zero_width.png", &ihdr(&|d| d[0..4].copy_from_slice(&[0, 0, 0, 0])));
        o.put("ihdr_zero_height.png", &ihdr(&|d| d[4..8].copy_from_slice(&[0, 0, 0, 0])));
        o.put("ihdr_depth3.png", &ihdr(&|d| d[8] = 3));
        o.put("ihdr_color1.png", &ihdr(&|d| d[9] = 1));
        o.put("ihdr_rgb_depth4.png", &ihdr(&|d| d[8] = 4));
        o.put("ihdr_pal_depth16.png", &ihdr(&|d| { d[9] = 3; d[8] = 16 }));
        o.put("ihdr_ga_depth1.png", &ihdr(&|d| { d[9] = 4; d[8] = 1 }));
        o.put("ihdr_compression1.png", &ihdr(&|d| d[10] = 1));
        o.put("ihdr_filter1.png", &ihdr(&|d| d[11] = 1));
        o.put("ihdr_interlace2.png", &ihdr(&|d| d[12] = 2));
        o.put("ihdr_huge_70000x70000_rgba.png", &ihdr(&|d| { d[0..4].copy_from_slice(&70000u32.to_be_bytes()); d[4..8].copy_from_slice(&70000u32.to_be_bytes()); d[9] = 6 }));
        o.put("ihdr_max_dims.png", &ihdr(&|d| { d[0..4].copy_from_slice(&u32::MAX.to_be_bytes()); d[4..8].copy_from_slice(&u32::MAX.to_be_bytes()) }));
        o.put("ihdr_wide_16bit.png", &ihdr(&|d| { d[0..4].copy_from_slice(&100000u32.to_be_bytes()); d[8] = 16; d[9] = 6 }));
        o.put("ihdr_short.png", &{
            let mut v = vc.clone();
            v[0].data.truncate(12);
            build_png(&v)
        });
        o.put("ihdr_long.png", &{
            let mut v = vc.clone();
            v[0].data.push(0);
            build_png(&v)
        });
        o.put("ihdr_twice.png", &{
            let mut v = vc.clone();
            v.insert(1, v[0].clone());
            build_png(&v)
        });
        o.put("ihdr_missing.png", &{
            let mut v = vc.clone();
            v.remove(0);
            build_png(&v)
        });
        o.put("sig_bad_tail.png", &{
            let mut b = valid.clone();
            b[7] = 0x0b;
            b
        });
        o.put("sig_bad_crlf.png", &{
            let mut b = valid.clone();
            b[5] = 0x0b;
            b
        });
    }
    // PLTE / indexed problems.
    {
        let pbase = make(9, 7, 3, 8, &Opt { palette: Some(pal(4)), ..plain.clone() });
        let pc = parse_png(&pbase);
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v.remove(i);
        o.put("pal_missing.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v.insert(i, v[i].clone());
        o.put("pal_twice.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v[i].data.push(1);
        o.put("pal_len_not_mult3_plus1.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v[i].data.truncate(2);
        o.put("pal_len_2.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v[i].data = vec![];
        o.put("pal_len_0.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v[i].data = vec![5; 771];
        o.put("pal_len_771.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v[i].data = vec![5; 768];
        o.put("pal_len_768.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        let p = v.remove(i);
        let j = find(&v, b"IDAT");
        v.insert(j, c(b"tRNS", &[1, 2]));
        v.insert(j + 1, p);
        o.put("pal_trns_before_plte.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v.insert(i, c(b"bKGD", &[1]));
        v.remove(i + 1);
        o.put("pal_bkgd_without_palette.png", &build_png(&v));
        let mut v = pc.clone();
        v.insert(1, c(b"bKGD", &[1]));
        o.put("pal_bkgd_before_plte.png", &build_png(&v));
        let mut v = pc.clone();
        let i = find(&v, b"PLTE");
        v.insert(i + 1, c(b"bKGD", &[1]));
        v.insert(i + 2, c(b"bKGD", &[2]));
        o.put("pal_bkgd_twice.png", &build_png(&v));
        let mut v = vc.clone();
        v.insert(1, c(b"PLTE", &[1, 2, 3, 4, 5, 6]));
        o.put("rgb_with_plte.png", &build_png(&v));
        let mut v = vc.clone();
        v.insert(1, c(b"tRNS", &[1, 2]));
        let _ = &v;
        o.put("rgb_trns_len2.png", &build_png(&v));
        let ga = make(5, 5, 4, 8, &plain);
        let mut v = parse_png(&ga);
        v.insert(1, c(b"tRNS", &[0, 1]));
        o.put("graya_with_trns.png", &build_png(&v));
    }
    // Stream-level damage.
    {
        let idat = idat_all(&vc);
        let hdr = |z: &[u8]| -> Vec<u8> {
            let mut v = z.to_vec();
            let _ = &mut v;
            v
        };
        let _ = hdr;
        // zlib header
        for (nm, edit) in [
            ("zhdr_method", (0usize, 0x09u8)),
            ("zhdr_window", (0, 0x88)),
            ("zhdr_check", (1, 0x00)),
            ("zhdr_dict", (1, 0x3f)),
        ] {
            let mut z = idat.clone();
            z[edit.0] = edit.1;
            o.put(&format!("z_{nm}.png"), &build_png(&with_idat(&vc, z)));
        }
        // block type 3 / stored mismatch / bad hlit etc. from hand-made deflate
        let raw: Vec<u8> = (0..16 * 10 * 3 + 10).map(|i| if i % (16 * 3 + 1) == 0 { 0 } else { (i * 7) as u8 }).collect();
        let zl = |body: &[u8]| -> Vec<u8> {
            let mut z = vec![0x78, 0x9c];
            z.extend_from_slice(body);
            z.extend_from_slice(&[0, 0, 0, 1]);
            z
        };
        o.put("z_btype3.png", &build_png(&with_idat(&vc, zl(&[0x07, 0x00, 0x00]))));
        // stored block with LEN != ~NLEN
        o.put("z_stored_mismatch.png", &build_png(&with_idat(&vc, zl(&[0x01, 0x05, 0x00, 0x00, 0x00, 1, 2, 3, 4, 5]))));
        // dynamic block, hlit = 31 (288)
        o.put("z_hlit_big.png", &build_png(&with_idat(&vc, zl(&[0xfd, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0]))));
        // valid stored blocks carrying exactly the image bytes (no compression), correct
        let mut stored = vec![0x78, 0x01];
        for (i, ch) in raw[..raw.len() - 10].chunks(100).enumerate() {
            let last = (i + 1) * 100 >= raw.len() - 10;
            stored.push(if last { 1 } else { 0 });
            stored.extend_from_slice(&(ch.len() as u16).to_le_bytes());
            stored.extend_from_slice(&(!(ch.len() as u16)).to_le_bytes());
            stored.extend_from_slice(ch);
        }
        stored.extend_from_slice(&[0, 0, 0, 1]);
        o.put("z_stored_ok.png", &build_png(&with_idat(&vc, stored.clone())));
        // same, but a bad filter byte (row 3)
        let mut bad = raw[..raw.len() - 10].to_vec();
        bad[2 * (16 * 3 + 1)] = 9;
        let enc = |d: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(d, 6);
        o.put("filter_byte_invalid.png", &build_png(&with_idat(&vc, enc(&bad))));
        let mut bad = raw[..raw.len() - 10].to_vec();
        bad[0] = 4;
        o.put("filter_byte_first_row_paeth_ok.png", &build_png(&with_idat(&vc, enc(&bad))));
        // too little data: image needs 10 rows, give 5; and 9.5
        let good = raw[..raw.len() - 10].to_vec();
        let rowlen = 16 * 3 + 1;
        o.put("short_data_5rows.png", &build_png(&with_idat(&vc, enc(&good[..5 * rowlen]))));
        o.put("short_data_partial_row.png", &build_png(&with_idat(&vc, enc(&good[..9 * rowlen + 20]))));
        let mut more = good.clone();
        more.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
        o.put("extra_data.png", &build_png(&with_idat(&vc, enc(&more))));
        o.put("exact_data.png", &build_png(&with_idat(&vc, enc(&good))));
        // zlib stream missing the adler trailer / with a bad one
        let z = enc(&good);
        o.put("z_no_trailer.png", &build_png(&with_idat(&vc, z[..z.len() - 4].to_vec())));
        o.put("z_trailer_partial.png", &build_png(&with_idat(&vc, z[..z.len() - 2].to_vec())));
        let mut zb = z.clone();
        let n = zb.len();
        zb[n - 1] ^= 0xff;
        o.put("z_bad_adler.png", &build_png(&with_idat(&vc, zb)));
        let mut ze = z.clone();
        ze.extend_from_slice(&[9, 9, 9, 9, 9]);
        o.put("z_trailing_bytes.png", &build_png(&with_idat(&vc, ze)));
        // empty IDAT
        o.put("idat_empty.png", &build_png(&with_idat(&vc, vec![])));
        // IDAT split into many chunks, the zlib header alone in the first
        {
            let mut v: Vec<Chunk> = vec![];
            for c0 in &vc {
                if &c0.ty == b"IDAT" {
                    v.push(Chunk { ty: *b"IDAT", data: z[..1].to_vec() });
                    v.push(Chunk { ty: *b"IDAT", data: z[1..2].to_vec() });
                    for part in z[2..].chunks(13) {
                        v.push(Chunk { ty: *b"IDAT", data: part.to_vec() });
                    }
                } else {
                    v.push(c0.clone());
                }
            }
            o.put("idat_split_tiny.png", &build_png(&v));
            // bad CRC in the second IDAT
            let mut b = build_png(&v);
            let spans = chunk_spans(&b);
            let (off, len) = spans[2];
            b[off + 8 + len] ^= 1;
            o.put("idat_split_badcrc.png", &b);
            // non-consecutive IDATs
            let mut w = v.clone();
            let i = w.iter().position(|c| &c.ty == b"IDAT").unwrap();
            w.insert(i + 1, c(b"tEXt", b"a\0b"));
            o.put("idat_not_consecutive.png", &build_png(&w));
        }
        // IDAT corrupted past a valid CRC: flip a bit in the deflate data and fix the CRC.
        for (k, at) in [4usize, 9, 20, 60, 100].into_iter().enumerate() {
            let mut z2 = enc(&good);
            if at < z2.len() - 4 {
                z2[at] ^= 0x10;
                o.put(&format!("z_flip_{k}.png"), &build_png(&with_idat(&vc, z2)));
            }
        }
    }
    // Non-PNG inputs.
    o.put("empty.bin", b"");
    o.put("one_byte.bin", b"\x89");
    o.put("png_magic_only.png", &SIG);
    o.put("unknown_magic.bin", b"not an image at all, just text");
    o.put("tiff_le.bin", b"II*\x00\x08\x00\x00\x00\x00\x00");
    o.put("tiff_be.bin", b"MM\x00*\x00\x00\x00\x08\x00\x00");
    o.put("qoi.bin", b"qoif\x00\x00\x00\x01\x00\x00\x00\x01\x03\x00");
    o.put("pnm_p6.bin", b"P6\n1 1\n255\n\x01\x02\x03");
    o.put("dds.bin", b"DDS \x7c\x00\x00\x00");
    o.put("ico.bin", &[0, 0, 1, 0, 1, 0, 0, 0]);
    o.put("hdr.bin", b"#?RADIANCE\n\n");
    o.put("farbfeld.bin", b"farbfeld\0\0\0\x01\0\0\0\x01");
    o.put("exr.bin", &[0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]);
    o.put("avif.bin", b"\0\0\0\x1cftypavif\0\0\0\0avifmif1");
    println!("{} inputs", o.count);
}
