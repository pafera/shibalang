//! The crate table, `deps.toml`, and the rules that use it: R7 and R9.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::OnceLock;

use proc_macro2::{Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::edits::Edits;
use crate::names::{self, Crate, Leaf, Use, Written};
use crate::rules::{range, Rewritten};
use crate::{comments, serdes, shown, tree, zones, Concern};

/// What a crate becomes. The fields are explained in `deps.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Entry {
    pub to: Option<String>,
    /// The name of its library, where that is not the package's.
    pub library: Option<String>,
    pub items: BTreeMap<String, String>,
    pub names: BTreeMap<String, String>,
    pub changed: BTreeMap<String, Changed>,
    pub plain: Vec<String>,
    pub differs: Option<String>,
    pub notes: Vec<Note>,
    pub package: Option<String>,
    pub stands: Option<String>,
    /// The crate's name in code, when its package's name is another one.
    pub lib: Option<String>,
    pub beside: Option<String>,
    pub drop: Vec<String>,
    /// What of `std` replaces it, for `shibac api`.
    pub api: Vec<String>,
    pub advice: Option<String>,
}

/// Something that differs only for code with one of these.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub text: String,
    /// Names, or parts of the text.
    pub when: Vec<String>,
    /// A feature that makes it the same.
    pub without: Option<String>,
    /// What the check looks for instead.
    pub concern: Option<Concern>,
}

impl Note {
    /// The lines of `text`, from 1, it is about: those with one of its names in the code, not in
    /// a comment or a string.
    pub fn lines(&self, text: &str) -> Vec<usize> {
        let is_name = |ch: char| ch.is_alphanumeric() || ch == '_';
        let (names, parts): (Vec<&str>, Vec<&str>) = (self.when.iter().map(String::as_str))
            .partition(|one| one.trim_end_matches('!').chars().all(is_name));
        let mut lines = BTreeSet::new();
        match text.parse::<TokenStream>() {
            Ok(tokens) => named(tokens, &names, &mut lines),
            Err(_) => lines.extend(1..=text.lines().count()),
        }
        for (at, line) in text.lines().enumerate() {
            if parts.iter().any(|part| line.contains(part)) {
                lines.insert(at + 1);
            }
        }
        lines.into_iter().collect()
    }
}

/// The lines of `tokens` with one of `names`. `json!` is only the macro, `json` anything else.
fn named(tokens: TokenStream, names: &[&str], lines: &mut BTreeSet<usize>) {
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        let line = token.span().start().line;
        let is_wanted = match token {
            TokenTree::Group(group) => {
                named(group.stream(), names, lines);
                false
            }
            TokenTree::Ident(name) => {
                let is_macro = matches!(tokens.peek(), Some(TokenTree::Punct(next))
                    if next.as_char() == '!' && next.spacing() == Spacing::Alone);
                let name = name.to_string();
                let name = name.trim_start_matches("r#");
                names.iter().any(|one| match one.strip_suffix('!') {
                    Some(one) => is_macro && one == name,
                    None => !is_macro && *one == name,
                })
            }
            // `0.1f32` and `1_f32` too.
            TokenTree::Literal(value) => {
                let value = value.to_string();
                value.starts_with(|ch: char| ch.is_ascii_digit())
                    && names.iter().any(|one| value.ends_with(one))
            }
            TokenTree::Punct(_) => false,
        };
        if is_wanted {
            lines.insert(line);
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changed {
    pub to: String,
    pub text: String,
}

/// The table, by Cargo package.
pub fn table() -> &'static BTreeMap<String, Entry> {
    static TABLE: OnceLock<BTreeMap<String, Entry>> = OnceLock::new();
    TABLE.get_or_init(|| toml::from_str(include_str!("deps.toml")).expect("deps.toml is valid"))
}

/// Where a path of an outside crate leads.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    /// How much of the path it stands for.
    taken: usize,
    path: String,
    /// A macro: no path and no `use`.
    macro_: bool,
    /// Its generic arguments go.
    plain: bool,
}

fn target(crates: &Crate, path: &[String]) -> Option<Target> {
    let head = path.first()?;
    let whole: Vec<&str> = path.iter().map(String::as_str).collect();
    if let ["std" | "core", "ffi", "c_void", ..] | ["std", "os", "raw", "c_void", ..] = whole[..] {
        if !crates.defined.contains(head) {
            return Some(Target {
                taken: if whole[1] == "os" { 4 } else { 3 },
                path: "std::ffi::CVoid".to_string(),
                macro_: false,
                plain: false,
            });
        }
    }
    if matches!(head.as_str(), "core" | "alloc") && !crates.defined.contains(head) {
        return Some(Target {
            taken: 1,
            path: "std".to_string(),
            macro_: false,
            plain: false,
        });
    }
    let package = crates.package(head)?;
    if package == "chrono-tz" && crates.standing.contains(package) {
        let mut new = zones::rename(path)?;
        new[0].clone_from(crates.renamed.get(head).unwrap_or(head));
        return Some(Target {
            taken: path.len(),
            path: new.join("::"),
            macro_: false,
            plain: false,
        });
    }
    let entry = table().get(package)?;
    if crates.standing.contains(package) {
        let head = crates.renamed.get(head).unwrap_or(head);
        // The same type without its generic arguments.
        let plain = [2, 1].into_iter().find_map(|parts| {
            let item = path.get(1..=parts)?.join("::");
            entry.plain.contains(&item).then(|| Target {
                taken: parts + 1,
                path: format!("{head}::{item}"),
                macro_: false,
                plain: true,
            })
        });
        if plain.is_some() {
            return plain;
        }
        let new = entry.names.get(path.get(1)?)?;
        return Some(Target {
            taken: 2,
            path: format!("{head}::{new}"),
            macro_: false,
            plain: false,
        });
    }
    let to = entry.to.as_ref()?;
    [2, 1].into_iter().find_map(|parts| {
        let item = path.get(1..=parts)?.join("::");
        let new = entry
            .items
            .get(&item)
            .or(entry.changed.get(&item).map(|changed| &changed.to))?;
        let word = new.strip_suffix('!');
        Some(Target {
            taken: parts + 1,
            path: word.map_or_else(|| format!("{to}::{new}"), str::to_string),
            macro_: word.is_some(),
            plain: entry.plain.contains(&item),
        })
    })
}

