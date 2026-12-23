//! Release decode time of the 1568x784 WebP inputs through `image::load_from_memory`.
//! `cargo run --release --offline --bin bench_webp -- <inputs dir>`
use std::time::Instant;

fn main() {
    let dir = std::env::args().nth(1).expect("inputs dir");
    for name in ["photo_1568x784_q80.webp", "photo_hi_1568x784_q85.webp"] {
        let bytes = std::fs::read(format!("{dir}/{name}")).unwrap();
        let mut best = f64::MAX;
        let mut first = 0.0;
        for i in 0..15 {
            let t = Instant::now();
            let img = image::load_from_memory(&bytes).unwrap();
            let s = t.elapsed().as_secs_f64();
            assert_eq!(img.width(), 1568);
            if i == 0 {
                first = s;
            }
            best = best.min(s);
        }
        println!("{name}: best {:.1} ms, first {:.1} ms", best * 1e3, first * 1e3);
    }
}
