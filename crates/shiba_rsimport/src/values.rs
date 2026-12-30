//! R56: `env!` and `option_env!` of a variable that a build script sets become its value if the
//! script has that as text. What a script gives when it runs is never written: it may hold a
//! secret of the machine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens as _;

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{moved, Expanded, Spans};
use crate::scripts::{is_std, main_of, string, walk};
use crate::{features, paths, tree, Finding, Kind};

/// An `env!` or `option_env!` of one literal name.
struct Use {
    place: Range<usize>,
    line: usize,
    name: String,
    is_option: bool,
}

impl Use {
    fn call(&self) -> String {
        let option = if self.is_option { "option_" } else { "" };
        format!("`{option}env!(\"{}\")`", self.name)
    }
}

/// Those in `text`, but for the ones that name the file of an `include!`.
fn uses(text: &str) -> Vec<Use> {
    let mut found = Vec::new();
    if !text.contains("env!") {
        return found;
    }
    let mut files: Vec<Range<usize>> = Vec::new();
    let tokens = tree::parse(text, str::parse::<TokenStream>).unwrap_or_default();
    walk(tokens, &mut |all, at| {
        let [TokenTree::Ident(word), TokenTree::Punct(mark), TokenTree::Group(group), ..] =
            &all[at..]
        else {
            return;
        };
        if mark.as_char() != '!' {
            return;
        }
        let given = group.stream();
        if word.to_string().starts_with("include") && tree::below("OUT_DIR", &given).is_some() {
            files.push(group.span().byte_range());
        }
        let is_option = word == "option_env";
        if !is_option && word != "env" {
            return;
        }
        let given: Vec<TokenTree> = given.into_iter().collect();
        let Some(name) = given.first().and_then(string) else {
            return;
        };
        let is_alone = match given.get(1) {
            None => true,
            Some(TokenTree::Punct(mark)) => mark.as_char() == ',',
            Some(_) => false,
        };
        let Some(start) = start(&all[..at]).filter(|_| is_alone) else {
            return;
        };
        found.push(Use {
            place: start.unwrap_or(word.span().byte_range().start)..group.span().byte_range().end,
            line: word.span().start().line,
            name,
            is_option,
        });
    });
    let is_file = |one: &Use| files.iter().any(|file| file.contains(&one.place.start));
    found.retain(|one| !is_file(one));
    found
}

/// Where the path before a macro's name starts, if it has one; `None` if it is not that of `std`.
#[allow(clippy::option_option)]
fn start(before: &[TokenTree]) -> Option<Option<usize>> {
    let colons = |two: &[TokenTree]| {
        two.iter()
            .all(|one| matches!(one, TokenTree::Punct(mark) if mark.as_char() == ':'))
    };
    let Some((rest, _)) = (before.split_last_chunk::<2>()).filter(|(_, two)| colons(&two[..]))
    else {
        return Some(None);
    };
    let (Some(TokenTree::Ident(head)), rest) = (rest.last(), &rest[..rest.len().max(1) - 1]) else {
        return None;
    };
    if head != "std" && head != "core" {
        return None;
    }
    let first = (rest.split_last_chunk::<2>())
        .filter(|(_, two)| colons(&two[..]))
        .map_or(head.span(), |(_, two)| two[0].span());
    Some(Some(first.byte_range().start))
}

/// Whether cargo sets the variable for the code itself, or some that start so.
fn is_cargos(name: &str) -> bool {
    name == "OUT_DIR" || name.starts_with("CARGO")
}

/// The key of the line that sets a variable.
const KEY: &str = "rustc-env";

/// What ends a program without an error.
const ENDS: [&str; 4] = ["_exit", "abort", "exec", "exit"];

/// Whether one of `words` is in `tokens`.
fn has(tokens: TokenStream, words: &[&str]) -> bool {
    let mut found = false;
    walk(tokens, &mut |all, at| {
        found |= matches!(&all[at], TokenTree::Ident(word) if words.iter().any(|one| word == one));
    });
    found
}

/// The names that the script `text` sets, as far as they are text.
pub fn named(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        let name = string(&all[at]).and_then(|text| Some(told(&text)?.0));
        names.extend(name);
    });
    names
}

