//! Goldens of `image::load_from_memory` (0.25.10, zune-jpeg 0.5.15 with its
//! default `neon` feature) over `<dir>/*.jpg` plus 2,000 fuzz mutations.
//! `cargo run --release --offline --bin gen_jpeg -- <inputs dir> <fixtures>/jpeg.json <fixtures>/jpeg_zune_neon.json`
//! The second file is zune-jpeg driven directly (see `zune_direct`), for the
//! comparison with `gen_jpeg_scalar`.
#[path = "../jpeg_common.rs"]
mod jpeg_common;
use image::imageops::FilterType;
use image::DynamicImage;
use jpeg_common::*;
use serde_json::{json, Value};

fn samples(i: &DynamicImage) -> (&'static str, Vec<u8>) {
    match i {
        DynamicImage::ImageLuma8(x) => ("L8", x.as_raw().clone()),
        DynamicImage::ImageLumaA8(x) => ("La8", x.as_raw().clone()),
        DynamicImage::ImageRgb8(x) => ("Rgb8", x.as_raw().clone()),
        DynamicImage::ImageRgba8(x) => ("Rgba8", x.as_raw().clone()),
        _ => ("other", vec![]),
    }
}

fn record(bytes: &[u8], resizes: bool) -> Value {
    let r = std::panic::catch_unwind(|| image::load_from_memory(bytes));
    match r {
        Err(_) => json!({"panic": true}),
        Ok(Err(e)) => json!({"err": e.to_string()}),
        Ok(Ok(img)) => {
            let (variant, s) = samples(&img);
            let rgba = img.to_rgba8();
            let mut v = json!({"variant": variant, "w": img.width(), "h": img.height(), "samples": hex(&s), "rgba": hex(rgba.as_raw())});
            if resizes {
                let mut rs = vec![];
                let big = img.resize(1568, 1568, FilterType::Triangle);
                rs.push(json!([big.width(), big.height(), hex(&samples(&big).1)]));
                let small = img.resize(64, 64, FilterType::Triangle);
                rs.push(json!([small.width(), small.height(), hex(&samples(&small).1)]));
                let (tw, th) = ((img.width() / 3).max(1), (img.height() / 3).max(1));
                let third = img.resize_exact(tw, th, FilterType::Triangle);
                rs.push(json!([third.width(), third.height(), hex(&samples(&third).1)]));
                v["resize"] = Value::Array(rs);
            }
            v
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = &a[1];
    let mut cases = vec![];
    let mut direct = vec![];
    let mut bases: Vec<(String, Vec<u8>)> = vec![];
    for n in names(dir) {
        let bytes = std::fs::read(format!("{dir}/{n}")).unwrap();
        let mut c = record(&bytes, true);
        c["name"] = json!(n);
        cases.push(c);
        direct.push(json!([n, zune_direct(&bytes)]));
        if is_base(&n, &bytes) {
            bases.push((n.clone(), bytes));
        }
    }
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut fuzz = vec![];
    for i in 0..2000 {
        let b = rng.below(bases.len());
        let data = mutate(&mut rng, &bases[b].1);
        let mut r = record(&data, false);
        r["b"] = json!(b);
        fuzz.push(r);
        direct.push(json!([format!("fuzz{i}"), zune_direct(&data)]));
    }
    let out = json!({
        "family": "image-jpeg", "reference": "image 0.25.10 + zune-jpeg 0.5.15 (neon), macOS arm64",
        "cases": cases,
        "fuzz_bases": bases.iter().map(|b| b.0.clone()).collect::<Vec<_>>(),
        "fuzz": fuzz,
    });
    std::fs::write(&a[2], serde_json::to_string(&out).unwrap()).unwrap();
    std::fs::write(&a[3], serde_json::to_string(&direct).unwrap()).unwrap();
}
