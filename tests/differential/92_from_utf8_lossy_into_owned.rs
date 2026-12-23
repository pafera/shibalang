fn main() {
    let s = String::from_utf8_lossy(b"caf\xc3\xa9 \xff!").into_owned();
    println!("{} {}", s, s.len());
    let t = String::from_utf8_lossy(&[104, 105]).into_owned().len();
    println!("{}", t);
}
