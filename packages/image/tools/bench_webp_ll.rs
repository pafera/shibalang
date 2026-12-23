//! Release decode time of the lossless WebP bench inputs through `image::load_from_memory`.
//! `cargo run --release --offline --bin bench_webp_ll -- <inputs dir> [names..]`
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("inputs dir");
    let mut names: Vec<String> = args.collect();
    if names.is_empty() {
        names = ["bench_ll_ui_1568x784.webp", "ll_photo_200x150_m6.webp", "ll_ui_400x300.webp"].iter().map(|s| s.to_string()).collect();
    }
    for name in names {
        let bytes = std::fs::read(format!("{dir}/{name}")).unwrap();
        let mut best = f64::MAX;
        let mut first = 0.0;
        for i in 0..15 {
            let t = Instant::now();
            let img = image::load_from_memory(&bytes).unwrap();
            let s = t.elapsed().as_secs_f64();
            std::hint::black_box(&img);
            if i == 0 {
                first = s;
            }
            best = best.min(s);
        }
        println!("{name}: best {:.2} ms, first {:.2} ms", best * 1e3, first * 1e3);
    }
}
