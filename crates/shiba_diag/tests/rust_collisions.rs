//! A shiba code number that Rust also uses names what Rust means by it.

use shiba_diag::{all_codes, explain, rust_alias, rust_collision};

/// Every code `rustc --explain` knows (rustc 1.97.1).
fn rust_codes() -> Vec<&'static str> {
    include_str!("rust_codes.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect()
}

#[test]
fn every_shiba_code_rust_also_uses_names_rusts_meaning() {
    let rust = rust_codes();
    let shiba: Vec<&str> = all_codes().iter().map(|(code, _)| *code).collect();
    for code in &shiba {
        if rust.contains(code) {
            assert!(
                rust_collision(code).is_some(),
                "{code} is a Rust code with no `RUST_COLLISIONS` row"
            );
        }
    }
    for code in &rust {
        let Some(row) = rust_collision(code) else {
            continue;
        };
        assert!(shiba.contains(code), "{code}: a row for a code shiba lacks");
        assert!(!row.0.is_empty(), "{code}: no meaning");
        if !row.1.is_empty() {
            for target in row.1.split(" or ") {
                assert!(explain(target).is_some(), "{code}: {target} is no code");
            }
        }
    }
}

#[test]
fn every_rust_alias_names_a_shiba_code() {
    for code in rust_codes() {
        if let Some(shiba) = rust_alias(code) {
            assert!(explain(shiba).is_some(), "{code} -> {shiba} is no code");
        }
    }
}
