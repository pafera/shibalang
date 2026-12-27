//! A module that several integration tests have (`mod common;`), put into the package once.
//!
//! Each such test is a crate in Rust, with a copy of its own; here all are modules of one
//! package. The converted copies are compared, so whatever makes one differ keeps them apart.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned as _;
use syn::visit::{self, Visit};

pub const RULE: &str = "R6 modules that several tests share";

/// One converted module of an integration test, the test's own file included.
pub struct One<'a> {
    pub rust: &'a Path,
    /// Its shiba file, relative to the package.
    pub out: &'a Path,
    /// The module of the test it belongs to.
    pub test: &'a str,
    /// The names that lead to it from there.
    pub path: &'a [String],
    /// Its text is in its parent's.
    pub inlined: bool,
}

/// What to do with the texts of [`One`]s, by their number.
#[derive(Debug, Default)]
pub struct Shared {
    /// Copies that go.
    pub gone: BTreeSet<usize>,
    /// The new file of what is there once, and the module it is.
    pub moved: BTreeMap<usize, (PathBuf, Vec<String>)>,
    /// What each file that had a copy has instead, by its old file.
    pub instead: HashMap<PathBuf, PathBuf>,
    /// How many modules are shared.
    pub count: usize,
}

/// One that a test has, and all below it.
struct Tree {
    root: usize,
    /// The files in it, by their module path below the root.
    files: BTreeMap<Vec<String>, usize>,
    /// Those files with the root's name left out.
    texts: Vec<(Vec<String>, String)>,
}

/// Stands for the path of the shared module while copies are compared.
const HOLE: &str = "crate::\u{1}";

/// What a file has that decides whether a module can be shared.
#[derive(Debug, Default)]
struct Facts {
    /// The names of its first level, whatever they are of.
    names: BTreeSet<String>,
    /// The types it defines, anywhere.
    types: BTreeSet<String>,
    /// The names that a `use` gives, anywhere.
    uses: BTreeSet<String>,
    /// The type of each `impl`, if it is just a name.
    impls: BTreeSet<Option<String>>,
    /// The most `super`s that one path starts with.
    supers: usize,
    /// A macro is defined, or gets code that cannot be judged.
    macros: bool,
    /// Where the first item starts.
    first: usize,
}

impl Facts {
    fn of(text: &str) -> Option<Facts> {
        let file = crate::tree::parse(text, syn::parse_file).ok()?;
        let mut facts = Facts {
            first: (file.items.first()).map_or(text.len(), |one| one.span().byte_range().start),
            ..Facts::default()
        };
        // Code for some systems only.
        facts.macros = file.attrs.iter().any(|one| one.path().is_ident("cfg"));
        for item in &file.items {
            let name = match item {
                syn::Item::Const(one) => &one.ident,
                syn::Item::Enum(one) => &one.ident,
                syn::Item::ExternCrate(one) => &one.ident,
                syn::Item::Fn(one) => &one.sig.ident,
                syn::Item::Mod(one) if one.content.is_some() => &one.ident,
                syn::Item::Static(one) => &one.ident,
                syn::Item::Struct(one) => &one.ident,
                syn::Item::Trait(one) => &one.ident,
                syn::Item::TraitAlias(one) => &one.ident,
                syn::Item::Type(one) => &one.ident,
                syn::Item::Union(one) => &one.ident,
                _ => continue,
            };
            facts.names.insert(name.to_string());
        }
        facts.visit_file(&file);
        Some(facts)
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(word) if word == "impl" || word == "macro_rules" => {
                    self.macros = true;
                }
                TokenTree::Ident(word) if word == "super" => self.supers = usize::MAX,
                _ => {}
            }
        }
    }

    fn tree(&mut self, tree: &syn::UseTree, supers: usize) {
        self.supers = self.supers.max(supers);
        match tree {
            syn::UseTree::Path(one) => {
                self.tree(&one.tree, supers + usize::from(one.ident == "super"));
            }
            syn::UseTree::Group(all) => {
                for one in &all.items {
                    self.tree(one, supers);
                }
            }
            syn::UseTree::Name(one) => {
                self.supers = (self.supers).max(supers + usize::from(one.ident == "super"));
                self.uses.insert(one.ident.to_string());
            }
            syn::UseTree::Rename(one) => {
                self.supers = (self.supers).max(supers + usize::from(one.ident == "super"));
                self.uses.insert(one.rename.to_string());
            }
            syn::UseTree::Glob(_) => {}
        }
    }
}

impl<'ast> Visit<'ast> for Facts {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.tree(&item.tree, 0);
        visit::visit_visibility(self, &item.vis);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let supers = path.segments.iter().filter(|one| one.ident == "super");
        self.supers = self.supers.max(supers.count());
        visit::visit_path(self, path);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.types.insert(item.ident.to_string());
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.types.insert(item.ident.to_string());
        visit::visit_item_enum(self, item);
    }

    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.types.insert(item.ident.to_string());
        visit::visit_item_union(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let name = match &*item.self_ty {
            // A longer path may lead to another's type of the same name.
            syn::Type::Path(one) if one.qself.is_none() && one.path.segments.len() == 1 => {
                one.path.segments.first()
            }
            _ => None,
        };
        self.impls.insert(name.map(|name| name.ident.to_string()));
        visit::visit_item_impl(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.macros |= call.path.is_ident("macro_rules");
        self.tokens(call.tokens.clone());
    }
}

