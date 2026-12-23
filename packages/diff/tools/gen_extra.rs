//! Extra goldens from the real `similar` 2.7 (the 43 cases in similar.json are small).
//! Run as a bin of a scratch crate with `similar = "=2.7.0"` and `serde_json`:
//! `cargo run --release --offline > ../fixtures/extra.json`. Same shape as similar.json.
use serde_json::{json, Value};
use similar::TextDiff;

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

fn ops(d: &TextDiff<'_, '_, '_, str>) -> Value {
    Value::Array(d.ops().iter().map(|op| {
        let (t, o, n) = op.as_tag_tuple();
        json!([format!("{t:?}"), [o.start, o.end], [n.start, n.end]])
    }).collect())
}

fn case(label: &str, a: &str, b: &str) -> Value {
    let l = TextDiff::from_lines(a, b);
    let mut grouped = serde_json::Map::new();
    for ctx in [0usize, 1, 3] {
        let g: Vec<Value> = l.grouped_ops(ctx).iter().map(|g| {
            json!(g.iter().map(|op| { let (t, o, n) = op.as_tag_tuple(); json!([format!("{t:?}"), [o.start, o.end], [n.start, n.end]]) }).collect::<Vec<_>>())
        }).collect();
        grouped.insert(ctx.to_string(), Value::Array(g));
    }
    let mut unified = serde_json::Map::new();
    for ctx in [0usize, 1, 3] {
        unified.insert(ctx.to_string(), json!(l.unified_diff().context_radius(ctx).header("a/f", "b/f").to_string()));
    }
    unified.insert("no_header_ctx3".into(), json!(l.unified_diff().context_radius(3).to_string()));
    let (mut ins, mut del, mut eq) = (0, 0, 0);
    let changes: Vec<Value> = l.iter_all_changes().map(|c| {
        let t = match c.tag() {
            similar::ChangeTag::Equal => { eq += 1; "equal" }
            similar::ChangeTag::Delete => { del += 1; "delete" }
            similar::ChangeTag::Insert => { ins += 1; "insert" }
        };
        json!([t, c.old_index(), c.new_index(), c.value()])
    }).collect();
    let c = TextDiff::from_chars(a, b);
    json!({"label": label, "old": a, "new": b, "expected": {
        "lines": {"ops": ops(&l), "changes": changes, "counts": {"insert": ins, "delete": del, "equal": eq},
                  "ratio": l.ratio(), "grouped_ops": grouped, "unified": unified},
        "chars": {"ops": ops(&c), "ratio": c.ratio()}}})
}

fn pick(r: &mut Lcg, alpha: &[&str]) -> String {
    alpha[r.below(alpha.len())].to_string()
}

fn edit(r: &mut Lcg, base: &[String], per_mille: usize, alpha: &[&str]) -> Vec<String> {
    let mut b = Vec::new();
    for line in base {
        if r.below(1000) < per_mille {
            match r.below(3) {
                0 => {}
                1 => { b.push(line.clone()); b.push(pick(r, alpha)); }
                _ => b.push(pick(r, alpha)),
            }
        } else {
            b.push(line.clone());
        }
    }
    b
}

fn main() {
    let mut cases = Vec::new();
    let code = ["{\n", "}\n", "\n", "    x;\n", "    y;\n", "fn f() {\n", "if a {\n", "} else {\n"];
    let uniq: Vec<String> = (0..60).map(|i| format!("line {i}\n")).collect();
    let uniq_alpha: Vec<String> = uniq.clone();
    let ua: Vec<&str> = uniq_alpha.iter().map(|s| s.as_str()).collect();
    let mut r = Lcg(7);
    // large unique-line files, 2% .. 10% edits (interning path, > 100 lines)
    for (k, (n, pm)) in [(150usize, 20usize), (400, 20), (400, 100), (1000, 20), (1000, 60)].iter().enumerate() {
        let base: Vec<String> = (0..*n).map(|i| format!("row {i} {}\n", r.below(1000))).collect();
        let new = edit(&mut r, &base, *pm, &["new a\n", "new b\n", "row 5\n"]);
        cases.push(case(&format!("big_unique_{k}"), &base.concat(), &new.concat()));
    }
    // repetitive code-like lines: stresses tie-breaking and Compact
    for k in 0..16 {
        let n = 30 + r.below(250);
        let base: Vec<String> = (0..n).map(|_| pick(&mut r, &code)).collect();
        let pm = 30 + r.below(200);
        let new = edit(&mut r, &base, pm, &code);
        cases.push(case(&format!("code_like_{k}"), &base.concat(), &new.concat()));
    }
    // unrelated and shifted
    for k in 0..4 {
        let a: Vec<String> = (0..(40 + r.below(60))).map(|_| pick(&mut r, &code)).collect();
        let b: Vec<String> = (0..(40 + r.below(60))).map(|_| pick(&mut r, &code)).collect();
        cases.push(case(&format!("unrelated_{k}"), &a.concat(), &b.concat()));
    }
    let a: Vec<String> = ua.iter().map(|s| s.to_string()).collect();
    let mut b = a[20..].to_vec();
    b.extend_from_slice(&a[..20]);
    cases.push(case("rotate_20_of_60", &a.concat(), &b.concat()));
    let mut b = a.clone();
    b.reverse();
    cases.push(case("reverse_60", &a.concat(), &b.concat()));
    // endings
    let t = a.concat();
    cases.push(case("end_no_eol_changed", &t, &format!("{}tail", &t[..t.len() - 1].replace("line 59", "line 59x"))));
    cases.push(case("lone_cr", "a\rb\rc\rd", "a\rB\rc\rd\r"));
    cases.push(case("crlf_vs_lf", "a\r\nb\r\nc\r\n", "a\nb\nc\n"));
    cases.push(case("trailing_blank_lines", "a\n\n\n", "a\n"));
    // chars: small alphabets, longer strings
    let cal = ["a", "b", "c", "é", "日", " "];
    for k in 0..12 {
        let a: String = (0..(20 + r.below(150))).map(|_| pick(&mut r, &cal)).collect();
        let b: String = if k % 3 == 0 {
            (0..(20 + r.below(150))).map(|_| pick(&mut r, &cal)).collect()
        } else {
            a.chars().map(|c| if r.below(10) == 0 { pick(&mut r, &cal).chars().next().unwrap() } else { c }).collect()
        };
        cases.push(case(&format!("chars_{k}"), &a, &b));
    }
    let doc = json!({"family": "similar-extra", "reference": "similar 2.7.0", "count": cases.len(), "cases": cases});
    println!("{}", serde_json::to_string(&doc).unwrap());
}
