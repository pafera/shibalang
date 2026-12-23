use std::io::{self, BufRead};

fn main() {
    let mut n: usize = 0;
    for line in io::stdin().lock().lines() {
        n = line.unwrap().trim().parse::<usize>().unwrap();
    }
    let words = (n / 64) + 1;
    let mut bits: Vec<u64> = vec![0; words];
    let mut primes: i64 = 0;
    let mut sum: i64 = 0;
    for p in 2..n {
        if bits[p / 64] & (1u64 << (p % 64)) != 0 {
            continue;
        }
        primes += 1;
        sum += p as i64;
        let mut m = p;
        while m < n {
            bits[m / 64] |= 1u64 << (m % 64);
            m += p;
        }
    }
    println!("primes {} sum {}", primes, sum);
}
