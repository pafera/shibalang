//! What `shibac import` says is left (docs/design/importer.md §5.5, §5.6).

use std::collections::BTreeMap;

use serde_json::{json, Value};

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
        "[dependencies]\nureq = \"3\"\nmine = { package = \"whatlang\", version = \"1\" }\n\
         unused-one = \"1\"\nserde_json = \"1\"\n",
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "mod a;\nmod b;\nuse ureq::Agent;\n\nfn main() {\n    let n = Agent::new();\n    \
             a::a();\n    let x: i64 = \"a\";\n    \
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
    assert!(count("crate", "ureq") >= 2, "{causes:#?}");
    assert_eq!(count("crate", "whatlang"), 1, "{causes:#?}");
    assert_eq!(count("code", "expected `…`, found `…`"), 2, "{causes:#?}");
    let port = &files["PORT.md"];
    let decisions = section(port, "Decisions");
    holds(
        decisions,
        &[
            "**`ureq`**",
            "**`whatlang`**: 1 errors, 1 uses in 1 files: `parse` 1. No replacement is known",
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
        &["`unknown_name` 1", "from the crate `ureq`"],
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
             let a = 1; let b = 2; println!(\"{}\", a + b);\n        let k = env!(\"CARGO_CRATE_NAME\");\n    }\n}\n\
             fn main() { B.go(); A.go(); }\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let port = &files["PORT.md"];
    let lines: Vec<&str> = files["src/main.shiba"].lines().collect();
    let line = lines
        .iter()
        .position(|line| line.contains("CARGO_CRATE_NAME"))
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
fn fix_runs_before_the_check() {
    let app = manifest("app", "");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        ("rs/src/main.rs", "fn main() {\n    let _m = Mutex::new(1);\n    \
             println!(\"{:?}\", most(usize::MAX));\n}\n\nfn most(n: usize) -> Result<i64, Box<dyn std::error::Error>> {\n    \
             Ok(n as i64)\n}\n"),
    ]);
    let (_, files) = import(&dir);
    assert!(!files["src/main.shiba"].contains("use std"));
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "fixed", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).expect("read");
    let new = read("fixed/src/main.shiba");
    assert!(new.contains("use std::sync::Mutex"));
    // `shibac fix` alone makes it `try_from`, which fails here.
    assert!(new.contains("n as i64"), "{new}");
    let port = read("fixed/PORT.md");
    holds(&port, &["`shibac fix` "]);
}

