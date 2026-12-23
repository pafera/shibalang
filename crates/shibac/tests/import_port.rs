//! What `shibac import` says is left (docs/design/importer.md §5.5, §5.6).

use serde_json::json;

use crate::import::{import, shibac, tree};

fn manifest(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
}

/// The text of one section.
fn section<'a>(port: &'a str, title: &str) -> &'a str {
    let start = port
        .find(&format!("\n## {title}\n"))
        .unwrap_or_else(|| panic!("no {title}: {port}"));
    let rest = &port[start + 1..];
    &rest[..rest.find("\n## ").unwrap_or(rest.len())]
}

#[track_caller]
fn holds(text: &str, wanted: &[&str]) {
    for wanted in wanted {
        assert!(text.contains(wanted), "no `{wanted}` in {text}");
    }
}

#[test]
fn every_failing_program_is_listed() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "fn main() {\n    let x: i64 = \"a\";\n}\n",
        ),
        ("rs/src/bin/one.rs", "fn main() {\n    missing();\n}\n"),
        (
            "rs/src/bin/two.rs",
            "fn main() {\n    let s: String = 1;\n    let t: String = 2;\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let package = &data["packages"][0];
    assert_eq!(
        package["programs"],
        json!({"app": 1, "one": 1, "two": 2}),
        "{data:#}"
    );
    assert_eq!(package["errors"], 4);
    assert_eq!(data["errors"], 4);
    let port = &files["PORT.md"];
    let state = section(port, "State");
    holds(state, &["4 (`app` 1, `one` 1, `two` 2)"]);
    holds(
        section(port, "Order of work"),
        &[
            "`src/main.shiba` 1",
            "`src/bin/one.shiba` 1",
            "`src/bin/two.shiba` 2",
        ],
    );
    assert!(
        !files.keys().any(|name| name.contains("target")),
        "{:?}",
        files.keys()
    );
}

#[test]
fn errors_go_to_the_crate_they_come_from() {
    let app = manifest(
        "app",
        "[dependencies]\ntokio = \"1\"\nmine = { package = \"sqlparser\", version = \"1\" }\n\
         unused-one = \"1\"\nserde_json = \"1\"\ndirs = \"5\"\n",
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "mod a;\nmod b;\nuse tokio::sync::Notify;\n\nfn main() {\n    let n = Notify::new();\n    \
             a::a();\n    dirs::home_dir();\n    let x: i64 = \"a\";\n    \
             let y = serde_json::to_string(&1).unwrap();\n}\n",
        ),
        ("rs/src/a.rs", "use crate::b::b;\n\npub fn a() {\n    mine::parse();\n    b();\n    unknown_name();\n}\n"),
        ("rs/src/b.rs", "pub fn b() {\n    let x: i64 = \"b\";\n}\n"),
    ]);
    let (data, files) = import(&dir);
    let causes = data["causes"].as_array().expect("causes");
    let count = |kind: &str, text: &str| {
        let found = causes
            .iter()
            .find(|c| c["kind"] == kind && c["text"].as_str().is_some_and(|t| t.contains(text)));
        found.map_or(0, |cause| cause["errors"].as_u64().expect("count"))
    };
    assert!(count("crate", "tokio") >= 2, "{causes:#?}");
    assert_eq!(count("crate", "sqlparser"), 1, "{causes:#?}");
    assert_eq!(count("crate", "dirs"), 1, "{causes:#?}");
    assert_eq!(count("code", "expected `…`, found `…`"), 2, "{causes:#?}");
    let port = &files["PORT.md"];
    let decisions = section(port, "Decisions");
    holds(
        decisions,
        &[
            "**`tokio`**",
            "No async",
            "**`sqlparser`**: 1 errors, 1 uses in 1 files: `parse` 1. No replacement is known",
            "`pub fn home_dir() -> Option<PathBuf>`",
            "`to_string` (1 uses) returns a `String`",
            "not named in the code: `unused-one`",
        ],
    );
    // What the others use comes first.
    let work = section(port, "Order of work");
    let at = |name: &str| {
        work.find(name)
            .unwrap_or_else(|| panic!("no {name}: {work}"))
    };
    assert!(
        at("src/b.shiba") < at("src/a.shiba") && at("src/a.shiba") < at("src/main.shiba"),
        "{work}"
    );
    holds(
        section(port, "Causes"),
        &["`unknown_name` 1", "from the crate `tokio`"],
    );
}

