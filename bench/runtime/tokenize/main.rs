fn main() {
    let mut text = String::new();
    let mut seed: i64 = 7;
    for _ in 0..20000000 {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        let length = (seed / 65536) % 8;
        for j in 0..length {
            let letter = (seed / (j + 1)) % 26;
            text.push((b'a' + (letter % 6) as u8) as char);
        }
        text.push(' ');
    }
    let (mut words, mut letters, mut longest) = (0, 0, 0);
    for word in text.split_whitespace() {
        words += 1;
        letters += word.len();
        if word.len() > longest {
            longest = word.len();
        }
    }
    println!("words {} letters {} longest {}", words, letters, longest);
}
