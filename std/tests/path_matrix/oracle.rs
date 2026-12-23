// The rustc side of `std/tests/path_matrix`: prints one `path|op|result` line
// per cell. `expected.txt` is its output; regenerate with
//   rustc -O oracle.rs -o /tmp/path_oracle && /tmp/path_oracle > expected.txt
// and on a Windows host, for `expected_windows.txt` (Windows path rules):
//   rustc -O oracle.rs -o path_oracle.exe && ./path_oracle.exe > expected_windows.txt
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};

fn unempty(s: &str) -> &str {
    if s == "<empty>" { "" } else { s }
}

fn comp(c: Component) -> String {
    match c {
        Component::RootDir => String::from("R"),
        Component::CurDir => String::from("C"),
        Component::ParentDir => String::from("P"),
        Component::Normal(s) => format!("N{:?}", s),
        Component::Prefix(prefix) => format!("X{:?}", prefix.as_os_str()),
    }
}

fn show(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

fn hash_of(p: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

fn main() {
    let mut paths: Vec<&str> = include_str!("paths.txt").lines().map(unempty).collect();
    let mut bases: Vec<&str> = include_str!("bases.txt").lines().map(unempty).collect();
    // The Windows rules have inputs of their own (backslashes, drives, verbatim).
    if cfg!(windows) {
        paths.extend(include_str!("paths_windows.txt").lines());
        bases.extend(include_str!("bases_windows.txt").lines());
    }
    for s in &paths {
        let p = Path::new(s);
        let line = |op: &str, r: String| println!("{:?}|{}|{}", s, op, r);
        let comps: Vec<String> = p.components().map(comp).collect();
        line("components", comps.join(","));
        line("parent", format!("{:?}", p.parent().map(show)));
        line("file_name", format!("{:?}", p.file_name()));
        line("file_stem", format!("{:?}", p.file_stem()));
        line("extension", format!("{:?}", p.extension()));
        line("is_absolute", format!("{}", p.is_absolute()));
        line("has_root", format!("{}", p.has_root()));
        line("with_extension", show(&p.with_extension("x")));
        line("with_extension_empty", show(&p.with_extension("")));
        line("with_file_name", show(&p.with_file_name("n")));
        line("join_rel", show(&p.join("r/s")));
        line("join_abs", show(&p.join("/z")));
        line("join_empty", show(&p.join("")));
        let mut buf = PathBuf::from(s);
        let popped = buf.pop();
        line("pop", format!("{} {}", popped, show(&buf)));
        let mut buf = PathBuf::from(s);
        buf.push("q");
        line("push", show(&buf));
        let mut sp = Vec::new();
        let mut sw = Vec::new();
        let mut ew = Vec::new();
        let mut eq = Vec::new();
        let mut ord = Vec::new();
        let mut he = Vec::new();
        for b in &bases {
            let q = Path::new(b);
            sp.push(match p.strip_prefix(q) {
                Ok(r) => show(r),
                Err(_) => String::from("-"),
            });
            sw.push(format!("{}", p.starts_with(q)));
            ew.push(format!("{}", p.ends_with(q)));
            eq.push(format!("{}", p == q));
            ord.push(format!("{:?}", p.cmp(q)));
            he.push(format!("{}", hash_of(p) == hash_of(q)));
        }
        line("strip_prefix", sp.join(" "));
        line("starts_with", sw.join(" "));
        line("ends_with", ew.join(" "));
        line("eq", eq.join(" "));
        line("cmp", ord.join(" "));
        line("hash_eq", he.join(" "));
    }
}
