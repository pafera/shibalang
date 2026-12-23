//! `gen_mutants <render.json> <seed> <n> <out.json>`: {"in":[...]} of mutated seed inputs (lossy UTF-8).
struct Xor(u64);
impl Xor {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn mutate(src: &str, rng: &mut Xor) -> Vec<u8> {
    let mut b: Vec<u8> = src.as_bytes().to_vec();
    let specials = "<>&/!-=\"'\r\n\0;#x ]\t".as_bytes();
    let tags = [
        "<table>", "<td colspan=0>", "<td colspan=99999999999999999999>", "<td rowspan=3>", "<td rowspan=2 colspan=2>", "<tr>", "</td>", "<ul>",
        "<ol start=-5>", "<li>", "<dl>", "<dt>", "<dd>", "<a href=x>", "<a name=n>", "</a>", "<img src=a>", "<img alt=\"\u{65e5}\u{672c}\">", "<svg>",
        "<title>", "<pre>", "<br>", "<sup>2</sup>", "<s>", "<h2>", "<blockquote>", "<em id=e>", "<template>", "<p id=p>", "\u{200b}", "\u{a0}", "\u{65e5}",
        "\u{301}", "\u{1f600}", "\u{fe0f}", "\u{200d}",
    ];
    let rounds = 1 + rng.below(4);
    for _ in 0..rounds {
        if b.is_empty() {
            b.push(specials[rng.below(specials.len())]);
            continue;
        }
        let at = rng.below(b.len());
        match rng.below(7) {
            0 => b[at] ^= 1 << rng.below(8),
            1 => b.truncate(at),
            2 => b.insert(at, specials[rng.below(specials.len())]),
            3 => {
                b.remove(at);
            }
            4 => {
                let end = (at + 1 + rng.below(16)).min(b.len());
                let piece: Vec<u8> = b[at..end].to_vec();
                for &item in &piece {
                    b.insert(at, item);
                }
            }
            5 => {
                let t = tags[rng.below(tags.len())].as_bytes();
                for &item in t.iter().rev() {
                    b.insert(at, item);
                }
            }
            _ => b[at] = specials[rng.below(specials.len())],
        }
    }
    b
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let fix: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&a[1]).unwrap()).unwrap();
    let mut seeds: Vec<String> = fix["full"].as_array().unwrap().iter().map(|c| c["in"].as_str().unwrap().to_string()).collect();
    for x in fix["soup_render"]["in"].as_array().unwrap() {
        seeds.push(x.as_str().unwrap().to_string());
    }
    let mut rng = Xor(a[2].parse().unwrap());
    let n: usize = a[3].parse().unwrap();
    let mut out = vec![];
    for _ in 0..n {
        let s = &seeds[rng.below(seeds.len())];
        out.push(String::from_utf8_lossy(&mutate(s, &mut rng)).into_owned());
    }
    std::fs::write(&a[4], serde_json::json!({ "in": out }).to_string()).unwrap();
}
