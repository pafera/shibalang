// str::parse::<f64>/<f32> is correctly rounded; 700 generated strings
// (long mantissas, exponents at the limits, halfway digits) and rejected forms.
fn main() {
    let mut s: u64 = 88172645463325252;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let mut h64: u64 = 0;
    let mut h32: u64 = 0;
    let mut errs = 0;
    let mut texts: Vec<String> = Vec::new();
    for k in 0..700u64 {
        let digits = 1 + next() % 40;
        let mut m = String::new();
        for _ in 0..digits {
            m.push((b'0' + (next() % 10) as u8) as char);
        }
        let exp = (next() % 700) as i64 - 380;
        let point = (next() % (digits + 1)) as usize;
        let text = match k % 7 {
            0 => format!("{}e{}", m, exp),
            1 => format!("{}.{}e{}", &m[..point], &m[point..], exp),
            2 => format!("0.{}", m),
            3 => format!("{}{}", m, "0".repeat((next() % 30) as usize)),
            4 => format!("{}.{}E-{}", &m[..point], &m[point..], next() % 340),
            5 => format!("{}e+{}", m, next() % 320),
            _ => format!("{}5e{}", m, exp),
        };
        texts.push(text);
    }
    for t in ["", "+", ".", "e5", "1e", "1_0", "0x1", " 1", "1 ", "nan(1)", "infx", "1.5f32", "inf", "-Infinity", "+NaN", "-.5e1", "5.e1"] {
        texts.push(t.to_string());
    }
    for t in &texts {
        match t.parse::<f64>() {
            Ok(v) => h64 = h64.rotate_left(5) ^ if v.is_nan() { 1 } else { v.to_bits() },
            Err(_) => errs += 1,
        }
        match t.parse::<f32>() {
            Ok(v) => h32 = h32.rotate_left(5) ^ if v.is_nan() { 1 } else { v.to_bits() as u64 },
            Err(_) => errs += 1,
        }
    }
    println!("{} {:016x} {:016x} {}", texts.len(), h64, h32, errs);
    println!("{:?} {:?}", "1.6e-06".parse::<f64>().unwrap(), "1.00000005960464477539062500001".parse::<f32>().unwrap());
}
