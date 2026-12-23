use std::time::Instant;
fn main() {
    for p in std::env::args().skip(1) {
        let b = std::fs::read(&p).unwrap();
        let mut best = 1e9f64;
        let mut first = 0.0;
        for i in 0..7 {
            let t = Instant::now();
            let im = image::load_from_memory(&b).unwrap();
            let s = t.elapsed().as_secs_f64();
            if i == 0 { first = s; }
            best = best.min(s);
            drop(im);
        }
        println!("{p}: best {:.4} s first {:.4} s", best, first);
    }
}