/// Names of `std` that only an idiom R8 rewrites needs.
const DROPPED: &[&str] = &[
    "std::sync::PoisonError",
    "std::alloc::System",
    "std::alloc::GlobalAlloc",
];

/// Crates whose type is an allocator with no settings.
const ALLOCATORS: &[&str] = &[
    "jemallocator",
    "mimalloc",
    "snmalloc-rs",
    "tikv-jemallocator",
];

/// The `#[global_allocator]` items that only choose a faster allocator.
fn allocators(file: &syn::File, crates: &Crate) -> Vec<(Range<usize>, usize)> {
    struct Found<'a>(&'a Crate, Vec<(Range<usize>, usize)>);
    use syn::spanned::Spanned;
    impl<'ast> Visit<'ast> for Found<'_> {
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            let mark = |attribute: &&syn::Attribute| attribute.path().is_ident("global_allocator");
            let Some(mark) = item.attrs.iter().find(mark) else {
                return;
            };
            let syn::Type::Path(ty) = &*item.ty else {
                return;
            };
            let mut path: Vec<String> = (ty.path.segments.iter())
                .map(|part| part.ident.to_string())
                .collect();
            if let [name] = path.as_slice() {
                let mut from = self.0.imported.get(name).into_iter().flatten();
                let Some(whole) = from.next() else {
                    return;
                };
                path = whole.clone();
            }
            let known = path.join("::") == "std::alloc::System"
                || (path.first().and_then(|head| self.0.package(head)))
                    .is_some_and(|package| ALLOCATORS.contains(&package));
            if known {
                self.1.push((range(item), mark.span().start().line));
            }
        }
    }
    let mut found = Found(crates, Vec::new());
    found.visit_file(file);
    found.1
}

fn last(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let Ok(tokens) = text.parse::<TokenStream>() else {
        return;
    };
    let uses = names::uses(file);
    let mut skip: Vec<_> = uses.iter().map(|item| item.place.clone()).collect();
    for (place, line) in allocators(file, crates) {
        edits.replace(crate::rules::whole_line(text, place.clone()), "");
        let why = "`#[global_allocator]` was dropped: shiba uses the system's allocator";
        out.differ.push((line, why.to_string()));
        skip.push(place);
    }
    let written = names::paths(tokens.clone(), &skip);
    let mut rule = Rule {
        text,
        crates,
        edits,
        out,
        local: BTreeMap::new(),
        plain: BTreeSet::new(),
        used: written
            .iter()
            .filter(|path| !path.attribute)
            .filter_map(|path| path.parts.first().map(|(name, _)| name.clone()))
            .collect(),
        called: (written.iter())
            .filter(|path| path.call && path.parts.len() == 1)
            .map(|path| path.parts[0].0.clone())
            .collect(),
        single: (written.iter())
            .filter(|path| !path.attribute && path.parts.len() == 1)
            .map(|path| path.parts[0].0.clone())
            .collect(),
        heads: BTreeMap::new(),
        globs: uses
            .iter()
            .flat_map(|item| &item.leaves)
            .any(|leaf| leaf.glob),
        own: BTreeSet::new(),
        twice: BTreeSet::new(),
        gone: Vec::new(),
        zones: BTreeMap::new(),
    };
    let types = names::defined_in(file);
    let mut from: BTreeMap<&str, &[String]> = BTreeMap::new();
    for leaf in uses
        .iter()
        .flat_map(|item| &item.leaves)
        .filter(|leaf| !leaf.glob)
    {
        rule.own.insert(leaf.local().to_string());
        let package = leaf.path.first().and_then(|head| crates.package(head));
        if package.is_some_and(|name| name == "chrono-tz" && crates.standing.contains(name)) {
            let name = leaf.local().to_string();
            // Another module of the file may have its own `Europe`.
            if !types.contains(&name) {
                rule.zones.insert(name, leaf.path.clone());
            }
        }
        if from
            .insert(leaf.local(), &leaf.path)
            .is_some_and(|other| other != leaf.path)
        {
            rule.twice.insert(leaf.local().to_string());
        }
    }
    for item in &uses {
        rule.import(item);
    }
    rule.version(tokens);
    for path in &written {
        rule.path(path);
    }
    Externs(&mut rule, Held::default()).visit_file(file);
}

/// Each `extern crate name as alias;`, and whether `#[macro_use]` is on it.
pub fn extern_crates(file: &syn::File) -> Vec<(String, Option<String>, bool)> {
    (file.items.iter())
        .filter_map(|item| match item {
            syn::Item::ExternCrate(item) => Some((
                item.ident.to_string(),
                item.rename.as_ref().map(|(_, name)| name.to_string()),
                item.attrs
                    .iter()
                    .any(|attribute| attribute.path().is_ident("macro_use")),
            )),
            _ => None,
        })
        .collect()
}

