//! Lossless / alpha / extended / animated WebP inputs for the decoder goldens: the `webp` 0.3.1
//! encoder (libwebp 1.3.x) with varied configs, host `cwebp` / `img2webp` / `webpmux`, hand-built
//! RIFF containers and bit-level malformed VP8L streams.
//! `cargo run --release --offline --bin mkwebp_ll -- <out dir>`
#[path = "../common.rs"]
mod common;
use common::Rng;
use std::process::Command;
use webp::{AnimEncoder, AnimFrame, Encoder, WebPConfig};

fn clamp(v: f64) -> u8 {
    v.round().max(0.0).min(255.0) as u8
}

/// Smooth gradients, shapes and noise (RGB).
fn photo(w: usize, h: usize, seed: u64, noise: f64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let f = |lo: f64, hi: f64, rng: &mut Rng| lo + (hi - lo) * (rng.next() % 10000) as f64 / 10000.0;
    let (fx, fy) = (f(0.02, 0.2, &mut rng), f(0.02, 0.2, &mut rng));
    let ph: Vec<f64> = (0..3).map(|_| f(0.0, 6.28, &mut rng)).collect();
    let mut px = vec![0f64; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                px[(y * w + x) * 3 + c] = 128.0 + 90.0 * ((x as f64 * fx + ph[c]).sin() * (y as f64 * fy + ph[(c + 1) % 3]).cos());
            }
        }
    }
    let shapes = 4 + (w * h / 1500).min(40);
    for _ in 0..shapes {
        let (cx, cy) = (f(0.0, w as f64, &mut rng), f(0.0, h as f64, &mut rng));
        let (rx, ry) = (f(1.0, (w as f64 / 3.0).max(2.0), &mut rng), f(1.0, (h as f64 / 3.0).max(2.0), &mut rng));
        let col = [f(0.0, 255.0, &mut rng), f(0.0, 255.0, &mut rng), f(0.0, 255.0, &mut rng)];
        let ellipse = rng.below(2) == 0;
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = ((x as f64 - cx) / rx, (y as f64 - cy) / ry);
                let inside = if ellipse { dx * dx + dy * dy <= 1.0 } else { dx.abs() <= 1.0 && dy.abs() <= 1.0 };
                if inside {
                    for c in 0..3 {
                        px[(y * w + x) * 3 + c] = col[c];
                    }
                }
            }
        }
    }
    let mut out = vec![0u8; w * h * 3];
    for i in 0..w * h * 3 {
        let n = (rng.next() % 1000) as f64 / 1000.0 - 0.5;
        out[i] = clamp(px[i] + n * noise);
    }
    out
}

fn content(kind: &str, w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    match kind {
        "photo" => photo(w, h, seed, 6.0),
        "smooth" => photo(w, h, seed, 0.0),
        "flat" => (0..w * h).flat_map(|_| [200u8, 120, 40]).collect(),
        "gradient" => (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); [clamp(x as f64 * 255.0 / w as f64), clamp(y as f64 * 255.0 / h as f64), clamp((x + y) as f64 * 127.0 / (w + h) as f64)] }).collect(),
        "noise" => (0..w * h * 3).map(|_| (rng.next() & 255) as u8).collect(),
        "checker" => (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); if (x / 3 + y / 3) % 2 == 0 { [255u8, 255, 255] } else { [0, 0, 0] } }).collect(),
        "lines" => {
            let mut v = vec![255u8; w * h * 3];
            for _ in 0..(w + h) / 4 + 2 {
                let (x0, y0) = (rng.below(w) as i64, rng.below(h) as i64);
                let (dx, dy) = (rng.below(7) as i64 - 3, rng.below(7) as i64 - 3);
                let col = [(rng.next() & 255) as u8, (rng.next() & 255) as u8, (rng.next() & 255) as u8];
                for t in 0..(w.max(h) as i64) {
                    let (x, y) = (x0 + dx * t / 2, y0 + dy * t / 2);
                    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                        let o = (y as usize * w + x as usize) * 3;
                        v[o..o + 3].copy_from_slice(&col);
                    }
                }
            }
            v
        }
        // UI-like: flat panels, text-like bars, a few gradients and a little noise
        "ui" => {
            let mut v = vec![0u8; w * h * 3];
            for y in 0..h {
                for x in 0..w {
                    let o = (y * w + x) * 3;
                    let panel = (x / 160 + y / 120) % 4;
                    let base = [[245u8, 245, 250], [30, 34, 44], [220, 232, 250], [250, 240, 230]][panel];
                    let mut c = [base[0] as f64, base[1] as f64, base[2] as f64];
                    if (y / 14) % 3 == 1 && (x % 160) > 12 && (x % 160) < 12 + ((y / 14 * 37) % 120) as usize && (x / 2 + y / 14) % 5 < 3 {
                        c = [20.0, 20.0, 30.0];
                    }
                    if panel == 2 {
                        c[0] += (y % 120) as f64 * 0.3;
                        c[2] -= (x % 160) as f64 * 0.2;
                    }
                    if rng.below(60) == 0 {
                        c[0] += 3.0;
                    }
                    v[o] = clamp(c[0]);
                    v[o + 1] = clamp(c[1]);
                    v[o + 2] = clamp(c[2]);
                }
            }
            v
        }
        _ => panic!("kind"),
    }
}

/// `k` colors in blocks and runs.
fn palette_img(w: usize, h: usize, k: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let cols: Vec<[u8; 3]> = (0..k).map(|_| [(rng.next() & 255) as u8, (rng.next() & 255) as u8, (rng.next() & 255) as u8]).collect();
    (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); cols[(x / 2 + y / 3 + rng.below(3)) % k] }).collect()
}

fn to_rgba(rgb: &[u8], alpha: impl Fn(usize) -> u8) -> Vec<u8> {
    rgb.chunks_exact(3).enumerate().flat_map(|(i, p)| [p[0], p[1], p[2], alpha(i)]).collect()
}