/// Find what is shared, and change `texts` for it. `taken` are other names of the package,
/// and `macros` says whether a Rust file defines a macro, as it is before any is expanded.
pub fn find(
    all: &BTreeMap<usize, One<'_>>,
    texts: &mut BTreeMap<usize, String>,
    taken: &dyn Fn(&str) -> bool,
    macros: &dyn Fn(&Path) -> bool,
) -> Shared {
    let mut shared = Shared::default();
    let mut same: BTreeMap<&Path, Vec<usize>> = BTreeMap::new();
    for (&at, one) in all {
        // One further in may be seen through the module it is in.
        if !one.inlined && one.path.len() == 1 {
            same.entry(one.rust).or_default().push(at);
        }
    }
    same.retain(|_, copies| copies.len() > 1);
    let tests: BTreeSet<&str> = (same.values().flatten()).map(|at| all[at].test).collect();
    let mut facts: BTreeMap<usize, Facts> = BTreeMap::new();
    for (&at, one) in all.iter().filter(|(_, one)| tests.contains(one.test)) {
        let known = match texts.get(&at) {
            // Its text is judged with its parent's.
            _ if one.inlined => Some(Facts::default()),
            text => text.and_then(|text| Facts::of(text)),
        };
        let Some(mut known) = known else {
            continue;
        };
        known.macros |= macros(one.rust);
        facts.insert(at, known);
    }
    let mut names = BTreeSet::new();
    for copies in same.into_values() {
        let mut groups: Vec<Vec<Tree>> = Vec::new();
        for root in copies {
            let Some(tree) = tree(all, texts, &facts, root) else {
                continue;
            };
            match (groups.iter_mut()).find(|group| group[0].texts == tree.texts) {
                Some(group) => group.push(tree),
                None => groups.push(vec![tree]),
            }
        }
        for group in groups.into_iter().filter(|group| group.len() > 1) {
            let last = all[&group[0].root].path.last();
            let name = last.map_or("", String::as_str);
            let mut name = format!("{}_tests", name.trim_end_matches("_tests"));
            while taken(&name) || !names.insert(name.clone()) {
                name.insert_str(0, "shared_");
            }
            put(all, texts, &facts, &group, &name, &mut shared);
        }
    }
    shared
}

fn module(one: &One<'_>) -> String {
    format!("crate::{}::{}", one.test, one.path.join("::"))
}