/// Whether paths of the crate `head` are rewritten where they are used.
fn maps(crates: &Crate, head: &str) -> bool {
    (crates
        .package(head)
        .and_then(|package| table().get(package)))
    .is_some_and(|entry| entry.to.is_some() && !entry.items.is_empty())
}

/// Write `leaves` in place of `item`.
pub fn put(text: &str, item: &Use, leaves: &[Leaf], edits: &mut Edits) {
    let global = text[item.before.end..item.place.end]
        .trim_start_matches("use")
        .trim_start()
        .starts_with("::");
    // One `use` for each module, in the order first seen.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for leaf in leaves {
        let mut path = leaf.path.clone();
        let mut name = if leaf.glob {
            "*".to_string()
        } else {
            path.pop().unwrap_or_default()
        };
        if let Some(alias) = &leaf.alias {
            name = format!("{name} as {alias}");
        }
        let module = path.join("::");
        match groups.iter_mut().find(|(other, _)| *other == module) {
            Some((_, names)) if !names.contains(&name) => names.push(name),
            Some(_) => {}
            None => groups.push((module, vec![name])),
        }
    }
    let before = &text[item.before.clone()];
    let line = text[..item.place.start].rfind('\n').map_or(0, |at| at + 1);
    let indent = &text[line..item.place.start];
    let indent = &indent[..indent.len() - indent.trim_start().len()];
    let lines: Vec<String> = groups
        .iter()
        .map(|(module, names)| {
            let lead = if global && !module.starts_with("std") {
                "::"
            } else {
                ""
            };
            match (module.is_empty(), names.as_slice()) {
                (true, [name]) => format!("{before}use {lead}{name};"),
                (true, _) => format!("{before}use {{{}}};", names.join(", ")),
                (false, [name]) => format!("{before}use {lead}{module}::{name};"),
                (false, _) => format!("{before}use {lead}{module}::{{{}}};", names.join(", ")),
            }
        })
        .collect();
    let comments = comments::kept(&text[item.before.end..item.place.end]);
    let new = comments.into_iter().chain(lines).collect::<Vec<_>>();
    let mut place = item.place.clone();
    if new.is_empty() {
        // The whole line goes with it.
        let rest = &text[place.end..];
        if indent.len() + line == place.start && rest.starts_with('\n') {
            place = line..place.end + 1;
        }
    }
    edits.replace(place, new.join(&format!("\n{indent}")));
}

struct Rule<'a> {
    text: &'a str,
    crates: &'a Crate,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
    /// Names this file now has another word for.
    local: BTreeMap<String, String>,
    /// Names whose generic arguments go.
    plain: BTreeSet<String>,
    /// First names of the file's paths.
    used: BTreeSet<String>,
    /// Names of one part that are called as macros.
    called: BTreeSet<String>,
    /// The ones of a path of one name.
    single: BTreeSet<String>,
    /// `use serde_json as sj;`
    heads: BTreeMap<String, String>,
    /// Whether the file has a `use path::*;`.
    globs: bool,
    /// The names it imports.
    own: BTreeSet<String>,
    /// The ones that mean two things, in two of its scopes.
    twice: BTreeSet<String>,
    /// Places already rewritten whole.
    gone: Vec<Range<usize>>,
    /// What this file imports from `chrono-tz`, by its name here.
    zones: BTreeMap<String, Vec<String>>,
}

