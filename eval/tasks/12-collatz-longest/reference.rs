fn chain(start: u64) -> (u64, u64) {
    let mut n = start;
    let mut length = 1;
    let mut peak = n;
    while n != 1 {
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        length += 1;
        peak = peak.max(n);
    }
    (length, peak)
}

fn main() {
    let limit: u64 = std::env::args().nth(1).unwrap().parse().unwrap();
    let mut best = (1, 1, 1);
    for s in 1..=limit {
        let (length, peak) = chain(s);
        if length > best.1 {
            best = (s, length, peak);
        }
    }
    println!("start {}", best.0);
    println!("length {}", best.1);
    println!("peak {}", best.2);
}
