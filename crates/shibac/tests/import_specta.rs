//! R54: a program that writes TypeScript with `specta` writes the same after import: each
//! `.txt` is the output of the Rust program beside it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::import::{findings, has, import, import_tauri, shibac, tree};

const TAURI: &str = "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n\
     tauri = \"2\"\nspecta = { version = \"=2.0.0-rc.22\", features = [\"derive\", \"function\"] }\n\
     specta-typescript = \"0.0.9\"\n\
     tauri-specta = { version = \"=2.0.0-rc.21\", features = [\"derive\", \"typescript\"] }\n";

fn manifest(name: &str, crates: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{crates}"
    )
}

/// The path and text of the file with `part`.
#[track_caller]
fn with<'a>(files: &'a BTreeMap<String, String>, part: &str) -> (&'a str, &'a str) {
    let mut all = files.iter().filter(|(path, _)| path.contains("src/"));
    let found = all.find(|(_, text)| text.contains(part));
    let (path, text) = found.unwrap_or_else(|| panic!("no {part} in {files:#?}"));
    (path, text)
}

/// [`shibac`] for a command that builds Tauri, which has a `build.shiba`.
fn built(dir: &Path, args: &[&str]) -> (i32, String) {
    let output = crate::shibac_build_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let all = text + &String::from_utf8_lossy(&output.stderr);
    (output.status.code().unwrap_or(-1), all)
}

/// Where the project went without `shibac fix`, and as an import does it by itself.
#[track_caller]
fn places(dir: &tempfile::TempDir) -> [PathBuf; 2] {
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "whole", "--json"]);
    assert_eq!(code, 0, "{all}");
    [dir.path().join("out"), dir.path().join("whole")]
}

#[track_caller]
fn same(name: &str, crates: &str, files: &[(&str, &str)], wanted: &str) {
    let manifest = manifest(name, crates);
    let dir = tree(&[&[("rs/Cargo.toml", manifest.as_str())], files].concat());
    let (data, _) = import(&dir);
    let found = findings(&data);
    let wrong = |one: &String| one.contains("TypeScript") || one.contains("importer bug");
    assert!(!found.iter().any(wrong), "{found:#?}");
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        assert_eq!(code, 0, "{all}");
        for (line, (got, wanted)) in all.lines().zip(wanted.lines()).enumerate() {
            assert_eq!(got, wanted, "line {}", line + 1);
        }
        assert!(all.starts_with(wanted), "{all}");
    }
}

#[test]
fn every_form_of_a_type_has_the_same_text() {
    same(
        "forms",
        "serde = { version = \"1\", features = [\"derive\", \"rc\"] }\nserde_json = \"1\"\n\
         chrono = { version = \"0.4\", features = [\"serde\"] }\n\
         uuid = { version = \"1\", features = [\"serde\"] }\n\
         url = { version = \"2\", features = [\"serde\"] }\n\
         specta = { version = \"=2.0.0-rc.22\", features = [\"derive\", \"chrono\", \"uuid\"] }\n\
         specta-typescript = \"0.0.9\"\n",
        &[
            (
                "rs/src/main.rs",
                include_str!("import_fixtures/specta/forms.rs"),
            ),
            (
                "rs/src/more.rs",
                include_str!("import_fixtures/specta/more.rs"),
            ),
        ],
        include_str!("import_fixtures/specta/forms.txt"),
    );
}

#[test]
fn commands_events_and_constants_have_the_same_text() {
    same(
        "app",
        TAURI,
        &[
            (
                "rs/src/main.rs",
                include_str!("import_fixtures/specta/app.rs"),
            ),
            (
                "rs/src/notes.rs",
                include_str!("import_fixtures/specta/notes.rs"),
            ),
        ],
        include_str!("import_fixtures/specta/app.txt"),
    );
}

/// Through a prelude, an alias and another package of the project, and beside types of the
/// same name in a function.
#[test]
fn types_of_other_crates_are_known_by_any_way() {
    let base = manifest(
        "base",
        "chrono = \"0.4\"\nuuid = \"1\"\n\
         specta = { version = \"=2.0.0-rc.22\", features = [\"derive\", \"chrono\", \"uuid\"] }\n",
    );
    same(
        "far",
        "base = { path = \"base\" }\nchrono = \"0.4\"\nurl = \"2\"\nuuid = \"1\"\n\
         specta = { version = \"=2.0.0-rc.22\", features = [\"derive\", \"url\"] }\n\
         specta-typescript = \"0.0.9\"\n",
        &[
            ("rs/base/Cargo.toml", &base),
            (
                "rs/base/src/lib.rs",
                include_str!("import_fixtures/specta/base.rs"),
            ),
            (
                "rs/src/main.rs",
                include_str!("import_fixtures/specta/far.rs"),
            ),
        ],
        include_str!("import_fixtures/specta/far.txt"),
    );
}

