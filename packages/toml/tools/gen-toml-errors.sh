#!/bin/sh
# Regenerates tests/data/toml-errors.jsonl from the Rust `toml` 1.1.4 crate (needs cargo).
set -e
root=$(cd "$(dirname "$0")/.." && pwd)
work=${1:-/tmp/tomlmsgs}
mkdir -p "$work/src"
cat > "$work/Cargo.toml" <<'EOF'
[package]
name = "tomlmsgs"
version = "0.0.0"
edition = "2021"
[dependencies]
toml = "=1.1.4"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
[workspace]
EOF
cat > "$work/src/main.rs" <<'EOF'
use serde::Deserialize;
use serde_json::json;
use std::io::Read;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Server {
    host: String,
    port: u16,
    #[serde(default)]
    tls: bool,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize, Debug)]
struct Limits {
    max: i64,
    ratio: f64,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Fast,
    Slow,
}

#[derive(Deserialize, Debug)]
struct Prov {
    name: String,
    mode: Option<Mode>,
}

#[derive(Deserialize, Debug)]
struct Cfg {
    name: String,
    server: Server,
    limits: Option<Limits>,
    #[serde(default)]
    providers: Vec<Prov>,
    #[serde(default)]
    nums: Vec<i64>,
}

fn syntax(name: &str, doc: &str, out: &mut Vec<serde_json::Value>) {
    match toml::from_str::<toml::Table>(doc) {
        Ok(_) => {}
        Err(e) => {
            let span = e.span().map(|s| json!([s.start, s.end]));
            out.push(json!({"name": name, "kind": "syntax", "toml": doc,
                "display": e.to_string(), "message": e.message(), "span": span}));
        }
    }
}

fn typed(name: &str, doc: &str, out: &mut Vec<serde_json::Value>) {
    match toml::from_str::<Cfg>(doc) {
        Ok(_) => out.push(json!({"name": name, "kind": "typed-ok", "toml": doc})),
        Err(e) => {
            let span = e.span().map(|s| json!([s.start, s.end]));
            out.push(json!({"name": name, "kind": "typed", "toml": doc,
                "display": e.to_string(), "message": e.message(), "span": span}));
        }
    }
    if let Ok(value) = toml::from_str::<toml::Value>(doc) {
        if let Err(e) = value.try_into::<Cfg>() {
            out.push(json!({"name": name, "kind": "value", "toml": doc,
                "display": e.to_string(), "message": e.message()}));
        }
    }
}

