use std::io::Read;

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut v: Vec<i64> = text
        .split_whitespace()
        .map(|w| w.parse().unwrap())
        .collect();
    let k = v.len() / 2;
    let (left, right) = v.split_at_mut(k);
    let mut lrefs: Vec<&mut i64> = left.iter_mut().collect();
    let mut rrefs: Vec<&mut i64> = right.iter_mut().collect();
    for i in 0..k {
        std::mem::swap(&mut *lrefs[i], &mut *rrefs[i]);
    }
    for r in lrefs.iter_mut() {
        **r += 100;
    }
    for r in rrefs.iter_mut() {
        **r *= 2;
    }
    println!("{v:?}");
    println!("sum={}", v.iter().sum::<i64>());
}
