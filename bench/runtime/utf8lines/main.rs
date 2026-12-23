fn main() {
    let mut chunk: Vec<u8> = Vec::new();
    while chunk.len() < 10485760 {
        chunk.extend_from_slice("y\n".as_bytes());
    }
    let mut total: usize = 0;
    for _round in 0..10 {
        let mut at = 0;
        while at < chunk.len() {
            total += String::from_utf8_lossy(&chunk[at..at + 2]).into_owned().len();
            at += 2;
        }
    }
    println!("bytes {total}");
}
