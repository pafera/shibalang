//! What a file's `use tokio::..` names mean, and where another item or variable of the same
//! name makes that unsure.

use std::collections::BTreeMap;
use std::ops::Range;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::{self, Visit};

use crate::names::{flatten, Crate, Leaf};
use crate::rules::range;

/// Rust's name spaces.
pub const VALUE: u8 = 1;
pub const TYPE: u8 = 2;
pub const MACRO: u8 = 4;
const ALL: u8 = VALUE | TYPE | MACRO;

#[derive(Debug, PartialEq, Eq)]
pub enum Whose<'a> {
    /// The name's last part in tokio.
    Tokio(&'a str),
    /// The file has another of that name.
    Unsure,
    Other,
}

pub struct Bound<'a> {
    crates: &'a Crate,
    /// Each `use` of tokio's: the name here, the one there and where it holds.
    tokio: Vec<(String, String, Range<usize>)>,
    others: BTreeMap<String, u8>,
    /// Where a `use path::*` holds that may bring in anything.
    globs: Vec<Range<usize>>,
    /// The blocks and modules around, and whether each is a module.
    scopes: Vec<(Range<usize>, bool)>,
}

impl<'a> Bound<'a> {
    pub fn new(file: &syn::File, crates: &'a Crate) -> Bound<'a> {
        let mut bound = Bound {
            crates,
            tokio: Vec::new(),
            others: BTreeMap::new(),
            globs: Vec::new(),
            scopes: vec![(0..usize::MAX, false)],
        };
        bound.visit_file(file);
        bound
    }

    /// What `name` is at the place `at`.
    pub fn whose(&self, name: &str, space: u8, at: usize) -> Whose<'_> {
        let here =
            (self.tokio.iter()).filter(|(local, _, held)| local == name && held.contains(&at));
        let Some((_, there, held)) = here.min_by_key(|(_, _, held)| held.len()) else {
            return Whose::Other;
        };
        let two = self
            .tokio
            .iter()
            .any(|(local, last, _)| local == name && last != there);
        let glob = |glob: &Range<usize>| glob.contains(&at) && glob.len() < held.len();
        if two || self.is_other(name, space) || self.globs.iter().any(glob) {
            Whose::Unsure
        } else {
            Whose::Tokio(there)
        }
    }

    /// Whether something that is not tokio's has that name somewhere in the file.
    pub fn is_other(&self, name: &str, space: u8) -> bool {
        self.others
            .get(name)
            .is_some_and(|spaces| spaces & space != 0)
    }

    fn other(&mut self, name: impl ToString, spaces: u8) {
        *self.others.entry(name.to_string()).or_default() |= spaces;
    }

    fn leaf(&mut self, leaf: &Leaf) {
        let (scope, module) = self
            .scopes
            .last()
            .cloned()
            .unwrap_or((0..usize::MAX, false));
        let tokio = leaf.path.first().and_then(|head| self.crates.package(head)) == Some("tokio");
        if leaf.glob {
            let outer = module && leaf.path.len() == 1 && leaf.path[0] == "super";
            if !tokio && !outer {
                self.globs.push(scope);
            }
        } else if let Some(last) = leaf.path.last().filter(|_| tokio) {
            self.tokio
                .push((leaf.local().to_string(), last.clone(), scope));
        } else {
            self.other(leaf.local(), ALL);
        }
    }

    fn within(&mut self, scope: Range<usize>, module: bool, inside: impl FnOnce(&mut Self)) {
        self.scopes.push((scope, module));
        inside(self);
        self.scopes.pop();
    }

