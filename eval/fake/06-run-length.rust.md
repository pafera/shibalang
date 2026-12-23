Here it is in a fence.

```rust
use std::io::BufRead;

fn encode(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let mut n = 1;
        while chars.peek() == Some(&c) {
            chars.next();
            n += 1;
        }
        out.push_str(&n.to_string());
        out.push(c);
    }
    out
}

fn decode(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for c in text.chars() {
        match c.to_digit(10) {
            Some(d) => count = count * 10 + d as usize,
            None => {
                for _ in 0..count {
                    out.push(c);
                }
                count = 0;
            }
        }
    }
    out
}

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let (command, payload) = line.split_once(' ').unwrap();
        match command {
            "encode" => println!("{}", encode(payload)),
            "decode" => println!("{}", decode(payload)),
            _ => panic!("unknown command {command}"),
        }
    }
}
```