#[test]
fn a_finding_names_the_shiba_line() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        ("rs/notes.txt", "x"),
        (
            "rs/src/main.rs",
            "struct A; struct B;\nimpl A { fn go(&self) -> i64 { 1 } }\nimpl B {\n    fn go(&self) {\n        \
             let a = 1; let b = 2; println!(\"{}\", a + b);\n        let k = env!(\"CARGO_MANIFEST_DIR\");\n    }\n}\n\
             fn main() { B.go(); A.go(); }\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let port = &files["PORT.md"];
    let lines: Vec<&str> = files["src/main.shiba"].lines().collect();
    let line = lines
        .iter()
        .position(|line| line.contains("CARGO_MANIFEST_DIR"))
        .expect("the line")
        + 1;
    assert_ne!(line, 6, "formatting moved it");
    holds(port, &[&format!("`src/main.shiba:{line}` (Rust 6)")]);
}

#[test]
fn a_package_waits_for_the_ones_it_uses() {
    let low = manifest("low", "");
    let top = manifest("top", "[dependencies]\nlow = { path = \"../low\" }\n");
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"top\", \"low\"]\n",
        ),
        ("rs/low/Cargo.toml", &low),
        ("rs/low/src/lib.rs", "pub fn f() -> i64 {\n    \"a\"\n}\n"),
        ("rs/top/Cargo.toml", &top),
        (
            "rs/top/src/main.rs",
            "fn main() {\n    println!(\"{}\", low::f());\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 1, "{data:#}");
    holds(
        section(&files["PORT.md"], "State"),
        &["not known: the packages it uses have errors"],
    );
}

#[test]
fn the_report_keeps_to_its_size_and_loses_nothing_unsaid() {
    let mut deps = String::from("[dependencies]\n");
    let mut text = String::new();
    for at in 0..150 {
        deps.push_str(&format!("some-long-crate-name-{at} = \"1\"\n"));
        text.push_str(&format!(
            "fn f{at}() {{\n    some_long_crate_name_{at}::first_item_of_it();\n    \
             some_long_crate_name_{at}::second_item_of_it();\n    let p = include_str!(\"missing-{at}\");\n}}\n"
        ));
    }
    text.push_str("fn main() {}\n");
    let app = manifest("app", &deps);
    let dir = tree(&[("rs/Cargo.toml", &app), ("rs/src/main.rs", &text)]);
    let (_, files) = import(&dir);
    let (port, rest) = (&files["PORT.md"], &files["PORT-rest.md"]);
    assert!(port.len() <= 24 * 1024, "{}", port.len());
    holds(port, &["more: in `PORT-rest.md`", "## Last step"]);
    let all = format!("{port}{rest}");
    for at in 0..150 {
        holds(
            &all,
            &[
                &format!("**`some-long-crate-name-{at}`**"),
                &format!("`missing-{at}`"),
            ],
        );
    }
}

#[test]
fn fix_runs_before_the_check_when_asked() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        ("rs/src/main.rs", "fn main() {\n    let m = Mutex::new(1);\n    println!(\"{}\", m.lock().unwrap());\n}\n"),
    ]);
    let (_, files) = import(&dir);
    assert!(!files["src/main.shiba"].contains("use std"));
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "fixed", "--fix", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).expect("read");
    assert!(read("fixed/src/main.shiba").contains("use std::sync::Mutex"));
    let port = read("fixed/PORT.md");
    holds(&port, &["`shibac fix` "]);
}

