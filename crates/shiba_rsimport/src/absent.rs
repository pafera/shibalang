//! R31: a function that only tests use, and that needs a crate with no form here, panics with
//! that crate's name, so that the other tests can run.

use std::collections::BTreeMap;
use std::ops::Range;

use quote::ToTokens;
use syn::visit::{self, Visit};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, Rewritten};
use crate::{deps, shown};

const RULE: &str = "R31 crates of tests";

pub fn rewrite(
    _text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut tests = Tests {
        crates,
        local: BTreeMap::new(),
        inside: false,
        edits,
        out,
    };
    for leaf in names::uses(file).iter().flat_map(|item| &item.leaves) {
        if let Some(package) = leaf.path.first().and_then(|head| tests.absent(head)) {
            tests.local.insert(leaf.local().to_string(), package);
        }
    }
    tests.visit_file(file);
}

struct Tests<'a> {
    crates: &'a Crate,
    /// What the file's `use`s bring in from such a crate, and its Cargo package.
    local: BTreeMap<String, String>,
    /// Whether the item is there for tests only.
    inside: bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// `#[cfg(test)]`, `#[test]` and `#[tokio::test]`.
pub fn tested(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|one| {
        let path = one.path();
        path.segments
            .last()
            .is_some_and(|last| last.ident == "test")
            || path.is_ident("cfg")
                && one
                    .parse_args::<syn::Path>()
                    .is_ok_and(|path| path.is_ident("test"))
    })
}

impl Tests<'_> {
    /// The Cargo package of a crate that nothing here stands in for.
    fn absent(&self, head: &str) -> Option<String> {
        let package = self.crates.package(head)?;
        let known = self.crates.standing.contains(package) || deps::table().contains_key(package);
        (!known).then(|| package.to_string())
    }

    fn needs(&self, code: &impl ToTokens) -> Option<String> {
        let none: [Range<usize>; 0] = [];
        (names::paths(code.to_token_stream(), &none).iter()).find_map(|path| {
            let (head, _) = path.parts.first()?;
            let local = self.local.get(head).cloned();
            local.or_else(|| self.absent(head).filter(|_| path.parts.len() > 1))
        })
    }

    fn function(&mut self, signature: &syn::Signature, block: &syn::Block) {
        // A body that only panics has no type for an `impl Trait`.
        let open = signature
            .output
            .to_token_stream()
            .to_string()
            .contains("impl");
        if open || self.needs(signature).is_some() {
            return;
        }
        let Some(package) = self.needs(block) else {
            return;
        };
        let text = format!("this needs the Rust crate {package}");
        self.edits
            .replace(range(block), format!("{{\n    panic!(\"{text}\")\n}}"));
        count(&mut self.out.counts, RULE, 1);
        self.out.findings.push((
            signature.ident.span().start().line,
            format!(
                "`{}` is only for tests and needs `{}`: it panics here",
                signature.ident,
                shown(&package)
            ),
        ));
    }

    fn within(&mut self, attributes: &[syn::Attribute], walk: impl FnOnce(&mut Self)) {
        let outer = self.inside;
        self.inside |= tested(attributes);
        walk(self);
        self.inside = outer;
    }
}

impl<'ast> Visit<'ast> for Tests<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.within(&item.attrs, |on| visit::visit_item_mod(on, item));
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.within(&item.attrs, |on| visit::visit_item_impl(on, item));
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut leaves = Vec::new();
        names::flatten(&item.tree, &mut Vec::new(), &mut leaves);
        let all = (leaves.iter())
            .all(|leaf| (leaf.path.first()).is_some_and(|head| self.absent(head).is_some()));
        self.within(&item.attrs, |on| {
            if on.inside && all && !leaves.is_empty() {
                on.edits.replace(range(item), "");
                count(&mut on.out.counts, RULE, 1);
            }
        });
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.within(&item.attrs, |on| {
            if on.inside {
                on.function(&item.sig, &item.block);
            }
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.within(&item.attrs, |on| {
            if on.inside {
                on.function(&item.sig, &item.block);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    #[test]
    fn a_test_that_needs_a_crate_panics() {
        let mut crates = Crate::default();
        crates.crates.insert("odd".into(), "odd-crate".into());
        crates.crates.insert("tempfile".into(), "tempfile".into());
        crates.standing.insert("tempfile".into());
        let text = "fn a() { odd::b(); }\n#[cfg(test)]\nfn c() -> u8 { odd::b() }\n#[cfg(test)]\nmod t {\n    \
                    use odd::d;\n    #[test]\n    fn e() { d(); }\n    #[test]\n    fn f() { tempfile::tempdir(); }\n}\n";
        let new = crate::rules::rewrite(text, &crates).unwrap().unwrap();
        assert!(new.text.starts_with("fn a() { odd::b(); }\n"));
        assert!(new.text.contains("fn f() { tempfile::tempdir(); }"));
        assert!(!new.text.contains("use odd::d"), "{}", new.text);
        assert_eq!(
            new.text
                .matches("this needs the Rust crate odd-crate")
                .count(),
            2
        );
        assert_eq!(new.findings.len(), 2, "{:?}", new.findings);
    }
}
