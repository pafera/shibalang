// The rustc side of `std/tests/float_parse`: one line per input line of
// `inputs.txt`: `f64 bits or E|f32 bits or E`. `expected.txt` is its output;
//   rustc -O oracle.rs -o /tmp/fp_oracle && /tmp/fp_oracle < inputs.txt > expected.txt
use std::io::Read;

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    for line in text.lines() {
        let a = match line.parse::<f64>() {
            Ok(v) => format!("{:016x}", if v.is_nan() { 0x7ff8000000000000 } else { v.to_bits() }),
            Err(_) => "E".to_string(),
        };
        let b = match line.parse::<f32>() {
            Ok(v) => format!("{:08x}", if v.is_nan() { 0x7fc00000 } else { v.to_bits() }),
            Err(_) => "E".to_string(),
        };
        println!("{}|{}", a, b);
    }
}
