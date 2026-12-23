//! Release decode time of `image::load_from_memory` on each argument, best of 20.
use std::time::Instant;
fn main() {
    for p in std::env::args().skip(1) {
        let b = std::fs::read(&p).unwrap();
        let mut best = f64::MAX;
        let mut first = 0.0;
        for i in 0..20 {
            let t = Instant::now();
            let im = image::load_from_memory(&b).unwrap();
            let e = t.elapsed().as_secs_f64();
            std::hint::black_box(&im);
            if i == 0 { first = e; }
            best = best.min(e);
        }
        println!("{p}: best {:.2} ms, first {:.2} ms", best * 1e3, first * 1e3);
    }
}