fn main() {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut corpus = String::new();
    std::fs::File::open(std::env::args().nth(1).unwrap()).unwrap().read_to_string(&mut corpus).unwrap();
    for line in corpus.lines() {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        syntax(v["name"].as_str().unwrap(), v["toml"].as_str().unwrap(), &mut out);
    }
    for (i, doc) in std::fs::read_to_string(std::env::args().nth(2).unwrap()).unwrap().split("\n====\n").enumerate() {
        syntax(&format!("extra/{i}"), doc, &mut out);
    }
    let top = "name = \"n\"\n";
    let tail = "[server]\nhost = \"h\"\nport = 80\n";
    let base = format!("{top}{tail}");
    let cases: Vec<(&str, String)> = vec![
        ("name-int", "name = 5\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-bool", "name = true\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-float", "name = 1.5\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-array", "name = [1, 2]\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-table", "name = { a = 1 }\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-datetime", "name = 1979-05-27\n[server]\nhost = \"h\"\nport = 80\n".into()),
        ("name-missing", "[server]\nhost = \"h\"\nport = 80\n".into()),
        ("server-missing", "name = \"n\"\n".into()),
        ("server-string", "name = \"n\"\nserver = \"x\"\n".into()),
        ("server-array", "name = \"n\"\nserver = [1]\n".into()),
        ("host-missing", "name = \"n\"\n[server]\nport = 80\n".into()),
        ("port-string", "name = \"n\"\n[server]\nhost = \"h\"\nport = \"80\"\n".into()),
        ("port-float", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80.5\n".into()),
        ("port-big", "name = \"n\"\n[server]\nhost = \"h\"\nport = 70000\n".into()),
        ("port-negative", "name = \"n\"\n[server]\nhost = \"h\"\nport = -1\n".into()),
        ("port-bool", "name = \"n\"\n[server]\nhost = \"h\"\nport = true\n".into()),
        ("tls-int", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80\ntls = 1\n".into()),
        ("tags-string", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80\ntags = \"a\"\n".into()),
        ("tags-elem-int", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80\ntags = [\"a\", 2]\n".into()),
        ("server-unknown", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80\nextra = 1\n".into()),
        ("server-unknown2", "name = \"n\"\n[server]\nhost = \"h\"\nport = 80\nhostt = 1\nporx = 2\n".into()),
        ("limits-ratio-str", format!("{base}[limits]\nmax = 1\nratio = \"x\"\n")),
        ("limits-max-float", format!("{base}[limits]\nmax = 1.5\nratio = 1.0\n")),
        ("limits-missing", format!("{base}[limits]\nmax = 1\n")),
        ("provider-missing-name", format!("{base}[[providers]]\nmode = \"fast\"\n")),
        ("provider-mode-bad", format!("{base}[[providers]]\nname = \"a\"\nmode = \"warp\"\n")),
        ("provider-mode-int", format!("{base}[[providers]]\nname = \"a\"\nmode = 3\n")),
        ("provider-second", format!("{base}[[providers]]\nname = \"a\"\n[[providers]]\nname = 2\n")),
        ("providers-table", format!("{top}providers = {{ a = 1 }}\n{tail}")),
        ("providers-string", format!("{top}providers = \"x\"\n{tail}")),
        ("providers-elem-int", format!("{top}providers = [1]\n{tail}")),
        ("nums-elem-str", format!("{top}nums = [1, \"two\", 3]\n{tail}")),
        ("nums-string", format!("{top}nums = \"abc\"\n{tail}")),
        ("nums-inline-nested", format!("{top}nums = [[1]]\n{tail}")),
        ("inline-server", "name = \"n\"\nserver = { host = \"h\", port = \"p\" }\n".into()),
        ("inline-server-missing", "name = \"n\"\nserver = { host = \"h\" }\n".into()),
        ("dotted-server", "name = \"n\"\nserver.host = \"h\"\nserver.port = 1.5\n".into()),
        ("empty", "".into()),
        ("crlf-type", "name = 5\r\n[server]\r\nhost = \"h\"\r\nport = 80\r\n".into()),
        ("unicode-before", "name = \"é\"\n[server]\nhost = \"ü\"\nport = \"ñ\"\n".into()),
        ("comment-after", "name = \"n\"\n[server]\nhost = \"h\"\nport = \"x\" # c\n".into()),
        ("ok", format!("{base}[limits]\nmax = 1\nratio = 2.0\n")),
        ("syntax-in-typed", "name = \n".into()),
        ("dup-key", "name = \"a\"\nname = \"b\"\n".into()),
        ("dup-table", format!("{base}[server]\nhost = \"x\"\n")),
    ];
    for (name, doc) in &cases {
        typed(name, doc, &mut out);
    }
    // A seeded random-document sweep: header and key shapes that disagree about
    // what a table is, which is where a parser's order of checks shows. 600
    // documents from a fixed seed, so the golden is stable; only the ones the
    // crate refuses are recorded.
    let mut state: u64 = 0x2545F4914F6CDD1D;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let fragments = [
        "[a]", "[[a]]", "[a.b]", "[[a.b]]", "[b]", "[[b]]", "[\"a\"]", "[[\"a\"]]",
        "[a.b.c]", "[[a.b.c]]", "a = 3", "a.b = 2", "b = 1", "b.c = 1", "x = 1",
        "a = {b = 1}", "a.b = {b = 1}", "a . b = {b = 1}", "a = [1]", "a.b = [1]",
        "a.b.c = 1", "a.b.c = 2", "a = {}", "b = {c = 1}", "[[a]]\nb = 1",
    ];
    for seed in 0..600u64 {
        let count = 1 + (next() % 5) as usize;
        let mut doc = String::new();
        for _ in 0..count {
            let fragment = fragments[(next() % fragments.len() as u64) as usize];
            doc.push_str(fragment);
            doc.push('\n');
        }
        syntax(&format!("random/{seed}"), &doc, &mut out);
    }
    for v in out {
        println!("{}", v);
    }
}
EOF
cat > "$work/extra.txt" <<'EOF'
a = 
====
a = 1 b = 2
====
[a
====
a = "unterminated
====
a = 'unterminated
====
a = """unterminated
====
é = 
====
ü = 1
é = 2 x
====
a = [1, 2
====
a = { b = 1
====
a = 1__0
====
a = 0x
====
a = 12:3
====
a = 1979-13-01
====
a = 1979-05-27T25:00:00
====
a = "\q"
====
a = "\u12"
====
a = "\uD800"
====
a = "tab	ok"
====
a = "bad ctrl 
====
=1
====
a.=1
====
a..b = 1
====
[a]
[a]
====
a = 1
a = 2
====
a = 1
[a]
====
[a.b]
c = 1
[a]
c = 2
[a.b]
====
a = [1,,2]
====
a = {b=1,,c=2}
====
a = {b=1,}
====
a = tru
====
a = nan1
====
a = +inf2
====
a = 1.
====
a = .1
====
a = 1e
====
a = 0b102
====
a = 0o8
====
a = 00
====
a = 01
====
a = -0x1
====
key = value
====
a = 1
	b = 2 
====
a = "x"
b = "y
c = 2
====
[[a]
====
[a]]
====
[]
====
[a.]
====
[.a]
====
a = [
  1,
  2
  3
]
====
a = 'it''s'
====
a = '''x''''''
====
a = """\
  x \ y"""
====
a = 1 # ok
b = @
====
x = "😀" y
====
a = 1
   
bad line here
====
a = 9223372036854775808
====
a = -9223372036854775809
====
a = 0xFFFFFFFFFFFFFFFFF
====
a = 1979-05-27T07:32:00.Z
====
a = 07:32:00.
====
a = 1979-05-27 07:32:00 +
====
a = A
====
a = [1, 2] x
====
a = {} x
====
[a] x
====
[[a]] x
====
a = "x"x
====
a = 1
=
====
"a
====
'a
====
a b = 1
====
a = 
b = 2
====
a = 1 =
====
a = "line
two"
====
a = {b = 
 1}
====
a = [

EOF
(cd "$work" && cargo run -q -- "$root/tests/data/toml-test.jsonl" extra.txt) > "$root/tests/data/toml-errors.jsonl"