/// Most of the types are from a script that chose the parameters by chance.
#[test]
fn defaults_of_parameters_have_the_same_text() {
    same(
        "defaults",
        "chrono = \"0.4\"\n\
         specta = { version = \"=2.0.0-rc.22\", features = [\"derive\", \"chrono\"] }\n\
         specta-typescript = \"0.0.9\"\n",
        &[(
            "rs/src/main.rs",
            include_str!("import_fixtures/specta/defaults.rs"),
        )],
        include_str!("import_fixtures/specta/defaults.txt"),
    );
}

const NAMED: &str = include_str!("import_fixtures/specta/named.rs");

fn dated() -> String {
    let dates = "chrono = { version = \"0.4\", features = [\"serde\"] }\n";
    TAURI.replace("\"function\"]", "\"function\", \"chrono\"]") + dates
}

#[test]
fn names_that_another_module_gives_on_are_known() {
    let wanted = include_str!("import_fixtures/specta/named.txt");
    same("app", &dated(), &[("rs/src/main.rs", NAMED)], wanted);
}

#[test]
fn a_name_that_is_given_on_goes_without_an_export() {
    let start = NAMED.find("    /// The trait itself.").expect("the bound");
    let end = start + NAMED[start..].find("\n}\n").expect("its module's end") + 1;
    let main = NAMED.find("fn main() {").expect("main");
    let main = format!(
        "{}{}fn main() {{\n    let _ = lists::builder().invoke_handler();\n    println!(\"ran\");\n}}\n",
        &NAMED[..start],
        &NAMED[end..main]
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", &dated())),
        ("rs/src/main.rs", &main),
    ]);
    import(&dir);
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        assert!(code == 0 && all.starts_with("ran\n"), "{all}");
    }
}

/// The program itself names `specta` only in its `Cargo.toml`.
#[test]
fn a_prelude_of_another_package_is_enough() {
    let specta = "specta = { version = \"=2.0.0-rc.22\", features = [\"derive\"] }\n";
    let types = manifest("types", specta);
    same(
        "only",
        &format!("types = {{ path = \"types\" }}\nspecta-typescript = \"0.0.9\"\n{specta}"),
        &[
            ("rs/types/Cargo.toml", &types),
            (
                "rs/types/src/lib.rs",
                include_str!("import_fixtures/specta/types.rs"),
            ),
            (
                "rs/src/main.rs",
                include_str!("import_fixtures/specta/only.rs"),
            ),
        ],
        include_str!("import_fixtures/specta/only.txt"),
    );
}

/// `sqlx` has a derive of that name, too.
#[test]
fn a_type_of_another_crate_is_not_reported() {
    let crates = format!("{TAURI}sqlx = {{ version = \"0.8\", features = [\"sqlite\"] }}\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", &crates)),
        (
            "rs/src/main.rs",
            "mod a {\n    use sqlx::Type;\n    \
             #[derive(Clone, Copy, Type)]\n    #[repr(i64)]\n    pub enum K { One = 1 }\n}\n\
             #[derive(specta::Type)]\nstruct Own(bool);\n\
             fn main() {\n    let ts = specta_typescript::Typescript::default();\n    \
             println!(\"{}\", specta_typescript::export::<Own>(&ts).unwrap());\n    \
             println!(\"{}\", a::K::One as i64);\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    assert!(
        !found.iter().any(|one| one.contains("TypeScript")),
        "{found:#?}"
    );
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        let wanted = "export type Own = boolean\n1\n";
        assert!(code == 0 && all.starts_with(wanted), "{all}");
    }
}

const GLOBS: [(&str, &str); 3] = [
    (
        "rs/src/main.rs",
        include_str!("import_fixtures/specta/globs.rs"),
    ),
    (
        "rs/src/commands.rs",
        include_str!("import_fixtures/specta/commands.rs"),
    ),
    (
        "rs/src/prelude.rs",
        include_str!("import_fixtures/specta/prelude.rs"),
    ),
];

