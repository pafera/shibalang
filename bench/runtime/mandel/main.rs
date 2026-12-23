fn main() {
    let width: i64 = 3500;
    let height: i64 = 3500;
    let mut inside: i64 = 0;
    for y in 0..height {
        for x in 0..width {
            let cr = (x as f64) / (width as f64) * 3.0 - 2.0;
            let ci = (y as f64) / (height as f64) * 2.0 - 1.0;
            let (mut zr, mut zi) = (0.0, 0.0);
            let mut steps = 0;
            while steps < 50 {
                let next_r = zr * zr - zi * zi + cr;
                let next_i = 2.0 * zr * zi + ci;
                zr = next_r;
                zi = next_i;
                if zr * zr + zi * zi > 4.0 {
                    break;
                }
                steps += 1;
            }
            if steps == 50 {
                inside += 1;
            }
        }
    }
    println!("inside {}", inside);
}
