//! Goldens of `image::load_from_memory` (0.25.10) over the lossless / alpha / extended WebP inputs
//! plus 2,000 fuzz mutations and 600 random VP8L entropy setups.
//! `cargo run --release --offline --bin golden_webp_ll -- <inputs dir> > <fixtures>/webp_ll.json`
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

fn samples(i: &DynamicImage) -> (&'static str, Vec<u8>) {
    match i {
        DynamicImage::ImageRgb8(x) => ("Rgb8", x.as_raw().clone()),
        DynamicImage::ImageRgba8(x) => ("Rgba8", x.as_raw().clone()),
        _ => ("other", vec![]),
    }
}

fn record(bytes: &[u8], resizes: bool, with_rgba: bool) -> Value {
    let r = std::panic::catch_unwind(|| image::load_from_memory(bytes));
    match r {
        Err(_) => json!({"panic": true}),
        Ok(Err(e)) => json!({"err": e.to_string()}),
        Ok(Ok(img)) => {
            let (variant, s) = samples(&img);
            let mut v = json!({"variant": variant, "w": img.width(), "h": img.height(), "samples": hex(&s)});
            if with_rgba {
                v["rgba"] = json!(hex(img.to_rgba8().as_raw()));
            }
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
    std::panic::set_hook(Box::new(|_| {}));
    let dir = std::env::args().nth(1).expect("inputs dir");
    let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let mut cases = vec![];
    let mut bases: Vec<(String, Vec<u8>)> = vec![];
    for n in &names {
        let bytes = std::fs::read(format!("{dir}/{n}")).unwrap();
        let bad = n.starts_with("bad_");
        let rec = record(&bytes, bytes.len() <= 12000 && !bad, true);
        if bytes.len() <= 8000 && bytes.len() >= 30 && rec.get("variant").is_some() && !bad && !n.starts_with("bench") {
            bases.push((n.clone(), bytes.clone()));
        }
        let mut c = rec;
        c["name"] = json!(n);
        cases.push(c);
    }
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut fuzz = vec![];
    for _ in 0..2000 {
        let b = rng.below(bases.len());
        let data = mutate_ll(&mut rng, &bases[b].1);
        let mut r = record(&data, false, false);
        r["b"] = json!(b);
        fuzz.push(r);
    }
    // random entropy setups over the small plain VP8L bases
    let mut rng = Rng(0x2545F4914F6CDD1D);
    let mut hdr = vec![];
    let small: Vec<usize> = (0..bases.len()).filter(|&i| &bases[i].1[12..16] == b"VP8L" && bases[i].1.len() <= 3000 && bases[i].1.len() > 40).collect();
    for _ in 0..600 {
        let b = small[rng.below(small.len())];
        let mut skip = 0;
        let mut r = loop {
            let data = randomize_ll_header(&mut rng, &bases[b].1);
            let r = record(&data, false, false);
            if r.get("variant").is_some() || skip == 11 {
                break r;
            }
            skip += 1;
        };
        r["b"] = json!(b);
        r["skip"] = json!(skip);
        hdr.push(r);
    }
    let out = json!({
        "family": "webp_ll", "reference": "image 0.25.10 (webp = image-webp 0.2.4), lossless / alpha / extended",
        "cases": cases,
        "fuzz_bases": bases.iter().map(|b| b.0.clone()).collect::<Vec<_>>(),
        "fuzz": fuzz,
        "hdr": hdr,
    });
    println!("{}", serde_json::to_string(&out).unwrap());
}
