//! Where a `macro_rules!` of the project can be called. Rust reads a crate
//! from its root down, and a macro is known from its definition to the end of
//! the module around it, also in the modules declared there.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::visit::Visit;

use crate::expand::{whole, Definitions};
use crate::rules::range;
use crate::tree;

/// A macro that is known somewhere in a file.
#[derive(Debug, Clone)]
pub struct Seen {
    pub name: String,
    /// Its file, and where its definition starts there.
    pub defined: (PathBuf, usize),
    /// Where it is known: after `from`, inside `within`.
    pub from: usize,
    pub within: Range<usize>,
    /// Whether a `cfg` can leave it out.
    pub cfg: bool,
}

/// What a `use` item names.
#[derive(Debug)]
pub struct Used {
    pub root: String,
    /// The last part of the path, `*` for a glob, and the name it gets.
    pub last: String,
    pub name: String,
}

#[derive(Default)]
pub struct Scopes {
    /// Per file, for each time a crate has it: the crate, and the macros in the order Rust reads
    /// them.
    pub seen: HashMap<PathBuf, Vec<(usize, Vec<Seen>)>>,
    /// Per crate, its root, and the crates whose macros it takes with `#[macro_use]`.
    pub roots: Vec<(PathBuf, Vec<String>)>,
    /// The crates, by number, that a file is in.
    pub crates: HashMap<PathBuf, Vec<usize>>,
    pub uses: HashMap<PathBuf, Vec<Used>>,
    /// The names of all modules, and of the functions, types and values.
    pub modules: HashSet<String>,
    pub items: HashSet<String>,
}

/// How often a file may be in the module tree of one crate.
const OFTEN: usize = 64;

pub type Texts<'a> = HashMap<&'a Path, &'a str>;

/// What of a file matters here. Reading another file ends its spans.
enum Node {
    Macro(Seen),
    Module {
        name: String,
        paths: Vec<String>,
        /// Whether it may be in none of `paths`.
        plain: bool,
        /// The braces, and what is in them.
        inline: Option<(Range<usize>, Vec<Node>)>,
        macro_use: bool,
        cfg: bool,
        end: usize,
    },
}

fn nodes(file: &Path, items: &[syn::Item]) -> Vec<Node> {
    let node = |item: &syn::Item| match item {
        syn::Item::Macro(item) if item.mac.path.is_ident("macro_rules") => {
            Some(Node::Macro(seen(file, item, 0..usize::MAX)?))
        }
        syn::Item::Mod(item) => Some(Node::Module {
            name: item.ident.to_string().trim_start_matches("r#").to_string(),
            paths: item.attrs.iter().filter_map(path_of).collect(),
            plain: !item.attrs.iter().any(|a| a.path().is_ident("path")),
            inline: (item.content.as_ref())
                .map(|(brace, inner)| (brace.span.join().byte_range(), nodes(file, inner))),
            macro_use: item.attrs.iter().any(|a| a.path().is_ident("macro_use")),
            cfg: has_cfg(&item.attrs),
            end: range(item).end,
        }),
        _ => None,
    };
    items.iter().filter_map(node).collect()
}

fn seen(file: &Path, item: &syn::ItemMacro, within: Range<usize>) -> Option<Seen> {
    let at = whole(item);
    Some(Seen {
        name: item.ident.as_ref()?.to_string(),
        defined: (file.to_path_buf(), at.start),
        from: at.end,
        within,
        cfg: has_cfg(&item.attrs),
    })
}

/// The file that `#[path = ".."]` names, or `#[cfg_attr(.., path = "..")]`.
fn path_of(attribute: &syn::Attribute) -> Option<String> {
    let named = |meta: &syn::Meta| {
        let syn::Meta::NameValue(meta) = meta else {
            return None;
        };
        match &meta.value {
            syn::Expr::Lit(value) if meta.path.is_ident("path") => match &value.lit {
                syn::Lit::Str(path) => Some(path.value()),
                _ => None,
            },
            _ => None,
        }
    };
    if attribute.path().is_ident("cfg_attr") {
        let metas = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
        let metas = attribute.parse_args_with(metas).ok()?;
        return metas.iter().skip(1).find_map(named);
    }
    named(&attribute.meta)
}

