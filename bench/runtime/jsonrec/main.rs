fn main() {
    let mut text = String::new();
    for i in 0..3000000 {
        text.push_str("{\"id\":");
        text.push_str(&i.to_string());
        text.push_str(",\"score\":");
        text.push_str(&((i * 7) % 100).to_string());
        text.push_str("}\n");
    }
    let (mut records, mut digits) = (0, 0);
    for byte in text.bytes() {
        if byte == b'\n' {
            records += 1;
        }
        if byte.is_ascii_digit() {
            digits += 1;
        }
    }
    println!("len {} records {} digits {}", text.len(), records, digits);
}