impl Rule<'_> {
    fn count(&mut self, rule: &'static str) {
        *self.out.counts.entry(rule).or_default() += 1;
    }

    /// Whether every `name` of the crate is `path`, so that all can change.
    fn everywhere(&self, name: &str, path: &[String], new: &str) -> bool {
        !self.twice.contains(name)
            && !self.crates.heads.contains(new)
            && !self.crates.defined.contains(new)
            && !self.crates.defined.contains(name)
            // `enum City { Tokyo }`: its names are in JSON, and `City::Tokyo` stays.
            && !self.crates.variants.contains(name)
            && self.outside(name).is_some_and(|only| only == path)
    }

    /// Where `name` comes from, if every file that imports it from outside the
    /// crate means the same.
    fn outside(&self, name: &str) -> Option<&'_ [String]> {
        let mut paths = self
            .crates
            .imported
            .get(name)?
            .iter()
            .filter(|path| !inside(path));
        let first = paths.next()?;
        paths.next().is_none().then_some(first)
    }

    fn import(&mut self, item: &Use) {
        let mut changed = false;
        let mut leaves = Vec::new();
        for leaf in &item.leaves {
            match self.leaf(leaf) {
                Some(new) => {
                    changed = true;
                    leaves.extend(new);
                }
                None => leaves.push(leaf.clone()),
            }
        }
        if !changed {
            return;
        }
        self.count("R7 paths");
        put(self.text, item, &leaves, self.edits);
    }

    /// What one name of a `use` becomes; `None` when it stays.
    fn leaf(&mut self, leaf: &Leaf) -> Option<Vec<Leaf>> {
        let local = leaf.local().to_string();
        let whole = leaf.path.join("::");
        let idle = || {
            let entry = table().get(self.crates.package(leaf.path.first()?)?)?;
            Some(leaf.path.len() > 1 && entry.drop.contains(leaf.path.last()?))
        };
        let unused = !leaf.glob && !self.used.contains(&local);
        // `use anyhow::anyhow;`, a macro of the crate's name.
        let same = leaf.path.len() == 2 && leaf.path[0] == leaf.path[1];
        let unused = unused || same && !leaf.glob && !self.single.contains(&local);
        // A dropped macro, whose name a variable may have too.
        let unused_macro = local.starts_with(char::is_lowercase) && !self.called.contains(&local);
        // `w!("..")` is written out where it was.
        let text = matches!(&*leaf.path, [head, .., last]
            if self.crates.bindings.contains_key(head) && matches!(last.as_str(), "w" | "s"));
        if (unused || unused_macro) && text
            || unused && DROPPED.contains(&whole.as_str())
            || (unused || unused_macro) && idle() == Some(true)
        {
            return Some(Vec::new());
        }
        let named = target(self.crates, &leaf.path).is_some();
        if let Some(new) = self.renamed(leaf.path.first()?).filter(|_| !named) {
            let mut leaf = leaf.clone();
            if leaf.path.len() == 1 && !leaf.glob {
                leaf.alias = Some(local);
            }
            leaf.path[0] = new;
            return Some(vec![leaf]);
        }
        if let [head] = leaf.path.as_slice() {
            // The crate itself: its paths are rewritten where they are used.
            let entry = table().get(self.crates.package(head)?)?;
            entry.to.as_ref()?;
            if leaf.glob || entry.items.is_empty() {
                return None;
            }
            self.heads.insert(local, head.clone());
            return Some(Vec::new());
        }
        if inside(&leaf.path) {
            // `use super::Map`, where every `Map` is one that changes.
            let path = self.outside(leaf.path.last()?)?.to_vec();
            let path = &path;
            let target = target(self.crates, path)?;
            let name = leaf.path.last()?.clone();
            let new = last(&target.path).to_string();
            if target.plain {
                self.plain.insert(local.clone());
            }
            if target.macro_ || new == name || !self.everywhere(&name, path, &new) {
                return None;
            }
            if leaf.alias.is_none() {
                self.local.insert(local, new.clone());
            }
            let mut path = leaf.path.clone();
            *path.last_mut()? = new;
            return Some(vec![Leaf {
                path,
                ..leaf.clone()
            }]);
        }
        let target = target(self.crates, &leaf.path)?;
        if target.macro_ {
            return Some(Vec::new());
        }
        let mut path: Vec<String> = target.path.split("::").map(str::to_string).collect();
        path.extend_from_slice(&leaf.path[target.taken..]);
        let mut alias = leaf.alias.clone();
        if target.taken == leaf.path.len() && !leaf.glob {
            if target.plain {
                self.plain.insert(local.clone());
            }
            let new = path.last().cloned().unwrap_or_default();
            if alias.is_none() && new != local {
                if self.everywhere(&local, &leaf.path, &new) {
                    self.local.insert(local, new);
                } else {
                    alias = Some(local);
                }
            }
        }
        Some(vec![Leaf {
            path,
            alias,
            glob: leaf.glob,
        }])
    }

    fn path(&mut self, path: &Written) {
        if path.attribute {
            return;
        }
        let Some((first, place)) = path.parts.first() else {
            return;
        };
        let whole: Vec<String> = path.parts.iter().map(|(name, _)| name.clone()).collect();
        // `libc::stat(..)` is the function, not the type that is `Stat` here.
        let target = |parts: &[String]| {
            let upper = |name: &str| name.starts_with(char::is_uppercase);
            target(self.crates, parts).filter(|new| {
                !path.applied
                    || new.taken < parts.len()
                    || upper(&parts[parts.len() - 1])
                    || !upper(last(&new.path))
            })
        };
        let here = whole.len() > 1 && target(&whole).is_none();
        if let Some(new) = self.renamed(first).filter(|_| here) {
            self.edits.replace(place.clone(), new);
            self.count("R7 paths");
            return;
        }
        let start = place.start;
        if self.gone.iter().any(|gone| gone.contains(&start)) {
            return;
        }
        let mut parts = whole;
        if let Some(head) = self.heads.get(first) {
            parts[0].clone_from(head);
        }
        if parts.len() > 1 {
            if let Some(target) = target(&parts) {
                if target.macro_ != path.call && target.taken == parts.len() {
                    return;
                }
                // `::serde_json::x` has two colons to lose.
                let start = if path.global {
                    self.colons(start)
                } else {
                    start
                };
                let end = path.parts[target.taken - 1].1.end;
                self.edits.replace(start..end, target.path);
                self.count("R7 paths");
                if target.plain && target.taken == parts.len() {
                    self.plainly(path);
                }
                return;
            }
        }
        if path.global {
            return;
        }
        self.zone(path);
        if let Some(new) = self.local.get(first).cloned().or(self.by_glob(first)) {
            self.edits.replace(place.clone(), new);
            self.count("R7 paths");
        }
        if parts.len() == 1
            && !self.twice.contains(first)
            && (self.plain.contains(first) || self.plain_by_glob(first))
        {
            self.plainly(path);
        }
    }

    /// `Europe::Berlin` after `use chrono_tz::Europe;`: what follows the first name.
    fn zone(&mut self, path: &Written) {
        let Some(from) = path
            .parts
            .first()
            .and_then(|(name, _)| self.zones.get(name))
        else {
            return;
        };
        let mut whole = from.clone();
        whole.extend(path.parts[1..].iter().map(|(name, _)| name.clone()));
        let Some(new) = zones::rename(&whole) else {
            return;
        };
        for ((old, place), new) in path.parts[1..].iter().zip(&new[from.len()..]) {
            if old != new {
                self.edits.replace(place.clone(), new.clone());
                self.count("R7 paths");
            }
        }
    }

    /// What the crate `head` is called here, if not that.
    fn renamed(&self, head: &str) -> Option<String> {
        if let Some(new) = self.crates.given.get(head) {
            return Some(new.clone());
        }
        self.crates.package(head)?;
        self.crates.renamed.get(head).cloned()
    }

    /// Where the `::` before `at` starts.
    fn colons(&self, at: usize) -> usize {
        self.text[..at].rfind("::").unwrap_or(at)
    }

    fn plainly(&mut self, path: &Written) {
        if let Some(generics) = &path.generics {
            self.edits.replace(generics.clone(), "");
            self.gone.push(generics.clone());
        }
    }

    /// The item a name stands for that this file has only by a glob.
    fn globbed(&self, name: &str) -> Option<Target> {
        if self.crates.defined.contains(name) {
            return None;
        }
        // The file says itself what it is, or has no glob to get it by.
        if !self.globs || self.own.contains(name) {
            return None;
        }
        let path = self.outside(name).filter(|path| path.len() > 1)?;
        let target = target(self.crates, path)?;
        (!target.macro_ && target.taken == path.len()).then_some(target)
    }

    fn by_glob(&self, name: &str) -> Option<String> {
        let target = self.globbed(name)?;
        let new = last(&target.path);
        let path = self.outside(name)?;
        (new != name && self.everywhere(name, path, new)).then(|| new.to_string())
    }

    fn plain_by_glob(&self, name: &str) -> bool {
        self.globbed(name).is_some_and(|target| target.plain)
    }

    /// R9: `env!("CARGO_PKG_VERSION")`, its name, and its directory, which is where the
    /// tests run.
    fn version(&mut self, tokens: TokenStream) {
        let home = &self.crates.home;
        let here = if home.is_empty() { "." } else { home }.to_string();
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else {
                continue;
            };
            let called = at > 0
                && matches!(&tokens[at - 1], TokenTree::Punct(mark) if mark.as_char() == '!');
            let word = at
                .checked_sub(2)
                .and_then(|at| tokens.get(at))
                .filter(|_| called);
            let name = match word {
                Some(TokenTree::Ident(word)) if word == "env" || word == "option_env" => {
                    crate::tree::one_literal(&group.stream()).map(|(name, _)| (word, name))
                }
                // Its file is found from the source file: see `Names::includes`.
                Some(TokenTree::Ident(word))
                    if word.to_string().starts_with("include")
                        && crate::tree::below_manifest(&group.stream()).is_some() =>
                {
                    continue;
                }
                _ => None,
            };
            let Some((word, name)) = name.filter(|(_, name)| name.starts_with("CARGO_")) else {
                self.version(group.stream());
                continue;
            };
            let value = match name.as_str() {
                "CARGO_PKG_VERSION" => Some(&self.crates.version),
                "CARGO_PKG_NAME" => Some(&self.crates.name),
                "CARGO_MANIFEST_DIR" => Some(&here),
                _ => None,
            };
            if name == "CARGO_MANIFEST_DIR" && word == "env" {
                let text = format!("`CARGO_MANIFEST_DIR` is `{}` now: right only for a program started in the package's directory, not for the directories above the project, and the `.rs` files there are `.shiba` files: where a string names one, compare it", shown(&here));
                self.out.differ.push((word.span().start().line, text));
            }
            match value {
                Some(value) if word == "env" => {
                    // `core::env!` too.
                    let mut first = at - 2;
                    while first > 2
                        && matches!(&tokens[first - 1], TokenTree::Punct(_))
                        && matches!(&tokens[first - 2], TokenTree::Punct(mark) if mark.as_char() == ':')
                        && matches!(&tokens[first - 3], TokenTree::Ident(_))
                    {
                        first -= 3;
                    }
                    let place =
                        tokens[first].span().byte_range().start..token.span().byte_range().end;
                    self.gone.push(place.clone());
                    self.edits.replace(place, format!("{value:?}"));
                    self.count("R9 package version");
                }
                _ => self.out.findings.push((
                    word.span().start().line,
                    format!(
                        "`{word}!(\"{}\")`: Cargo sets it, shibac does not",
                        shown(&name)
                    ),
                )),
            }
        }
    }
}

