//! R29: `std::thread::Scope<'scope, 'env>` as `Scope<'env>`: shiba's has one lifetime.

use syn::visit::{self, Visit};
use syn::GenericArgument;

use crate::edits::Edits;
use crate::names;
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R29 thread::Scope";

pub fn rewrite(_text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let leaves: Vec<(String, Vec<String>)> = (names::uses(file).iter())
        .flat_map(|item| &item.leaves)
        .map(|leaf| (leaf.local().to_string(), leaf.path.clone()))
        .collect();
    Scopes { leaves, edits, out }.visit_file(file);
}

struct Scopes<'a> {
    /// What `use` brings in, and from where.
    leaves: Vec<(String, Vec<String>)>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Scopes<'_> {
    /// Whether `path` leads to std's `Scope`.
    fn is_scope(&self, path: &syn::Path) -> bool {
        let mut parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        if path.leading_colon.is_none() {
            let head = self.leaves.iter().find(|(local, _)| *local == parts[0]);
            if let Some((_, from)) = head {
                parts.splice(..1, from.iter().cloned());
            }
        }
        parts == ["std", "thread", "Scope"]
    }
}

impl<'ast> Visit<'ast> for Scopes<'_> {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        if let Some(syn::PathArguments::AngleBracketed(given)) =
            path.segments.last().map(|last| &last.arguments)
        {
            let given: Vec<_> = given.args.iter().collect();
            if let [first @ GenericArgument::Lifetime(_), env @ GenericArgument::Lifetime(_)] =
                given.as_slice()
            {
                if self.is_scope(path) {
                    self.edits.replace(range(first).start..range(env).start, "");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
        }
        visit::visit_path(self, path);
    }
}

#[cfg(test)]
mod tests {
    use crate::edits::Edits;
    use crate::rules::Rewritten;

    fn new(text: &str) -> String {
        let file = syn::parse_file(text).expect("Rust");
        let (mut edits, mut out) = (Edits::default(), Rewritten::default());
        super::rewrite(text, &file, &mut edits, &mut out);
        edits.apply(text).expect("edits")
    }

    #[test]
    fn a_scope_has_one_lifetime() {
        for (old, wanted) in [
            (
                "use std::thread;\nfn f<'s, 'e>(s: &'s thread::Scope<'s, 'e>, t: &'e str) {}",
                "use std::thread;\nfn f<'s, 'e>(s: &'s thread::Scope<'e>, t: &'e str) {}",
            ),
            (
                "use std::thread::{Scope as S, ScopedJoinHandle};\nfn f<'s>(s: &'s S<'s, '_>) -> ScopedJoinHandle<'s, u8> {}",
                "use std::thread::{Scope as S, ScopedJoinHandle};\nfn f<'s>(s: &'s S<'_>) -> ScopedJoinHandle<'s, u8> {}",
            ),
            (
                "fn f(s: &std::thread::Scope<'_, '_>) {}",
                "fn f(s: &std::thread::Scope<'_>) {}",
            ),
        ] {
            assert_eq!(new(old), wanted);
        }
        let own = "struct Scope<'a, 'b>(&'a u8, &'b u8);\nfn f(s: Scope<'_, '_>) {}";
        assert_eq!(new(own), own);
    }
}
