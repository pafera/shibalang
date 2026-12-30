//! R56: `env!` and `option_env!` of a variable that a build script sets become its value if the
//! script has that as text. What a script gives when it runs is never written: it may hold a
//! secret of the machine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{moved, Expanded, Spans};
use crate::scripts::{is_std, string, walk};
use crate::{features, paths, shown, tree, Finding, Kind};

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
        format!("`{option}env!(\"{}\")`", shown(&self.name))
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

/// The names that the script `text` sets, as far as they are text.
pub fn named(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        let name = string(&all[at]).and_then(|text| told(&text));
        names.extend(name);
    });
    names
}

/// The name in `cargo:rustc-env=NAME=value`.
fn told(line: &str) -> Option<String> {
    let line = line.trim();
    let line = (line.strip_prefix("cargo::")).or_else(|| line.strip_prefix("cargo:"))?;
    let (name, _) = line.strip_prefix(KEY)?.strip_prefix('=')?.split_once('=')?;
    (!name.contains(['{', '}'])).then(|| name.to_string())
}

/// Whether the build script `text`, a module of it or a crate may set variables for the code.
pub fn may_set(package: &CargoPackage, text: &str) -> bool {
    let mut crates = package.build.iter().filter(|dep| !is_std(dep));
    text.contains(KEY)
        || text.contains("mod ")
        || crates.any(|dep| !["cc", "tauri-build"].contains(&dep.package.as_str()))
}

/// Whether `text` may read the variable otherwise than by `env!`: it has the name as a text, or
/// asks for all.
fn may_read(text: &str, name: &str) -> bool {
    if !text.contains(name) && !text.contains("vars") {
        return false;
    }
    let mut found = false;
    let mut macros: Vec<Range<usize>> = Vec::new();
    walk(
        text.parse().unwrap_or_default(),
        &mut |all, at| match &all[at..] {
            [TokenTree::Ident(word), TokenTree::Punct(_), TokenTree::Group(group), ..]
                if word == "env" || word == "option_env" =>
            {
                macros.push(group.span().byte_range());
            }
            [TokenTree::Ident(word), TokenTree::Group(_), ..] => {
                found |= word == "vars" || word == "vars_os";
            }
            [one, ..] if string(one).is_some_and(|text| text == name) => {
                let at = one.span().byte_range().start;
                found |= !macros.iter().any(|group| group.contains(&at));
            }
            _ => {}
        },
    );
    found
}

/// What to say of the variables that are put into the code: cargo also sets them for the program
/// when it starts it, which counts if the code may read them then, or does not with `env!`.
/// `texts` are those of the project, and whether each is of the script's package.
pub fn at_run_time(
    texts: &[(bool, String)],
    given: BTreeMap<String, usize>,
) -> Vec<(Kind, usize, String)> {
    let mut found = Vec::new();
    for (name, line) in given {
        let may = texts.iter().any(|(_, text)| may_read(text, &name));
        let mut own = texts.iter().filter(|(is_own, _)| *is_own);
        let is_used = own.any(|(_, text)| uses(text).iter().any(|one| one.name == name));
        if may || !is_used {
            let name = shown(&name);
            let text = format!(
                "`cargo:rustc-env={name}=..`: `cargo run` and `cargo test` also give `{name}` to \
                 the program, for `std::env::var`; shiba does not: set it where the program is \
                 started, if it reads it"
            );
            found.push((Kind::Check, line, text));
        }
    }
    found
}

/// What is known of the variables that a script sets.
pub struct Known {
    pub given: BTreeMap<String, String>,
    pub named: BTreeSet<String>,
    /// Whether it may set others.
    pub has_more: bool,
}

/// Puts the variables that are given into the code in `file`, and tells of the others. A file
/// that several packages have keeps them: one text cannot be right for all.
pub fn put(
    source: &Path,
    file: &Path,
    (script, is_shared): (&Path, bool),
    known: &Known,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    let whole = source.join(file);
    let Some(old) = features::read(source, &whole, files) else {
        return;
    };
    let script = shown(&paths::slashed(script));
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
        } else if is_shared && (known.named.contains(name) || known.has_more && !is_cargos(name)) {
            let text = format!(
                "{call}: `{script}` may set it, but other packages have this file too, with \
                 another value or none: set `{}` where `shibac` is started",
                shown(name)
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
                 `{}` where `shibac` is started{none}",
                shown(name)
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
    use super::uses;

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
}
