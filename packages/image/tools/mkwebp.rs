//! Lossy WebP inputs for the decoder goldens: synthetic content through the `webp` 0.3.1 encoder
//! (libwebp 1.3.x) with varied configs, a few through host `cwebp`, and hand-made malformed files.
//! `cargo run --release --offline --bin mkwebp -- <out dir>`
#[path = "../common.rs"]
mod common;
use common::Rng;
use std::process::Command;
use webp::{Encoder, WebPConfig};

fn clamp(v: f64) -> u8 {
    v.round().max(0.0).min(255.0) as u8
}

/// Smooth gradients, shapes and region-dependent noise.
fn photo(w: usize, h: usize, seed: u64, amps: (f64, f64)) -> Vec<u8> {
    let mut rng = Rng(seed);
    let mut f = |lo: f64, hi: f64, rng: &mut Rng| lo + (hi - lo) * (rng.next() % 10000) as f64 / 10000.0;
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
    for y in 0..h {
        for x in 0..w {
            let amp = if x < w / 2 { amps.0 } else { amps.1 };
            for c in 0..3 {
                let n = (rng.next() % 1000) as f64 / 1000.0 - 0.5;
                out[(y * w + x) * 3 + c] = clamp(px[(y * w + x) * 3 + c] + n * amp);
            }
        }
    }
    out
}

fn content(kind: &str, w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    match kind {
        "photo" => photo(w, h, seed, (2.0, 14.0)),
        "photo_hi" => photo(w, h, seed, (22.0, 34.0)),
        "flat" => vec![[200u8, 120, 40][0]; 0].into_iter().chain((0..w * h).flat_map(|_| [200u8, 120, 40])).collect(),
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
        _ => panic!("kind"),
    }
}

struct Cfg {
    q: f32,
    method: i32,
    segments: i32,
    sns: i32,
    filter: i32,
    sharp: i32,
    strong: bool,
    partitions: i32,
    autofilter: bool,
    sharp_yuv: bool,
    pre: i32,
}
impl Default for Cfg {
    fn default() -> Cfg {
        Cfg { q: 75.0, method: 4, segments: 4, sns: 50, filter: 60, sharp: 0, strong: true, partitions: 0, autofilter: false, sharp_yuv: false, pre: 0 }
    }
}

fn encode(rgb: &[u8], w: usize, h: usize, c: &Cfg) -> Vec<u8> {
    let mut cfg = WebPConfig::new().unwrap();
    cfg.lossless = 0;
    cfg.quality = c.q;
    cfg.method = c.method;
    cfg.segments = c.segments;
    cfg.sns_strength = c.sns;
    cfg.filter_strength = c.filter;
    cfg.filter_sharpness = c.sharp;
    cfg.filter_type = c.strong as i32;
    cfg.partitions = c.partitions;
    cfg.autofilter = c.autofilter as i32;
    cfg.use_sharp_yuv = c.sharp_yuv as i32;
    cfg.preprocessing = c.pre;
    let m = Encoder::from_rgb(rgb, w as u32, h as u32).encode_advanced(&cfg).expect("encode");
    m.to_vec()
}

