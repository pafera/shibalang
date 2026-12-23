//! Generate the `\p{…}` tables of `packages/regex/src/unicode.shiba`.
//!
//! A bin of a scratch crate (`regex-syntax =0.8.11`, the crate `regex` 1.12.4
//! parses with). Run from this directory:
//!
//! ```text
//! cargo run --release --offline --bin gen_properties
//! ```
//!
//! It rewrites the property section of `src/unicode.shiba` — everything from the
//! `Property` struct down — and leaves the case tables above it alone. A
//! property's `cost` is what one copy of its class costs in `regex`'s NFA
//! builder, which is the accounting its size limit compares (`builder_bytes`).
//! Ranges come from parsing each spelling with `regex_syntax::Parser`, so
//! `\p{…}` here accepts exactly what `regex` 1.12.4 accepts and matches the
//! same code points. The names to try are the ones `data/property_names.rs`
//! and `data/property_values.rs` list — the crate's own generated tables,
//! vendored so generation is offline and the name set is reviewable.
use regex_syntax::hir::{Hir, HirKind};
use std::collections::HashMap;
use std::fmt::Write as _;

/// A normalised symbolic name, as UAX44-LM3 spells it: an `is` prefix gone,
/// ASCII lower-cased, `_`, `-`, space and every non-ASCII byte dropped.
fn normalise(name: &str) -> String {
    let bytes = name.as_bytes();
    let is = bytes.len() >= 2
        && bytes[0].eq_ignore_ascii_case(&b'i')
        && bytes[1].eq_ignore_ascii_case(&b's');
    let start = if is { 2 } else { 0 };
    let mut out = String::new();
    for &b in &bytes[start..] {
        if b == b' ' || b == b'_' || b == b'-' {
            continue;
        }
        if b.is_ascii_uppercase() {
            out.push((b + 32) as char);
        } else if b.is_ascii() {
            out.push(b as char);
        }
    }
    // `isc` abbreviates ISO_Comment, which the `is` rule above eats.
    if is && out == "c" {
        return "isc".to_string();
    }
    out
}

/// The `("alias", "Canonical")` rows of a generated table file.
fn rows(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("(\"") {
            continue;
        }
        let parts: Vec<&str> = line.split('"').collect();
        if parts.len() >= 4 {
            out.push((parts[1].to_string(), parts[3].to_string()));
        }
    }
    out
}

/// `property_values.rs`: canonical property name, then its `(value, canonical)`
/// rows. The file spells one property as a quoted name line, then `&[`, then a
/// line per value, then `],`.
fn value_rows(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let line = line.trim();
        let quoted: Vec<&str> = line.split('"').collect();
        if !open {
            // `"Age",` opens a property; the `&[` after it adds nothing.
            if line.starts_with('"') && line.ends_with(',') && quoted.len() >= 2 {
                out.push((quoted[1].to_string(), Vec::new()));
                open = true;
            }
            continue;
        }
        if line.starts_with("],") || line == ")" {
            open = false;
            continue;
        }
        if line.starts_with("(\"") && quoted.len() >= 4 {
            let at = out.len() - 1;
            out[at].1.push((quoted[1].to_string(), quoted[3].to_string()));
        }
    }
    out
}

/// The code points the pattern matches, as `lo, hi` pairs, or `None` when the
/// parser refuses it.
fn ranges_of(pattern: &str) -> Option<Vec<u32>> {
    let hir = regex_syntax::Parser::new().parse(pattern).ok()?;
    let mut out = Vec::new();
    collect(&hir, &mut out);
    Some(out)
}

fn collect(hir: &Hir, out: &mut Vec<u32>) {
    match hir.kind() {
        HirKind::Class(regex_syntax::hir::Class::Unicode(found)) => {
            for range in found.ranges() {
                out.push(range.start() as u32);
                out.push(range.end() as u32);
            }
        }
        HirKind::Literal(_) => {}
        other => panic!("a property is one class, not {other:?}"),
    }
}

struct Pool {
    pairs: Vec<u32>,
    seen: HashMap<Vec<u32>, (usize, usize)>,
    costs: HashMap<usize, (u64, u64)>,
}

impl Pool {
    /// Add `ranges`, measuring what one copy of `spelling`'s class costs and
    /// what its complement costs; equal range sets share the first measurement.
    fn add(&mut self, ranges: &[u32], spelling: &str) -> (usize, usize) {
        if let Some(&found) = self.seen.get(ranges) {
            return found;
        }
        let start = self.pairs.len() / 2;
        self.pairs.extend_from_slice(ranges);
        self.seen
            .insert(ranges.to_vec(), (start, ranges.len() / 2));
        let cost = class_cost(spelling);
        let neg = match complement(spelling) {
            Some(other) => class_cost(&other),
            None => cost,
        };
        self.costs.insert(start, (cost, neg));
        (start, ranges.len() / 2)
    }
}

