//! Text goldens from html2text 0.16.7 `from_read` (stdout = fixtures/text.json).
//! `gen_text <render.json> <fixtures/bench dir>`: results at widths 100, 40, 10, 3, 1, 0 for every
//! input of render.json (full cases keep the text, the others a hash), plus 50 synthetic
//! pages (seed 0x5EED) at width 100.
//! `gen_text corpus <dir>`: 2,000 rustdoc pages (seed 0x5EED) -> <dir>/index.tsv (path, hash) at 100.
//! `gen_text time <bench dir>`: timings (bench pages x100, synthetic pages, the 2 MiB nested-table page).
//! `gen_text show <file> <width>`: the result.
//! `gen_text fresh-text <in.json> <out.json>`: {"in":[...]} (e.g. from `gen_render_tree fresh`) -> {"in","h"}.
use gen::*;
use std::time::Instant;

const WIDTHS: [usize; 6] = [100, 40, 10, 3, 1, 0];

/// "T" + text, "E" + the error's Display, or "P" when the crate panics.
fn res(b: &[u8], w: usize) -> String {
    match std::panic::catch_unwind(|| html2text::from_read(b, w)) {
        Ok(Ok(s)) => format!("T{s}"),
        Ok(Err(e)) => format!("E{e}"),
        Err(_) => "P".to_string(),
    }
}

const WORDS: [&str; 26] = [
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa", "lambda", "mu", "nu", "xi",
    "omicron", "pi", "rho", "sigma", "tau", "upsilon", "phi", "chi", "psi", "omega", "caf\u{e9}", "\u{65e5}\u{672c}\u{8a9e}",
];

fn words(rng: &mut Lcg, n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(WORDS[rng.below(WORDS.len())]);
    }
    s
}

fn page(rng: &mut Lcg, target: usize) -> String {
    let mut s = String::from("<!DOCTYPE html><html><head><title>");
    s.push_str(&words(rng, 3));
    s.push_str("</title><style>x{}</style></head><body><ul>");
    for i in 0..12 {
        let w = words(rng, 2);
        s.push_str(&format!("<li><a href=\"/p/{i}\">{w}</a></li>"));
    }
    s.push_str("</ul>");
    while s.len() < target {
        match rng.below(5) {
            0 => {
                let l = 1 + rng.below(4);
                let w = words(rng, 3);
                s.push_str(&format!("<h{l}>{w}</h{l}>"));
            }
            1 => {
                s.push_str("<p>");
                let n = 20 + rng.below(41);
                for i in 0..n {
                    if i > 0 {
                        s.push(' ');
                    }
                    let w = words(rng, 1);
                    if i % 8 == 7 {
                        match rng.below(4) {
                            0 => s.push_str(&format!("<a href=\"/x/{i}\">{w}</a>")),
                            1 => s.push_str(&format!("<code>{w}</code>")),
                            2 => s.push_str(&format!("<em>{w}</em>")),
                            _ => s.push_str(&format!("<strong>{w}</strong>")),
                        }
                    } else {
                        s.push_str(&w);
                    }
                }
                s.push_str("</p>");
            }
            2 => {
                s.push_str("<table>");
                let rows = 2 + rng.below(6);
                let cols = 2 + rng.below(4);
                for _ in 0..rows {
                    s.push_str("<tr>");
                    for _ in 0..cols {
                        let n = 1 + rng.below(8);
                        s.push_str("<td>");
                        s.push_str(&words(rng, n));
                        s.push_str("</td>");
                    }
                    s.push_str("</tr>");
                }
                s.push_str("</table>");
            }
            3 => {
                s.push_str("<pre><code>");
                for k in 0..4 {
                    let w = words(rng, 4);
                    s.push_str(&format!("{}{w}\n", " ".repeat(4 * (k % 3))));
                }
                s.push_str("</code></pre>");
            }
            _ => {
                let tag = if rng.below(2) == 0 { "ul" } else { "ol" };
                s.push_str(&format!("<{tag}>"));
                let n = 3 + rng.below(5);
                for _ in 0..n {
                    let k = 1 + rng.below(10);
                    let w = words(rng, k);
                    s.push_str(&format!("<li>{w}</li>"));
                }
                s.push_str(&format!("</{tag}>"));
            }
        }
    }
    s.push_str("</body></html>");
    s
}

