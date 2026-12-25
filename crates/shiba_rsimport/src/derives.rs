//! R34: a derive macro of the project's own is run, when the caller allows it,
//! and what it writes goes beside the type.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::Token;

use crate::cargo::{CargoPackage, Project, MACRO_CRATE};
use crate::edits::Edits;
use crate::expand::{files_of, imports, moved, Expanded, Spans};
use crate::rules::range;
use crate::{tree, Finding, Kind};

/// A proc-macro crate of the project.
#[derive(Debug)]
pub struct MacroCrate<'a> {
    /// The project's root directory.
    pub source: &'a Path,
    /// The crate's own, and its library, relative to that.
    pub dir: &'a Path,
    pub lib: &'a Path,
    pub package: &'a str,
    /// Each derive's name and function.
    pub derives: BTreeMap<String, String>,
}

/// Runs derives: for each `(name, item)` what it writes, or why there is none.
pub type Runner = fn(&MacroCrate<'_>, &[(String, String)]) -> Result<Vec<Written>, String>;

/// What a derive wrote, or its error.
pub type Written = Result<String, String>;

#[derive(Default)]
struct Found {
    derives: BTreeMap<String, String>,
    helpers: HashSet<String>,
    /// The crate's name in a path.
    krate: String,
    /// Whether the crate has other macros too.
    others: bool,
}

/// Derives of these names are Rust's unless the file imports the project's.
const RUSTS: [&str; 9] = [
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Eq",
    "Hash",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

pub fn run(
    source: &Path,
    project: &mut Project,
    runner: Option<Runner>,
    files: &mut HashMap<PathBuf, Rc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    let mut gone: Vec<PathBuf> = Vec::new();
    let crates: Vec<(PathBuf, PathBuf, String, String)> = (project.packages.iter())
        .filter(|package| package.macros)
        .filter_map(|package| {
            let lib = package.lib.as_ref()?;
            let krate = lib.name.replace('-', "_");
            Some((
                package.dir.clone(),
                lib.path.clone(),
                krate,
                package.name.clone(),
            ))
        })
        .collect();
    for (dir, lib, krate, name) in crates {
        let found = derives_of(source, &lib, krate);
        if found.derives.is_empty() {
            continue;
        }
        let uses = uses(source, &project.packages, &dir, &found, files);
        if uses.is_empty() {
            continue;
        }
        let Some(runner) = runner else {
            let names: Vec<String> = found.derives.keys().map(|n| format!("`{n}`")).collect();
            findings.push(Finding::new(
                Kind::NotConverted,
                &lib,
                0,
                format!(
                    "the project's own derive {} was not run; `shibac import --run-macros` builds \
                     this crate with cargo and runs it",
                    names.join(", ")
                ),
            ));
            continue;
        };
        let given = MacroCrate {
            source,
            dir: &dir,
            lib: &lib,
            package: &name,
            derives: found.derives.clone(),
        };
        let asked: Vec<(String, String)> = (uses.iter().flat_map(|file| &file.items))
            .filter(|item| !item.cfg)
            .flat_map(|item| (item.names.iter()).map(|name| (name.clone(), item.given.clone())))
            .collect();
        let made = match runner(&given, &asked) {
            Ok(made) if made.len() == asked.len() => made,
            Ok(_) => {
                findings.push(Finding::new(
                    Kind::NotConverted,
                    &lib,
                    0,
                    "running its derives gave too few results",
                ));
                continue;
            }
            Err(why) => {
                findings.push(Finding::new(
                    Kind::NotConverted,
                    &lib,
                    0,
                    format!("its derives could not be run: {why}"),
                ));
                continue;
            }
        };
        let mut made = made.into_iter();
        let mut whole = true;
        for file in uses {
            whole &= file.put(source, &mut made, files, findings);
        }
        if whole && !found.others {
            unimport(source, &project.packages, &dir, &found, files);
            let manifest = dir.join("Cargo.toml");
            findings.retain(|known| known.file != manifest || known.text != MACRO_CRATE);
            gone.push(dir);
        }
    }
    // Nothing needs the crate any more.
    (project.packages).retain(|package| !gone.contains(&package.dir));
    for package in &mut project.packages {
        (package.deps).retain(|dep| !dep.path.as_ref().is_some_and(|path| gone.contains(path)));
    }
}

/// Take the derives out of the `use` items.
fn unimport(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    found: &Found,
    files: &mut HashMap<PathBuf, Rc<Expanded>>,
) {
    let mut texts = texts(source, packages, own, files);
    // A trait of the same name is imported by the same path.
    let traits: HashSet<&String> = (found.derives.keys())
        .filter(|name| {
            let made = format!("trait {name}");
            texts.iter().any(|(_, text, _)| text.contains(&made))
        })
        .collect();
    texts.retain(|(_, text, _)| text.contains(&found.krate) || found.named(text));
    for (file, text, lines) in texts {
        let foreign = foreign(&text, packages);
        let spans = imports(&text, &|root, name| {
            root == found.krate
                || found.derives.contains_key(name)
                    && !foreign.contains(name)
                    && !traits.iter().any(|known| *known == name)
        });
        let mut edits = Edits::default();
        for (at, new) in &spans {
            edits.replace(at.clone(), new.clone());
        }
        if let Some(new) = edits.apply(&text).filter(|_| !spans.is_empty()) {
            let lines = moved(&text, &lines, &spans);
            files.insert(source.join(&file), Rc::new(Expanded { text: new, lines }));
        }
    }
}

impl Found {
    fn named(&self, text: &str) -> bool {
        self.derives.keys().any(|name| text.contains(name.as_str()))
    }
}

/// The names that the `use` items of `text` take from outside the project.
fn foreign(text: &str, packages: &[CargoPackage]) -> HashSet<String> {
    let own: HashSet<String> = (packages.iter())
        .filter_map(|package| Some(package.lib.as_ref()?.name.replace('-', "_")))
        .chain(["crate", "self", "super"].map(String::from))
        .collect();
    let names = RefCell::new(HashSet::new());
    imports(text, &|root, name| {
        if !own.contains(root) {
            names.borrow_mut().insert(name.to_string());
        }
        false
    });
    names.into_inner()
}

/// The Rust files of the packages but `own`, as they are by now, with the old
/// line of each line.
fn texts(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    files: &HashMap<PathBuf, Rc<Expanded>>,
) -> Vec<(PathBuf, String, Vec<usize>)> {
    let mut out = Vec::new();
    for package in packages.iter().filter(|package| package.dir != own) {
        for file in files_of(source, &package.dir) {
            if let Some(expanded) = files.get(&source.join(&file)) {
                out.push((file, expanded.text.clone(), expanded.lines.clone()));
            } else if let Ok(text) = tree::read(source, &file) {
                let lines = (1..=text.matches('\n').count() + 1).collect();
                out.push((file, text, lines));
            }
        }
    }
    out
}

fn derives_of(source: &Path, lib: &Path, krate: String) -> Found {
    let mut found = Found {
        krate,
        ..Found::default()
    };
    let Ok(text) = tree::read(source, lib) else {
        return found;
    };
    let Ok(file) = tree::parse(&text, syn::parse_file) else {
        return found;
    };
    for item in &file.items {
        let syn::Item::Fn(item) = item else { continue };
        for attribute in &item.attrs {
            found.others |= attribute.path().is_ident("proc_macro")
                || attribute.path().is_ident("proc_macro_attribute");
            if !attribute.path().is_ident("proc_macro_derive") {
                continue;
            }
            let parse = Punctuated::<syn::Meta, Token![,]>::parse_terminated;
            let Ok(list) = attribute.parse_args_with(parse) else {
                continue;
            };
            for meta in list {
                match meta {
                    syn::Meta::Path(name) => {
                        if let Some(name) = name.get_ident() {
                            let own = item.sig.ident.to_string();
                            found.derives.insert(name.to_string(), own);
                        }
                    }
                    syn::Meta::List(list) if list.path.is_ident("attributes") => {
                        let names = list
                            .parse_args_with(Punctuated::<syn::Ident, Token![,]>::parse_terminated);
                        let names = names.into_iter().flatten().map(|name| name.to_string());
                        found.helpers.extend(names);
                    }
                    _ => {}
                }
            }
        }
    }
    found
}

/// The items of one file that a derive is on.
struct FileUses {
    file: PathBuf,
    text: String,
    lines: Vec<usize>,
    items: Vec<Item>,
}

struct Item {
    /// The derives, in order.
    names: Vec<String>,
    /// Whether a `cfg` is on a part of it, which a derive does not see.
    cfg: bool,
    /// The item as the derive sees it.
    given: String,
    /// Where its derives and helper attributes are, and what stays there.
    edits: Spans,
    end: usize,
    line: usize,
}

fn uses(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    found: &Found,
    files: &HashMap<PathBuf, Rc<Expanded>>,
) -> Vec<FileUses> {
    let mut out = Vec::new();
    for (file, text, lines) in texts(source, packages, own, files) {
        if !found.named(&text) {
            continue;
        }
        let Ok(parsed) = tree::parse(&text, syn::parse_file) else {
            continue;
        };
        let imported = Cell::new(false);
        imports(&text, &|root, _| {
            imported.set(imported.get() || root == found.krate);
            false
        });
        let mut items = Items {
            text: &text,
            found,
            imported: imported.get(),
            foreign: foreign(&text, packages),
            items: Vec::new(),
        };
        items.visit_file(&parsed);
        let items = items.items;
        if !items.is_empty() {
            out.push(FileUses {
                file,
                text,
                lines,
                items,
            });
        }
    }
    out
}

struct Items<'a> {
    text: &'a str,
    found: &'a Found,
    /// Whether the file has a `use` of the macro crate.
    imported: bool,
    foreign: HashSet<String>,
    items: Vec<Item>,
}

impl Items<'_> {
    /// The project's own derive that `path` names.
    fn own(&self, path: &syn::Path) -> Option<String> {
        let name = path.segments.last()?.ident.to_string();
        let ours = match path.segments.len() {
            1 => {
                !self.foreign.contains(&name) && (self.imported || !RUSTS.contains(&name.as_str()))
            }
            _ => path.segments[0].ident == self.found.krate,
        };
        (ours && self.found.derives.contains_key(&name)).then_some(name)
    }
}

