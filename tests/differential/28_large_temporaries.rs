fn build(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    for i in 0..n {
        v[i] = (i % 251) as u8;
    }
    v
}
fn digest(v: &[u8]) -> u64 {
    let mut h = 1469598103934665603u64;
    for &b in v {
        h = (h ^ b as u64).wrapping_mul(1099511628211);
    }
    h
}
fn main() {
    let mut total = 0u64;
    for i in 0..40 {
        total = total.wrapping_add(digest(&build(1 << 20)) ^ i);
    }
    println!("{}", total);
    let mut s = 0usize;
    for i in 0..30 {
        s += build(2_000_000 + i).len();
        s += String::from_utf8(vec![b'x'; 1_500_000]).unwrap().len();
        s += vec![1u64; 200_000].iter().sum::<u64>() as usize;
    }
    println!("{}", s);
    let big: Vec<Vec<u8>> = (0..8).map(|i| build(1_100_000 + i)).collect();
    println!("{}", big.iter().map(|v| v.len()).sum::<usize>());
}