/// The name and the value in `cargo:rustc-env=NAME=value`.
fn told(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    let line = (line.strip_prefix("cargo::")).or_else(|| line.strip_prefix("cargo:"))?;
    let (name, value) = line.strip_prefix(KEY)?.strip_prefix('=')?.split_once('=')?;
    (!name.contains(['{', '}'])).then(|| (name.to_string(), value.to_string()))
}

/// The variables whose name and value the script `text` prints as they stand there, in
/// statements that `main` always reaches.
pub fn given(text: &str) -> BTreeMap<String, String> {
    let mut given = BTreeMap::new();
    if !text.contains(KEY) {
        return given;
    }
    let Ok(file) = tree::parse(text, syn::parse_file) else {
        return given;
    };
    let Some(main) = main_of(&file).filter(|main| main.attrs.is_empty()) else {
        return given;
    };
    // Another function may end the program, and a macro or a module do anything.
    let is_open = file.items.iter().any(|item| match item {
        syn::Item::Macro(_) => true,
        syn::Item::Mod(module) => module.content.is_none(),
        syn::Item::Fn(function) if function.sig.ident == "main" => false,
        syn::Item::Use(item) if has(item.to_token_stream(), &["println"]) => true,
        other => has(other.to_token_stream(), &ENDS),
    });
    if is_open {
        return given;
    }
    let mut handled = BTreeSet::new();
    for stmt in &main.block.stmts {
        let tokens = stmt.to_token_stream();
        let is_macro = matches!(stmt, syn::Stmt::Item(syn::Item::Macro(_)));
        if is_macro || has(tokens.clone(), &ENDS) || has(tokens, &["return"]) {
            break;
        }
        let syn::Stmt::Macro(call) = stmt else {
            continue;
        };
        let Some((line, place)) = tree::one_literal(&call.mac.tokens) else {
            continue;
        };
        // The braces of the format string.
        let line = line.replace("{{", "\u{1}").replace("}}", "\u{2}");
        if !call.attrs.is_empty()
            || !call.mac.path.is_ident("println")
            || line.contains(['{', '}', '\n', '\r'])
        {
            continue;
        }
        let line = line.replace('\u{1}', "{").replace('\u{2}', "}");
        if let Some((name, value)) = told(&line) {
            handled.insert(place.start);
            given.insert(name, value);
        }
    }
    // Another line for the same one may count, or one whose name is not known.
    let mut others = BTreeSet::new();
    let mut is_known = true;
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        let TokenTree::Literal(literal) = &all[at] else {
            return;
        };
        if handled.contains(&literal.span().byte_range().start) {
            return;
        }
        let shown = literal.to_string();
        let is_made = shown.contains("cargo:{") || shown.contains("cargo::{");
        match string(&all[at]).and_then(|text| told(&text)) {
            Some((name, _)) => {
                others.insert(name);
            }
            None => is_known &= !is_made && !shown.contains(KEY),
        }
    });
    given.retain(|name, _| is_known && !others.contains(name));
    given
}

/// Whether the build script `text`, a module of it or a crate may set variables for the code.
pub fn may_set(package: &CargoPackage, text: &str) -> bool {
    let mut crates = package.build.iter().filter(|dep| !is_std(dep));
    text.contains(KEY)
        || text.contains("mod ")
        || crates.any(|dep| !["cc", "tauri-build"].contains(&dep.package.as_str()))
}

/// What is known of the variables that a script sets.
pub struct Known {
    pub given: BTreeMap<String, String>,
    pub named: BTreeSet<String>,
    /// Whether it may set others.
    pub has_more: bool,
}