#[test]
fn names_that_come_by_a_glob_or_a_module_are_known() {
    let wanted = include_str!("import_fixtures/specta/globs.txt");
    same("app", TAURI, &GLOBS, wanted);
}

#[test]
fn such_names_go_without_an_export() {
    let main = GLOBS[0].1;
    let start = main.find("    let ts = ").expect("the export");
    let main = format!(
        "{}    let _ = builder().invoke_handler();\n    println!(\"ran\");\n}}\n",
        &main[..start]
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        ("rs/src/main.rs", &main),
        GLOBS[1],
        GLOBS[2],
    ]);
    let (_, files) = import(&dir);
    for (path, text) in files.iter().filter(|(path, _)| path.contains("src/")) {
        assert!(!text.contains("impl specta::Type"), "{path}: {text}");
    }
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        assert!(code == 0 && all.starts_with("ran\n"), "{all}");
    }
}

/// A derive that is dropped without a description is in the report.
#[test]
fn a_derive_that_nothing_explains_is_told() {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        (
            "rs/src/main.rs",
            "mod a;\nfn main() {\n    let ts = specta_typescript::Typescript::default();\n    \
             println!(\"{}\", specta_typescript::export::<a::A>(&ts).is_ok());\n}\n",
        ),
        (
            "rs/src/a.rs",
            "mod b { pub use specta::Type; }\nuse far::gone::*;\n#[derive(Type)]\npub struct A(i32);\n",
        ),
    ]);
    let (data, _) = import(&dir);
    has(
        &findings(&data),
        "`A` has no TypeScript: whether its `Type` is that of `specta` is not known",
    );
}

/// The impls have the condition of the export, also that of its module.
#[test]
fn a_condition_that_asks_for_debug_is_copied() {
    let cfg = "#[cfg(all(debug_assertions, not(target_os = \"android\")))]";
    let main = format!(
        "{cfg}\nmod export;\n#[derive(specta::Type)]\nstruct Own(bool);\n\
         fn main() {{\n    {cfg}\n    export::show();\n    println!(\"{{}}\", Own(true).0);\n}}\n"
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        ("rs/src/main.rs", &main),
        (
            "rs/src/export.rs",
            "// ─\npub fn show() {\n    let ts = specta_typescript::Typescript::default();\n    \
             println!(\"{}\", specta_typescript::export::<super::Own>(&ts).unwrap());\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let (_, text) = with(&files, "impl specta::Type for Own");
    assert!(
        text.contains(&format!("{cfg}\nimpl specta::Type for Own")),
        "{text}"
    );
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        let wanted = "export type Own = boolean\ntrue\n";
        assert!(code == 0 && all.starts_with(wanted), "{all}");
        // `--release` needs LLVM.
        if !cfg!(feature = "llvm") {
            continue;
        }
        let (code, all) = built(&place, &["run", "--release"]);
        assert!(code == 0 && all.starts_with("true\n"), "{all}");
    }
}

/// Where the project has `serde_json` do so.
#[test]
fn a_constant_keeps_its_order_when_asked() {
    let crates = TAURI.replace(
        "serde_json = \"1\"",
        "serde_json = { version = \"1\", features = [\"preserve_order\"] }",
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", &crates)),
        (
            "rs/src/main.rs",
            "#[derive(serde::Serialize, specta::Type)]\nstruct Size {\n    width: f32,\n    height: u8,\n}\n\
             fn main() {\n    let size = Size { width: 0.5, height: 6 };\n    \
             let builder = tauri_specta::Builder::<tauri::Wry>::new().constant(\"size\", size);\n    \
             println!(\"{}\", builder.export_str(specta_typescript::Typescript::default()).unwrap());\n}\n",
        ),
    ]);
    import(&dir);
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        let wanted = "size = {\"width\":0.5,\"height\":6} as const;";
        assert!(code == 0 && all.contains(wanted), "{all}");
    }
}