/// Whether a path starts in the crate.
fn inside(path: &[String]) -> bool {
    path.first()
        .is_some_and(|head| matches!(head.as_str(), "crate" | "super" | "self"))
}

/// `extern crate alloc;`, and the attributes and derives of `drop`; whether it
/// is in an enum's variant.
struct Externs<'a, 'b>(&'a mut Rule<'b>, Held);

fn tokens(attributes: &[syn::Attribute]) -> String {
    let all = attributes.iter().map(ToTokens::to_token_stream);
    all.collect::<TokenStream>().to_string()
}

/// Whether the `serde` attributes of one item have the option `name`.
fn has_option(attributes: &[syn::Attribute], name: &str) -> bool {
    (attributes.iter())
        .filter(|attribute| attribute.path().is_ident("serde"))
        .filter_map(|attribute| {
            let list = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
            attribute.parse_args_with(list).ok()
        })
        .flatten()
        .any(|option| option.path().is_ident(name))
}

/// Whether the attributes may have serde's `default` with a `cfg`.
fn may_default(attributes: &[syn::Attribute]) -> bool {
    (attributes.iter())
        .filter(|attribute| attribute.path().is_ident("cfg_attr"))
        .map(|attribute| attribute.to_token_stream().to_string())
        .any(|text| text.contains("serde") && text.contains("default"))
}

