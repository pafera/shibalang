//! Goldens from the real `unicode-width` 0.2.0 (cjk). Bin `gen_width` of a scratch crate with
//! `unicode-width = "=0.2.0"`, `serde_json`; `cargo run --release --offline --bin gen_width -- OUT_DIR
//! EMOJI_TEST_TXT` writes `char_width.json` and `str_width.json` (the crate's `tests/emoji-test.txt`).
use serde_json::{json, Value};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn w(c: char) -> (u32, u32) {
    (c.width().map_or(255, |x| x as u32), c.width_cjk().map_or(255, |x| x as u32))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = &args[1];
    // Every scalar value, run-length coded.
    let mut runs: Vec<Value> = Vec::new();
    let mut cur: Option<(u32, u32, (u32, u32))> = None;
    for cp in 0..=0x10FFFFu32 {
        let Some(c) = char::from_u32(cp) else { continue };
        let k = w(c);
        match cur {
            Some((s, e, kk)) if kk == k && e + 1 == cp => cur = Some((s, cp, kk)),
            Some((s, e, kk)) => {
                runs.push(json!([s, e, kk.0, kk.1]));
                cur = Some((cp, cp, k));
                let _ = (s, e);
            }
            None => cur = Some((cp, cp, k)),
        }
    }
    let (s, e, kk) = cur.unwrap();
    runs.push(json!([s, e, kk.0, kk.1]));
    std::fs::write(format!("{out}/char_width.json"), serde_json::to_string(&runs).unwrap()).unwrap();

    let mut strs: Vec<String> = Vec::new();
    // Curated.
    let curated = [
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}", "\u{1F1FA}\u{1F1F8}", "\u{1F1FA}\u{1F1F8}\u{1F1EC}\u{1F1E7}\u{1F1E9}",
        "#\u{FE0F}\u{20E3}", "*\u{FE0F}\u{20E3}", "1\u{FE0F}\u{20E3}", "\u{1F44D}\u{1F3FD}", "\u{1F9D1}\u{1F3FF}\u{200D}\u{1F9B0}",
        "\u{2764}\u{FE0F}", "\u{2764}\u{FE0E}", "\u{2648}\u{FE0E}", "\u{2648}\u{FE0F}", "\u{1F21A}\u{FE0E}",
        "\u{0644}\u{0627}", "\u{0644}\u{064B}\u{0627}", "\u{0644}\u{0644}\u{0627}", "\u{A4F8}\u{A4FC}", "\u{A4FC}\u{A4F8}",
        "\u{0301}", "a\u{0301}", "\u{0301}a", "\r\n", "\n\r", "\r\r\n", "a\r\nb", "\t", "\u{7F}", "\u{85}", "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}",
        "<\u{338}", "=\u{338}\u{0627}", "\u{17D2}\u{1780}", "\u{2D4F}\u{2D7F}\u{2D3E}", "\u{10C32}\u{200D}\u{10C03}",
        "\u{1A15}\u{1A17}\u{200D}\u{1A10}", "\u{05D0}\u{200D}\u{05DC}", "", " ", "\u{FFFD}", "\u{10FFFF}", "\u{E0100}", "\u{1F6F3}\u{FE0F}",
    ];
    strs.extend(curated.iter().map(|s| s.to_string()));
    // Sweep the emoji-relevant ranges with VS16, VS15, a skin tone, a ZWJ pair.
    let mut sweep: Vec<u32> = vec![0x23, 0x2A, 0xA9, 0xAE];
    sweep.extend(0x30..=0x39);
    sweep.extend(0x203C..=0x3300);
    sweep.extend(0x1F000..=0x1FAFF);
    for cp in sweep {
        let Some(c) = char::from_u32(cp) else { continue };
        strs.push(format!("{c}\u{FE0F}"));
        strs.push(format!("{c}\u{FE0E}"));
        strs.push(format!("{c}\u{1F3FB}"));
        if cp % 7 == 0 {
            strs.push(format!("{c}\u{200D}{c}"));
        }
    }
    // The crate's emoji-test.txt (fully-qualified and component sequences).
    for line in std::fs::read_to_string(&args[2]).unwrap().lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cps, status) = line.split_once(';').unwrap();
        let status = status.trim();
        if status.starts_with("fully-qualified") || status.starts_with("component") {
            strs.push(cps.trim().split(' ').map(|s| char::from_u32(u32::from_str_radix(s, 16).unwrap()).unwrap()).collect());
        }
    }
    // 20,000 random strings from a weighted pool.
    let pool: Vec<char> = [
        0x20u32, 0x41, 0x7A, 0x0A, 0x0D, 0x09, 0x00, 0x7F, 0x85, 0xA0, 0xAD, 0xB7, 0x0301, 0x0338, 0x0387, 0x200D, 0x200B, 0xFE0E, 0xFE0F,
        0x20E3, 0x23, 0x2A, 0x31, 0x3C, 0x3D, 0x3E, 0x1F1E6, 0x1F1FA, 0x1F1F8, 0x1F3FB, 0x1F3FF, 0x1F3F4, 0xE0061, 0xE0030, 0xE007F,
        0x1F468, 0x1F469, 0x1F466, 0x1F4A9, 0x1F600, 0x2764, 0x2648, 0x1F21A, 0x1F6F3, 0x2640, 0x2642, 0x2B50, 0x231A, 0x24C2, 0x2122,
        0x0644, 0x06B8, 0x0623, 0x0627, 0x065F, 0x0605, 0x0890, 0x05D0, 0x05DC, 0x1A10, 0x1A15, 0x1A17, 0x2D31, 0x2D4F, 0x2D7F, 0x2D3E,
        0xA4F8, 0xA4FB, 0xA4FC, 0xA4FD, 0x10C03, 0x10C32, 0x1780, 0x1784, 0x17D2, 0x17A4, 0x17D8, 0x17B5, 0x34F, 0x180B, 0xE0100,
        0x4E2D, 0x6587, 0x3042, 0xAC00, 0x1100, 0x1160, 0x11A8, 0xFF21, 0xFF76, 0x2081, 0x00A1, 0x2500, 0xA8FA, 0x0CC0, 0x1B3B, 0x3000,
    ]
    .iter()
    .map(|&u| char::from_u32(u).unwrap())
    .collect();
    let mut rng = Lcg(0x9E3779B97F4A7C15);
    for _ in 0..20000 {
        let len = rng.below(13);
        let mut s = String::new();
        for _ in 0..len {
            match rng.below(10) {
                0 => loop {
                    let cp = rng.below(0x110000) as u32;
                    if let Some(c) = char::from_u32(cp) {
                        s.push(c);
                        break;
                    }
                },
                1 => s.push(char::from_u32(0x61 + rng.below(26) as u32).unwrap()),
                2 => s.push(char::from_u32(0x4E00 + rng.below(0x5000) as u32).unwrap()),
                _ => s.push(pool[rng.below(pool.len())]),
            }
        }
        strs.push(s);
    }
    let rows: Vec<Value> = strs.iter().map(|s| json!({"s": s, "w": s.width(), "w_cjk": s.width_cjk()})).collect();
    std::fs::write(format!("{out}/str_width.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    eprintln!("{} runs, {} strings", runs.len(), rows.len());
}
