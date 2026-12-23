Here is the program.

```rust
fn main() {
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let mut fibs: Vec<u64> = vec![0, 1];
    let first = &fibs[0];
    while fibs.len() < n {
        let k = fibs.len();
        fibs.push(fibs[k - 1] + fibs[k - 2]);
    }
    println!("0 {first}");
    for (k, f) in fibs.iter().enumerate().take(n).skip(1) {
        println!("{k} {f}");
    }
}
```