/// Up to three code points of `ranges` as `hex,hex,hex`, or `None` when the
/// class is empty. They are what the engine must match.
fn samples_of(ranges: &[u32]) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    let pairs = ranges.len() / 2;
    let mut picked: Vec<u32> = Vec::new();
    for index in [0usize, pairs / 2, pairs - 1] {
        let value = ranges[index * 2];
        if !picked.contains(&value) {
            picked.push(value);
        }
    }
    let mut out = String::new();
    for value in picked {
        if !out.is_empty() {
            out.push(',');
        }
        write!(out, "{value:x}").unwrap();
    }
    Some(out)
}

/// The NFA builder's byte accounting for `pattern`: the smallest `size_limit`
/// that lets `regex` 1.12.4 build it. Its `check_size_limit` compares that
/// number as it goes, so the minimum is the cost the pattern really carries.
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

/// The bytes one copy of `spelling`'s class costs: the slope of `{n}`, so the
/// program's own entry and match states stay out of it.
fn class_cost(spelling: &str) -> u64 {
    let two = builder_bytes(&format!("{spelling}{{2}}"));
    let ten = builder_bytes(&format!("{spelling}{{10}}"));
    match (two, ten) {
        (Some(two), Some(ten)) => (ten - two) / 8,
        _ => 0,
    }
}

/// `\p{…}` as the crate spells its complement: `\P{…}`.
fn complement(spelling: &str) -> Option<String> {
    let rest = spelling.strip_prefix("\\p")?;
    Some(format!("\\P{rest}"))
}