fn alpha_plane(kind: &str, w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    (0..w * h).map(|i| {
        let (x, y) = (i % w, i / w);
        match kind {
            "radial" => {
                let (dx, dy) = (x as f64 - w as f64 / 2.0, y as f64 - h as f64 / 2.0);
                clamp(255.0 - (dx * dx + dy * dy).sqrt() * 510.0 / w.max(h) as f64)
            }
            "edge" => if x * h > y * w { 255 } else { 0 },
            "noise" => (rng.next() & 255) as u8,
            "ramp_h" => clamp(x as f64 * 255.0 / w as f64),
            "ramp_v" => clamp(y as f64 * 255.0 / h as f64),
            "grad" => clamp((x + y) as f64 * 255.0 / (w + h) as f64),
            "stripes" => if (x / 3) % 2 == 0 { 255 } else { 0 },
            "blob" => if ((x as i64 - w as i64 / 2).pow(2) + (y as i64 - h as i64 / 2).pow(2)) < (w.min(h) as i64 / 3).pow(2) { 255 } else { 0 },
            "zero" => 0,
            _ => 255,
        }
    }).collect()
}

fn lossless_cfg(method: i32, quality: f32) -> WebPConfig {
    let mut c = WebPConfig::new().unwrap();
    c.lossless = 1;
    c.method = method;
    c.quality = quality;
    c
}

fn lossy_cfg(q: f32, alpha_comp: i32, alpha_filter: i32, alpha_q: i32) -> WebPConfig {
    let mut c = WebPConfig::new().unwrap();
    c.lossless = 0;
    c.quality = q;
    c.alpha_compression = alpha_comp;
    c.alpha_filtering = alpha_filter;
    c.alpha_quality = alpha_q;
    c
}

fn enc(buf: &[u8], rgba: bool, w: usize, h: usize, cfg: &WebPConfig) -> Vec<u8> {
    let e = if rgba { Encoder::from_rgba(buf, w as u32, h as u32) } else { Encoder::from_rgb(buf, w as u32, h as u32) };
    e.encode_advanced(cfg).expect("encode").to_vec()
}

// ---- RIFF building ----

fn chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = fourcc.to_vec();
    v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    v.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        v.push(0);
    }
    v
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = chunks.concat();
    let mut v = b"RIFF".to_vec();
    v.extend_from_slice(&(4 + body.len() as u32).to_le_bytes());
    v.extend_from_slice(b"WEBP");
    v.extend_from_slice(&body);
    v
}

fn parse_chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = vec![];
    let mut p = 12;
    while p + 8 <= file.len() {
        let s = u32::from_le_bytes([file[p + 4], file[p + 5], file[p + 6], file[p + 7]]) as usize;
        out.push(([file[p], file[p + 1], file[p + 2], file[p + 3]], file[p + 8..p + 8 + s].to_vec()));
        p += 8 + s + (s & 1);
    }
    out
}

fn payload(file: &[u8], fourcc: &[u8; 4]) -> Vec<u8> {
    parse_chunks(file).into_iter().find(|c| &c.0 == fourcc).unwrap().1
}

fn le3(v: u32) -> [u8; 3] {
    [v as u8, (v >> 8) as u8, (v >> 16) as u8]
}

fn vp8x(flags: u8, w: u32, h: u32) -> Vec<u8> {
    let mut p = vec![flags, 0, 0, 0];
    p.extend_from_slice(&le3(w - 1));
    p.extend_from_slice(&le3(h - 1));
    chunk(b"VP8X", &p)
}

fn anmf(x: u32, y: u32, w: u32, h: u32, dur: u32, flags: u8, inner: &[Vec<u8>]) -> Vec<u8> {
    let mut p = vec![];
    p.extend_from_slice(&le3(x / 2));
    p.extend_from_slice(&le3(y / 2));
    p.extend_from_slice(&le3(w - 1));
    p.extend_from_slice(&le3(h - 1));
    p.extend_from_slice(&le3(dur));
    p.push(flags);
    p.extend_from_slice(&inner.concat());
    chunk(b"ANMF", &p)
}

fn anim_chunk() -> Vec<u8> {
    chunk(b"ANIM", &[0xff, 0xff, 0xff, 0xff, 0, 0])
}

const ICC: u8 = 0x20;
const ALPHA: u8 = 0x10;
const EXIF: u8 = 0x08;
const XMP: u8 = 0x04;
const ANIMF: u8 = 0x02;

// ---- bit writer for crafted VP8L streams ----

struct BitW {
    bytes: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitW {
    fn new() -> BitW {
        BitW { bytes: vec![], acc: 0, n: 0 }
    }
    fn put(&mut self, v: u32, bits: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.bytes.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.bytes.push(self.acc as u8);
        }
        self.bytes
    }
}

/// The VP8L chunk payload: header for `w` x `h` (stored fields `wm1`, `hm1`), then what `f` writes.
fn vp8l_raw(wm1: u32, hm1: u32, alpha: u32, version: u32, f: impl FnOnce(&mut BitW)) -> Vec<u8> {
    let mut b = BitW::new();
    b.put(0x2f, 8);
    b.put(wm1, 14);
    b.put(hm1, 14);
    b.put(alpha, 1);
    b.put(version, 3);
    f(&mut b);
    b.finish()
}

fn file_of(chunk_payload: &[u8], fourcc: &[u8; 4]) -> Vec<u8> {
    riff(&[chunk(fourcc, chunk_payload)])
}

