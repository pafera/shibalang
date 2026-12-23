Fixed.

```rust
fn main() {
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let mut a: u64 = 0;
    let mut b: u64 = 1;
    for k in 0..n {
        println!("{k} {a}");
        let next = b;
        if k + 2 < n {
            b += a;
        }
        a = next;
    }
}
```
