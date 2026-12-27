//! Where a `macro_rules!` of the project can be called. Rust reads a crate
//! from its root down, and a macro is known from its definition to the end of
//! the module around it, also in the modules declared there.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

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
    /// Per file, for each crate it is in, in the order Rust reads them.
    pub seen: HashMap<PathBuf, Vec<Vec<Seen>>>,
    /// The crates, by number, that a file is in.
    pub crates: HashMap<PathBuf, Vec<usize>>,
    pub uses: HashMap<PathBuf, Vec<Used>>,
    /// The names of all modules, and of the functions, types and values.
    pub modules: HashSet<String>,
    pub items: HashSet<String>,
    count: usize,
}

pub type Texts<'a> = HashMap<&'a Path, &'a str>;

/// What of a file matters here. Reading another file ends its spans.
enum Node {
    Macro(Seen),
    Module {
        name: String,
        path: Option<String>,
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
            path: item.attrs.iter().find_map(path_of),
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

/// The file that `#[path = ".."]` names.
fn path_of(attribute: &syn::Attribute) -> Option<String> {
    let syn::Meta::NameValue(meta) = &attribute.meta else {
        return None;
    };
    match &meta.value {
        syn::Expr::Lit(value) if meta.path.is_ident("path") => match &value.lit {
            syn::Lit::Str(path) => Some(path.value()),
            _ => None,
        },
        _ => None,
    }
}

impl Scopes {
    /// Read the crate with this root.
    pub fn walk(&mut self, root: &Path, texts: &Texts<'_>) {
        let number = self.count;
        self.count += 1;
        let dir = root.parent().unwrap_or(Path::new("")).to_path_buf();
        self.file(number, root, &dir, texts, &mut Vec::new());
    }

    fn file(
        &mut self,
        number: usize,
        file: &Path,
        dir: &Path,
        texts: &Texts<'_>,
        known: &mut Vec<Seen>,
    ) {
        let Some(text) = texts.get(file) else { return };
        let crates = self.crates.entry(file.to_path_buf()).or_default();
        if crates.contains(&number) {
            return;
        }
        crates.push(number);
        let first = crates.len() == 1;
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
        let mut read = Read {
            scopes: self,
            number,
            file,
            texts,
            seen: &mut there,
        };
        read.nodes(&nodes, dir, &all, known);
        there.extend(inner);
        self.seen.entry(file.to_path_buf()).or_default().push(there);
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
}

impl Read<'_, '_> {
    fn nodes(&mut self, nodes: &[Node], dir: &Path, within: &Range<usize>, known: &mut Vec<Seen>) {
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
                    path,
                    inline,
                    macro_use,
                    cfg,
                    end,
                } => {
                    let before = known.len();
                    if let Some((inside, inner)) = inline {
                        self.nodes(inner, &dir.join(name), inside, known);
                    } else if let Some((file, dir)) = self.child(path.as_deref(), dir, name) {
                        let texts = self.texts;
                        self.scopes.file(self.number, &file, &dir, texts, known);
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

    /// The file of `mod name;`, and where that looks for its own.
    fn child(&self, path: Option<&str>, dir: &Path, name: &str) -> Option<(PathBuf, PathBuf)> {
        if let Some(path) = path {
            let file = self.file.parent()?.join(path);
            let dir = file.parent()?.to_path_buf();
            return Some((file, dir));
        }
        let own = dir.join(name);
        [dir.join(format!("{name}.rs")), own.join("mod.rs")]
            .into_iter()
            .find(|file| self.texts.contains_key(file.as_path()))
            .map(|file| (file, own))
    }
}