/// A normal-form Huffman code (code-length code with two 1-bit symbols 0 and 1, `lens` coded as 0/1 bits).
fn two_symbol_lengths(b: &mut BitW, lens: &[u32]) {
    b.put(0, 1); // normal
    b.put(0, 4); // 4 code length code lengths: 17, 18, 0, 1
    for v in [0u32, 0, 1, 1] {
        b.put(v, 3);
    }
    b.put(0, 1); // max_symbol = alphabet size
    for &l in lens {
        b.put(l, 1);
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("out dir");
    std::fs::create_dir_all(&dir).unwrap();
    let mut put = |name: &str, bytes: &[u8]| {
        std::fs::write(format!("{dir}/{name}.webp"), bytes).unwrap();
    };
    let seed = |s: u64| 0x9E3779B97F4A7C15u64 ^ s.wrapping_mul(0x2545F4914F6CDD1D);
    let tmp = format!("{dir}/../host_tmp");
    std::fs::create_dir_all(&tmp).unwrap();

    // ---- lossless, libwebp 1.3.x ----
    let rgb = content("photo", 96, 72, seed(1));
    for m in [0, 3, 6] {
        for q in [0.0f32, 60.0, 100.0] {
            put(&format!("ll_m{m}_q{}_96x72", q as i32), &enc(&rgb, false, 96, 72, &lossless_cfg(m, q)));
        }
    }
    let smooth = content("smooth", 80, 60, seed(2));
    put("ll_smooth_m6", &enc(&smooth, false, 80, 60, &lossless_cfg(6, 100.0)));
    put("ll_smooth_m2", &enc(&smooth, false, 80, 60, &lossless_cfg(2, 50.0)));
    for k in [1usize, 2, 3, 4, 5, 8, 16, 17, 64, 200, 256] {
        let img = palette_img(37, 23, k, seed(10 + k as u64));
        put(&format!("ll_pal{k}_37x23"), &enc(&img, false, 37, 23, &lossless_cfg(4, 75.0)));
    }
    for (k, ws) in [(2usize, 1..=9usize), (4, 1..=5), (16, 1..=3)] {
        for w in ws {
            let img = palette_img(w, 5, k, seed(100 + (k * 10 + w) as u64));
            put(&format!("ll_pal{k}_{w}x5"), &enc(&img, false, w, 5, &lossless_cfg(4, 75.0)));
        }
    }
    for (w, h) in [(1, 1), (2, 1), (1, 2), (3, 5), (7, 9), (16, 16), (17, 33), (63, 1), (1, 63), (100, 3), (3, 100), (255, 17), (33, 65)] {
        let rgb = content("photo", w, h, seed(200 + (w * 1000 + h) as u64));
        put(&format!("ll_size_{w}x{h}"), &enc(&rgb, false, w, h, &lossless_cfg(4, 75.0)));
    }
    for kind in ["flat", "gradient", "noise", "checker", "lines"] {
        let rgb = content(kind, 64, 64, seed(300));
        put(&format!("ll_kind_{kind}_64x64"), &enc(&rgb, false, 64, 64, &lossless_cfg(4, 75.0)));
    }
    let rgb = content("photo", 120, 90, seed(310));
    for hint in [1u32, 2, 3] {
        let mut c = lossless_cfg(5, 90.0);
        c.image_hint = unsafe { std::mem::transmute(hint) };
        put(&format!("ll_hint{hint}"), &enc(&rgb, false, 120, 90, &c));
    }
    for nl in [0, 60] {
        let mut c = lossless_cfg(4, 75.0);
        c.near_lossless = nl;
        put(&format!("ll_near{nl}"), &enc(&rgb, false, 120, 90, &c));
    }
    put("ll_photo_200x150_m6", &enc(&content("photo", 200, 150, seed(320)), false, 200, 150, &lossless_cfg(6, 100.0)));
    put("ll_ui_400x300", &enc(&content("ui", 400, 300, seed(321)), false, 400, 300, &lossless_cfg(6, 100.0)));
    // alpha in lossless
    let rgb = content("photo", 64, 48, seed(330));
    for kind in ["radial", "edge", "noise", "stripes"] {
        let rgba = to_rgba(&rgb, { let a = alpha_plane(kind, 64, 48, seed(331)); move |i| a[i] });
        put(&format!("ll_alpha_{kind}"), &enc(&rgba, true, 64, 48, &lossless_cfg(4, 75.0)));
    }
    let rgba = to_rgba(&rgb, { let a = alpha_plane("blob", 64, 48, seed(331)); move |i| a[i] });
    for exact in [0, 1] {
        let mut c = lossless_cfg(4, 75.0);
        c.exact = exact;
        put(&format!("ll_blob_exact{exact}"), &enc(&rgba, true, 64, 48, &c));
    }
    put("ll_alpha_opaque", &enc(&to_rgba(&rgb, |_| 255), true, 64, 48, &lossless_cfg(4, 75.0)));
    // the benchmark input
    put("bench_ll_ui_1568x784", &enc(&content("ui", 1568, 784, seed(340)), false, 1568, 784, &lossless_cfg(4, 70.0)));

    // ---- host cwebp -lossless -z N ----
    let rgb = content("photo", 140, 100, seed(400));
    let png = format!("{tmp}/z.png");
    image::save_buffer(&png, &rgb, 140, 100, image::ColorType::Rgb8).unwrap();
    for z in 0..=9 {
        let out = format!("{dir}/host_ll_z{z}.webp");
        let st = Command::new("cwebp").args(["-lossless", "-z", &z.to_string(), "-quiet", &png, "-o", &out]).status().unwrap();
        assert!(st.success());
    }
    let rgba = to_rgba(&content("photo", 90, 70, seed(401)), { let a = alpha_plane("radial", 90, 70, 0); move |i| a[i] });
    let pnga = format!("{tmp}/a.png");
    image::save_buffer(&pnga, &rgba, 90, 70, image::ColorType::Rgba8).unwrap();
    for (name, args) in [
        ("host_ll_exact", vec!["-lossless", "-exact"]),
        ("host_ll_z9_alpha", vec!["-lossless", "-z", "9"]),
        ("host_lossy_alpha_f0", vec!["-q", "75", "-alpha_filter", "none"]),
        ("host_lossy_alpha_f1", vec!["-q", "75", "-alpha_filter", "fast"]),
        ("host_lossy_alpha_f2", vec!["-q", "75", "-alpha_filter", "best"]),
        ("host_lossy_alpha_m0", vec!["-q", "60", "-alpha_method", "0"]),
        ("host_lossy_alpha_q30", vec!["-q", "60", "-alpha_q", "30", "-alpha_filter", "best"]),
        ("host_lossy_alpha_exact", vec!["-q", "60", "-exact"]),
    ] {
        let out = format!("{dir}/{name}.webp");
        let st = Command::new("cwebp").args(&args).args(["-quiet", &pnga, "-o", &out]).status().unwrap();
        assert!(st.success());
    }

    // ---- lossy + alpha through the crate ----
    for (kind, w, h) in [("radial", 48usize, 40usize), ("edge", 33, 17), ("noise", 32, 32), ("ramp_h", 61, 29), ("ramp_v", 29, 61), ("grad", 50, 50), ("stripes", 40, 24), ("blob", 70, 51)] {
        let rgb = content("photo", w, h, seed(500 + w as u64));
        let a = alpha_plane(kind, w, h, seed(501));
        let rgba = to_rgba(&rgb, move |i| a[i]);
        for (ac, af, aq) in [(1, 0, 100), (1, 2, 100), (0, 0, 100), (0, 2, 100)] {
            put(&format!("la_{kind}_c{ac}_f{af}_q{aq}"), &enc(&rgba, true, w, h, &lossy_cfg(70.0, ac, af, aq)));
        }
    }
    let rgb = content("photo", 64, 48, seed(510));
    for (aq, af) in [(50, 1), (0, 2), (20, 0)] {
        let a = alpha_plane("radial", 64, 48, 0);
        let rgba = to_rgba(&rgb, move |i| a[i]);
        put(&format!("la_radial_aq{aq}_f{af}"), &enc(&rgba, true, 64, 48, &lossy_cfg(50.0, 1, af, aq)));
    }
    for (w, h) in [(1usize, 1usize), (2, 3), (15, 15), (17, 3), (1, 40)] {
        let rgb = content("photo", w, h, seed(520 + w as u64));
        let a = alpha_plane("grad", w, h, 0);
        let rgba = to_rgba(&rgb, move |i| a[i]);
        put(&format!("la_size_{w}x{h}"), &enc(&rgba, true, w, h, &lossy_cfg(60.0, 1, 2, 100)));
    }

    // ---- hand-built alpha: raw ALPH with every filter, preprocessing flag, lossless ALPH ----
    let rgb = content("photo", 33, 17, seed(600));
    let lossy = enc(&rgb, false, 33, 17, &lossy_cfg(60.0, 1, 0, 100));
    let vp8 = payload(&lossy, b"VP8 ");
    let (aw, ah) = (33usize, 17usize);
    let mut rng = Rng(seed(601));
    let resid: Vec<u8> = (0..aw * ah).map(|i| if i % 7 == 0 { (rng.next() & 255) as u8 } else { (i % 5) as u8 }).collect();
    for filter in 0..4u8 {
        let mut p = vec![filter << 2];
        p.extend_from_slice(&resid);
        put(&format!("va_raw_f{filter}"), &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &p), chunk(b"VP8 ", &vp8)]));
    }
    let mut p = vec![(1 << 4) | (3 << 2)];
    p.extend_from_slice(&resid);
    put("va_raw_pre1", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &p), chunk(b"VP8 ", &vp8)]));
    // ALPH compressed by VP8L: the stream of an image whose green channel is the (residual) alpha
    let mut argb = vec![];
    for &a in &resid {
        argb.extend_from_slice(&[0, a, 0, 255]);
    }
    let llfile = enc(&argb, true, aw, ah, &{ let mut c = lossless_cfg(4, 75.0); c.exact = 1; c });
    let llp = payload(&llfile, b"VP8L");
    for filter in 0..4u8 {
        let mut p = vec![(filter << 2) | 1];
        p.extend_from_slice(&llp[5..]);
        put(&format!("va_ll_f{filter}"), &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &p), chunk(b"VP8 ", &vp8)]));
    }
    // alpha flag without ALPH, ALPH without the flag, bad info bytes, short raw data
    put("va_no_alph", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"VP8 ", &vp8)]));
    {
        let mut p = vec![0u8];
        p.extend_from_slice(&resid);
        put("va_alph_noflag", &riff(&[vp8x(0, aw as u32, ah as u32), chunk(b"ALPH", &p), chunk(b"VP8 ", &vp8)]));
        put("va_plain_noflag", &riff(&[vp8x(0, aw as u32, ah as u32), chunk(b"VP8 ", &vp8)]));
        put("bad_va_pre2", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &[2 << 4]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_comp2", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &[2]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_comp3", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &[3]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_empty", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &[]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_short", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &p[..p.len() - 3]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_ll_short", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"ALPH", &[1, 0, 0, 0]), chunk(b"VP8 ", &vp8)]));
        put("bad_va_dims", &riff(&[vp8x(ALPHA, aw as u32 + 1, ah as u32), chunk(b"ALPH", &p), chunk(b"VP8 ", &vp8)]));
        put("bad_va_alph_last", &riff(&[vp8x(ALPHA, aw as u32, ah as u32), chunk(b"VP8 ", &vp8), chunk(b"ALPH", &p)]));
    }

    // ---- VP8X: lossless / lossy with ICC, EXIF, XMP (host webpmux) ----
    let basell = enc(&content("photo", 40, 30, seed(700)), false, 40, 30, &lossless_cfg(3, 60.0));
    let baselossy = enc(&content("photo", 40, 30, seed(701)), false, 40, 30, &lossy_cfg(60.0, 1, 0, 100));
    std::fs::write(format!("{tmp}/icc.bin"), (0..300u32).map(|i| (i * 7) as u8).collect::<Vec<_>>()).unwrap();
    std::fs::write(format!("{tmp}/exif.bin"), b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0").unwrap();
    std::fs::write(format!("{tmp}/xmp.bin"), b"<x:xmpmeta xmlns:x='adobe:ns:meta/'></x:xmpmeta>").unwrap();
    for (nm, base) in [("ll", &basell), ("lossy", &baselossy)] {
        std::fs::write(format!("{tmp}/base.webp"), base).unwrap();
        for (tag, sets) in [("icc", vec!["icc"]), ("exif", vec!["exif"]), ("xmp", vec!["xmp"]), ("all", vec!["icc", "exif", "xmp"])] {
            let mut cur = format!("{tmp}/base.webp");
            for (i, s) in sets.iter().enumerate() {
                let next = format!("{tmp}/step{i}.webp");
                let st = Command::new("webpmux").args(["-set", s, &format!("{tmp}/{s}.bin"), &cur, "-o", &next]).status().unwrap();
                assert!(st.success());
                cur = next;
            }
            std::fs::copy(&cur, format!("{dir}/x_{nm}_{tag}.webp")).unwrap();
        }
    }
    // hand-built static VP8X
    let llp = payload(&basell, b"VP8L");
    let vp8p = payload(&baselossy, b"VP8 ");
    put("x_ll_plain", &riff(&[vp8x(0, 40, 30), chunk(b"VP8L", &llp)]));
    put("x_ll_alphaflag", &riff(&[vp8x(ALPHA, 40, 30), chunk(b"VP8L", &llp)]));
    put("x_vp8_plain", &riff(&[vp8x(0, 40, 30), chunk(b"VP8 ", &vp8p)]));
    put("x_ll_unknown_chunk", &riff(&[vp8x(0, 40, 30), chunk(b"JUNK", b"abc"), chunk(b"VP8L", &llp), chunk(b"ZZZZ", b"")]));
    put("x_ll_exif_before", &riff(&[vp8x(EXIF, 40, 30), chunk(b"EXIF", b"zz"), chunk(b"VP8L", &llp)]));
    put("x_ll_riff_small", &{ let mut v = riff(&[vp8x(0, 40, 30), chunk(b"VP8L", &llp)]); v[4..8].copy_from_slice(&20u32.to_le_bytes()); v });
    put("x_ll_riff_huge", &{ let mut v = riff(&[vp8x(0, 40, 30), chunk(b"VP8L", &llp)]); v[4..8].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes()); v });
    put("x_ll_trailing", &{ let mut v = riff(&[vp8x(0, 40, 30), chunk(b"VP8L", &llp)]); v.extend_from_slice(&[1, 2, 3]); v });

    // ---- animations (libwebp's animation encoder, host img2webp) ----
    let mut frames: Vec<Vec<u8>> = vec![];
    for i in 0..3u64 {
        let rgb = content("photo", 48, 40, seed(800 + i));
        let a = alpha_plane("blob", 48, 40, 0);
        let rgba = to_rgba(&rgb, move |k| if (k % 48) as u64 + i * 4 > 40 { 0 } else { a[k] });
        frames.push(rgba);
    }
    for (name, cfg) in [("anim_ll", lossless_cfg(4, 75.0)), ("anim_lossy", lossy_cfg(60.0, 1, 0, 100))] {
        let mut e = AnimEncoder::new(48, 40, &cfg);
        for (i, f) in frames.iter().enumerate() {
            e.add_frame(AnimFrame::from_rgba(f, 48, 40, i as i32 * 100));
        }
        put(name, &e.encode().to_vec());
    }
    // opaque lossless frames; transparent margins (cropped first frame, offsets)
    {
        let rgb = content("photo", 48, 40, seed(810));
        let rgba = to_rgba(&rgb, |k| { let (x, y) = (k % 48, k / 48); if x >= 6 && x < 40 && y >= 4 && y < 30 { 255 } else { 0 } });
        let rgba2 = to_rgba(&content("photo", 48, 40, seed(811)), |_| 255);
        let cfg = lossless_cfg(4, 75.0);
        let mut e = AnimEncoder::new(48, 40, &cfg);
        e.add_frame(AnimFrame::from_rgba(&rgba, 48, 40, 0));
        e.add_frame(AnimFrame::from_rgba(&rgba2, 48, 40, 100));
        put("anim_ll_margin", &e.encode().to_vec());
        let cfg = lossy_cfg(60.0, 1, 0, 100);
        let mut e = AnimEncoder::new(48, 40, &cfg);
        e.add_frame(AnimFrame::from_rgba(&rgba, 48, 40, 0));
        e.add_frame(AnimFrame::from_rgba(&rgba2, 48, 40, 100));
        put("anim_lossy_margin", &e.encode().to_vec());
    }
    for (i, f) in frames.iter().enumerate() {
        image::save_buffer(format!("{tmp}/f{i}.png"), f, 48, 40, image::ColorType::Rgba8).unwrap();
    }
    for (name, args) in [
        ("host_anim_ll", vec!["-lossless"]),
        ("host_anim_lossy", vec!["-lossy", "-q", "70"]),
        ("host_anim_mixed", vec!["-mixed", "-q", "60"]),
    ] {
        let out = format!("{dir}/{name}.webp");
        let mut c = Command::new("img2webp");
        c.args(&args);
        for i in 0..3 {
            c.args(["-d", "80", &format!("{tmp}/f{i}.png")]);
        }
        let st = c.args(["-o", &out]).status().unwrap();
        assert!(st.success());
    }

    // ---- hand-built animations: first-frame placement, blending, every frame kind ----
    let ll_small = enc(&to_rgba(&content("photo", 20, 14, seed(900)), { let a = alpha_plane("radial", 20, 14, 0); move |i| a[i] }), true, 20, 14, &lossless_cfg(4, 75.0));
    let llf = chunk(b"VP8L", &payload(&ll_small, b"VP8L"));
    let ll_op = enc(&content("photo", 20, 14, seed(901)), false, 20, 14, &lossless_cfg(4, 75.0));
    let llo = chunk(b"VP8L", &payload(&ll_op, b"VP8L"));
    let lossy_small = enc(&content("photo", 20, 14, seed(902)), false, 20, 14, &lossy_cfg(60.0, 1, 0, 100));
    let vpf = chunk(b"VP8 ", &payload(&lossy_small, b"VP8 "));
    let la_small = enc(&to_rgba(&content("photo", 20, 14, seed(903)), { let a = alpha_plane("radial", 20, 14, 0); move |i| a[i] }), true, 20, 14, &lossy_cfg(60.0, 1, 2, 100));
    let alf = chunk(b"ALPH", &payload(&la_small, b"ALPH"));
    let vaf = chunk(b"VP8 ", &payload(&la_small, b"VP8 "));
    let cases: Vec<(&str, u32, u32, u32, u32, u8, Vec<Vec<u8>>, u8)> = vec![
        // name, canvas w, h, x, y, frame flags, frame chunks, vp8x flags
        ("ah_ll_alpha_blend", 30, 24, 4, 2, 0, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_ll_alpha_noblend", 30, 24, 4, 2, 2, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_ll_alpha_blend_noflag", 30, 24, 4, 2, 0, vec![llf.clone()], ANIMF),
        ("ah_ll_alpha_noblend_noflag", 30, 24, 4, 2, 2, vec![llf.clone()], ANIMF),
        ("ah_ll_opaque_full", 20, 14, 0, 0, 0, vec![llo.clone()], ANIMF | ALPHA),
        ("ah_ll_alpha_full_noblend", 20, 14, 0, 0, 2, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_ll_alpha_full_blend", 20, 14, 0, 0, 0, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_vp8_off", 26, 20, 6, 4, 0, vec![vpf.clone()], ANIMF),
        ("ah_vp8_off_alpha", 26, 20, 6, 4, 0, vec![vpf.clone()], ANIMF | ALPHA),
        ("ah_vp8_full_noblend", 20, 14, 0, 0, 2, vec![vpf.clone()], ANIMF),
        ("ah_alph_blend", 26, 20, 2, 6, 0, vec![alf.clone(), vaf.clone()], ANIMF | ALPHA),
        ("ah_alph_noblend", 26, 20, 2, 6, 2, vec![alf.clone(), vaf.clone()], ANIMF | ALPHA),
        ("ah_alph_full", 20, 14, 0, 0, 0, vec![alf.clone(), vaf.clone()], ANIMF | ALPHA),
        ("ah_dispose_flag", 26, 20, 2, 2, 1, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_edge_fit", 30, 28, 10, 14, 0, vec![llf.clone()], ANIMF | ALPHA),
        ("ah_far_offset", 2000, 1000, 1980, 986, 0, vec![llf.clone()], ANIMF | ALPHA),
    ];
    for (name, cw, ch, x, y, fl, inner, vf) in &cases {
        put(name, &riff(&[vp8x(*vf, *cw, *ch), anim_chunk(), anmf(*x, *y, 20, 14, 50, *fl, inner)]));
    }
    // second frame present (only the first is decoded), unknown subchunk after the frame data
    put("ah_two_frames", &riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(4, 2, 20, 14, 50, 0, &[llf.clone()]), anmf(0, 0, 20, 14, 50, 0, &[llo.clone()])]));
    put("ah_unknown_sub", &riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(4, 2, 20, 14, 50, 0, &[llf.clone(), chunk(b"JUNK", b"12345")])]));
    put("ah_anim_after", &riff(&[vp8x(ANIMF | ALPHA, 30, 24), anmf(4, 2, 20, 14, 50, 0, &[llf.clone()]), anim_chunk()]));
    put("ah_static_with_anmf", &riff(&[vp8x(ALPHA, 20, 14), chunk(b"VP8L", &payload(&ll_small, b"VP8L")), anmf(0, 0, 20, 14, 50, 0, &[llf.clone()])]));
    put("ah_noflag_anmf_vp8", &riff(&[vp8x(0, 20, 14), anmf(0, 0, 20, 14, 50, 0, &[vpf.clone()])]));
    put("ah_noflag_anmf_ll_vp8l", &riff(&[vp8x(0, 20, 14), chunk(b"VP8L", &payload(&ll_small, b"VP8L")), anmf(0, 0, 20, 14, 50, 0, &[vpf.clone()])]));

    // ---- malformed: VP8X structure ----
    put("bad_x_no_image", &riff(&[vp8x(0, 20, 14)]));
    put("bad_x_both", &riff(&[vp8x(0, 20, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L")), chunk(b"VP8 ", &payload(&lossy_small, b"VP8 "))]));
    put("bad_x_exif_flag", &riff(&[vp8x(EXIF, 20, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("bad_x_xmp_flag", &riff(&[vp8x(XMP, 20, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("ok_x_icc_flag_only", &riff(&[vp8x(ICC, 20, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("bad_x_anim_no_anim", &riff(&[vp8x(ANIMF, 20, 14), anmf(0, 0, 20, 14, 50, 0, &[llo.clone()])]));
    put("bad_x_anim_no_anmf", &riff(&[vp8x(ANIMF, 20, 14), anim_chunk()]));
    put("bad_x_anim_size5", &riff(&[vp8x(ANIMF, 20, 14), chunk(b"ANIM", &[0; 5]), anmf(0, 0, 20, 14, 50, 0, &[llo.clone()])]));
    put("bad_x_anim_size7", &riff(&[vp8x(ANIMF, 20, 14), chunk(b"ANIM", &[0; 7]), anmf(0, 0, 20, 14, 50, 0, &[llo.clone()])]));
    put("bad_x_anim_size0", &riff(&[vp8x(ANIMF, 20, 14), chunk(b"ANIM", &[]), anmf(0, 0, 20, 14, 50, 0, &[llo.clone()])]));
    put("bad_x_canvas_huge", &riff(&[vp8x(0, 1 << 24, 1 << 24), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("bad_x_canvas_big", &riff(&[vp8x(0, 60000, 60000), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("bad_x_canvas_mismatch", &riff(&[vp8x(0, 21, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    put("bad_x_canvas_mismatch_vp8", &riff(&[vp8x(0, 20, 15), chunk(b"VP8 ", &payload(&lossy_small, b"VP8 "))]));
    put("bad_x_canvas_mismatch_a", &riff(&[vp8x(ALPHA, 21, 14), chunk(b"VP8L", &payload(&ll_op, b"VP8L"))]));
    for (nm, cw, ch, x, y, w, h) in [
        ("bad_anmf_outside_x", 30u32, 24u32, 12u32, 2u32, 20u32, 14u32),
        ("bad_anmf_outside_y", 30, 24, 4, 12, 20, 14),
        ("bad_anmf_dims_vs_data", 30, 24, 4, 2, 21, 14),
        ("bad_anmf_dims_small", 30, 24, 4, 2, 19, 14),
        ("bad_anmf_toolarge", 30, 24, 0, 0, 16385, 14),
        ("bad_anmf_w16384", 16384, 24, 0, 0, 16384, 14),
    ] {
        put(nm, &riff(&[vp8x(ANIMF | ALPHA, cw, ch), anim_chunk(), anmf(x, y, w, h, 50, 0, &[llf.clone()])]));
    }
    {
        let good = riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(4, 2, 20, 14, 50, 0, &[llf.clone()])]);
        let anmf_at = chunk_find(&good, b"ANMF");
        for (nm, sz) in [("size20", 20u32), ("size24", 24), ("size28", 28), ("size31", 31), ("size32", 32), ("size_over", 4000), ("huge", 0xFFFF_FFFF)] {
            let mut v = good.clone();
            v[anmf_at + 4..anmf_at + 8].copy_from_slice(&sz.to_le_bytes());
            put(&format!("bad_anmf_{nm}"), &v);
        }
        for (nm, fourcc) in [("sub_junk", b"JUNK"), ("sub_anim", b"ANIM"), ("sub_alph", b"ALPH"), ("sub_vp8", b"VP8 ")] {
            let mut v = good.clone();
            v[anmf_at + 24..anmf_at + 28].copy_from_slice(fourcc);
            put(&format!("bad_anmf_{nm}"), &v);
        }
        for cut in [30usize, 40, 50, anmf_at, anmf_at + 8, anmf_at + 12, anmf_at + 16, anmf_at + 20, anmf_at + 24, anmf_at + 28, anmf_at + 31, anmf_at + 40, anmf_at + 60] {
            put(&format!("bad_anim_trunc_{cut}"), &good[..cut.min(good.len())]);
        }
        let mut v = good.clone();
        let sub_size = u32::from_le_bytes([v[anmf_at + 28], v[anmf_at + 29], v[anmf_at + 30], v[anmf_at + 31]]);
        v[anmf_at + 28..anmf_at + 32].copy_from_slice(&(sub_size + 50).to_le_bytes());
        put("bad_anmf_sub_size_over", &v);
        v[anmf_at + 28..anmf_at + 32].copy_from_slice(&(sub_size / 2).to_le_bytes());
        put("bad_anmf_sub_size_half", &v);
    }
    {
        let good = riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(4, 2, 20, 14, 50, 0, &[alf.clone(), vaf.clone()])]);
        let anmf_at = chunk_find(&good, b"ANMF");
        let alph_size = u32::from_le_bytes([good[anmf_at + 28], good[anmf_at + 29], good[anmf_at + 30], good[anmf_at + 31]]);
        for (nm, sz) in [("zero", 0u32), ("big", alph_size + 100), ("half", alph_size / 2)] {
            let mut v = good.clone();
            v[anmf_at + 28..anmf_at + 32].copy_from_slice(&sz.to_le_bytes());
            put(&format!("bad_anmf_alph_size_{nm}"), &v);
        }
        for cut in [anmf_at + 24, anmf_at + 32, anmf_at + 36, anmf_at + 24 + 8 + alph_size as usize + 2, anmf_at + 24 + 8 + alph_size as usize + 8 + 4] {
            put(&format!("bad_anim_alph_trunc_{cut}"), &good[..cut.min(good.len())]);
        }
    }
    // ANMF whose VP8 frame is another size than the ANMF fields say (with ALPH)
    {
        let other = enc(&to_rgba(&content("photo", 24, 14, seed(910)), |_| 200), true, 24, 14, &lossy_cfg(60.0, 1, 0, 100));
        let vp = chunk(b"VP8 ", &payload(&other, b"VP8 "));
        put("bad_anmf_alph_vp8_wide", &riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(0, 0, 20, 14, 50, 0, &[alf.clone(), vp.clone()])]));
        put("bad_anmf_vp8_wide", &riff(&[vp8x(ANIMF, 30, 24), anim_chunk(), anmf(0, 0, 20, 14, 50, 0, &[vp.clone()])]));
        put("bad_anmf_ll_wide", &riff(&[vp8x(ANIMF | ALPHA, 30, 24), anim_chunk(), anmf(0, 0, 24, 14, 50, 0, &[llf.clone()])]));
    }

    // ---- malformed: VP8L headers and entropy setup ----
    {
        let good = enc(&content("photo", 33, 17, seed(950)), false, 33, 17, &lossless_cfg(4, 75.0));
        put("bad_ll_good_base", &good);
        for cut in [8usize, 11, 12, 15, 19, 20, 21, 24, 25, 26, 28, 30, 34, 40, 60, 100] {
            put(&format!("bad_ll_trunc_{cut}"), &good[..cut.min(good.len())]);
        }
        put("bad_ll_trunc_mid", &good[..good.len() / 2]);
        put("bad_ll_trunc_last", &good[..good.len() - 1]);
        put("bad_ll_trunc_last8", &good[..good.len() - 8]);
        let le = |v: &mut Vec<u8>, off: usize, x: u32| v[off..off + 4].copy_from_slice(&x.to_le_bytes());
        for (nm, riff_size) in [("zero", 0u32), ("small", 20), ("huge", 0xFFFF_FFF0)] {
            let mut v = good.clone();
            le(&mut v, 4, riff_size);
            put(&format!("bad_ll_riff_{nm}"), &v);
        }
        for (nm, sz) in [("zero", 0u32), ("one", 1), ("five", 5), ("six", 6), ("half", good.len() as u32 / 2), ("over", good.len() as u32 + 100), ("huge", 0xFFFF_FFFF)] {
            let mut v = good.clone();
            le(&mut v, 16, sz);
            put(&format!("bad_ll_chunk_{nm}"), &v);
        }
        for sig in [0x2eu8, 0x2f ^ 0x80, 0] {
            let mut v = good.clone();
            v[20] = sig;
            put(&format!("bad_ll_sig_{sig:02x}"), &v);
        }
        let mk = |wm1: u32, hm1: u32, alpha: u32, version: u32, tail: &[u8]| {
            let mut p = vp8l_raw(wm1, hm1, alpha, version, |_| {});
            p.extend_from_slice(tail);
            file_of(&p, b"VP8L")
        };
        let tail = payload(&good, b"VP8L")[5..].to_vec();
        for version in 1..8u32 {
            put(&format!("bad_ll_version{version}"), &mk(32, 16, 0, version, &tail));
        }
        put("bad_ll_dims_other", &mk(33, 16, 0, 0, &tail));
        put("bad_ll_dims_other_h", &mk(32, 17, 0, 0, &tail));
        put("bad_ll_w16384", &mk(16383, 16, 0, 0, &tail));
        put("bad_ll_h16384", &mk(32, 16383, 0, 0, &tail));
        put("bad_ll_w16384_alpha", &mk(16383, 16, 1, 0, &tail));
        put("bad_ll_big_16383", &mk(16382, 16382, 0, 0, &tail));
        put("bad_ll_big_alpha_16383", &mk(16382, 16382, 1, 0, &tail));
        put("bad_ll_alpha_bit_set", &mk(32, 16, 1, 0, &tail));
        // entropy setup
        let stream = |f: Box<dyn FnOnce(&mut BitW)>| file_of(&vp8l_raw(3, 2, 0, 0, f), b"VP8L");
        put("bad_ll_transform_repeat", &stream(Box::new(|b| { b.put(1, 1); b.put(2, 2); b.put(1, 1); b.put(2, 2); b.put(0, 8) })));
        put("bad_ll_transform_repeat_pred", &stream(Box::new(|b| { b.put(1, 1); b.put(2, 2); b.put(1, 1); b.put(0, 2); b.put(1, 1); b.put(0, 2) })));
        for bits in [0u32, 12, 13, 15] {
            put(&format!("bad_ll_cache{bits}"), &stream(Box::new(move |b| { b.put(0, 1); b.put(1, 1); b.put(bits, 4); b.put(0, 8) })));
        }
        // five simple one-symbol codes: a constant image (valid)
        let simple1 = |b: &mut BitW, sym: u32| { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(sym, 1); };
        put("ll_const_simple", &stream(Box::new(move |b| { b.put(0, 1); b.put(0, 1); b.put(0, 1); for s in [1, 0, 1, 1, 0] { simple1(b, s) } })));
        // simple two-symbol codes, 1 bit per channel
        put("ll_two_color", &stream(Box::new(move |b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            for _ in 0..4 { b.put(1, 1); b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(1, 8); }
            simple1(b, 0);
            for i in 0..16u32 { for c in 0..4u32 { b.put((i >> c) & 1, 1) } }
        })));
        // simple code whose symbol is outside the alphabet (distance code, 40 symbols; 8-bit symbol 200)
        put("bad_ll_simple_sym_range", &stream(Box::new(move |b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            for s in [1, 0, 1, 1] { simple1(b, s) }
            b.put(1, 1); b.put(0, 1); b.put(1, 1); b.put(200, 8);
        })));
        put("bad_ll_simple_two_range", &stream(Box::new(move |b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            for s in [1, 0, 1, 1] { simple1(b, s) }
            b.put(1, 1); b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(40, 8);
        })));
        // normal codes
        put("bad_ll_huff_oversub", &stream(Box::new(|b| { b.put(0, 1); b.put(0, 1); b.put(0, 1); two_symbol_lengths(b, &[1; 280]); b.put(0, 16) })));
        put("bad_ll_huff_empty", &stream(Box::new(|b| { b.put(0, 1); b.put(0, 1); b.put(0, 1); two_symbol_lengths(b, &[0; 280]); b.put(0, 16) })));
        put("bad_ll_huff_incomplete", &stream(Box::new(|b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            b.put(0, 1); b.put(1, 4); // 5 code length code lengths: 17, 18, 0, 1, 2
            for v in [0u32, 0, 1, 0, 1] { b.put(v, 3) }
            b.put(0, 1);
            let mut l = vec![0u32; 280]; l[0] = 1; l[1] = 1;
            for x in l { b.put(x, 1) }
            b.put(0, 16);
        })));
        put("bad_ll_huff_cl_empty", &stream(Box::new(|b| { b.put(0, 1); b.put(0, 1); b.put(0, 1); b.put(0, 1); b.put(0, 4); for _ in 0..4 { b.put(0, 3) } b.put(0, 16) })));
        put("bad_ll_huff_cl_single_17", &stream(Box::new(|b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            b.put(0, 1); b.put(0, 4); for v in [1u32, 0, 0, 0] { b.put(v, 3) }
            b.put(0, 1);
            b.put(0, 16);
        })));
        for maxsym_bits in [0u32, 1, 7] {
            put(&format!("bad_ll_huff_maxsym{maxsym_bits}"), &stream(Box::new(move |b| {
                b.put(0, 1); b.put(0, 1); b.put(0, 1);
                b.put(0, 1); b.put(0, 4); for v in [0u32, 0, 1, 1] { b.put(v, 3) }
                b.put(1, 1); b.put(maxsym_bits, 3); b.put((1u32 << (2 + 2 * maxsym_bits)) - 1, 2 + 2 * maxsym_bits);
                b.put(0, 16);
            })));
        }
        // one valid green code (two symbols 0/1 of length 1), the other four simple
        put("ll_green_two_normal", &stream(Box::new(|b| {
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            let mut l = vec![0u32; 280]; l[0] = 1; l[1] = 1;
            two_symbol_lengths(b, &l);
            for s in [1, 1, 1, 0] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1); }
            for i in 0..16u32 { b.put(i & 1, 1) }
        })));
        // meta Huffman image: two groups announced, one given
        put("bad_ll_meta_two_groups", &stream(Box::new(|b| {
            b.put(0, 1); b.put(0, 1);
            b.put(1, 1); b.put(0, 3);
            b.put(0, 1);
            for s in [1, 0, 1, 1, 1] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
            for s in [1, 0, 1, 0, 1] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
            b.put(0, 8);
        })));
        // the same with both groups: valid (entropy image of one pixel selects group 1)
        put("ll_meta_two_groups", &stream(Box::new(|b| {
            b.put(0, 1); b.put(0, 1);
            b.put(1, 1); b.put(0, 3);
            b.put(0, 1);
            for s in [1, 0, 1, 1, 1] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
            for s in [1, 0, 1, 0, 1] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
            for s in [0, 1, 0, 1, 0] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
        })));
        // color indexing with a one-color table
        put("ll_index_one_color", &stream(Box::new(|b| {
            b.put(1, 1); b.put(3, 2); b.put(0, 8);
            b.put(0, 1);
            for s in [1, 0, 1, 1, 0] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
            b.put(0, 1); b.put(0, 1); b.put(0, 1);
            for s in [0, 0, 0, 0, 0] { b.put(1, 1); b.put(0, 1); b.put(0, 1); b.put(s, 1) }
        })));
        put("bad_ll_index_table_trunc", &stream(Box::new(|b| { b.put(1, 1); b.put(3, 2); b.put(255, 8); b.put(0, 4) })));
    }

    // ---- 8x8 donut: predictor modes by hand are not needed (libwebp covers them) ----
    std::fs::remove_dir_all(&tmp).unwrap();
    // identical files are one test
    let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let mut seen = std::collections::HashSet::new();
    for nm in names {
        let bytes = std::fs::read(format!("{dir}/{nm}")).unwrap();
        if !seen.insert(bytes) {
            std::fs::remove_file(format!("{dir}/{nm}")).unwrap();
        }
    }
    eprintln!("{} inputs", std::fs::read_dir(&dir).unwrap().count());
}

fn chunk_find(file: &[u8], fourcc: &[u8; 4]) -> usize {
    let mut p = 12;
    while p + 8 <= file.len() {
        if &file[p..p + 4] == fourcc {
            return p;
        }
        let s = u32::from_le_bytes([file[p + 4], file[p + 5], file[p + 6], file[p + 7]]) as usize;
        p += 8 + s + (s & 1);
    }
    panic!("no chunk")
}