/// The attributes of an item, its fields and its variants.
#[derive(Default)]
struct Attributes<'ast>(Vec<&'ast syn::Attribute>);

impl<'ast> Visit<'ast> for Attributes<'ast> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        self.0.push(attribute);
    }
}

impl<'ast> Visit<'ast> for Items<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        visit::visit_item(self, item);
        let mut attributes = Attributes::default();
        match item {
            syn::Item::Struct(item) => attributes.visit_item_struct(item),
            syn::Item::Enum(item) => attributes.visit_item_enum(item),
            syn::Item::Union(item) => attributes.visit_item_union(item),
            _ => return,
        }
        let place = range(item);
        let mut names = Vec::new();
        let mut edits = Vec::new();
        let mut given = Edits::default();
        let mut cfg = false;
        for attribute in attributes.0 {
            cfg |= attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr");
            let at = range(attribute);
            let inner = at.start - place.start..at.end - place.start;
            if attribute.path().is_ident("derive") {
                let list =
                    attribute.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
                let mut kept = Vec::new();
                for path in list.into_iter().flatten() {
                    match self.own(&path) {
                        Some(name) => names.push(name),
                        None => kept.push(self.text[range(&path)].to_string()),
                    }
                }
                given.replace(inner, "");
                let kept = if kept.is_empty() {
                    String::new()
                } else {
                    format!("#[derive({})]", kept.join(", "))
                };
                edits.push((at, kept));
            } else if (attribute.path().get_ident())
                .is_some_and(|name| self.found.helpers.contains(&name.to_string()))
            {
                edits.push((at, String::new()));
            }
        }
        if names.is_empty() {
            return;
        }
        let Some(given) = given.apply(&self.text[place.clone()]) else {
            return;
        };
        self.items.push(Item {
            names,
            cfg,
            given,
            edits,
            end: place.end,
            line: self.text[..place.start].matches('\n').count(),
        });
    }
}