fn main() {
    let dir = std::env::args().nth(1).expect("out dir");
    std::fs::create_dir_all(&dir).unwrap();
    let mut n = 0;
    let mut put = |name: &str, bytes: &[u8]| {
        std::fs::write(format!("{dir}/{name}.webp"), bytes).unwrap();
        n += 1;
    };
    let seed = |s: u64| 0x9E3779B97F4A7C15u64 ^ s.wrapping_mul(0x2545F4914F6CDD1D);
    // quality sweep
    let rgb = content("photo", 96, 80, seed(1));
    for q in [0.0f32, 10.0, 30.0, 50.0, 75.0, 90.0, 100.0] {
        put(&format!("q{}_96x80", q as i32), &encode(&rgb, 96, 80, &Cfg { q, ..Default::default() }));
    }
    // settings on one image
    let rgb = content("photo", 128, 96, seed(2));
    let base = || Cfg { q: 60.0, ..Default::default() };
    for sns in [0, 100] {
        put(&format!("sns{sns}"), &encode(&rgb, 128, 96, &Cfg { sns, ..base() }));
    }
    for f in [0, 20, 60, 100] {
        put(&format!("filter{f}_strong"), &encode(&rgb, 128, 96, &Cfg { filter: f, ..base() }));
        put(&format!("filter{f}_simple"), &encode(&rgb, 128, 96, &Cfg { filter: f, strong: false, ..base() }));
    }
    for s in [0, 3, 7] {
        put(&format!("sharp{s}"), &encode(&rgb, 128, 96, &Cfg { sharp: s, ..base() }));
        put(&format!("sharp{s}_simple"), &encode(&rgb, 128, 96, &Cfg { sharp: s, strong: false, ..base() }));
    }
    for s in 1..=4 {
        put(&format!("segments{s}"), &encode(&rgb, 128, 96, &Cfg { segments: s, ..base() }));
    }
    for p in 0..=3 {
        put(&format!("partitions{p}"), &encode(&rgb, 128, 96, &Cfg { partitions: p, ..base() }));
    }
    for m in [0, 2, 6] {
        put(&format!("method{m}"), &encode(&rgb, 128, 96, &Cfg { method: m, ..base() }));
    }
    put("autofilter", &encode(&rgb, 128, 96, &Cfg { autofilter: true, ..base() }));
    put("sharp_yuv", &encode(&rgb, 128, 96, &Cfg { sharp_yuv: true, ..base() }));
    put("pre1", &encode(&rgb, 128, 96, &Cfg { pre: 1, ..base() }));
    put("pre2", &encode(&rgb, 128, 96, &Cfg { pre: 2, ..base() }));
    put("segments1_sns0_filter0", &encode(&rgb, 128, 96, &Cfg { segments: 1, sns: 0, filter: 0, ..base() }));
    put("q100_nofilter", &encode(&rgb, 128, 96, &Cfg { q: 100.0, filter: 0, ..base() }));
    // odd sizes
    for (w, h) in [(1, 1), (2, 1), (1, 2), (2, 2), (3, 5), (15, 15), (16, 16), (17, 17), (17, 33), (31, 47), (33, 17), (63, 1), (1, 63), (100, 3), (3, 100), (255, 17), (48, 48), (65, 66)] {
        let rgb = content("photo", w, h, seed(100 + (w * 1000 + h) as u64));
        put(&format!("size_{w}x{h}"), &encode(&rgb, w, h, &Cfg::default()));
    }
    for (w, h) in [(7, 9), (40, 30)] {
        let rgb = content("photo", w, h, seed(300 + (w * 1000 + h) as u64));
        put(&format!("size_{w}x{h}_simple"), &encode(&rgb, w, h, &Cfg { strong: false, q: 40.0, ..Default::default() }));
        put(&format!("size_{w}x{h}_q95"), &encode(&rgb, w, h, &Cfg { q: 95.0, ..Default::default() }));
    }
    // content kinds
    for kind in ["flat", "gradient", "noise", "checker", "lines"] {
        let rgb = content(kind, 64, 64, seed(400));
        put(&format!("kind_{kind}"), &encode(&rgb, 64, 64, &Cfg::default()));
        put(&format!("kind_{kind}_q20"), &encode(&rgb, 64, 64, &Cfg { q: 20.0, ..Default::default() }));
        put(&format!("kind_{kind}_q100"), &encode(&rgb, 64, 64, &Cfg { q: 100.0, ..Default::default() }));
    }
    // larger
    let rgb = content("photo", 320, 240, seed(500));
    put("photo_320x240_q50", &encode(&rgb, 320, 240, &Cfg { q: 50.0, partitions: 2, ..Default::default() }));
    let rgb = content("photo", 1568, 784, seed(501));
    put("photo_1568x784_q80", &encode(&rgb, 1568, 784, &Cfg { q: 80.0, ..Default::default() }));
    let rgb = content("photo_hi", 1568, 784, seed(502));
    put("photo_hi_1568x784_q85", &encode(&rgb, 1568, 784, &Cfg { q: 85.0, ..Default::default() }));
    // host cwebp 1.6.0 (PNG in)
    let tmp = format!("{dir}/../host_tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    for (name, w, h, args) in [
        ("host_q40", 200usize, 150usize, vec!["-q", "40"]),
        ("host_sns80_f30_seg3", 200, 150, vec!["-q", "70", "-sns", "80", "-f", "30", "-segments", "3"]),
        ("host_nostrong", 200, 150, vec!["-q", "55", "-nostrong"]),
        ("host_sharp_yuv_m6", 120, 90, vec!["-q", "85", "-sharp_yuv", "-m", "6"]),
        ("host_af_sharp4", 150, 100, vec!["-q", "65", "-af", "-sharpness", "4"]),
        ("host_odd_97x61", 97, 61, vec!["-q", "60"]),
    ] {
        let rgb = content("photo", w, h, seed(600 + w as u64 + h as u64));
        let png = format!("{tmp}/{name}.png");
        image::save_buffer(&png, &rgb, w as u32, h as u32, image::ColorType::Rgb8).unwrap();
        let out = format!("{dir}/{name}.webp");
        let st = Command::new("cwebp").args(&args).arg("-quiet").arg(&png).arg("-o").arg(&out).status().unwrap();
        assert!(st.success());
        n += 1;
    }
    std::fs::remove_dir_all(&tmp).unwrap();
    // malformed, derived from a small valid file
    let rgb = content("photo", 33, 17, seed(700));
    let good = encode(&rgb, 33, 17, &Cfg { q: 70.0, partitions: 1, ..Default::default() });
    let mut put2 = |name: &str, bytes: Vec<u8>| std::fs::write(format!("{dir}/{name}.webp"), bytes).unwrap();
    put2("bad_good_base", good.clone());
    for cut in [8usize, 11, 12, 15, 19, 20, 22, 23, 25, 26, 28, 29, 30, 31, 34, 40, 60] {
        put2(&format!("bad_trunc_{cut}"), good[..cut.min(good.len())].to_vec());
    }
    put2("bad_trunc_mid", good[..good.len() / 2].to_vec());
    put2("bad_trunc_last", good[..good.len() - 1].to_vec());
    let le = |v: &mut Vec<u8>, off: usize, x: u32| v[off..off + 4].copy_from_slice(&x.to_le_bytes());
    for (nm, riff) in [("zero", 0u32), ("small", 20), ("huge", 0xFFFF_FFF0), ("plus1", good.len() as u32 - 7)] {
        let mut v = good.clone();
        le(&mut v, 4, riff);
        put2(&format!("bad_riff_size_{nm}"), v);
    }
    for (nm, sz) in [("zero", 0u32), ("four", 4), ("ten", 10), ("half", good.len() as u32 / 2), ("over", good.len() as u32), ("huge", 0xFFFF_FFFF)] {
        let mut v = good.clone();
        le(&mut v, 16, sz);
        put2(&format!("bad_chunk_size_{nm}"), v);
    }
    let mut v = good.clone();
    v[23] = 0x9c;
    put2("bad_sync0", v);
    let mut v = good.clone();
    v[25] = 0x2b;
    put2("bad_sync2", v);
    for (nm, w, h) in [("w0", 0u16, 17u16), ("h0", 33, 0), ("both0", 0, 0), ("big", 16383, 16383), ("wide", 16383, 1), ("w_scale", 0xC021, 17)] {
        let mut v = good.clone();
        v[26..28].copy_from_slice(&w.to_le_bytes());
        v[28..30].copy_from_slice(&h.to_le_bytes());
        put2(&format!("bad_dims_{nm}"), v);
    }
    let mut v = good.clone();
    v[20] |= 1;
    put2("bad_interframe", v);
    for (nm, psize) in [("zero", 0u32), ("one", 1), ("big", 400000), ("max", 0x7FFFF)] {
        let mut v = good.clone();
        let tag = (v[20] as u32 | (v[21] as u32) << 8 | (v[22] as u32) << 16) & 31 | (psize << 5);
        v[20] = tag as u8;
        v[21] = (tag >> 8) as u8;
        v[22] = (tag >> 16) as u8;
        put2(&format!("bad_part0_{nm}"), v);
    }
    let mut v = good.clone();
    v[12..16].copy_from_slice(b"VP9 ");
    put2("bad_fourcc_vp9", v);
    let mut v = good.clone();
    v[12..16].copy_from_slice(b"ALPH");
    put2("bad_fourcc_alph", v);
    let mut v = good.clone();
    v[8..12].copy_from_slice(b"WEBX");
    put2("bad_webp_sig", v); // sniffs as unknown
    let mut v = good.clone();
    v.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
    put2("bad_trailing", v);
    let mut v = good.clone();
    let last = v.len();
    for b in &mut v[last - 12..] {
        *b = 0;
    }
    put2("bad_tail_zero", v);
    eprintln!("{n} inputs");
}
