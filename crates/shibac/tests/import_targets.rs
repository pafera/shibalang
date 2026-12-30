//! What `shibac import` makes of a project's macros, integers, examples, benches, profiles and
//! folders (docs/design/importer.md §5.2, §5.3, §7).

use tempfile::TempDir;

use crate::import::{import, shibac, tree};

fn manifest(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
}

#[track_caller]
fn holds(text: &str, wanted: &[&str]) {
    for wanted in wanted {
        assert!(text.contains(wanted), "no `{wanted}` in {text}");
    }
}

#[track_caller]
fn lacks(text: &str, unwanted: &[&str]) {
    for unwanted in unwanted {
        assert!(!text.contains(unwanted), "`{unwanted}` in {text}");
    }
}

/// A project with a macro crate that uses `syn`, whose program is `main`.
fn with_macros(main: &str) -> TempDir {
    let app = manifest(
        "app",
        "[dependencies]\nnamed-derive = { path = \"../named\" }\n",
    );
    let named = manifest(
        "named-derive",
        "[lib]\nproc-macro = true\n[dependencies]\nsyn = \"2\"\nquote = \"1\"\n",
    );
    let lib = r#"
use proc_macro::TokenStream;

#[proc_macro_derive(Named, attributes(named))]
pub fn named(input: TokenStream) -> TokenStream {
    let item = syn::parse_macro_input!(input as syn::DeriveInput);
    let name = &item.ident;
    quote::quote! { impl #name { pub const NAME: &'static str = "x"; } }.into()
}

#[proc_macro_attribute]
pub fn traced(_: TokenStream, item: TokenStream) -> TokenStream { item }
"#;
    tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"named\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        ("rs/app/src/main.rs", main),
        ("rs/named/Cargo.toml", &named),
        ("rs/named/src/lib.rs", lib),
    ])
}

/// What the command prints, and `PORT.md`.
fn screen(dir: &TempDir, more: &[&str]) -> (String, String) {
    let args = [&["import", "rs", "seen"], more].concat();
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let port = std::fs::read_to_string(dir.path().join("seen/PORT.md")).expect("PORT.md");
    (all, port)
}

#[test]
fn a_derive_that_was_not_run_is_the_first_step() {
    let dir = with_macros(
        "use named_derive::Named;\n\n#[derive(Named)]\nstruct Row;\n\nfn main() {\n    let _ = \
         Row;\n    println!(\"{}\", Row::NAME);\n}\n",
    );
    let (all, port) = screen(&dir, &[]);
    let first = "import again with `--run-macros`: it runs the project's own derive `Named`, \
                 which at least ";
    holds(&all, &[&format!("1. {first}")]);
    holds(&port, &[&format!("**First step:** {first}")]);
    for text in [&all, &port] {
        holds(text, &["errors come from. That runs code of the project"]);
        lacks(text, &["`traced`"]);
    }
    lacks(&all, &["`syn`", "`quote`"]);
    lacks(&port, &["`shibac add", "`quote`"]);
}

#[test]
fn no_first_step_without_a_derive_to_run() {
    // The derive is not used, and no option runs an attribute.
    let dir = with_macros(
        "#[named_derive::traced]\nfn go() -> i64 {\n    1\n}\n\nfn main() {\n    \
         println!(\"{}\", go());\n}\n",
    );
    let (all, port) = screen(&dir, &[]);
    for text in [&all, &port] {
        lacks(text, &["import again with", "First step"]);
    }
    holds(
        &port,
        &["the project's own macro `traced` was not run, also not by `--run-macros`"],
    );
}

/// The text of `main` after the import, `PORT.md`, and what the program prints.
fn ran(main: &str) -> (String, String, String) {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        ("rs/src/main.rs", main),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    (
        files["src/main.shiba"].clone(),
        files["PORT.md"].clone(),
        all,
    )
}

#[test]
fn an_integer_whose_type_shows_gets_it() {
    let (text, port, all) = ran(r#"
fn size<T>(_: T) -> usize {
    std::mem::size_of::<T>()
}

fn main() {
    println!("{}", 1 << 31);
    println!("{:x}", -1);
    println!("{}", size(1));
    let mut n = 0;
    for word in "a b c".split(' ') {
        n += word.len() as i32 * 0 + 1;
    }
    println!("{n}");
    let mut count = 0;
    for _ in "abc".chars() {
        count += 1;
    }
    println!("{count}");
    let bits = 6;
    println!("{:?}", bits.to_string());
}
"#);
    assert!(
        all.starts_with("-2147483648\nffffffff\n4\n3\n3\n\"6\"\n"),
        "{all}"
    );
    holds(
        &text,
        &[
            "1i32 << 31",
            "-1i32",
            "size(1i32)",
            "let mut count = 0i32\n",
            "let bits = 6\n",
        ],
    );
    lacks(&port, &["An integer that nothing gives a type"]);
}

#[test]
fn an_integer_of_which_only_the_value_counts_stays() {
    let (text, port, all) = ran(r#"
fn main() {
    for i in 0..3 {
        print!("{i} {} ", i * 2);
    }
    let rows = [("a", 1), ("b", 2)];
    for (name, n) in rows {
        print!("{name}{n} ");
    }
    println!("{}", (1 << 20) as u64);
}
"#);
    assert!(all.starts_with("0 0 1 2 2 4 a1 b2 1048576\n"), "{all}");
    lacks(&text, &["i32"]);
    lacks(&port, &["An integer that nothing gives a type"]);
}

#[test]
fn an_integer_that_is_not_followed_is_reported() {
    let (text, port, _) = ran(r#"
struct Pair<T> {
    one: T,
}

fn main() {
    let pair = Pair { one: 7 };
    println!("{}", pair.one);
}
"#);
    lacks(&text, &["i32"]);
    holds(
        &port,
        &["An integer that nothing gives a type is `i64`, not `i32`"],
    );
}

/// The folder for the check has a random name and goes away with the import.
#[test]
fn the_folder_for_the_check_is_the_imports_own() {
    use std::process::Stdio;

    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", 1 << 31);\n}\n",
        ),
        ("temp/note.txt", ""),
        ("temp/plain", ""),
    ]);
    let temp = dir.path().join("temp");
    let run = |temp: &std::path::Path, out: &str| {
        let mut command = crate::shibac_cmd();
        for name in ["TMPDIR", "TMP", "TEMP"] {
            command.env(name, temp);
        }
        command
            .current_dir(dir.path())
            .args(["import", "rs", out])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run shibac")
    };
    let names = |at: &std::path::Path| {
        let mut names: Vec<String> = std::fs::read_dir(at)
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    };
    // The name was that of the process, which is known once it runs.
    let child = run(&temp, "out");
    let old = temp.join(format!("shibac-import-{}", child.id()));
    std::fs::create_dir(&old).expect("mkdir");
    std::fs::write(old.join("theirs.txt"), "keep").expect("write");
    let output = child.wait_with_output().expect("wait");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(names(&old), ["theirs.txt"]);
    let old = old
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert_eq!(names(&temp), ["note.txt", "plain", &old]);
    assert_eq!(names(dir.path()), ["out", "rs", "temp"]);

    // Without one there is no check, and nothing is written.
    let output = run(&temp.join("plain"), "none")
        .wait_with_output()
        .expect("wait");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let said = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    holds(&said, &["no folder for the check in `"]);
    assert_eq!(names(dir.path()), ["out", "rs", "temp"]);
}