fn flattens(fields: &syn::Fields) -> bool {
    (fields.iter()).any(|field| has_option(&field.attrs, "flatten"))
}

const SKIPPED: &str = "a field that is not read gets its default when the read comes to it; serde \
                       makes it last, and not if the read failed: it matters if making it has an \
                       effect";

const FLATTENED: &str = "an object with a flattened field has each member once; serde writes one \
                         twice if two parts have it";

/// What holds the attribute at hand.
#[derive(Default)]
struct Held {
    variant: bool,
    /// `struct Id(u8);`, which is its field's JSON.
    newtype: bool,
    /// Whether the struct takes a name that it does not read.
    lax: bool,
    /// Whether the struct or the field has a `default`, so that a skipped field has its value.
    defaults: bool,
    /// Whether a `cfg` decides on the struct's `default`.
    unsure: bool,
    /// Whether a flattened field is beside it: serde writes a member twice then.
    flat: bool,
    /// Whether it is in an enum that refuses unknown members, and whose variants do not in shiba.
    strict: bool,
    /// Whether the type can be read.
    read: bool,
    /// A field of a `lax` struct with no function of its own.
    plain: bool,
    /// A named field that `std::json::write_only` can stand at.
    free: bool,
}

impl Externs<'_, '_> {
    /// The crate whose `drop` names what `path` is.
    fn dropped(&self, path: &syn::Path) -> Option<String> {
        let parts: Vec<String> = path
            .segments
            .iter()
            .map(|part| part.ident.to_string())
            .collect();
        let crates = self.0.crates;
        let last = parts.last()?;
        let from = if parts.len() > 1 {
            vec![parts[0].clone()]
        } else {
            let mut from: Vec<String> = crates
                .imported
                .get(last)
                .into_iter()
                .flatten()
                .filter_map(|path| path.first().cloned())
                .collect();
            // `#[specta(..)]`, a derive's own attribute.
            from.push(last.clone());
            from
        };
        from.into_iter().find_map(|head| {
            let package = crates.package(&head)?;
            let entry = table().get(package)?;
            entry.drop.contains(last).then(|| package.to_string())
        })
    }
}

impl<'ast> Visit<'ast> for Externs<'_, '_> {
    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if matches!(item.ident.to_string().as_str(), "alloc" | "core" | "std")
            && item.rename.is_none()
        {
            self.0.edits.replace(range(item), "");
            self.0.count("R7 paths");
            return;
        }
        // Shiba has no such item, and needs none.
        let plain = matches!(item.vis, syn::Visibility::Inherited) && item.ident != "self";
        if plain {
            let new = (item.rename.as_ref())
                .filter(|(_, alias)| !maps(self.0.crates, &alias.to_string()))
                .map(|(_, name)| format!("use {} as {name};", item.ident))
                .unwrap_or_default();
            self.0.edits.replace(range(item), new);
            self.0.count("R7 paths");
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.1.newtype =
            matches!(&item.fields, syn::Fields::Unnamed(fields) if fields.unnamed.len() == 1);
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        self.1.newtype = false;
        self.1.lax = !tokens(&item.attrs).contains("deny_unknown_fields");
        self.1.defaults = has_option(&item.attrs, "default");
        self.1.read = tokens(&item.attrs).contains("Deserialize");
        self.1.unsure = may_default(&item.attrs);
        self.1.flat = flattens(&item.fields);
        self.visit_generics(&item.generics);
        self.visit_fields(&item.fields);
        self.1.lax = false;
        self.1.defaults = false;
        self.1.unsure = false;
        self.1.flat = false;
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let has = |name| has_option(&item.attrs, name);
        self.1.strict = has("deny_unknown_fields") && !has("untagged") && !has("content");
        self.1.read = tokens(&item.attrs).contains("Deserialize");
        visit::visit_item_enum(self, item);
        self.1.strict = false;
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        let all = tokens(&field.attrs);
        let own = ["with =", "default =", "flatten", "skip_serializing_if"];
        self.1.plain = self.1.lax && !own.iter().any(|own| all.contains(own));
        // A field has one module, so `with` and its like leave no place for `write_only`.
        self.1.free = field.ident.is_some()
            && !(self.1.unsure || self.1.flat || self.1.strict || may_default(&field.attrs))
            && !(["with", "serialize_with", "deserialize_with", serdes::WITH].iter())
                .any(|name| has_option(&field.attrs, name));
        let line = field.span().start().line;
        // One that is left has a finding of its own.
        let skipped = has_option(&field.attrs, "skip")
            || self.1.free && has_option(&field.attrs, "skip_deserializing");
        if self.1.read && skipped {
            self.0.out.differ.push((line, SKIPPED.to_string()));
        }
        if has_option(&field.attrs, "flatten") {
            self.0.out.differ.push((line, FLATTENED.to_string()));
        }
        let whole = self.1.defaults;
        self.1.defaults = whole || has_option(&field.attrs, "default");
        visit::visit_field(self, field);
        self.1.defaults = whole;
        self.1.plain = false;
        self.1.free = false;
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.1.variant = true;
        for attribute in &variant.attrs {
            self.visit_attribute(attribute);
        }
        self.1.variant = false;
        self.1.flat = flattens(&variant.fields);
        self.visit_fields(&variant.fields);
        self.1.flat = false;
    }

    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        let text = self.0.text;
        if !text[range(attribute)].starts_with('#') {
            return;
        }
        let path = attribute.path();
        if path.is_ident("derive") {
            let Ok(list) = attribute.parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            ) else {
                return;
            };
            let (gone, kept): (Vec<_>, Vec<_>) =
                list.iter().partition(|path| self.dropped(path).is_some());
            // A derive has no path in shiba.
            let serde = |path: &syn::Path| {
                let parts: Vec<_> = path.segments.iter().collect();
                matches!(parts.as_slice(), [head, name]
                    if matches!(self.0.crates.package(&head.ident.to_string()), Some("serde" | "miniserde"))
                        && (name.ident == "Serialize" || name.ident == "Deserialize"))
            };
            if gone.is_empty() && !kept.iter().any(|path| serde(path)) {
                return;
            }
            for path in gone {
                self.lost(path);
            }
            if kept.is_empty() {
                let place = crate::rules::whole_line(text, range(attribute));
                self.0.edits.replace(place, "");
            } else {
                let mut names: Vec<&str> = kept
                    .into_iter()
                    .map(|path| match path.segments.last() {
                        Some(name) if serde(path) => &text[range(&name.ident)],
                        _ => &text[range(path)],
                    })
                    .collect();
                // `serde::Serialize, miniserde::Serialize` is one derive here.
                let mut seen = std::collections::HashSet::new();
                names.retain(|name| seen.insert(*name));
                self.0.edits.replace(range(&list), names.join(", "));
            }
        } else if path.is_ident("serde")
            && (["serde", "miniserde"].iter()).any(|name| self.0.crates.package(name) == Some(name))
        {
            self.serde(attribute);
        } else if self.dropped(path).is_some() {
            self.lost(path);
            let place = crate::rules::whole_line(text, range(attribute));
            self.0.edits.replace(place, "");
        }
        visit::visit_attribute(self, attribute);
    }
}