#[test]
fn a_macro_of_a_crate_counts_for_the_crate() {
    let app = manifest("app", "[dependencies]\ntokio = \"1\"\nfutures = \"0.3\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "use futures::pin_mut;\nmacro_rules! own { ($($t:tt)*) => { ${count($t)} } }\n\nfn main() {\n    \
             tokio::join!(1);\n    pin_mut!(b);\n    own!();\n}\n",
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
    assert!(causes.contains(&("crate", "tokio")), "{causes:#?}");
    assert!(causes.contains(&("crate", "futures")), "{causes:#?}");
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
    let app = manifest("app", "[dependencies]\nlog = \"0.4\"\nureq = \"3\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "mod log;\n#[cfg(unix)]\nmod plat;\nuse log::missing;\nuse ureq::Agent;\nfn main() {\n    missing();\n    let _n = Agent::new();\n}\n",
        ),
        ("rs/src/log.rs", "pub fn there() {}\n"),
        ("rs/src/plat.rs", "pub fn go() {}\n"),
    ]);
    let (_, files) = import(&dir);
    let causes = section(&files["PORT.md"], "Causes");
    holds(causes, &["from the crate `ureq`"]);
    assert!(!causes.contains("from the crate `log`"), "{causes}");
    assert!(!causes.contains("cannot find `…`: `Agent`"), "{causes}");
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
        "[dependencies]\nrayon = \"1\"\nrusqlite = \"0.31\"\n",
    );
    let mut main = "use rayon::prelude::*;\nuse rusqlite::{Connection, Result};\nfn one(_c: Connection) -> Result<i64> {\n    Ok(1)\n}\nfn main() {\n".to_string();
    for _ in 0..12 {
        main.push_str("    let _ = std::panic::catch_unwind(|| 1);\n");
    }
    main.push_str("    join(|| 1, || 2);\n}\n");
    let dir = tree(&[("rs/Cargo.toml", &app), ("rs/src/main.rs", &main)]);
    let (_, files) = import(&dir);
    let port = &files["PORT.md"];
    let decisions = section(port, "Decisions");
    holds(
        decisions,
        &["**`rayon`**: 1 errors, 1 uses in 1 files: `prelude::*` 1"],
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

/// `shibac import` with these packages bundled.
fn import_with(packages: &[&str], files: &[(&str, &str)]) -> (Value, BTreeMap<String, String>) {
    let dir = tree(files);
    for name in packages {
        let root = dir.path().join("home/packages").join(name);
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        let text =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n");
        std::fs::write(root.join("shiba.toml"), text).expect("write");
        let text = "pub mod ops\n\npub struct Sum {\n    pub total: i64,\n}\n";
        std::fs::write(root.join("src/lib.shiba"), text).expect("write");
        let text =
            "pub fn add(a: i64, b: i64) -> crate::Sum {\n    crate::Sum { total: a + b }\n}\n";
        std::fs::write(root.join("src/ops.shiba"), text).expect("write");
    }
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .env("SHIBA_HOME", dir.path().join("home"))
        .args(["import", "rs", "out", "--json"])
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data: Value = serde_json::from_str(&text).expect("JSON");
    let mut out = BTreeMap::new();
    for name in [
        "PORT.md",
        "shiba.toml",
        "src/main.shiba",
        "app/shiba.toml",
        "other/shiba.toml",
    ] {
        if let Ok(text) = std::fs::read_to_string(dir.path().join("out").join(name)) {
            out.insert(name.to_string(), text);
        }
    }
    (data["data"].clone(), out)
}

const USES_TINY: &str =
    "use tiny_sum::{ops, Sum};\n\nfn main() {\n    let s: Sum = ops::add(1, 2);\n    \
                         println!(\"{} {}\", s.total, tiny_sum::ops::add(3, 4).total);\n}\n";

#[test]
fn a_bundled_stand_in_becomes_a_dependency() {
    let app = manifest(
        "app",
        "[dependencies]\ntiny-sum = \"1\"\ntiny-idle = \"1\"\n",
    );
    let files = [
        ("rs/Cargo.toml", app.as_str()),
        ("rs/src/main.rs", USES_TINY),
    ];
    let (data, out) = import_with(&["rs_tiny_sum", "rs_tiny_idle"], &files);
    assert_eq!(data["errors"], 0, "{data:#}\n{out:#?}");
    let package = &data["packages"][0];
    assert_eq!(package["provided"], json!({"tiny-sum": "rs_tiny_sum"}));
    let unmapped = package["unmapped"].as_array().expect("unmapped");
    assert_eq!(unmapped.len(), 1, "{unmapped:?}");
    let written = &out["shiba.toml"];
    holds(
        written,
        &["\ntiny_sum = { path = ", "package = \"rs_tiny_sum\""],
    );
    assert!(!written.contains("idle"), "{written}");
    let port = &out["PORT.md"];
    holds(
        section(port, "What the importer changed"),
        &["`tiny-sum` is now the bundled package `rs_tiny_sum`"],
    );
    assert!(!section(port, "Decisions").contains("tiny-sum"), "{port}");

    // Not bundled: advice, as for any other crate.
    let (data, out) = import_with(&[], &files);
    assert!(data["errors"].as_u64() > Some(0), "{data:#}");
    assert!(!out["shiba.toml"].contains("tiny"), "{}", out["shiba.toml"]);
    holds(section(&out["PORT.md"], "Decisions"), &["**`tiny-sum`**"]);
}

#[test]
fn a_stand_in_has_the_name_the_code_uses() {
    let app = manifest(
        "app",
        "[dependencies]\nsums = { package = \"tiny-sum\", version = \"1\" }\ntime = \"1\"\n",
    );
    let main = "use sums::ops;\nuse time::ops::add;\n\nfn main() {\n    println!(\"{}\", ops::add(1, 2).total);\n    \
                println!(\"{}\", time::ops::add(1, 2).total);\n    println!(\"{}\", add(1, 2).total);\n}\n";
    let (data, out) = import_with(
        &["rs_tiny_sum", "rs_time"],
        &[("rs/Cargo.toml", &app), ("rs/src/main.rs", main)],
    );
    // `std` has a `time`, so that crate is called something else.
    let wanted = ["\nsums = { path = ", "\ntime_crate = { path = "];
    holds(&out["shiba.toml"], &wanted);
    let text = &out["src/main.shiba"];
    holds(
        text,
        &["time_crate::ops::add(1, 2)", "use time_crate::ops::add"],
    );
    assert_eq!(data["errors"], 0, "{data:#}\n{text}");
}

#[test]
fn a_dependency_name_cannot_write_into_the_manifest() {
    let key = r#""x = { path = 'y' }\n[build]\nz""#;
    let deps = format!(
        "[dependencies]\ntiny-sum = \"1\"\n{key} = {{ package = \"tiny-sum\", version = \"1\" }}\n"
    );
    let app = manifest("app", &deps);
    let files = [
        ("rs/Cargo.toml", app.as_str()),
        ("rs/src/main.rs", USES_TINY),
    ];
    let (data, out) = import_with(&["rs_tiny_sum"], &files);
    assert_eq!(data["errors"], 0, "{data:#}");
    let written = &out["shiba.toml"];
    assert!(!written.contains("build"), "{written}");
    assert!(!written.contains("path = 'y'"), "{written}");
}

#[test]
fn each_package_gets_the_stand_ins_it_names() {
    let app = manifest("app", "[dev-dependencies]\ntiny-sum = \"1\"\n");
    let other = manifest("other", "[dependencies]\ntiny-sum = \"1\"\n");
    let test = "fn main() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        \
                assert_eq!(tiny_sum::ops::add(1, 2).total, 3);\n    }\n}\n";
    let (data, out) = import_with(
        &["rs_tiny_sum"],
        &[
            (
                "rs/Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"other\"]\n",
            ),
            ("rs/app/Cargo.toml", &app),
            ("rs/app/src/main.rs", test),
            ("rs/other/Cargo.toml", &other),
            (
                "rs/other/src/main.rs",
                "use tiny_sum::missing;\n\nfn main() {\n    missing();\n}\n",
            ),
        ],
    );
    let text = &out["app/shiba.toml"];
    holds(text, &["[dev-dependencies]\ntiny_sum = "]);
    assert!(!text.contains("[dependencies]"), "{text}");
    holds(&out["other/shiba.toml"], &["[dependencies]\ntiny_sum = "]);
    // What a stand-in lacks stays an error, and is said.
    assert_eq!(data["packages"][1]["errors"], 2, "{data:#}");
    holds(
        section(&out["PORT.md"], "Decisions"),
        &[
            "**`tiny-sum`**: 2 errors",
            "The package `rs_tiny_sum` stands in for it",
        ],
    );
}

#[test]
fn a_call_is_told_by_the_crate_and_module_it_goes_to() {
    let tokio = "[dependencies]\ntokio = { version = \"1\", features = [\"full\"] }\n";
    let app =
        format!("{tokio}util = {{ path = \"../util\" }}\nother = {{ path = \"../other\" }}\n");
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"util\", \"other\"]\nresolver = \"2\"\n",
        ),
        ("rs/app/Cargo.toml", &manifest("app", &app)),
        ("rs/util/Cargo.toml", &manifest("util", tokio)),
        ("rs/other/Cargo.toml", &manifest("other", tokio)),
        (
            "rs/app/src/main.rs",
            "mod jobs;\nmod user;\n#[tokio::main]\nasync fn main() {\n    let _ = util::start().await;\n    \
             other::util::start().await;\n    user::go().await;\n}\n",
        ),
        ("rs/app/src/jobs.rs", "pub use tokio::spawn as begin;\npub use util::start;\n"),
        (
            "rs/app/src/user.rs",
            "use crate::jobs::*;\nmod fake {\n    pub async fn start() {}\n}\npub async fn go() {\n    \
             let _ = start().await;\n    fake::start().await;\n    let _ = begin(async {}).await;\n}\n",
        ),
        // The module `util` of another crate, with the names of the crate `util`.
        ("rs/other/src/lib.rs", "pub mod util {\n    pub async fn start() {}\n}\n"),
        (
            "rs/util/src/lib.rs",
            "pub fn start() -> tokio::task::JoinHandle<()> {\n    tokio::spawn(async {})\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    holds(
        &files["app/src/main.shiba"],
        &[
            "let _ = util::start().wait_task()\n",
            "    other::util::start()\n",
        ],
    );
    holds(
        &files["app/src/user.shiba"],
        &[
            "let _ = start().wait_task()\n",
            "    fake::start()\n",
            "begin(fn() {}).wait_task()\n",
        ],
    );
}