/// The program's own types are described only in its tests; those of a library that it uses
/// always, as a library's tests do not run then.
#[test]
fn what_only_tests_export_is_only_in_tests() {
    let app = manifest("app", TAURI) + "near = { path = \"near\" }\n";
    let near = manifest(
        "near",
        "specta = { version = \"2.0.0-rc.22\", features = [\"derive\"] }\n",
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &app),
        ("rs/near/Cargo.toml", &near),
        (
            "rs/near/src/lib.rs",
            "#[derive(specta::Type)]\npub struct Near(pub i32);\n",
        ),
        (
            "rs/src/main.rs",
            "use tauri_specta::{collect_commands, Builder};\n\
             #[derive(serde::Serialize, specta::Type)]\nstruct Own(bool);\n\
             #[tauri::command]\n#[specta::specta]\nfn get() -> Own {\n    Own(near::Near(1).0 == 1)\n}\n\
             fn builder() -> Builder<tauri::Wry> {\n    \
             Builder::<tauri::Wry>::new()\n        .commands(collect_commands![get])\n        \
             .typ::<near::Near>()\n}\n\
             fn main() {\n    let _ = builder().invoke_handler();\n    println!(\"ran\");\n}\n\
             #[cfg(test)]\nmod tests {\n    #[test]\n    fn the_text() {\n        \
             let ts = specta_typescript::Typescript::default();\n        \
             let text = super::builder().export_str(ts).unwrap();\n        \
             for part in [\"async get() : Promise<Own>\", \"type Own = boolean\", \"type Near = number\"] {\n            \
             assert!(text.contains(part), \"{text}\");\n        }\n    }\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let (path, text) = with(&files, "struct Own");
    let (_, made) = with(&files, "impl specta::Type for Own");
    let words = [text, made].join(" ");
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    for wanted in [
        "#[cfg(test)] impl specta::Type for Own",
        "#[cfg(test)] pub(package) fn get__specta(",
        "#[cfg(test)] let commands = commands.described(",
        "#[cfg(test)] let typed = typed.typ::<near::Near>()",
    ] {
        assert!(words.contains(wanted), "no {wanted} in {text}");
    }
    let (_, near) = with(&files, "impl specta::Type for Near");
    assert!(near.contains("impl specta::Type for Near"), "{near}");
    assert!(!near.contains("cfg"), "{near}");
    let inner = path.strip_suffix("src/main.shiba").expect("the program");
    for place in places(&dir) {
        let place = place.join(inner);
        let (code, all) = built(&place, &["test"]);
        assert!(code == 0 && all.contains("1 passed"), "{all}\n{text}");
        let (code, all) = built(&place, &["run"]);
        assert!(code == 0 && all.starts_with("ran\n"), "{all}");
    }
}

/// What describes types and commands is in a child of each module, which sees its private items.
/// The module has only what a person writes, and one line for all of it.
#[test]
fn what_is_made_has_a_file_of_its_own() {
    let shown = "type Shown = { of: Hidden; far: Top; all: number[] }";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        (
            "rs/src/main.rs",
            "mod notes;\nmod bare;\nuse tauri_specta::{collect_commands, Builder};\n\
             /// At the top.\n#[derive(serde::Serialize, specta::Type)]\nstruct Top(bool);\n\
             fn main() {\n    let builder = Builder::<tauri::Wry>::new()\n        \
             .commands(collect_commands![notes::show, notes::inner::two, bare::none]);\n    \
             println!(\"{}\", builder.export_str(specta_typescript::Typescript::default()).unwrap());\n}\n",
        ),
        (
            "rs/src/notes.rs",
            "//! Notes.\nuse std::collections::BTreeMap;\nuse serde::Serialize;\n\n\
             #[derive(Serialize, specta::Type)]\nstruct Hidden { by: BTreeMap<String, u8> }\n\n\
             type All = Vec<u8>;\n\n\
             #[derive(Serialize, specta::Type)]\npub struct Shown { of: self::Hidden, far: super::Top, all: All }\n\n\
             fn made() -> Shown {\n    Shown { of: Hidden { by: BTreeMap::new() }, far: super::Top(true), all: vec![] }\n}\n\n\
             #[tauri::command]\n#[specta::specta]\npub(super) fn show(far: Option<super::Top>) -> Shown {\n    \
             let _ = far;\n    made()\n}\n\n\
             #[tauri::command]\n#[specta::specta]\npub fn count() -> usize {\n    1\n}\n\n\
             pub mod inner {\n    #[tauri::command]\n    #[specta::specta]\n    pub fn two() -> u8 {\n        2\n    }\n}\n",
        ),
        (
            "rs/src/bare.rs",
            "#[tauri::command]\n#[specta::specta]\npub async fn none() {}\n",
        ),
    ]);
    // A command reads each argument.
    let rust = fs::read_to_string(dir.path().join("rs/src/main.rs")).expect("main.rs");
    let rust = rust.replace(
        "(serde::Serialize,",
        "(serde::Serialize, serde::Deserialize,",
    );
    fs::write(dir.path().join("rs/src/main.rs"), rust).expect("main.rs");
    let (data, files) = import_tauri(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    for (module, rust) in [("main", "main"), ("notes", "notes"), ("bare", "bare")] {
        let text = &files[&format!("src/{module}.shiba")];
        let (own, inner) = text.split_once("mod inner").unwrap_or((text, ""));
        for gone in [
            "shiba_generated",
            "specta::Type for",
            "fn show__specta",
            "fn show__command",
        ] {
            assert!(!own.contains(gone), "{gone} in {text}");
        }
        assert_eq!(
            inner.contains("fn two__command"),
            module == "notes",
            "{text}"
        );
        let child = if module == "main" { "" } else { module };
        let place = Path::new("src").join(child).join("bindings.shiba");
        let made = &files[&place.to_string_lossy().replace('\\', "/")];
        let first = made.lines().next().expect("a line");
        assert!(first.contains("Generated by `shibac import`"), "{made}");
        assert!(first.contains(&format!("src/{rust}.rs`")), "{made}");
        // One line names all, and none is there where nothing is named.
        let names = text
            .lines()
            .filter(|line| line.contains("bindings::*"))
            .count();
        assert_eq!(names, usize::from(module != "main"), "{text}");
    }
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        assert_eq!(code, 0, "{all}");
        let words = all.split_whitespace().collect::<Vec<_>>().join(" ");
        for wanted in [
            shown,
            "async show(far: Top | null) : Promise<Shown>",
            "async two()",
            "async none()",
        ] {
            assert!(words.contains(wanted), "no {wanted} in {all}");
        }
    }
}

