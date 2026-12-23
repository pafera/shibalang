// `from_utf8_lossy` against rustc: one U+FFFD per maximal subpart.
fn show(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut hex = String::new();
    for byte in text.as_bytes() {
        hex.push_str(&format!("{:02x}", *byte));
    }
    println!("{} {}", text.len(), hex);
}

fn main() {
    show(&[]);
    show(b"plain ascii, longer than sixteen bytes so the word path runs");
    show("caf\u{e9} \u{65e5}\u{672c} \u{1f642}".as_bytes());
    // Lone and stray bytes.
    show(&[0x80]);
    show(&[0xbf, 0x41]);
    show(&[0xc0, 0xaf]);
    show(&[0xc1, 0xbf]);
    show(&[0xf5, 0x80, 0x80, 0x80]);
    show(&[0xff, 0xfe, 0x41]);
    // Truncated sequences, mid-text and at the end.
    show(&[0xc3]);
    show(&[0x41, 0xc3, 0x42]);
    show(&[0xe6, 0x97]);
    show(&[0xe6, 0x97, 0x41]);
    show(&[0xf0, 0x9f, 0x99]);
    show(&[0xf0, 0x9f, 0x99, 0x41]);
    show(&[0xf0, 0x9f]);
    show(&[0xf0]);
    // Overlongs.
    show(&[0xe0, 0x80, 0xaf]);
    show(&[0xe0, 0x9f, 0xbf]);
    show(&[0xf0, 0x80, 0x80, 0xaf]);
    show(&[0xf0, 0x8f, 0xbf, 0xbf]);
    // Surrogates, alone and paired.
    show(&[0xed, 0xa0, 0x80]);
    show(&[0xed, 0xbf, 0xbf]);
    show(&[0xed, 0xa0, 0xbd, 0xed, 0xb2, 0xa9]);
    show(&[0xed, 0x9f, 0xbf]);
    // Four-byte boundaries.
    show(&[0xf0, 0x90, 0x80, 0x80]);
    show(&[0xf4, 0x8f, 0xbf, 0xbf]);
    show(&[0xf4, 0x90, 0x80, 0x80]);
    show(&[0xf4, 0x8f, 0xbf]);
    show(&[0xf1, 0x80, 0x80, 0xc0]);
    // Invalid bytes inside long ASCII runs, either side of a 16-byte word.
    show(b"0123456789abcdef\xff0123456789abcdef\xe2\x82");
    show(b"0123456789abcde\xe2\x82\xac0123456789abcdef");
    show(b"\x80\x80\x80 trailing run of continuation bytes");
}
