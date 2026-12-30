//! R48: `env!` and `option_env!` of a variable that a build script sets become the value that
//! it gave during the import, if the caller allows to run it.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};

use crate::builds::Built;
use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{files_of, moved, Expanded, Spans};
use crate::scripts::{is_std, string, walk};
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

/// Whether the build script `text`, a module of it or a crate may set variables for the code.
pub fn may_set(package: &CargoPackage, text: &str) -> bool {
    let mut crates = package.build.iter().filter(|dep| !is_std(dep));
    text.contains("rustc-env")
        || text.contains("mod ")
        || crates.any(|dep| !["cc", "tauri-build"].contains(&dep.package.as_str()))
}

/// What the code of `package` asks for and its build script may set.
pub fn asked(
    source: &Path,
    package: &CargoPackage,
    files: &HashMap<PathBuf, Arc<Expanded>>,
) -> BTreeSet<String> {
    let mut asked = BTreeSet::new();
    let Some(script) = &package.script else {
        return asked;
    };
    let text = tree::read(source, script).unwrap_or_default();
    let may = may_set(package, &text);
    for file in files_of(source, &package.dir) {
        if file == *script {
            continue;
        }
        let known = features::read(source, &source.join(&file), files);
        let names = uses(&known.map_or_else(String::new, |known| known.text));
        let names = names.into_iter().map(|one| one.name);
        asked.extend(names.filter(|name| says(&text, name) || may && !is_cargos(name)));
    }
    asked
}

/// Whether the script `text` has a line for the variable `name`.
fn says(text: &str, name: &str) -> bool {
    text.contains(&format!("rustc-env={name}="))
}

/// Puts the values of `built` into the code; `None` if no script may run.
pub fn run(
    source: &Path,
    package: &CargoPackage,
    asked: &BTreeSet<String>,
    built: Option<&Result<Built, String>>,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    let Some(script) = &package.script else {
        return;
    };
    let said = tree::read(source, script).unwrap_or_default();
    let shown = paths::slashed(script);
    for file in files_of(source, &package.dir) {
        if file == *script {
            continue;
        }
        let whole = source.join(&file);
        let Some(old) = features::read(source, &whole, files) else {
            continue;
        };
        let mut spans: Spans = Vec::new();
        let mut told = BTreeSet::new();
        for one in uses(&old.text) {
            let call = one.call();
            let mut tell = |kind, text: String| {
                let line = old.lines[one.line - 1];
                if told.insert((line, text.clone())) {
                    findings.push(Finding::new(kind, &file, line, text));
                }
            };
            if one.name == "OUT_DIR" {
                tell(
                    Kind::NotConverted,
                    format!(
                        "{call}: what `{shown}` writes is found only by an `include!`, \
                         `include_str!` or `include_bytes!` of `concat!(env!(\"OUT_DIR\"), \
                         \"/name\")`: read it so, and `shibac import --run-macros` puts it here"
                    ),
                );
                continue;
            }
            let Some(built) = built else {
                continue;
            };
            let why = match built.as_ref().map(|built| built.values.get(&one.name)) {
                Ok(Some(Ok(value))) => {
                    let value = format!("{value:?}");
                    let value = if one.is_option {
                        format!("Some({value})")
                    } else {
                        value
                    };
                    let git = built.as_ref().is_ok_and(|built| built.git);
                    let git = if git { "`.git` and " } else { "" };
                    tell(
                        Kind::Check,
                        format!(
                            "{call}: this is the value that `{shown}` gave during the import, \
                             without {git}most variables of your environment; it does not change \
                             any more"
                        ),
                    );
                    spans.push((one.place, value));
                    continue;
                }
                Ok(Some(Err(why))) => why.clone(),
                Ok(None) if says(&said, &one.name) => {
                    format!("`{shown}` gave it no value during the import")
                }
                Err(why) if asked.contains(&one.name) => {
                    let may = if says(&said, &one.name) {
                        "sets"
                    } else {
                        "may set"
                    };
                    format!("`{shown}` {may} it, but was run in vain: {why}")
                }
                _ => continue,
            };
            let none = if one.is_option {
                ", or it is `None`"
            } else {
                ""
            };
            tell(
                Kind::NotConverted,
                format!(
                    "{call}: {why}, so no value is written here: set `{}` where `shibac` is \
                     started{none}",
                    one.name
                ),
            );
        }
        let mut edits = Edits::default();
        for (at, new) in &spans {
            edits.replace(at.clone(), new.clone());
        }
        let Some(text) = edits.apply(&old.text).filter(|_| !spans.is_empty()) else {
            continue;
        };
        let lines = moved(&old.text, &old.lines, &spans);
        let html = old.html;
        files.insert(whole, Arc::new(Expanded { text, lines, html }));
    }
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