/// `path` without `.` and `..`, as the texts are named.
fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out
}

/// The crates whose macros every file of this one has.
fn externs(text: &str) -> Vec<String> {
    let Ok(parsed) = tree::parse(text, syn::parse_file) else {
        return Vec::new();
    };
    let of = |item: &syn::Item| match item {
        syn::Item::ExternCrate(item)
            if item.attrs.iter().any(|a| a.path().is_ident("macro_use")) =>
        {
            Some(item.ident.to_string())
        }
        _ => None,
    };
    parsed.items.iter().filter_map(of).collect()
}

impl Scopes {
    /// Read the crate with this root. Its number.
    pub fn walk(&mut self, root: &Path, texts: &Texts<'_>) -> usize {
        let number = self.roots.len();
        let externs = texts.get(root).map_or_else(Vec::new, |text| externs(text));
        self.roots.push((root.to_path_buf(), externs));
        let dir = root.parent().unwrap_or(Path::new("")).to_path_buf();
        self.file(number, root, &dir, texts, &mut Vec::new(), &mut Vec::new());
        number
    }

    fn file(
        &mut self,
        number: usize,
        file: &Path,
        dir: &Path,
        texts: &Texts<'_>,
        known: &mut Vec<Seen>,
        above: &mut Vec<PathBuf>,
    ) {
        let Some(text) = texts.get(file) else { return };
        if above.iter().any(|one| one == file) {
            return;
        }
        let crates = self.crates.entry(file.to_path_buf()).or_default();
        let first = crates.is_empty();
        if !crates.contains(&number) {
            crates.push(number);
        }
        let views = self.seen.entry(file.to_path_buf()).or_default();
        let times = views.iter().filter(|(one, _)| *one == number).count();
        if times >= OFTEN {
            // What it has here is not known.
            if times == OFTEN {
                views.push((number, Vec::new()));
            }
            return;
        }
        let Ok(parsed) = tree::parse(text, syn::parse_file) else {
            return;
        };
        let all = 0..usize::MAX;
        let entry = known.iter().map(|one| Seen {
            from: 0,
            within: all.clone(),
            ..one.clone()
        });
        let mut there: Vec<Seen> = entry.collect();
        let nodes = nodes(file, &parsed.items);
        let mut inner = Definitions::default();
        inner.visit_file(&parsed);
        let inner: Vec<Seen> = (inner.found.into_iter())
            .filter_map(|(item, scope)| seen(file, item, scope?))
            .collect();
        if first {
            self.names(file, &parsed);
        }
        above.push(file.to_path_buf());
        let mut read = Read {
            scopes: self,
            number,
            file,
            texts,
            seen: &mut there,
            above,
        };
        read.nodes(&nodes, dir, false, &all, known);
        above.pop();
        there.extend(inner);
        let views = self.seen.entry(file.to_path_buf()).or_default();
        views.push((number, there));
    }

    fn names(&mut self, file: &Path, parsed: &syn::File) {
        struct All<'a>(&'a mut Scopes, Vec<Used>);
        impl<'ast> Visit<'ast> for All<'_> {
            fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
                used(None, &item.tree, &mut self.1);
            }
            fn visit_item(&mut self, item: &'ast syn::Item) {
                let name = match item {
                    syn::Item::Fn(item) => &item.sig.ident,
                    syn::Item::Struct(item) => &item.ident,
                    syn::Item::Enum(item) => &item.ident,
                    syn::Item::Trait(item) => &item.ident,
                    syn::Item::Type(item) => &item.ident,
                    syn::Item::Const(item) => &item.ident,
                    syn::Item::Static(item) => &item.ident,
                    syn::Item::Mod(item) => {
                        self.0.modules.insert(item.ident.to_string());
                        &item.ident
                    }
                    _ => return syn::visit::visit_item(self, item),
                };
                self.0.items.insert(name.to_string());
                syn::visit::visit_item(self, item);
            }
        }
        let mut all = All(self, Vec::new());
        all.visit_file(parsed);
        let uses = all.1;
        self.uses.insert(file.to_path_buf(), uses);
    }

    /// Whether two files are in one crate; unknown ones are.
    pub fn together(&self, a: &Path, b: &Path) -> bool {
        match (self.crates.get(a), self.crates.get(b)) {
            (Some(a), Some(b)) => a.iter().any(|one| b.contains(one)),
            _ => true,
        }
    }
}