/// The `rename_all` rules shiba has.
const CASES: &[&str] = &[
    "lowercase",
    "snake_case",
    "camelCase",
    "kebab-case",
    "SCREAMING_SNAKE_CASE",
];

/// R5: one `#[serde(..)]` option as `#[json(..)]` has it.
fn json(option: &syn::Meta, text: &str) -> Option<String> {
    let name = option.path().get_ident()?.to_string();
    match option {
        syn::Meta::Path(_) => matches!(
            name.as_str(),
            "default" | "skip" | "flatten" | "untagged" | "deny_unknown_fields" | "other"
        )
        .then_some(name),
        syn::Meta::NameValue(pair) => {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return None;
            };
            let written = &text[range(&pair.value)];
            match name.as_str() {
                "rename" | "alias" | "default" | "tag" | "content" => {
                    Some(format!("{name} = {written}"))
                }
                serdes::WITH => Some(format!("with = {written}")),
                serdes::SKIP => Some(format!("skip_if = {written}")),
                "rename_all" if CASES.contains(&value.value().as_str()) => {
                    Some(format!("{name} = {written}"))
                }
                "skip_serializing_if"
                    if matches!(
                        value.value().trim_start_matches("::"),
                        "Option::is_none"
                            | "std::option::Option::is_none"
                            | "core::option::Option::is_none"
                    ) =>
                {
                    Some("skip_if_none".to_string())
                }
                "skip_serializing_if" => Some(format!("skip_if = {written}")),
                _ => None,
            }
        }
        syn::Meta::List(_) => None,
    }
}

/// Crates whose bundled package has its `with` modules in shiba's form.
const WITH: &[&str] = &["chrono", "hex", "rust_decimal", "uuid"];

impl Externs<'_, '_> {
    /// `with = "chrono::serde::ts_seconds"`.
    fn with(&self, option: &syn::Meta) -> Option<String> {
        let syn::Meta::NameValue(pair) = option else {
            return None;
        };
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(module),
            ..
        }) = &pair.value
        else {
            return None;
        };
        let module = module.value();
        let head = module.trim_start_matches("::").split("::").next()?;
        let crates = self.0.crates;
        let package = crates.package(head)?;
        let ours = pair.path.is_ident("with")
            && WITH.contains(&package)
            && crates.standing.contains(package);
        let path = module.trim_start_matches("::");
        let new = match crates.renamed.get(head) {
            Some(new) => path.replacen(head, new, 1),
            None => path.to_string(),
        };
        ours.then(|| format!("with = {new:?}"))
    }

    /// R5: what `#[json(..)]` has goes there; the rest stays and is reported.
    fn serde(&mut self, attribute: &syn::Attribute) {
        let Ok(list) = attribute.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        ) else {
            return;
        };
        let text = self.0.text;
        let mut new = Vec::new();
        let mut kept = Vec::new();
        let has = |name: &str| list.iter().any(|option| option.path().is_ident(name));
        let transparent = self.1.newtype && has("transparent");
        for option in &list {
            if transparent && option.path().is_ident("transparent") {
                continue;
            }
            if self.1.free && option.path().is_ident("skip_deserializing") {
                // A `default` of the struct or the field gives the value, as in serde.
                if !self.1.defaults {
                    new.push("default".to_string());
                }
                new.push("with = \"std::json::write_only\"".to_string());
                continue;
            }
            if self.1.plain && option.path().is_ident("skip_serializing") {
                new.push("skip_if = \"std::json::always\"".to_string());
                continue;
            }
            // `#[json(..)]` renames an enum's variants, not one's fields.
            let lacks = self.1.variant && option.path().is_ident("rename_all");
            let new_form = json(option, text).or_else(|| self.with(option));
            match new_form.filter(|_| !lacks) {
                Some(option) => new.push(option),
                None => kept.push(text[range(option)].to_string()),
            }
        }
        let mut out = Vec::new();
        if !new.is_empty() {
            out.push(format!("#[json({})]", new.join(", ")));
            self.0.count("R5 serde");
        }
        if !kept.is_empty() {
            let kept = kept.join(", ");
            self.0.out.findings.push((
                attribute.pound_token.spans[0].start().line,
                format!(
                    "`#[serde({})]` has no counterpart: write that impl by hand",
                    shown(&kept)
                ),
            ));
            out.push(format!("#[serde({kept})]"));
        }
        self.0.edits.replace(range(attribute), out.join(" "));
    }

    /// Count what was dropped: it marks what the crate was used for.
    fn lost(&mut self, path: &syn::Path) {
        if let Some(package) = self.dropped(path) {
            let name = self.0.text[range(path)].to_string();
            let name = name.rsplit("::").next().unwrap_or_default().trim();
            *self
                .0
                .out
                .dropped
                .entry((package, name.to_string()))
                .or_default() += 1;
            self.0.count("R7 attributes");
        }
    }
}