#[test]
fn a_macro_of_a_crate_counts_for_the_crate() {
    let app = manifest("app", "[dependencies]\ntracing = \"0.1\"\nanyhow = \"1\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "use anyhow::bail;\nmacro_rules! own { () => {} }\n\nfn main() {\n    \
             tracing::warn!(\"a {}\", 1);\n    bail!(\"b\");\n    own!();\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let causes: Vec<_> = (data["causes"].as_array().expect("causes").iter())
        .map(|cause| {
            (
                cause["kind"].as_str().expect("kind"),
                cause["text"].as_str().expect("text"),
            )
        })
        .collect();
    assert!(causes.contains(&("crate", "tracing")), "{causes:#?}");
    assert!(causes.contains(&("crate", "anyhow")), "{causes:#?}");
    assert!(
        causes.contains(&("code", "shiba has no macros: `own!`")),
        "{causes:#?}"
    );
}

#[test]
fn lines_that_look_alike_keep_their_order() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "fn go() {\n    let _ = std::panic::catch_unwind(|| 1);\n    println!(\"x\");\n    let _ = std::panic::catch_unwind(|| 1);\n}\nfn main() {\n    go();\n}\n",
        ),
        ("rs/src/lib.rs", "#[cfg(unix)]\nmod plat;\npub fn go() {\n    let _ = std::panic::catch_unwind(|| 1);\n}\n"),
        ("rs/src/plat.rs", "pub fn go() {\n    let _ = std::panic::catch_unwind(|| 2);\n}\n"),
    ]);
    let (_, files) = import(&dir);
    let main = &files["app-bin/src/bin/app.shiba"];
    let at: Vec<usize> = (main.lines().enumerate())
        .filter(|(_, line)| line.contains("catch_unwind"))
        .map(|(at, _)| at + 1)
        .collect();
    let port = &files["PORT.md"];
    holds(
        port,
        &[
            &format!("`app-bin/src/bin/app.shiba:{}` (Rust 2)", at[0]),
            &format!("`app-bin/src/bin/app.shiba:{}` (Rust 4)", at[1]),
            // Two functions `go` in one file: no line rather than a wrong one.
            "`app/src/lib.shiba` (Rust 4)",
            "`app/src/lib.shiba` (Rust `src/plat.rs` 2)",
        ],
    );
}

#[test]
fn a_program_with_no_error_of_its_own_hides_no_others() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        ("rs/src/lib.rs", "pub fn go() -> i64 {\n    \"a\"\n}\n"),
        (
            "rs/src/bin/a.rs",
            "fn main() {\n    missing();\n    app::go();\n}\n",
        ),
        ("rs/src/bin/b.rs", "fn main() {\n    app::go();\n}\n"),
    ]);
    let (data, files) = import(&dir);
    let total: u64 = (data["packages"].as_array().into_iter().flatten())
        .filter_map(|package| package["errors"].as_u64())
        .sum();
    assert_eq!(data["errors"], total, "{data:#}");
    let port = &files["PORT.md"];
    holds(section(port, "State"), &["`a` 1", "`b` not known: "]);
}

#[test]
fn a_module_named_like_a_crate_is_not_the_crate() {
    let app = manifest("app", "[dependencies]\nlog = \"0.4\"\ntokio = \"1\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "mod log;\n#[cfg(unix)]\nmod plat;\nuse log::missing;\nuse tokio::sync::Notify;\nfn main() {\n    missing();\n    let _n = Notify::new();\n}\n",
        ),
        ("rs/src/log.rs", "pub fn there() {}\n"),
        ("rs/src/plat.rs", "pub fn go() {}\n"),
    ]);
    let (_, files) = import(&dir);
    let causes = section(&files["PORT.md"], "Causes");
    holds(causes, &["from the crate `tokio`"]);
    assert!(!causes.contains("from the crate `log`"), "{causes}");
    assert!(!causes.contains("cannot find `…`: `Notify`"), "{causes}");
}