/// Puts the variables that are given into the code in `file`, and tells of the others.
pub fn put(
    source: &Path,
    file: &Path,
    script: &Path,
    known: &Known,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    let whole = source.join(file);
    let Some(old) = features::read(source, &whole, files) else {
        return;
    };
    let script = paths::slashed(script);
    let mut spans: Spans = Vec::new();
    let mut said = BTreeSet::new();
    for one in uses(&old.text) {
        let call = one.call();
        let name = &one.name;
        let (kind, text) = if name == "OUT_DIR" {
            let text = format!(
                "{call}: what `{script}` writes is found only by an `include!`, `include_str!` \
                 or `include_bytes!` of `concat!(env!(\"OUT_DIR\"), \"/name\")`: read it so, and \
                 `shibac import --run-macros` puts it here"
            );
            (Kind::NotConverted, text)
        } else if let Some(value) = known.given.get(name) {
            let new = if one.is_option {
                format!("Some({value:?})")
            } else {
                format!("{value:?}")
            };
            spans.push((one.place.clone(), new));
            let text = format!(
                "{call}: this is the text that `{script}` had for it during the import; it does \
                 not follow that script any more"
            );
            (Kind::Check, text)
        } else {
            let sure = known.named.contains(name);
            if !sure && (is_cargos(name) || !known.has_more) {
                continue;
            }
            let may = if sure { "sets" } else { "may set" };
            let none = if one.is_option {
                ", or it is `None`"
            } else {
                ""
            };
            let text = format!(
                "{call}: `{script}` {may} it when it runs, which `build.shiba` cannot: set \
                 `{name}` where `shibac` is started{none}"
            );
            (Kind::NotConverted, text)
        };
        let line = old.lines[one.line - 1];
        if said.insert((line, text.clone())) {
            findings.push(Finding::new(kind, file, line, text));
        }
    }
    let mut edits = Edits::default();
    for (at, new) in &spans {
        edits.replace(at.clone(), new.clone());
    }
    let Some(text) = edits.apply(&old.text).filter(|_| !spans.is_empty()) else {
        return;
    };
    let lines = moved(&old.text, &old.lines, &spans);
    let html = old.html;
    files.insert(whole, Arc::new(Expanded { text, lines, html }));
}

#[cfg(test)]
mod tests {
    use super::{given, uses};

    #[test]
    fn only_the_macros_of_std_are_found() {
        let text = "const A: &str = ::std::env!(\"A\");\nfn f() {\n    x(core::option_env!(\"B\"), env!(\"C\", \"why\"));\n    \
                    my::env!(\"D\"); env!(\"E\" x); env::var(\"F\"); // env!(\"G\")\n    \
                    \"env!(\\\"H\\\")\"; include_str!(concat!(env!(\"OUT_DIR\"), \"/x\"));\n}\n";
        let found: Vec<&str> = uses(text).into_iter().map(|one| &text[one.place]).collect();
        assert_eq!(
            found,
            [
                "::std::env!(\"A\")",
                "core::option_env!(\"B\")",
                "env!(\"C\", \"why\")"
            ]
        );
    }

    #[test]
    fn a_value_counts_if_it_is_text_that_is_always_printed() {
        let one = "println!(\"cargo:rustc-env=A=b {{c}} =d\");";
        let main = |body: &str| format!("fn main() {{ {body} }}");
        let all = |text: &str| -> Vec<(String, String)> { given(text).into_iter().collect() };
        let is = [("A".to_string(), "b {c} =d".to_string())];
        for text in [
            main(one),
            main(&format!("let x = f()?; {one} return;")),
            main(&format!("println!(\"cargo::rustc-env=A=1\"); {one}")),
        ] {
            assert_eq!(all(&text), is, "{text}");
        }
        for text in [
            main(&format!("if x {{ {one} }}")),
            main(&format!("if x {{ return; }} {one}")),
            main(&format!("std::process::exit(0); {one}")),
            main(&format!("#[cfg(unix)] {one}")),
            main(&format!("// {one}")),
            main(&format!("eprint!(\"\"); e{one}")),
            main(&format!("{one} println!(\"cargo:rustc-env=A={{}}\", x);")),
            main(&format!("{one} println!(\"cargo:rustc-env={{}}=2\", x);")),
            main(&format!("{one} println!(\"cargo:{{}}\", x);")),
            main("println!(\"cargo:rustc-env=A={x}\");"),
            main("println!(\"cargo:rustc-env=A={}\", \"b\");"),
            format!("mod other; {}", main(one)),
            format!("fn f() {{ exit(0) }} {}", main(one)),
            format!("macro_rules! println {{ () => {{}} }} {}", main(one)),
        ] {
            assert_eq!(all(&text), [], "{text}");
        }
    }
}