/// The crates that `#[serde(with = "hex")]` names, which no path does.
fn withs(file: &syn::File, crates: &Crate) -> Vec<(String, String, usize)> {
    struct Withs<'a>(&'a Crate, Vec<(String, String, usize)>);
    impl<'ast> Visit<'ast> for Withs<'_> {
        fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
            if !attribute.path().is_ident("serde") {
                return;
            }
            // An error ends it at an option that is not `name` or `name = value`.
            let _ = attribute.parse_nested_meta(|meta| {
                let Ok(value) = meta.value() else {
                    return Ok(());
                };
                let value: syn::Lit = value.parse()?;
                let syn::Lit::Str(value) = value else {
                    return Ok(());
                };
                let name = (meta.path.get_ident()).map_or(String::new(), ToString::to_string);
                if matches!(
                    name.as_str(),
                    "with" | "serialize_with" | "deserialize_with"
                ) {
                    let path = value.value();
                    let path = path.trim_start_matches("::");
                    let (head, rest) = path.split_once("::").unwrap_or((path, ""));
                    if let Some(package) = self.0.package(head) {
                        let item = if rest.is_empty() {
                            format!("#[serde({name})]")
                        } else {
                            rest.to_string()
                        };
                        let line = value.span().start().line;
                        self.1.push((package.to_string(), item, line));
                    }
                }
                Ok(())
            });
        }
    }
    let mut found = Withs(crates, Vec::new());
    found.visit_file(file);
    found.1
}

/// Where a file uses an outside crate: the Cargo package, what of it, the line.
pub fn sites(text: &str, crates: &Crate) -> Vec<(String, String, usize)> {
    let Ok(file) = tree::parse(text, syn::parse_file) else {
        return Vec::new();
    };
    let Ok(tokens) = text.parse::<TokenStream>() else {
        return Vec::new();
    };
    let uses = names::uses(&file);
    let skip: Vec<_> = uses.iter().map(|item| item.place.clone()).collect();
    let externs = extern_crates(&file);
    let mut found = withs(&file, crates);
    let mut local: BTreeMap<String, Vec<String>> = uses
        .iter()
        .flat_map(|item| &item.leaves)
        .filter(|leaf| !leaf.glob)
        .map(|leaf| (leaf.local().to_string(), leaf.path.clone()))
        .collect();
    let written = names::paths(tokens, &skip);
    for (name, alias, macros) in externs {
        if let Some(package) = crates.package(&name).filter(|_| macros) {
            found.push((package.to_string(), "#[macro_use]".to_string(), 1));
        }
        if let Some(alias) = alias {
            local.insert(alias, vec![name]);
        }
    }
    // What is only imported: a glob, a trait, a `pub use`.
    let named: BTreeSet<&String> = (written.iter())
        .filter_map(|path| path.parts.first().map(|(name, _)| name))
        .collect();
    for item in &uses {
        let line = text[..item.place.start].matches('\n').count() + 1;
        for leaf in &item.leaves {
            let package = leaf.path.first().and_then(|head| crates.package(head));
            let Some(package) =
                package.filter(|_| leaf.glob || !named.contains(&leaf.local().to_string()))
            else {
                continue;
            };
            let mut name = leaf.path[1..leaf.path.len().min(3)].join("::");
            if leaf.glob {
                name.push_str(if name.is_empty() { "*" } else { "::*" });
            }
            if !name.is_empty() {
                found.push((package.to_string(), name, line));
            }
        }
    }
    for path in written {
        let mut parts: Vec<String> = path.parts.iter().map(|(name, _)| name.clone()).collect();
        if let (Some(from), false) = (local.get(&parts[0]), path.global) {
            let mut whole = from.clone();
            whole.extend(parts.drain(1..));
            parts = whole;
        } else if parts.len() < 2 {
            continue;
        }
        if let Some(package) = crates.package(&parts[0]) {
            let mut name = parts[1..parts.len().min(3)].join("::");
            if path.call {
                name.push('!');
            }
            if !name.is_empty() {
                found.push((package.to_string(), name, path.line));
            }
        }
    }
    found
}
