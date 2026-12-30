//! R34: a derive macro of the project's own is run, when the caller allows it,
//! and what it writes goes beside the type.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use shiba_diag::progress;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::Token;

use crate::cargo::{CargoPackage, Project, MACRO_CRATE};
use crate::edits::Edits;
use crate::expand::{files_of, imports, moved, Expanded, Spans};
use crate::reach::used;
use crate::rules::range;
use crate::{tree, Finding, Kind, OwnMacros};

/// A proc-macro crate of the project.
#[derive(Debug)]
pub struct MacroCrate<'a> {
    /// The project's root directory.
    pub source: &'a Path,
    /// The one of its workspace, or its own, relative to that.
    pub workspace: &'a Path,
    /// The crate's own, and its library, relative to that.
    pub dir: &'a Path,
    pub lib: &'a Path,
    pub package: &'a str,
    /// Each derive's name and function.
    pub derives: BTreeMap<String, String>,
    /// The features that the project turns on in it.
    pub features: BTreeSet<String>,
    pub defaults: bool,
    /// The packages that use it.
    pub users: Vec<User>,
}

/// What a derive can see of the package that it runs for.
#[derive(Debug)]
pub struct User {
    pub name: String,
    pub version: String,
    pub edition: u16,
}

/// One derive to run on one item.
#[derive(Debug)]
pub struct Asked {
    pub derive: String,
    pub item: String,
    /// The place in `MacroCrate::users` of the item's package.
    pub user: usize,
}

