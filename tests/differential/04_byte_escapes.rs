fn main() {
    let b = b"\x8b";
    println!("{}", b.len());
    println!("{:?}", b);
    let c = b"a\n\t\r\\\"\0\x7f\xff";
    println!("{:?}", c);
    println!("{}", c.len());
    println!("{}", b'\x8b');
    println!("{}", b'\n' as u32 + b'\'' as u32);
    let s = "tab\there \"q\" \\ \u{e9} \u{1F600} \x41";
    println!("{}", s);
    println!("{}", s.len());
    println!("{}", s.chars().count());
    println!("{:?}", s);
    println!("{:?}", "\u{7f}\u{0}\r");
    println!("{:?}", 'a');
    println!("{:?}", '\'');
    println!("{:?}", '\n');
    println!("{:?}", '\u{e9}');
    let r = r"raw\n\x41";
    println!("{} {}", r, r.len());
    let r2 = r#"he said "hi""#;
    println!("{}", r2);
    let m = "line one \
             continued";
    println!("{}", m);
    println!("{:?}", "é".as_bytes());
    println!("{:?}", "😀".bytes().collect::<Vec<u8>>());
    println!("{}", '😀' as u32);
    println!("{:?}", b"abc".to_vec());
    println!("{:?}", &b"hello"[1..3]);
}
