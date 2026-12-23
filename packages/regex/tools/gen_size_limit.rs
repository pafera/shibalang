//! Generate `packages/regex/fixtures/size_limit.txt`: what `regex` 1.12.4
//! accepts and refuses at its default 10 MiB compiled-size limit, and the
//! message it refuses with.
//!
//! A bin of the same scratch crate as `gen_properties.rs` (`regex =1.12.4`).
//! Run from this directory:
//!
//! ```text
//! cargo run --release --offline --bin gen_size_limit
//! ```
//!
//! Each line is `pattern<TAB>ok` or `pattern<TAB>err<TAB>message`. The size the
//! crate charges is its NFA builder's own accounting, which `check_size_limit`
//! compares as it adds states; `builder_bytes` reads that number off the
//! smallest `size_limit` that lets the pattern build.
use std::fmt::Write as _;

/// The builder's byte accounting for `pattern`, or `None` when it is refused
/// for a reason other than the size limit.
fn builder_bytes(pattern: &str) -> Option<u64> {
    if regex::Regex::new(pattern).is_err() {
        return None;
    }
    let (mut lo, mut hi) = (0u64, 20 * 1024 * 1024);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if regex::RegexBuilder::new(pattern)
            .size_limit(mid as usize)
            .build()
            .is_ok()
        {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo)
}

fn row(out: &mut String, pattern: &str) {
    match regex::Regex::new(pattern) {
        Ok(_) => writeln!(out, "{pattern}\tok").unwrap(),
        Err(error) => writeln!(out, "{pattern}\terr\t{error}").unwrap(),
    }
}

fn main() {
    let mut out = String::new();
    for class in [
        "\\w",
        "\\W",
        "\\d",
        "\\pL",
        "\\p{Greek}",
        "\\p{N}",
        "[a-z]",
        "[\\p{Greek}\\p{Latin}]",
        ".",
        "a",
    ] {
        for count in [1usize, 10, 50, 100, 200, 300, 500, 1000] {
            row(&mut out, &format!("{class}{{{count}}}"));
        }
    }
    for pattern in [
        "a{1000}{1000}",
        "a{100}{100}",
        "a{10}{10}",
        "(?:a{100}){100}",
        "(?:a{1000}){100}",
        "\\w{2}{2}",
        "\\pL{10}{10}",
        "\\pL{2}{3}",
        "(?:\\w{10}){10}",
        "[a-z]{10}{10}",
    ] {
        row(&mut out, pattern);
    }
    std::fs::create_dir_all("../fixtures").expect("the fixture directory");
    std::fs::write("../fixtures/size_limit.txt", &out).expect("the fixture file");
    eprintln!(
        "size_limit.txt: {} rows; the per-copy costs the engine charges are \
         `{}` for `\\w`, `{}` for `\\pL`, `{}` for `.`",
        out.lines().count(),
        (builder_bytes("\\w{10}").unwrap() - builder_bytes("\\w{2}").unwrap()) / 8,
        (builder_bytes("\\pL{10}").unwrap() - builder_bytes("\\pL{2}").unwrap()) / 8,
        (builder_bytes(".{10}").unwrap() - builder_bytes(".{2}").unwrap()) / 8,
    );
}