/// `text` with `new` where the path `old` is, whole or the start of a longer one.
fn renamed(text: &str, old: &str, new: &str) -> String {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (at, _) in text.match_indices(old) {
        let before = text[..at].chars().next_back();
        let after = text[at + old.len()..].chars().next();
        if !before.is_some_and(|ch| word(ch) || ch == ':') && !after.is_some_and(word) {
            out.push_str(&text[from..at]);
            out.push_str(new);
            from = at + old.len();
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Whether `text` has a value that lives as long as the program: each test has its own in Rust.
fn holds(text: &str) -> bool {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    text.contains("thread_local")
        || text.match_indices("static").any(|(at, found)| {
            let before = text[..at].chars().next_back();
            let after = text[at + found.len()..].chars().next();
            !before.is_some_and(|ch| word(ch) || ch == '\'') && !after.is_some_and(word)
        })
}

/// The module `root` and those below it, unless it may be another thing in another test.
fn tree(
    all: &BTreeMap<usize, One<'_>>,
    texts: &BTreeMap<usize, String>,
    facts: &BTreeMap<usize, Facts>,
    root: usize,
) -> Option<Tree> {
    /// What tells where the code is, or has a meaning only there.
    const PLACED: [&str; 8] = [
        "include",
        "macro_rules",
        "module_path",
        "file!",
        "file(",
        "type_name",
        "#[test",
        "::test",
    ];
    let own = &all[&root];
    let name = module(own);
    let mut tree = Tree {
        root,
        files: BTreeMap::new(),
        texts: Vec::new(),
    };
    let folder = folder(own.out).to_string_lossy().replace('\\', "/");
    let mut inside = BTreeSet::new();
    let (mut types, mut uses, mut impls) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for (&at, one) in all.iter().filter(|(_, one)| one.test == own.test) {
        // One that does not parse may have anything in it.
        let known = facts.get(&at)?;
        if known.macros {
            // It may be known in the modules after it.
            return None;
        }
        if one.inlined {
            continue;
        }
        if !one.path.starts_with(own.path) {
            types.extend(&known.types);
            uses.extend(&known.uses);
            impls.extend(&known.impls);
            // The module's name is to be that of a `use` there.
            if one.path.is_empty() && !free(&own.path[0], known) {
                return None;
            }
            continue;
        }
        inside.extend(&known.types);
        let below = one.path[own.path.len()..].to_vec();
        let text = renamed(texts.get(&at)?, &name, HOLE);
        let placed = PLACED.iter().any(|word| text.contains(word));
        if placed || holds(&text) || text.contains(own.test) || known.supers > below.len() {
            return None;
        }
        tree.texts.push((below.clone(), text));
        tree.files.insert(below, at);
    }
    // An `impl` for what is shared, or for all types, would hold in the other tests too.
    let own_type = |name: &Option<String>| {
        (name.as_ref()).is_some_and(|name| {
            types.contains(name) && !uses.contains(name) && !inside.contains(name)
        })
    };
    if !impls.into_iter().all(own_type) {
        return None;
    }
    // Something reads the copy's file.
    if texts.values().any(|text| text.contains(&folder)) {
        return None;
    }
    tree.texts.sort();
    Some(tree)
}

/// Whether `use .. as name;` can stand in a file with `known`.
fn free(name: &str, known: &Facts) -> bool {
    syn::parse_str::<syn::Ident>(name).is_ok()
        && !name.starts_with("r#")
        && !known.names.contains(name)
        && !known.uses.contains(name)
}

/// Where the modules below the one in `out` are.
fn folder(out: &Path) -> PathBuf {
    if out.ends_with("mod.shiba") {
        out.parent().unwrap_or(Path::new("")).to_path_buf()
    } else {
        out.with_extension("")
    }
}

fn put(
    all: &BTreeMap<usize, One<'_>>,
    texts: &mut BTreeMap<usize, String>,
    facts: &BTreeMap<usize, Facts>,
    group: &[Tree],
    name: &str,
    shared: &mut Shared,
) {
    let new = format!("crate::{name}");
    shared.count += 1;
    let keep = &group[0];
    let old = folder(all[&keep.root].out);
    let mut places: HashMap<&Vec<String>, PathBuf> = HashMap::new();
    for (below, at) in &keep.files {
        let out = all[at].out;
        let place = match out.strip_prefix(&old) {
            Ok(rest) => Path::new("src").join(name).join(rest),
            Err(_) => Path::new("src").join(format!("{name}.shiba")),
        };
        let path = std::iter::once(name.to_string()).chain(below.iter().cloned());
        shared.moved.insert(*at, (place.clone(), path.collect()));
        places.insert(below, place);
    }
    for (below, text) in &keep.texts {
        texts.insert(keep.files[below], text.replace(HOLE, &new));
    }
    for tree in group {
        let own = &all[&tree.root];
        for (below, at) in &tree.files {
            (shared.instead).insert(all[at].out.to_path_buf(), places[below].clone());
            if tree.root != keep.root {
                shared.gone.insert(*at);
                texts.remove(at);
            }
        }
        let path = module(own);
        for (at, one) in all.iter().filter(|(_, one)| one.test == own.test) {
            let Some(text) = texts
                .get_mut(at)
                .filter(|_| !tree.files.values().any(|file| file == at))
            else {
                continue;
            };
            if !one.path.is_empty() {
                *text = renamed(text, &path, &new);
                continue;
            }
            // What is before the first item stays as it is, so its place stays right.
            let (head, rest) = text.split_at(facts[at].first);
            let last = &own.path[0];
            let line = if last == name {
                format!("use {new};\n")
            } else {
                format!("use {new} as {last};\n")
            };
            *text = format!("{head}{line}{}", renamed(rest, &path, &new));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{holds, renamed, Facts};

    #[test]
    fn a_path_is_renamed_only_as_a_whole() {
        let new = renamed(
            "crate::a::common::x crate::a::commons crate::a::common",
            "crate::a::common",
            "crate::c",
        );
        assert_eq!(new, "crate::c::x crate::a::commons crate::c");
    }

    #[test]
    fn items_start_after_the_file_s_own_attributes() {
        let first = |text: &str| text[Facts::of(text).expect("parses").first..].to_string();
        let text = "//! a\n\n#![allow(\n    dead_code, // [0]]\n)]\n/* b */ use c;\n";
        assert_eq!(first(text), "use c;\n");
        assert_eq!(first("/// a\nfn b() {}"), "/// a\nfn b() {}");
        assert_eq!(first("// a\n"), "");
    }

    #[test]
    fn a_static_is_no_lifetime() {
        assert!(holds("static A: i32 = 1") && holds("f(1)\nstatic mut A: i32 = 1"));
        assert!(!holds(
            "fn f(a: &'static str) {}\nlet is_static = statics()"
        ));
    }

    #[test]
    fn supers_are_counted_in_groups_and_macros() {
        let supers = |text: &str| Facts::of(text).expect("parses").supers;
        assert_eq!(supers("use super::{a, super::b};"), 2);
        assert_eq!(supers("fn f() { super::super::super::g() }"), 3);
        assert_eq!(supers("pub(super) fn f() {}"), 1);
        assert_eq!(supers("fn f() { superb::x() }"), 0);
        assert!(supers("fn f() { p!(super::x) }") > 9);
    }
}
