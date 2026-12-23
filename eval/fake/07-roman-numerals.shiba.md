Here is the program.

```shiba
use std::env

fn to_roman(number: u32) -> String {
    let table: [(u32, &str); 13] = [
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
    ]
    let mut n = number
    let mut out = String::new()
    for pair in table.iter() {
        while n >= pair.0 {
            out.push_str(pair.1)
            n -= pair.0
        }
    }
    return out
}

fn digit(c: char) -> i64 {
    match c {
        'I' => {
            return 1
        }
        'V' => {
            return 5
        }
        'X' => {
            return 10
        }
        'L' => {
            return 50
        }
        'C' => {
            return 100
        }
        'D' => {
            return 500
        }
        'M' => {
            return 1000
        }
        _ => {
            panic("bad numeral")
        }
    }
}

fn from_roman(text: &str) -> i64 {
    let values: Vec<i64> = text.chars().map(digit).collect()
    let mut total = 0
    for i in 0..values.len() {
        if i + 1 < values.len() && values[i] < values[i + 1] {
            total -= values[i]
        } else {
            total += values[i]
        }
    }
    return total
}

fn main() {
    let args = env::args()
    for i in 1..args.len() {
        let n = args[i].parse::<u32>().unwrap()
        let roman = to_roman(n)
        println("{} {}", n, roman)
    }
    return
}
```
