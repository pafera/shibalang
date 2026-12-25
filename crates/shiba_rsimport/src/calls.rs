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
    led(text, file, crates, package, None)
}

/// The crate's name of the macro that a path leads to, by way of the project's own imports.
/// The path comes with the `mod`s of the file around it.
pub type Lead<'a> = dyn Fn(&[String], &[String]) -> Option<String> + 'a;

/// The same, with the macros `lead` knows.
pub fn led(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    package: &str,
    lead: Option<&Lead<'_>>,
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
    // Also where a module of the project has the crate's name.
    let head = (crates.crates.iter()).find(|(_, of)| *of == package);
    let head = head.map(|(head, _)| head);
    let mut calls = Calls {
        crates,
        package,
        local,
        lead: head.zip(lead),
        within: Vec::new(),
        found: Vec::new(),
    };
    calls.tokens(tokens);
    calls.found
}

struct Calls<'a> {
    crates: &'a Crate,
    package: &'a str,
    local: BTreeMap<String, (String, String)>,
    /// With the name of the crate.
    lead: Option<(&'a String, &'a Lead<'a>)>,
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
            // Not the `:` of `field: name!(..)`.
            let path = |at: usize| {
                let second = at.checked_sub(1);
                mark(second, ':') && mark(at.checked_sub(2), ':')
            };
            let led = || {
                let (head, lead) = self.lead.filter(|_| called && !mark(before, '.'))?;
                let mut first = at;
                let mut names = vec![name.clone()];
                while path(first) {
                    names.push(word(first.checked_sub(3))?);
                    first -= 3;
                }
                names.reverse();
                let start = tokens[first].span().byte_range().start;
                Some((start, head.clone(), lead(&names, &self.within)?))
            };
            let (start, head, name) = if let Some(led) = led() {
                led
            } else if path(at) {
                let Some(head) = word(at.checked_sub(3)) else {
                    continue;
                };
                if self.crates.package(&head) != Some(self.package) {
                    continue;
                }
                let mut start = tokens[at - 3].span().byte_range().start;
                if path(at - 3) {
                    // `::head::name`, but not `other::head::name`.
                    let global = tokens[at - 5].span().byte_range().start;
                    let joined = (at.checked_sub(6)).is_some_and(|at| {
                        matches!(tokens[at], TokenTree::Ident(_))
                            && tokens[at].span().byte_range().end == global
                    });
                    if joined {
                        continue;
                    }
                    start = global;
                }
                (start, head, name)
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
