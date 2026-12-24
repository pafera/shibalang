# rs_getrandom

Random bytes from the operating system, with the API of the Rust crate `getrandom`,
for programs made by `shibac import`. In a new program, use `std::random`.

```shiba
fn main() {
    let mut key = [0u8; 32]
    rs_getrandom::fill(&mut key).unwrap()
    println("{}", rs_getrandom::u64().unwrap())
}
```

Differences from Rust: when the system's source fails the program panics, so no call
returns an error.
