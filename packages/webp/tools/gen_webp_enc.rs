// Goldens from webp 0.3.1 (libwebp 1.3.1). Scratch crate pins webp =0.3.1, sha2 =0.10.9,
// serde_json, base64 =0.22.1. Run: cargo run --release --offline --bin gen_webp_enc \
//   <read_image golden requests.json> > fixtures/webp_enc.json
use sha2::{Digest, Sha256};
use serde_json::json;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

// kind: solid (128,128,128,255), solid_alpha (128,128,128,128), gradient, gradient_alpha,
// noise, noise_alpha. noise bytes = Lcg(seed).next() & 255, in order; alpha noise is opaque
// except every 3rd pixel... no: all four channels noise for noise_alpha.
fn rgba(kind: &str, w: u32, h: u32, seed: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    let mut r = Lcg(seed);
    let (dx, dy, ds) = ((w - 1).max(1), (h - 1).max(1), (w + h - 2).max(1));
    for y in 0..h {
        for x in 0..w {
            let a = match (x / 8 + y / 8) % 3 { 0 => 0u8, 1 => 128, _ => 255 };
            let px = match kind {
                "solid" => [128, 128, 128, 255],
                "solid_alpha" => [128, 128, 128, 128],
                "gradient" => [(x * 255 / dx) as u8, (y * 255 / dy) as u8, ((x + y) * 255 / ds) as u8, 255],
                "gradient_alpha" => [(x * 255 / dx) as u8, (y * 255 / dy) as u8, ((x + y) * 255 / ds) as u8, a],
                "noise" => { let b = [r.next() as u8, r.next() as u8, r.next() as u8]; [b[0], b[1], b[2], 255] }
                "noise_alpha" => [r.next() as u8, r.next() as u8, r.next() as u8, r.next() as u8],
                _ => panic!(),
            };
            v.extend_from_slice(&px);
        }
    }
    v
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

fn main() {
    let mut cases = Vec::new();
    let mut add = |kind: &str, w: u32, h: u32, q: f32, tag: &str| {
        let seed = 0x5EED ^ (w as u64 * 31 + h as u64);
        let px = rgba(kind, w, h, seed);
        let out = webp::Encoder::from_rgba(&px, w, h).encode(q);
        let mut c = json!({"case": format!("{kind}_{w}x{h}_q{q}{tag}"), "kind": kind, "w": w, "h": h,
            "seed": seed, "q": q, "len": out.len(), "sha256": hex(&Sha256::digest(&*out))});
        if out.len() < 4096 { c["hex"] = json!(hex(&out)); }
        cases.push(c);
    };
    add("solid", 1, 1, 80.0, "");
    add("noise_alpha", 1, 1, 80.0, "");
    add("gradient", 2, 3, 80.0, "");
    for k in ["solid", "gradient", "noise", "gradient_alpha", "noise_alpha"] {
        add(k, 16, 16, 80.0, "");
    }
    for k in ["solid", "solid_alpha", "gradient", "noise", "gradient_alpha", "noise_alpha"] {
        add(k, 64, 64, 80.0, "");
    }
    add("solid_alpha", 1568, 784, 80.0, "");
    add("gradient", 1568, 784, 80.0, "");
    add("gradient", 1000, 1, 80.0, "");
    add("gradient_alpha", 1, 1000, 80.0, "");
    add("noise", 512, 512, 80.0, "");
    for q in [0.0, 50.0, 100.0] {
        add("gradient", 64, 64, q, "");
        add("noise_alpha", 64, 64, q, "");
        add("gradient_alpha", 16, 16, q, "");
    }
    // end-to-end: read_image golden request carries the data URL for shot.png (2000x1000
    // solid 128,128,128,128 -> triangle resize -> 1568x784 solid, as probed).
    let req = std::fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    let key = "data:image/webp;base64,";
    let s = req.find(key).unwrap() + key.len();
    let e = s + req[s..].find('"').unwrap();
    let golden = req[s..e].trim_end_matches('\\');
    let px = rgba("solid_alpha", 1568, 784, 0);
    let out = webp::Encoder::from_rgba(&px, 1568, 784).encode(80.0);
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&*out);
    assert_eq!(b64, golden, "e2e golden differs");
    let sol = cases.iter().find(|c| c["case"] == "solid_alpha_1568x784_q80").unwrap();
    assert_eq!(sol["sha256"], json!(hex(&Sha256::digest(&*out))));
    println!("{}", serde_json::to_string_pretty(&json!({"libwebp": "1.3.1", "webp": "0.3.1",
        "e2e_golden_base64": golden, "cases": cases})).unwrap());
}