#[test]
fn a_type_too_big_in_a_dependency_is_no_program_without_errors() {
    let a = manifest("a", "");
    let b = manifest("b", "[dependencies]\na = { path = \"../a\" }\n");
    let big = "pub fn f<T>() -> usize {\n    std::mem::size_of::<[T; 2305843009213693952]>()\n}\n";
    let calls = "fn main() {\n    println!(\"{}\", a::f::<u64>());\n}\n";
    let tested = format!("{calls}\n#[test]\nfn t() {{}}\n");
    let two = [
        ("rs/b/src/bin/one.rs", "fn main() {}\n"),
        ("rs/b/src/bin/two.rs", calls),
    ];
    for (own, wanted) in [
        (
            &[("rs/b/src/main.rs", tested.as_str())][..],
            "| 6 | 1 | not known: ",
        ),
        (&two[..], "`two` not known"),
    ] {
        let mut files = vec![
            (
                "rs/Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
            ),
            ("rs/a/Cargo.toml", a.as_str()),
            ("rs/a/src/lib.rs", big),
            ("rs/b/Cargo.toml", b.as_str()),
        ];
        files.extend(own);
        let (_, files) = import(&tree(&files));
        let state = section(&files["PORT.md"], "State").to_string();
        assert!(state.contains(wanted), "{wanted}: {state}");
    }
}