fn pages() -> Vec<String> {
    let mut rng = Lcg(0x5EED);
    let mut v = vec![];
    for _ in 0..50 {
        let target = 20_000 + rng.below(180_001);
        v.push(page(&mut rng, target));
    }
    v
}

/// Tables nested 50 deep, `rows` filler rows per level, about 2 MiB.
fn worst_page() -> String {
    let rows = 700;
    let mut s = String::new();
    for _ in 0..50 {
        s.push_str("<table>");
        for r in 0..rows {
            s.push_str(&format!("<tr><td>row {r} alpha beta</td><td>gamma delta</td></tr>"));
        }
        s.push_str("<tr><td>");
    }
    s.push_str("end");
    for _ in 0..50 {
        s.push_str("</td></tr></table>");
    }
    s
}

fn hash_all(b: &[u8]) -> String {
    let mut all = String::new();
    for w in WIDTHS {
        let r = res(b, w);
        if r == "P" {
            return "P".to_string();
        }
        all.push_str(&format!("{}:{}\u{1}", r.len(), r));
    }
    fnv(&all)
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
    let mut ents: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    ents.sort();
    for p in ents {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().map_or(false, |e| e == "html") {
            out.push(p.to_string_lossy().into_owned());
        }
    }
}

fn corpus(outdir: &str) {
    let root = concat!(env!("HOME"), "/.rustup/toolchains/stable-aarch64-apple-darwin/share/doc/rust/html");
    let mut all = vec![];
    walk(std::path::Path::new(root), &mut all);
    let mut rng = Lcg(0x5EED);
    let mut idx = String::new();
    let n = all.len();
    let t0 = Instant::now();
    let mut bytes_total = 0usize;
    for i in 0..2000 {
        let j = i + rng.below(n - i);
        all.swap(i, j);
        let bytes = std::fs::read(&all[i]).unwrap();
        bytes_total += bytes.len();
        idx.push_str(&format!("{}\t{}\n", all[i], fnv(&res(&bytes, 100))));
    }
    std::fs::write(format!("{outdir}/index.tsv"), idx).unwrap();
    eprintln!("{} files, 2000 sampled, {} bytes, {:?}", n, bytes_total, t0.elapsed());
}

fn best(mut f: impl FnMut()) -> f64 {
    let mut b = 1e9f64;
    for _ in 0..3 {
        let t0 = Instant::now();
        f();
        b = b.min(t0.elapsed().as_secs_f64());
    }
    b
}

