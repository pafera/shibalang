use std::time::{SystemTime, UNIX_EPOCH};

fn pi(s: &str) -> Result<i32, std::num::ParseIntError> {
    s.trim().parse::<i32>()
}

fn pf(s: &str) -> Result<f64, std::num::ParseFloatError> {
    s.trim().parse::<f64>()
}

fn main() {
    let now = SystemTime::now();
    println!("{}", UNIX_EPOCH <= now);
    println!("{}", SystemTime::UNIX_EPOCH == UNIX_EPOCH);
    println!("{}", now.duration_since(UNIX_EPOCH).unwrap().as_secs() > 1_700_000_000);
    println!("{:?} {:?}", pi("42"), pi("x").is_err());
    println!("{:?} {:?}", pf("2.5"), pf("y").is_err());
    println!("{}", pi("").unwrap_err());
}
