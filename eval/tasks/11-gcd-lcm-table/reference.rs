fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

fn table(name: &str, values: &[u64], cell: impl Fn(u64, u64) -> u64) {
    println!("{name}");
    for &x in values {
        let mut line = String::new();
        for &y in values {
            line.push_str(&format!("{:>9}", cell(x, y)));
        }
        println!("{line}");
    }
}

fn main() {
    let values: Vec<u64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().unwrap())
        .collect();
    table("gcd", &values, gcd);
    table("lcm", &values, |x, y| x / gcd(x, y) * y);
}