fn time_it(name: &str, bytes: &[u8], reps: usize) {
    let el = best(|| {
        for _ in 0..reps {
            let _ = html2text::from_read(bytes, 100);
        }
    });
    let mb = (bytes.len() * reps) as f64 / 1e6;
    println!("{name}: best of 3 {:.3} s for {:.2} MB = {:.1} MB/s", el, mb, mb / el);
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "corpus" {
        return corpus(&args[2]);
    }
    if args.len() == 4 && args[1] == "fresh-text" {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[2]).unwrap()).unwrap();
        let ins: Vec<&str> = v["in"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        let hs: Vec<String> = ins.iter().map(|s| hash_all(s.as_bytes())).collect();
        let o = serde_json::json!({"in": ins, "h": hs});
        std::fs::write(&args[3], o.to_string()).unwrap();
        eprintln!("{} inputs, {} panics", ins.len(), hs.iter().filter(|h| *h == "P").count());
        return;
    }
    if args.len() == 4 && args[1] == "show" {
        let b = std::fs::read(&args[2]).unwrap();
        print!("{}", &res(&b, args[3].parse().unwrap())[1..]);
        return;
    }
    if args.len() == 3 && args[1] == "time" {
        let dir = &args[2];
        let mut bench = vec![];
        for n in ["lipsum-zh.html", "lipsum.html", "medium-fragment.html", "small-fragment.html", "strong.html", "tiny-fragment.html"] {
            bench.extend(std::fs::read(format!("{dir}/{n}")).unwrap());
        }
        time_it("bench pages x100", &bench, 100);
        let pg = pages();
        let all: Vec<u8> = pg.iter().flat_map(|p| p.bytes()).collect();
        let el = best(|| {
            for p in &pg {
                let _ = html2text::from_read(p.as_bytes(), 100);
            }
        });
        println!("synthetic pages (50, {} bytes): best of 3 {:.3} s = {:.1} MB/s", all.len(), el, all.len() as f64 / 1e6 / el);
        let w = worst_page();
        let el = best(|| {
            let _ = html2text::from_read(w.as_bytes(), 100);
        });
        println!("worst page ({} bytes): best of 3 {:.3} s", w.len(), el);
        return;
    }
    let fix: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[1]).unwrap()).unwrap();
    let bench_dir = &args[2];
    let widths: Vec<String> = WIDTHS.iter().map(|w| w.to_string()).collect();
    let mut out = format!("{{\"widths\":[{}],\n\"full\":[\n", widths.join(","));
    let mut full_inputs: Vec<Vec<u8>> = vec![];
    let mut parts = vec![];
    for c in fix["full"].as_array().unwrap() {
        let b = c["in"].as_str().unwrap().as_bytes().to_vec();
        let rs: Vec<String> = WIDTHS.iter().map(|&w| esc(&res(&b, w))).collect();
        parts.push(format!("[{}]", rs.join(",")));
        full_inputs.push(b);
    }
    out.push_str(&parts.join(",\n"));
    out.push_str("],\n");
    let mut npanic = 0;
    for b in &full_inputs {
        for w in WIDTHS {
            if res(b, w) == "P" {
                npanic += 1;
            }
        }
    }
    eprintln!("full: {} inputs, {} panics", full_inputs.len(), npanic);
    let hl = |name: &str, inputs: &[Vec<u8>]| -> String {
        let hs: Vec<String> = inputs.iter().map(|b| format!("\"{}\"", hash_all(b))).collect();
        format!("\"{name}\":[{}]", hs.join(","))
    };
    let mut hashed = vec![];
    // long (strings), bytes (hex)
    let long: Vec<Vec<u8>> = fix["long"]["in"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().as_bytes().to_vec()).collect();
    hashed.push(hl("long", &long));
    let bytes: Vec<Vec<u8>> = fix["bytes"]["in"].as_array().unwrap().iter().map(|s| hex_decode(s.as_str().unwrap())).collect();
    hashed.push(hl("bytes", &bytes));
    let ctx: Vec<&str> = fix["ctx"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    let probe: Vec<&str> = fix["probe"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    let mut combo = vec![];
    for c in &ctx {
        for p in &probe {
            combo.push(format!("{c}{p}y").into_bytes());
        }
    }
    hashed.push(hl("combo", &combo));
    for name in ["soup_tok", "soup_tree", "soup_render"] {
        let v: Vec<Vec<u8>> = fix[name]["in"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().as_bytes().to_vec()).collect();
        hashed.push(hl(name, &v));
    }
    let mut deep = vec![];
    for d in fix["deep"].as_array().unwrap() {
        let n = d["n"].as_u64().unwrap() as usize;
        deep.push(format!("{}{}{}", d["unit"].as_str().unwrap().repeat(n), d["mid"].as_str().unwrap(), d["tail"].as_str().unwrap()).into_bytes());
    }
    hashed.push(hl("deep", &deep));
    let mut bench = vec![];
    for c in fix["bench"].as_array().unwrap() {
        bench.push(std::fs::read(format!("{bench_dir}/{}", c["name"].as_str().unwrap())).unwrap());
    }
    hashed.push(hl("bench", &bench));
    let pg: Vec<Vec<u8>> = pages().into_iter().map(|s| s.into_bytes()).collect();
    let ph: Vec<String> = pg.iter().map(|b| format!("\"{}\"", fnv(&res(b, 100)))).collect();
    hashed.push(format!("\"pages\":[{}]", ph.join(",")));
    let wp = worst_page();
    hashed.push(format!("\"worst\":\"{}\"", fnv(&res(wp.as_bytes(), 100))));
    out.push_str(&hashed.join(",\n"));
    out.push_str("}\n");
    print!("{out}");
}