    /// What a macro is given, or makes, as far as it shows.
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mark = |at: usize, wanted: &str| match tokens.get(at) {
            Some(TokenTree::Punct(mark)) => wanted.contains(mark.as_char()),
            _ => false,
        };
        let word = |at: usize, word: &str| matches!(tokens.get(at), Some(TokenTree::Ident(it)) if it == word);
        // Up to where a `use` was read, and whether one that does not parse goes on.
        let (mut read, mut used) = (0, false);
        for (at, token) in tokens.iter().enumerate() {
            if at < read {
                continue;
            }
            used &= !mark(at, ";");
            if !used && word(at, "use") {
                let end = (at..tokens.len()).find(|at| mark(*at, ";"));
                let item = end.map(|end| tokens[at..=end].iter().cloned().collect());
                if let Some(Ok(item)) = item.map(syn::parse2::<syn::ItemUse>) {
                    self.visit_item_use(&item);
                    read = end.map_or(0, |end| end + 1);
                    continue;
                }
            }
            let name = match token {
                TokenTree::Group(group) if used => {
                    self.used(group.stream());
                    continue;
                }
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                    let place = group.span().byte_range();
                    let module = at > 1 && word(at - 2, "mod");
                    self.within(place, module, |bound| bound.tokens(group.stream()));
                    continue;
                }
                TokenTree::Group(group) => {
                    self.tokens(group.stream());
                    continue;
                }
                TokenTree::Ident(name) => name,
                _ => continue,
            };
            used |= name == "use";
            let before = match at.checked_sub(1).map(|at| &tokens[at]) {
                Some(TokenTree::Ident(before)) => before.to_string(),
                _ => String::new(),
            };
            let called = matches!(tokens.get(at + 1), Some(TokenTree::Group(group))
                if group.delimiter() == Delimiter::Parenthesis)
                || mark(at + 1, "!")
                || mark(at + 1, ":") && mark(at + 2, ":");
            let field = at > 0 && mark(at - 1, ".") && !(at > 1 && mark(at - 2, "."));
            match before.as_str() {
                _ if used => self.other(name, ALL),
                "struct" | "enum" | "union" | "trait" | "type" | "mod" | "as" => {
                    self.other(name, ALL);
                }
                "fn" | "let" | "mut" => self.other(name, VALUE),
                _ if !called && !field => self.other(name, VALUE),
                _ => {}
            }
        }
    }

    /// The names in the braces of a `use`.
    fn used(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Ident(name) => self.other(name, ALL),
                TokenTree::Group(group) => self.used(group.stream()),
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Bound<'_> {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut leaves = Vec::new();
        flatten(&item.tree, &mut Vec::new(), &mut leaves);
        for leaf in &leaves {
            self.leaf(leaf);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.other(&item.ident, TYPE);
        self.within(range(item), true, |bound| {
            visit::visit_item_mod(bound, item);
        });
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(range(block), false, |bound| {
            visit::visit_block(bound, block);
        });
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if let Some(name) = &item.ident {
            self.other(name, MACRO);
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.tokens(call.tokens.clone());
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.other(&name.ident, VALUE);
        visit::visit_pat_ident(self, name);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.other(&item.sig.ident, VALUE);
        visit::visit_item_fn(self, item);
    }

    fn visit_foreign_item_fn(&mut self, item: &'ast syn::ForeignItemFn) {
        self.other(&item.sig.ident, VALUE);
        visit::visit_foreign_item_fn(self, item);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.other(&item.ident, VALUE);
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.other(&item.ident, VALUE);
        visit::visit_item_static(self, item);
    }

    fn visit_const_param(&mut self, param: &'ast syn::ConstParam) {
        self.other(&param.ident, VALUE);
        visit::visit_const_param(self, param);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.other(&item.ident, VALUE | TYPE);
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.other(&item.ident, TYPE);
        visit::visit_item_enum(self, item);
    }

    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.other(&item.ident, TYPE);
        visit::visit_item_union(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.other(&item.ident, TYPE);
        visit::visit_item_trait(self, item);
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.other(&item.ident, TYPE);
        visit::visit_item_type(self, item);
    }

    fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
        self.other(&param.ident, TYPE);
        visit::visit_type_param(self, param);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        let name = item.ident.to_string();
        let local = item.rename.as_ref().map(|(_, name)| name.to_string());
        if self.crates.package(&name) != Some("tokio") {
            self.other(local.unwrap_or(name), ALL);
        }
    }
}
