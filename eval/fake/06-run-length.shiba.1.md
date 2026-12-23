Here is the program.

```shiba
use std::io

fn encode(text: &str) -> String {
    let mut out = String::new()
    let chars: Vec<char> = text.chars().collect()
    let mut i = 0
    while i < chars.len() {
        let c = chars[i]
        let mut n = 1
        while i + n < chars.len() && chars[i + n] == c {
            n += 1
        }
        out.push(c)
        out.push_str(format("{}", n).as_str())
        i += n
    }
    return out
}

fn decode(text: &str) -> String {
    let mut out = String::new()
    let mut count: usize = 0
    for c in text.chars() {
        match c.to_digit(10) {
            Some(d) => {
                count = count * 10 + d as usize
            }
            None => {
                for _ in 0..count {
                    out.push(c)
                }
                count = 0
            }
        }
    }
    return out
}

fn main() {
    for line in io::stdin().lines() {
        let text = line.unwrap()
        let (command, payload) = text.split_once(" ").unwrap()
        if command == "encode" {
            println("{}", encode(payload))
        } else {
            println("{}", decode(payload))
        }
    }
    return
}
```
