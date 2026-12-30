//! What `shibac import` makes of a project's own macros (docs/design/importer.md §3).

use tempfile::TempDir;

use crate::import::{shibac, tree};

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
