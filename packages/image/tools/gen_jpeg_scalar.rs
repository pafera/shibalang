//! zune-jpeg 0.5.15 built without `neon` (scalar IDCT, color convert and
//! upsampling), driven as `image` drives it, over the same inputs and fuzz
//! mutations as `gen_jpeg`.
//! `cargo run --release --offline --bin gen_jpeg_scalar -- <inputs dir> <fixtures>/jpeg_zune_scalar.json`
#[path = "../../../gen/src/jpeg_common.rs"]
mod jpeg_common;
use jpeg_common::*;
use serde_json::json;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = &a[1];
    let mut direct = vec![];
    let mut bases: Vec<Vec<u8>> = vec![];
    for n in names(dir) {
        let bytes = std::fs::read(format!("{dir}/{n}")).unwrap();
        direct.push(json!([n, zune_direct(&bytes)]));
        if is_base(&n, &bytes) {
            bases.push(bytes);
        }
    }
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for i in 0..2000 {
        let b = rng.below(bases.len());
        let data = mutate(&mut rng, &bases[b]);
        direct.push(json!([format!("fuzz{i}"), zune_direct(&data)]));
    }
    std::fs::write(&a[2], serde_json::to_string(&direct).unwrap()).unwrap();
}