/// All that a `use` item names.
pub fn used(root: Option<&str>, tree: &syn::UseTree, out: &mut Vec<Used>) {
    let mut put = |last: String, name: String| {
        out.push(Used {
            root: root.unwrap_or_default().to_string(),
            last,
            name,
        });
    };
    match tree {
        syn::UseTree::Path(path) => {
            let first = path.ident.to_string();
            used(root.or(Some(&first)), &path.tree, out);
        }
        syn::UseTree::Name(name) => put(name.ident.to_string(), name.ident.to_string()),
        syn::UseTree::Rename(name) => put(name.ident.to_string(), name.rename.to_string()),
        syn::UseTree::Glob(_) => put("*".into(), "*".into()),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                used(root, item, out);
            }
        }
    }
}

fn has_cfg(attributes: &[syn::Attribute]) -> bool {
    (attributes.iter()).any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
}

struct Read<'a, 't> {
    scopes: &'a mut Scopes,
    number: usize,
    file: &'a Path,
    texts: &'a Texts<'t>,
    seen: &'a mut Vec<Seen>,
    /// The files around this one.
    above: &'a mut Vec<PathBuf>,
}

impl Read<'_, '_> {
    /// `inside` tells whether they are in a module of this file.
    fn nodes(
        &mut self,
        nodes: &[Node],
        dir: &Path,
        inside: bool,
        within: &Range<usize>,
        known: &mut Vec<Seen>,
    ) {
        for node in nodes {
            match node {
                Node::Macro(one) => {
                    let one = Seen {
                        within: within.clone(),
                        ..one.clone()
                    };
                    self.seen.push(one.clone());
                    known.push(one);
                }
                Node::Module {
                    name,
                    paths,
                    plain,
                    inline,
                    macro_use,
                    cfg,
                    end,
                } => {
                    let before = known.len();
                    // `#[path]` starts from the directory of the file, or of the module around.
                    let base = match self.file.parent() {
                        Some(parent) if !inside => parent,
                        _ => dir,
                    };
                    let mut cfg = *cfg;
                    if let Some((braces, inner)) = inline {
                        let dir = match paths.first() {
                            Some(path) => base.join(path),
                            None => dir.join(name),
                        };
                        self.nodes(inner, &dir, true, braces, known);
                    } else {
                        let files = self.children(paths, *plain, base, dir, name);
                        cfg |= files.len() > 1;
                        let mut found = Vec::new();
                        for (file, dir) in files {
                            let (number, texts) = (self.number, self.texts);
                            (self.scopes).file(number, &file, &dir, texts, known, self.above);
                            found.extend(known.drain(before..));
                        }
                        known.extend(found);
                    }
                    if !macro_use {
                        known.truncate(before);
                        continue;
                    }
                    for one in &mut known[before..] {
                        one.cfg |= cfg;
                        self.seen.push(Seen {
                            from: *end,
                            within: within.clone(),
                            ..one.clone()
                        });
                    }
                }
            }
        }
    }

    /// The files `mod name;` may be, and where each looks for its own.
    fn children(
        &self,
        paths: &[String],
        may_be_plain: bool,
        base: &Path,
        dir: &Path,
        name: &str,
    ) -> Vec<(PathBuf, PathBuf)> {
        let mut files: Vec<(PathBuf, PathBuf)> = (paths.iter())
            .map(|path| plain(&base.join(path)))
            .filter_map(|file| Some((file.clone(), file.parent()?.to_path_buf())))
            .collect();
        let own = dir.join(name);
        if may_be_plain {
            files.extend(
                [dir.join(format!("{name}.rs")), own.join("mod.rs")]
                    .map(|file| plain(&file))
                    .into_iter()
                    .find(|file| self.texts.contains_key(file.as_path()))
                    .map(|file| (file, own)),
            );
        }
        files
    }
}
