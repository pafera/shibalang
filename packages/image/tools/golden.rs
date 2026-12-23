//! Goldens of `image::load_from_memory` (0.25.10) over `<dir>` plus 2,000 fuzz mutations.
//! `cargo run --release --offline --bin golden -- <inputs dir> > <fixtures>/image.json`
#[path = "../common.rs"]
mod common;
use common::*;
use image::imageops::FilterType;
use image::DynamicImage;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn hex(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    h.finalize().iter().map(|x| format!("{x:02x}")).collect()
}

fn be16(v: &[u16]) -> Vec<u8> {
    v.iter().flat_map(|s| s.to_be_bytes()).collect()
}

fn samples(i: &DynamicImage) -> (&'static str, Vec<u8>) {
    match i {
        DynamicImage::ImageLuma8(x) => ("L8", x.as_raw().clone()),
        DynamicImage::ImageLumaA8(x) => ("La8", x.as_raw().clone()),
        DynamicImage::ImageRgb8(x) => ("Rgb8", x.as_raw().clone()),
        DynamicImage::ImageRgba8(x) => ("Rgba8", x.as_raw().clone()),
        DynamicImage::ImageLuma16(x) => ("L16", be16(x.as_raw())),
        DynamicImage::ImageLumaA16(x) => ("La16", be16(x.as_raw())),
        DynamicImage::ImageRgb16(x) => ("Rgb16", be16(x.as_raw())),
        DynamicImage::ImageRgba16(x) => ("Rgba16", be16(x.as_raw())),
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
    let dir = std::env::args().nth(1).expect("inputs dir");
    let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let mut cases = vec![];
    let mut bases: Vec<(String, Vec<u8>)> = vec![];
    let mut bases2: Vec<(String, Vec<u8>)> = vec![];
    for n in &names {
        let bytes = std::fs::read(format!("{dir}/{n}")).unwrap();
        let gb = n.ends_with(".gif") || n.ends_with(".bmp");
        let rec = record(&bytes, !gb || n.len() % 4 == 0);
        if n.ends_with(".png") && bytes.len() <= 20000 && rec.get("variant").is_some() {
            bases.push((n.clone(), bytes.clone()));
        }
        if (n.ends_with(".gif") || n.ends_with(".bmp")) && bytes.len() <= 4000 && rec.get("variant").is_some() {
            bases2.push((n.clone(), bytes.clone()));
        }
        let mut c = rec;
        c["name"] = json!(n);
        cases.push(c);
    }
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut fuzz = vec![];
    for _ in 0..2000 {
        let b = rng.below(bases.len());
        let data = mutate(&mut rng, &bases[b].1);
        let mut r = record(&data, false);
        r["b"] = json!(b);
        fuzz.push(r);
    }
    let mut fuzz2 = vec![];
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for _ in 0..1000 {
        let b = rng.below(bases2.len());
        let data = mutate2(&mut rng, &bases2[b].1);
        let mut r = record(&data, false);
        r["b"] = json!(b);
        fuzz2.push(r);
    }
    let out = json!({
        "family": "image", "reference": "image 0.25.10 (png, jpeg, gif, webp, bmp)",
        "cases": cases,
        "fuzz_bases": bases.iter().map(|b| b.0.clone()).collect::<Vec<_>>(),
        "fuzz": fuzz,
        "fuzz2_bases": bases2.iter().map(|b| b.0.clone()).collect::<Vec<_>>(),
        "fuzz2": fuzz2,
    });
    println!("{}", serde_json::to_string(&out).unwrap());
}