impl FileUses {
    /// Put what was made into the file; whether all of it was.
    fn put(
        self,
        source: &Path,
        made: &mut impl Iterator<Item = Written>,
        files: &mut HashMap<PathBuf, Rc<Expanded>>,
        findings: &mut Vec<Finding>,
    ) -> bool {
        let mut spans: Spans = Vec::new();
        let mut failed = Vec::new();
        for item in &self.items {
            let mut text = String::new();
            let mut whole = !item.cfg;
            if item.cfg {
                let names = item.names.join("`, `");
                let why = format!("the derive `{names}` was not run: a `cfg` is on this type");
                failed.push((item.line, why));
            }
            for name in item.names.iter().filter(|_| !item.cfg) {
                let written = (made.next())
                    .unwrap_or_else(|| Err("no result".to_string()))
                    .and_then(|text| match syn::parse_file(&text) {
                        Ok(file) => Ok(prettyplease::unparse(&file)),
                        Err(why) => Err(format!("what it writes is not Rust ({why})")),
                    });
                match written {
                    Ok(written) => {
                        text.push('\n');
                        text.push_str(&written);
                    }
                    Err(why) => {
                        whole = false;
                        failed.push((item.line, format!("the derive `{name}` failed here: {why}")));
                    }
                }
            }
            if whole {
                text.push('\n');
                spans.extend(item.edits.iter().cloned());
                spans.push((item.end..item.end, text));
            }
        }
        let whole = failed.is_empty();
        let mut edits = Edits::default();
        for (at, new) in &spans {
            edits.replace(at.clone(), new.clone());
        }
        let Some(text) = edits.apply(&self.text) else {
            return false;
        };
        let lines = moved(&self.text, &self.lines, &spans);
        for (line, why) in failed {
            let old = self.lines[line];
            let line = lines
                .iter()
                .position(|&at| at >= old)
                .map_or(0, |at| at + 1);
            findings.push(Finding::new(Kind::NotConverted, &self.file, line, why));
        }
        files.insert(source.join(&self.file), Rc::new(Expanded { text, lines }));
        whole
    }
}