fn main() {
    let names = rows(include_str!("data/property_names.rs"));
    let values = value_rows(include_str!("data/property_values.rs"));
    eprintln!(
        "{} name aliases, {} valued properties",
        names.len(),
        values.len()
    );

    let mut bare: Vec<(String, Vec<u32>, String)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut add_bare =
        |name: String, found: Vec<u32>, spelling: String, bare: &mut Vec<(String, Vec<u32>, String)>| {
            match index.get(&name) {
                Some(&at) => assert_eq!(bare[at].1, found, "`{name}` is two properties"),
                None => {
                    index.insert(name.clone(), bare.len());
                    bare.push((name, found, spelling));
                }
            }
        };

    // A bare name: every property alias (`\p{Alphabetic}`), every value alias
    // spelled alone (`\p{Greek}`, `\p{L}`, `\p{3.0}` is not one: `\p{Age}` and
    // a value alone are different things, and the crate accepts the second
    // only for the categories and scripts), and every one-letter spelling.
    for (alias, _canonical) in &names {
        let spelling = format!("\\p{{{alias}}}");
        if let Some(found) = ranges_of(&spelling) {
            add_bare(normalise(alias), found, spelling, &mut bare);
        }
    }
    for (_property, entries) in &values {
        for (value, _canonical) in entries {
            let spelling = format!("\\p{{{value}}}");
            if let Some(found) = ranges_of(&spelling) {
                add_bare(normalise(value), found, spelling, &mut bare);
            }
        }
    }
    // Three general-category names are the crate's own special cases, in no
    // generated table of its own.
    for name in ["Any", "ASCII", "Assigned"] {
        let spelling = format!("\\p{{{name}}}");
        let found = ranges_of(&spelling).expect("a special case");
        add_bare(normalise(name), found, spelling, &mut bare);
    }
    let mut one_letter = 0;
    for byte in 0u8..=127 {
        let letter = byte as char;
        let spelling = format!("\\p{letter}");
        if let Some(found) = ranges_of(&spelling) {
            one_letter += 1;
            add_bare(normalise(&letter.to_string()), found, spelling, &mut bare);
        }
    }
    bare.sort_by(|a, b| a.0.cmp(&b.0));
    eprintln!("bare: {} names ({one_letter} one-letter)", bare.len());

    // The `key=value` names: every alias of the property against every alias
    // of a value it accepts.
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    for (alias, canonical) in &names {
        aliases
            .entry(canonical.clone())
            .or_default()
            .push(alias.clone());
    }
    let mut pairs: Vec<(String, Vec<u32>, String)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut queries = 0;
    for (property, entries) in &values {
        let Some(keys) = aliases.get(property) else {
            continue;
        };
        for (value, _canonical) in entries {
            let pattern = format!("\\p{{{property}={value}}}");
            let Some(found) = ranges_of(&pattern) else {
                continue;
            };
            queries += 1;
            for key in keys {
                let name = format!("{}={}", normalise(key), normalise(value));
                match seen.get(&name) {
                    Some(&at) => assert_eq!(pairs[at].1, found, "`{name}` is two properties"),
                    None => {
                        seen.insert(name.clone(), pairs.len());
                        pairs.push((name, found.clone(), pattern.clone()));
                    }
                }
            }
        }
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    eprintln!("values: {queries} accepted pairs, {} names", pairs.len());

    let mut pool = Pool {
        pairs: Vec::new(),
        seen: HashMap::new(),
        costs: HashMap::new(),
    };
    let mut bare_rows = Vec::new();
    for (name, found, spelling) in &bare {
        let (start, count) = pool.add(found, spelling);
        bare_rows.push((name.clone(), start, count));
    }
    let mut pair_rows = Vec::new();
    for (name, found, spelling) in &pairs {
        let (start, count) = pool.add(found, spelling);
        pair_rows.push((name.clone(), start, count));
    }
    eprintln!(
        "pool: {} pairs, {} bytes",
        pool.pairs.len() / 2,
        pool.pairs.len() * 4
    );

    // The differential fixture: every spelling this package accepts, with
    // code points `regex` 1.12.4 puts in its class, so the test replays the
    // engine against the crate's own tables.
    let mut fixture = String::new();
    let mut sampled = 0;
    for (name, found, _spelling) in bare.iter().chain(pairs.iter()) {
        let pattern = if name.contains('=') {
            let at = name.find('=').unwrap();
            format!("\\p{{{}={}}}", &name[..at], &name[at + 1..])
        } else if name.chars().count() == 1 {
            format!("\\p{name}")
        } else {
            format!("\\p{{{name}}}")
        };
        let Some(samples) = samples_of(found) else {
            continue;
        };
        sampled += 1;
        writeln!(fixture, "{pattern}\t{samples}").unwrap();
    }
    std::fs::create_dir_all("../fixtures").expect("the fixture directory");
    std::fs::write("../fixtures/properties.txt", &fixture).expect("the fixture file");
    eprintln!("fixture: {sampled} spellings, {} bytes", fixture.len());

    let mut out = String::new();
    out.push_str(
        "/// One Unicode property: its name, normalised (lower case, no `_`,\n\
         /// `-` or space, no `is` prefix), and where its ranges start.\n\
         pub struct Property {\n    pub name: &'static str\n    \
         /// The index of its first `(lo, hi)` pair in `PROPERTY_RANGES`.\n    \
         pub start: usize\n    /// How many pairs it has.\n    pub count: usize\n    \
         /// The bytes one copy of the class costs in the NFA builder.\n    \
         pub cost: u64\n    /// The same for its complement, which `\\P{…}` takes.\n    \
         pub neg: u64\n}\n\n",
    );
    writeln!(
        out,
        "/// Every `(lo, hi)` pair of every property, ASCII included.\npub const PROPERTY_RANGES: [u32; {}] = [",
        pool.pairs.len()
    )
    .unwrap();
    for value in &pool.pairs {
        writeln!(out, "    {value},").unwrap();
    }
    out.push_str("]\n\n");
    for (doc, table, rows) in [
        (
            "a name alone: `\\p{L}`, `\\p{Greek}`, `\\p{Alphabetic}`",
            "PROPERTIES",
            &bare_rows,
        ),
        (
            "a `key=value` pair, both halves normalised: `\\p{gc=L}`, `\\p{scx=Greek}`",
            "PROPERTY_VALUES",
            &pair_rows,
        ),
    ] {
        writeln!(
            out,
            "/// The properties `\\p{{…}}` knows by {doc}, sorted by name.\npub static {table}: [Property; {}] = [",
            rows.len()
        )
        .unwrap();
        for (name, start, count) in rows.iter() {
            let (cost, neg) = pool.costs.get(start).copied().unwrap_or((0, 0));
            writeln!(
                out,
                "    Property {{ name: \"{name}\", start: {start}, count: {count}, cost: {cost}, neg: {neg} }},"
            )
            .unwrap();
        }
        out.push_str("]\n\n");
    }
    let path = "../src/unicode.shiba";
    let old = std::fs::read_to_string(path).expect("the table file");
    let marker = "/// One Unicode property: its name, normalised";
    let at = old.find(marker).expect("the property section");
    std::fs::write(path, format!("{}{}", &old[..at], out)).expect("the table file");
    eprintln!("unicode.shiba: property section rewritten");
}