#[test]
fn many_packages_keep_to_the_size() {
    let mut files = vec![(
        "rs/Cargo.toml".to_string(),
        "[workspace]\nmembers = [\"m*\"]\nresolver = \"2\"\n".to_string(),
    )];
    for at in 0..60 {
        files.push((
            format!("rs/m{at}/Cargo.toml"),
            manifest(&format!("a_member_{at}"), ""),
        ));
        files.push((
            format!("rs/m{at}/src/lib.rs"),
            "#[test]\nfn one() {\n    assert!(true);\n}\n".to_string(),
        ));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (&name[..], &text[..]))
        .collect();
    let dir = tree(&files);
    let out = dir.path().join("out");
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "out", "--no-check"]);
    assert_eq!(code, 0, "{all}");
    let port = std::fs::read_to_string(out.join("PORT.md")).expect("read PORT.md");
    assert!(port.len() <= 24 * 1024, "{}", port.len());
    assert!(section(&port, "Last step: tests").len() < 800, "{port}");
}

#[test]
fn a_crate_imported_whole_is_named() {
    let app = manifest(
        "app",
        "[dependencies]\ntokio = \"1\"\nrusqlite = \"0.31\"\n",
    );
    let mut main = "use tokio::task::*;\nuse rusqlite::{Connection, Result};\nfn one(_c: Connection) -> Result<i64> {\n    Ok(1)\n}\nfn main() {\n".to_string();
    for _ in 0..12 {
        main.push_str("    let _ = std::panic::catch_unwind(|| 1);\n");
    }
    main.push_str("    spawn_blocking(|| 1);\n}\n");
    let dir = tree(&[("rs/Cargo.toml", &app), ("rs/src/main.rs", &main)]);
    let (_, files) = import(&dir);
    let port = &files["PORT.md"];
    let decisions = section(port, "Decisions");
    holds(
        decisions,
        &["**`tokio`**: 1 errors, 1 uses in 1 files: `task::*` 1"],
    );
    assert!(!decisions.contains("not named in the code"), "{decisions}");
    assert!(!section(port, "Causes").contains("E0702"), "{port}");
    holds(port, &[" and 4 more, in `PORT-rest.md`"]);
    holds(&files["PORT-rest.md"], &["every place", "(Rust 18)"]);
}

#[test]
fn without_a_check_no_count_is_given() {
    let app = manifest(
        "app",
        "[dependencies]\nrayon = \"1\"\ntokio = \"1\"\nlog = \"0.4\"\n",
    );
    let main = "use rayon::prelude::*;\nfn main() {\n    tokio::spawn(1);\n}\n";
    let dir = tree(&[("rs/Cargo.toml", &app), ("rs/src/main.rs", main)]);
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "out", "--no-check"]);
    assert_eq!(code, 0, "{all}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("read PORT.md");
    assert!(!port.contains(" errors, "), "{port}");
    let decisions = section(&port, "Decisions");
    holds(
        decisions,
        &[
            "**`rayon`**: 1 uses in 1 files: `prelude::*` 1",
            "not named in the code: `log`",
        ],
    );
}

#[test]
fn what_is_cut_from_the_order_of_work_keeps_its_place() {
    let app = manifest("app", "");
    let mut files = vec![("rs/Cargo.toml".to_string(), app)];
    let mut root = String::new();
    for at in 0..50 {
        let name = format!("a_module_with_a_rather_long_name_{at}");
        root.push_str(&format!("mod {name};\n"));
        files.push((
            format!("rs/src/{name}.rs"),
            "pub fn go() {\n    missing();\n}\n".to_string(),
        ));
    }
    for at in 0..10 {
        let next = (at + 1) % 10;
        root.push_str(&format!("mod zz_member_{at};\n"));
        files.push((
            format!("rs/src/zz_member_{at}.rs"),
            format!("use crate::zz_member_{next}::go as next;\npub fn go() {{\n    missing();\n    next();\n}}\n"),
        ));
    }
    files.push(("rs/src/lib.rs".to_string(), root));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (&name[..], &text[..]))
        .collect();
    let (_, files) = import(&tree(&files));
    let shown = section(&files["PORT.md"], "Order of work");
    let rest = section(&files["PORT-rest.md"], "Order of work");
    assert!(
        !shown.contains("zz_member") || shown.contains("these use each other"),
        "{shown}"
    );
    holds(
        rest,
        &[
            "\n- `.`:\n  - ",
            "these use each other: ",
            "and with those: ",
        ],
    );
}