/// Runs derives: for each one asked what it writes, or why there is none.
pub type Runner = fn(&MacroCrate<'_>, &[Asked]) -> Result<Vec<Written>, String>;

/// What a derive wrote, or its error.
pub type Written = Result<String, String>;

#[derive(Default)]
struct Found {
    derives: BTreeMap<String, String>,
    helpers: HashSet<String>,
    /// The crate's name in a path.
    krate: String,
    /// The names of its other macros: attributes and functions.
    others: BTreeSet<String>,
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
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) -> OwnMacros {
    let mut left = OwnMacros::default();
    let mut gone: Vec<PathBuf> = Vec::new();
    let crates: Vec<(PathBuf, PathBuf, PathBuf, String, String)> = (project.packages.iter())
        .filter(|package| package.macros)
        .filter_map(|package| {
            let lib = package.lib.as_ref()?;
            let krate = lib.name.replace('-', "_");
            Some((
                package.dir.clone(),
                package.workspace.clone(),
                lib.path.clone(),
                krate,
                package.name.clone(),
            ))
        })
        .collect();
    for (dir, workspace, lib, krate, name) in crates {
        let found = derives_of(source, &lib, krate);
        let others = named(source, &project.packages, &dir, &found, files);
        if !others.is_empty() {
            findings.push(Finding::new(
                Kind::NotConverted,
                &lib,
                0,
                format!(
                    "the project's own {} {} not run, also not by `--run-macros`, which runs \
                     derives only: write what they make in the Rust code, or here",
                    list("macro", &others),
                    if others.len() == 1 { "was" } else { "were" }
                ),
            ));
        }
        if found.derives.is_empty() {
            continue;
        }
        let uses = uses(source, &project.packages, &dir, &found, files);
        if uses.is_empty() {
            continue;
        }
        let Some(runner) = runner else {
            findings.push(Finding::new(
                Kind::NotConverted,
                &lib,
                0,
                format!(
                    "the project's own {} {} not run; `shibac import --run-macros` builds this \
                     crate with cargo and runs it",
                    list("derive", found.derives.keys()),
                    if found.derives.len() == 1 {
                        "was"
                    } else {
                        "were"
                    }
                ),
            ));
            for item in uses.iter().flat_map(|file| &file.items) {
                left.types.insert(item.ty.clone());
                left.derives
                    .extend(item.names.iter().map(|(name, _)| name.clone()));
            }
            if others.is_empty() && found.others.is_empty() {
                left.dirs.insert(dir);
            }
            left.helpers.extend(found.helpers);
            continue;
        };
        let asking: Vec<_> = (project.packages.iter().flat_map(|package| &package.deps))
            .filter(|dep| dep.path.as_ref() == Some(&dir))
            .collect();
        let given = MacroCrate {
            source,
            workspace: &workspace,
            dir: &dir,
            lib: &lib,
            package: &name,
            derives: found.derives.clone(),
            features: (asking.iter().flat_map(|dep| dep.features.iter().cloned())).collect(),
            defaults: asking.is_empty() || asking.iter().any(|dep| dep.defaults),
            users: (project.packages.iter())
                .map(|package| User {
                    name: package.name.clone(),
                    version: package.version.clone(),
                    edition: package.edition,
                })
                .collect(),
        };
        let mut asked = Vec::new();
        for file in &uses {
            for item in file.items.iter().filter(|item| item.refused.is_none()) {
                asked.extend(item.names.iter().map(|(derive, given)| Asked {
                    derive: derive.clone(),
                    item: given.clone(),
                    user: file.user,
                }));
            }
        }
        let _item = progress::item(format_args!("the derive macros of `{name}`"), 1);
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
        if whole && found.others.is_empty() {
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
    left
}

/// "derive `A`", "derives `A`, `B`".
fn list<'a>(noun: &str, names: impl IntoIterator<Item = &'a String>) -> String {
    let names: Vec<String> = names.into_iter().map(|name| format!("`{name}`")).collect();
    let end = if names.len() == 1 { "" } else { "s" };
    format!("{noun}{end} {}", names.join(", "))
}

/// The attributes and function macros of the crate that another package has the name of.
fn named(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    found: &Found,
    files: &HashMap<PathBuf, Arc<Expanded>>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if found.others.is_empty() {
        return names;
    }
    for (_, text, ..) in texts(source, packages, own, files) {
        // The crate may be passed on by another, so only the name counts.
        let words = crate::layout::words(&crate::comments::code_only(&text));
        names.extend(found.others.intersection(&words).cloned());
    }
    names
}

/// Take the derives out of the `use` items.
fn unimport(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    found: &Found,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
) {
    let mut texts = texts(source, packages, own, files);
    // A trait of the same name is imported by the same path.
    let traits: HashSet<&String> = (found.derives.keys())
        .filter(|name| {
            let made = format!("trait {name}");
            texts.iter().any(|(_, text, ..)| text.contains(&made))
        })
        .collect();
    texts.retain(|(_, text, ..)| text.contains(&found.krate) || found.named(text));
    for (file, text, lines, _) in texts {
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
            files.insert(
                source.join(&file),
                Arc::new(Expanded {
                    text: new,
                    lines,
                    html: 0,
                }),
            );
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
/// line of each line, and the place of the package.
fn texts(
    source: &Path,
    packages: &[CargoPackage],
    own: &Path,
    files: &HashMap<PathBuf, Arc<Expanded>>,
) -> Vec<(PathBuf, String, Vec<usize>, usize)> {
    let mut out = Vec::new();
    let others = (packages.iter().enumerate()).filter(|(_, package)| package.dir != own);
    for (user, package) in others {
        for file in files_of(source, &package.dir) {
            if let Some(expanded) = files.get(&source.join(&file)) {
                out.push((file, expanded.text.clone(), expanded.lines.clone(), user));
            } else if let Ok(text) = tree::read(source, &file) {
                let lines = (1..=text.matches('\n').count() + 1).collect();
                out.push((file, text, lines, user));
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
            if ["proc_macro", "proc_macro_attribute"]
                .iter()
                .any(|kind| attribute.path().is_ident(kind))
            {
                found.others.insert(item.sig.ident.to_string());
            }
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
    /// The place of its package.
    user: usize,
}

struct Item {
    ty: String,
    /// The derives, in order, and the item as each sees it.
    names: Vec<(String, String)>,
    /// Why they cannot be run.
    refused: Option<&'static str>,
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
    files: &HashMap<PathBuf, Arc<Expanded>>,
) -> Vec<FileUses> {
    let mut out = Vec::new();
    let texts = texts(source, packages, own, files);
    let own = (packages.iter())
        .filter_map(|package| Some(package.lib.as_ref()?.name.replace('-', "_")))
        .chain(["crate", "self", "super"].map(String::from))
        .collect();
    for (file, text, lines, user) in texts {
        if !found.named(&text) {
            continue;
        }
        let Ok(parsed) = tree::parse(&text, syn::parse_file) else {
            continue;
        };
        let mut items = Items {
            text: &text,
            found,
            own: &own,
            everywhere: text.contains(&format!("extern crate {}", found.krate)),
            scopes: vec![Scope::of(&parsed.items, true)],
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
                user,
            });
        }
    }
    out
}

/// What the `use` items of one module or block bring in.
struct Scope {
    /// Each name, with the first and the last part of its path.
    names: HashMap<String, (String, String)>,
    /// The first parts of the paths of globs.
    globs: Vec<String>,
    module: bool,
}

impl Scope {
    fn of<'a>(items: impl IntoIterator<Item = &'a syn::Item>, module: bool) -> Scope {
        let mut all = Vec::new();
        for item in items {
            if let syn::Item::Use(item) = item {
                used(None, &item.tree, &mut all);
            }
        }
        let (globs, names): (Vec<_>, Vec<_>) = all.into_iter().partition(|used| used.last == "*");
        Scope {
            names: (names.into_iter())
                .map(|used| (used.name, (used.root, used.last)))
                .collect(),
            globs: globs.into_iter().map(|used| used.root).collect(),
            module,
        }
    }
}

struct Items<'a> {
    text: &'a str,
    found: &'a Found,
    /// The first parts of paths in the project.
    own: &'a HashSet<String>,
    /// Whether an `extern crate` can bring the derives in.
    everywhere: bool,
    scopes: Vec<Scope>,
    items: Vec<Item>,
}

const UNSURE: &str = "a `use` with `*` may name it or Rust's own";

impl Items<'_> {
    /// The project's own derive that `path` names, or why that is not known.
    fn own(&self, path: &syn::Path) -> Option<Result<String, &'static str>> {
        let known = |name: &str| self.found.derives.contains_key(name);
        let name = path.segments.last()?.ident.to_string();
        if path.segments.len() > 1 {
            let ours = path.segments[0].ident == self.found.krate;
            return (ours && known(&name)).then_some(Ok(name));
        }
        let mut unsure = false;
        for scope in self.scopes.iter().rev() {
            if let Some((root, last)) = scope.names.get(&name) {
                let ours = self.own.contains(root) && known(last);
                return ours.then(|| Ok(last.clone()));
            }
            if known(&name) && scope.globs.contains(&self.found.krate) {
                return Some(Ok(name));
            }
            let outer = scope.globs.iter().any(|root| root == "super");
            unsure |= (scope.globs.iter()).any(|root| root != "super" && self.own.contains(root));
            if scope.module && !outer {
                break;
            }
        }
        let rusts = RUSTS.contains(&name.as_str()) && !self.everywhere;
        match known(&name) {
            true if rusts && unsure => Some(Err(UNSURE)),
            true if !rusts => Some(Ok(name)),
            _ => None,
        }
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
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if let Some((_, items)) = &module.content {
            self.scopes.push(Scope::of(items, true));
            visit::visit_item_mod(self, module);
            self.scopes.pop();
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let items = block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        self.scopes.push(Scope::of(items, false));
        visit::visit_block(self, block);
        self.scopes.pop();
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        visit::visit_item(self, item);
        let mut attributes = Attributes::default();
        let ty = match item {
            syn::Item::Struct(item) => {
                attributes.visit_item_struct(item);
                &item.ident
            }
            syn::Item::Enum(item) => {
                attributes.visit_item_enum(item);
                &item.ident
            }
            syn::Item::Union(item) => {
                attributes.visit_item_union(item);
                &item.ident
            }
            _ => return,
        };
        let place = range(item);
        let mut names = Vec::new();
        let mut edits = Vec::new();
        // The derives so far; one sees those that come after its own.
        let mut gone = Vec::new();
        let mut refused = None;
        for attribute in attributes.0 {
            if attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr") {
                refused = Some("a `cfg` is on this type");
            }
            let at = range(attribute);
            let inner = at.start - place.start..at.end - place.start;
            if attribute.path().is_ident("derive") {
                let list =
                    attribute.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
                let mut kept = Vec::new();
                gone.push(inner);
                let mut given = Edits::default();
                for at in &gone {
                    given.replace(at.clone(), "");
                }
                let given = given.apply(&self.text[place.clone()]).unwrap_or_default();
                for path in list.into_iter().flatten() {
                    match self.own(&path) {
                        Some(Ok(name)) => names.push((name, given.clone())),
                        Some(Err(why)) => {
                            refused = Some(why);
                            names.push((self.text[range(&path)].to_string(), given.clone()));
                        }
                        None => kept.push(self.text[range(&path)].to_string()),
                    }
                }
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
        self.items.push(Item {
            ty: ty.to_string(),
            names,
            refused,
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
        files: &mut HashMap<PathBuf, Arc<Expanded>>,
        findings: &mut Vec<Finding>,
    ) -> bool {
        let mut spans: Spans = Vec::new();
        let mut failed = Vec::new();
        for item in &self.items {
            let mut text = String::new();
            let mut whole = item.refused.is_none();
            if let Some(why) = item.refused {
                let names: Vec<_> = item.names.iter().map(|(name, _)| name.as_str()).collect();
                let why = format!("the derive `{}` was not run: {why}", names.join("`, `"));
                failed.push((item.line, why));
            }
            for (name, _) in item.names.iter().filter(|_| item.refused.is_none()) {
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
        files.insert(
            source.join(&self.file),
            Arc::new(Expanded {
                text,
                lines,
                html: 0,
            }),
        );
        whole
    }
}
