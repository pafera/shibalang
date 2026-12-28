//! Where a file names an item of one outside crate, macros' arguments included.

use std::collections::BTreeMap;

use proc_macro2::{Group, TokenStream, TokenTree};

use crate::names::{self, Crate};

pub struct Found {
    /// Where the path starts, and where its last name ends.
    pub start: usize,
    pub end: usize,
    /// The crate's name here.
    pub head: String,
    pub name: String,
    /// What a macro is given.
    pub given: Option<Group>,
    /// The `mod name { .. }`s of the file around it.
    pub within: Vec<String>,
}

/// Each `head::name`, and each macro a `use` brings in.
pub fn of(text: &str, file: &syn::File, crates: &Crate, package: &str) -> Vec<Found> {
    of_these(text, file, crates, package, &[])
}

/// [`of`], where a `use package::*` or `#[macro_use]` brings in `macros`.
pub fn of_these(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    package: &str,
    macros: &[&str],
) -> Vec<Found> {
    of_local(text, file, crates, package, macros, &[])
}

/// [`of_these`], where `far` are macros that come by a `use` of the project, and what the crate
/// is called.
pub fn of_local(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    package: &str,
    macros: &[&str],
    far: &[(String, String)],
) -> Vec<Found> {
    let Ok(tokens) = text.parse::<TokenStream>() else {
        return Vec::new();
    };
    let mut local = BTreeMap::new();
    for leaf in names::uses(file).iter().flat_map(|item| &item.leaves) {
        if let ([head, name], false) = (leaf.path.as_slice(), leaf.glob) {
            if crates.package(head) == Some(package) {
                local.insert(leaf.local().to_string(), (head.clone(), name.clone()));
            }
        }
    }
    for head in names::starred(file, crates, package) {
        for name in macros.iter().filter(|name| !defines(file, name)) {
            (local.entry((*name).to_string())).or_insert((head.clone(), (*name).to_string()));
        }
    }
    for (name, head) in far.iter().filter(|(name, _)| !defines(file, name)) {
        (local.entry(name.clone())).or_insert((head.clone(), name.clone()));
    }
    let mut calls = Calls {
        crates,
        package,
        local,
        within: Vec::new(),
        found: Vec::new(),
    };
    calls.tokens(tokens);
    calls.found
}

/// Whether `file` has a `macro_rules!` of that name, which goes over a `use package::*`.
fn defines(file: &syn::File, name: &str) -> bool {
    struct Defined<'n>(&'n str, bool);
    impl<'ast> syn::visit::Visit<'ast> for Defined<'_> {
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            self.1 |= item.ident.as_ref().is_some_and(|name| name == self.0);
        }
    }
    let mut defined = Defined(name, false);
    syn::visit::Visit::visit_file(&mut defined, file);
    defined.1
}

struct Calls<'a> {
    crates: &'a Crate,
    package: &'a str,
    local: BTreeMap<String, (String, String)>,
    within: Vec<String>,
    found: Vec<Found>,
}

impl Calls<'_> {
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mark = |at: Option<usize>, ch: char| {
            at.and_then(|at| tokens.get(at)).is_some_and(
                |token| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ch),
            )
        };
        let word = |at: Option<usize>| match at.and_then(|at| tokens.get(at)) {
            Some(TokenTree::Ident(name)) => Some(name.to_string()),
            _ => None,
        };
        for (at, token) in tokens.iter().enumerate() {
            let name = match token {
                TokenTree::Group(group) => {
                    // The body of a `macro_rules!` is a pattern.
                    if word(at.checked_sub(3)).as_deref() == Some("macro_rules") {
                        continue;
                    }
                    let module = word(at.checked_sub(1))
                        .filter(|_| word(at.checked_sub(2)).as_deref() == Some("mod"));
                    let inside = module.is_some();
                    self.within.extend(module);
                    self.tokens(group.stream());
                    if inside {
                        self.within.pop();
                    }
                    continue;
                }
                TokenTree::Ident(name) => name.to_string(),
                _ => continue,
            };
            let before = at.checked_sub(1);
            let called = mark(Some(at + 1), '!');
            let place = token.span().byte_range();
            let (start, head, name) = if mark(before, ':') {
                let from = at.checked_sub(3);
                let Some(head) = word(from).filter(|_| !mark(at.checked_sub(4), ':')) else {
                    continue;
                };
                if self.crates.package(&head) != Some(self.package) {
                    continue;
                }
                (tokens[at - 3].span().byte_range().start, head, name)
            } else {
                match self.local.get(&name) {
                    Some((head, name)) if called && !mark(before, '.') => {
                        (place.start, head.clone(), name.clone())
                    }
                    _ => continue,
                }
            };
            let given = match tokens.get(at + 2) {
                Some(TokenTree::Group(group)) if called => Some(group.clone()),
                _ => None,
            };
            self.found.push(Found {
                start,
                end: place.end,
                head,
                name,
                given,
                within: self.within.clone(),
            });
        }
    }
}
