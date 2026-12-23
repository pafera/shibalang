Here is the program.

```rust
const TABLE: [(u32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

fn to_roman(mut n: u32) -> String {
    let mut out = String::new();
    for (value, symbol) in TABLE {
        while n >= value {
            out.push_str(symbol);
            n -= value;
        }
    }
    out
}

fn digit(c: char) -> u32 {
    match c {
        'I' => 1,
        'V' => 5,
        'X' => 10,
        'L' => 50,
        'C' => 100,
        'D' => 500,
        'M' => 1000,
        _ => panic!("bad numeral {c}"),
    }
}

fn from_roman(text: &str) -> u32 {
    let values: Vec<u32> = text.chars().map(digit).collect();
    let mut total = 0;
    for i in 0..values.len() {
        if i + 1 < values.len() && values[i] < values[i + 1] {
            total -= values[i] as i64;
        } else {
            total += values[i] as i64;
        }
    }
    total as u32
}

fn main() {
    for arg in std::env::args().skip(1) {
        let n: u32 = arg.parse().unwrap();
        let roman = to_roman(n);
        println!("{n} {roman} {}", from_roman(&roman));
    }
}
```
