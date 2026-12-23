fn main() {
    let line = "the quick brown fox jumps over the lazy dog: café ünïcödé 日本語 🙂 0123456789\n";
    let mut chunk: Vec<u8> = Vec::new();
    while chunk.len() < 10485760 {
        chunk.extend_from_slice(line.as_bytes());
    }
    let mut total: usize = 0;
    let mut check: u64 = 0;
    for round in 0..10 {
        let text = String::from_utf8_lossy(&chunk).into_owned();
        total += text.len();
        check += text.as_bytes()[text.len() - 1 - round] as u64;
    }
    println!("bytes {total} check {check}");
}