/// The child has another name if the project has that one.
#[test]
fn the_file_for_what_is_made_takes_no_name_of_the_project() {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        (
            "rs/src/main.rs",
            "mod bindings;\n#[tauri::command]\nfn get() -> u8 {\n    bindings::ONE\n}\n\
             fn main() {\n    println!(\"{}\", tauri::generate_handler![get].len());\n}\n",
        ),
        ("rs/src/bindings.rs", "pub const ONE: u8 = 1;\n"),
    ]);
    let (data, files) = import_tauri(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let made = &files["src/generated_bindings.shiba"];
    assert!(made.contains("fn get__command()"), "{made}");
    assert!(!files["src/bindings.shiba"].contains("Generated"));
}

/// Nothing describes the types of a program that exports nothing.
#[test]
fn without_an_export_the_derives_go() {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", TAURI)),
        (
            "rs/src/main.rs",
            "use tauri_specta::{collect_commands, collect_events, Builder, Event};\n\
             #[derive(Clone, serde::Serialize, specta::Type, Event)]\nstruct Own(#[specta(inline)] bool);\n\
             #[tauri::command]\n#[specta::specta]\nfn get() -> Own {\n    Own(true)\n}\n\
             fn builder() -> Builder<tauri::Wry> {\n    \
             Builder::<tauri::Wry>::new()\n        .commands(collect_commands![get])\n        \
             .events(collect_events![Own])\n        .typ::<Own>()\n}\n\
             fn main() {\n    let _ = builder().invoke_handler();\n    println!(\"{}\", Own::NAME);\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let text = &files["src/main.shiba"];
    for gone in ["specta::Type", "__specta", "typ::"] {
        assert!(!text.contains(gone), "{gone} in {text}");
    }
    for place in places(&dir) {
        let (code, all) = built(&place, &["run"]);
        assert!(code == 0 && all.starts_with("own\n"), "{all}\n{text}");
    }
}

/// What is not known is told, and the export does not compile.
#[test]
fn a_type_that_is_not_known_is_told() {
    let crates = "specta = { version = \"2.0.0-rc.22\", features = [\"derive\"] }\n\
         specta-typescript = \"0.0.9\"\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", crates)),
        (
            "rs/src/main.rs",
            "use specta::Type;\n#[derive(Type)]\n#[specta(remote = other::B)]\nstruct A { a: i32 }\n\
             #[derive(Type)]\nstruct C { f: fn(i32) -> i32 }\n\
             fn main() {\n    let ts = specta_typescript::Typescript::default();\n    \
             println!(\"{}\", specta_typescript::export::<C>(&ts).unwrap());\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    has(&found, "`A` has no TypeScript: `remote` is not known here");
    has(
        &found,
        "`C` has no TypeScript: a type of it is not known here",
    );
    let (code, all) = built(&dir.path().join("out"), &["check"]);
    assert!(code != 0 && all.contains("NamedType"), "{all}");
}
