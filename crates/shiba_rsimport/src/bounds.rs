//! R35: bounds without what shiba leaves out: `for<'a>`, `Unpin` and the
//! lifetime of `Deserialize`. An elided lifetime of a function type ties its
//! result to every argument, so what no longer fits is an error.

use std::collections::HashSet;
use std::ops::Range;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{GenericArgument, GenericParam, Token, TypeParamBound};

use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R35 bounds";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut bounds = Bounds {
        text,
        rows: crates.standing.contains("sqlx"),
        edits,
        done: 0,
    };
    bounds.visit_file(file);
    count(&mut out.counts, RULE, bounds.done);
}

struct Bounds<'a> {
    text: &'a str,
    /// Whether `rs_sqlx` is there, with traits for what borrows no row.
    rows: bool,
    edits: &'a mut Edits,
    done: usize,
}

type List = Punctuated<TypeParamBound, Token![+]>;

fn is_unpin(path: &syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|part| part.ident == "Unpin")
}

impl Bounds<'_> {
    /// Remove a range and the blanks after it.
    fn cut(&mut self, at: Range<usize>) {
        let rest = &self.text[at.end..];
        let blanks = rest.len() - rest.trim_start().len();
        self.edits.replace(at.start..at.end + blanks, "");
    }

    fn lifetimes(&mut self, of: &syn::BoundLifetimes, within: impl FnOnce(&mut Strip<'_, '_>)) {
        self.cut(range(of));
        let names = (of.lifetimes.iter())
            .filter_map(|param| match param {
                GenericParam::Lifetime(param) => Some(param.lifetime.ident.to_string()),
                _ => None,
            })
            .collect();
        within(&mut Strip {
            names,
            bounds: &mut Bounds {
                text: self.text,
                rows: self.rows,
                edits: self.edits,
                done: 0,
            },
        });
        self.done += 1;
    }

    fn list(&mut self, list: &List) {
        let gone = |bound: &TypeParamBound| matches!(bound, TypeParamBound::Trait(bound) if is_unpin(&bound.path));
        if !list.iter().any(gone) {
            return;
        }
        if list.iter().all(gone) {
            self.edits.replace(range(list), "Sized");
        } else {
            let kept: Vec<Range<usize>> = (list.iter())
                .filter(|bound| !gone(bound))
                .map(range)
                .collect();
            // Between two that stay there is one `+`.
            let whole = range(list);
            if whole.start < kept[0].start {
                self.edits.replace(whole.start..kept[0].start, "");
            }
            for pair in kept.windows(2) {
                let between = pair[0].end..pair[1].start;
                if self.text[between.clone()].contains("Unpin") {
                    self.edits.replace(between, " + ");
                }
            }
            let last = kept[kept.len() - 1].end;
            if last < whole.end {
                self.edits.replace(last..whole.end, "");
            }
        }
        self.done += 1;
    }
}

impl<'ast> Visit<'ast> for Bounds<'_> {
    fn visit_trait_bound(&mut self, bound: &'ast syn::TraitBound) {
        visit::visit_trait_bound(self, bound);
        if let Some(lifetimes) = &bound.lifetimes {
            let last = bound.path.segments.last();
            let last = last.filter(|last| last.ident == "FromRow" || last.ident == "Decode");
            if let Some(last) = last.filter(|_| self.rows) {
                self.cut(range(lifetimes));
                let new = format!("sqlx::{}Owned", last.ident);
                self.edits.replace(range(&bound.path), new);
                self.done += 1;
                return;
            }
            self.lifetimes(lifetimes, |strip| strip.visit_path(&bound.path));
        } else if let Some(last) = bound.path.segments.last() {
            let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
                return;
            };
            let lone = args.args.len() == 1;
            if let Some(GenericArgument::Lifetime(_)) = args.args.first().filter(|_| lone) {
                if last.ident == "Deserialize" {
                    self.edits.replace(range(args), "");
                    self.done += 1;
                }
            }
        }
    }

    fn visit_type_fn_ptr(&mut self, of: &'ast syn::TypeFnPtr) {
        visit::visit_type_fn_ptr(self, of);
        if let Some(lifetimes) = &of.lifetimes {
            self.lifetimes(lifetimes, |strip| visit::visit_type_fn_ptr(strip, of));
        }
    }

    fn visit_predicate_type(&mut self, of: &'ast syn::PredicateType) {
        visit::visit_predicate_type(self, of);
        if let Some(lifetimes) = &of.lifetimes {
            self.lifetimes(lifetimes, |strip| visit::visit_predicate_type(strip, of));
        }
        self.list(&of.bounds);
    }

    fn visit_type_param(&mut self, of: &'ast syn::TypeParam) {
        visit::visit_type_param(self, of);
        self.list(&of.bounds);
    }

    fn visit_type_impl_trait(&mut self, of: &'ast syn::TypeImplTrait) {
        visit::visit_type_impl_trait(self, of);
        self.list(&of.bounds);
    }

    fn visit_type_trait_object(&mut self, of: &'ast syn::TypeTraitObject) {
        visit::visit_type_trait_object(self, of);
        self.list(&of.bounds);
    }

    fn visit_item_trait(&mut self, of: &'ast syn::ItemTrait) {
        visit::visit_item_trait(self, of);
        let unpin = |bound: &TypeParamBound| matches!(bound, TypeParamBound::Trait(bound) if is_unpin(&bound.path));
        match &of.colon_token {
            // `Sized` would take its `dyn` away.
            Some(colon) if !of.supertraits.is_empty() && of.supertraits.iter().all(unpin) => {
                let at = range(colon).start..range(&of.supertraits).end;
                self.edits.replace(at, "");
                self.done += 1;
            }
            _ => self.list(&of.supertraits),
        }
    }

    fn visit_item_use(&mut self, of: &'ast syn::ItemUse) {
        let whole = &self.text[range(&of.tree)];
        if matches!(
            whole.trim_start_matches("::"),
            "std::marker::Unpin" | "core::marker::Unpin"
        ) {
            self.edits.replace(range(of), "");
            self.done += 1;
        }
    }

    fn visit_item_impl(&mut self, of: &'ast syn::ItemImpl) {
        match &of.trait_ {
            Some(implemented) if of.items.is_empty() && is_unpin(&implemented.0) => {
                self.edits.replace(range(of), "");
                self.done += 1;
            }
            _ => visit::visit_item_impl(self, of),
        }
    }
}

/// Takes the names of a `for<..>` out of what it is over.
struct Strip<'a, 'b> {
    names: HashSet<String>,
    bounds: &'a mut Bounds<'b>,
}

impl<'ast> Visit<'ast> for Strip<'_, '_> {
    /// `dyn T + 'a` in a result is tied to the arguments by `'_`.
    fn visit_type_param_bound(&mut self, of: &'ast TypeParamBound) {
        visit::visit_type_param_bound(self, of);
        if let TypeParamBound::Lifetime(lifetime) = of {
            if self.names.contains(&lifetime.ident.to_string()) {
                self.bounds.edits.replace(range(lifetime), "'_");
            }
        }
    }

    fn visit_type_reference(&mut self, of: &'ast syn::TypeReference) {
        visit::visit_type_reference(self, of);
        if let Some(lifetime) = &of.lifetime {
            if self.names.contains(&lifetime.ident.to_string()) {
                self.bounds.cut(range(lifetime));
            }
        }
    }

    fn visit_angle_bracketed_generic_arguments(
        &mut self,
        of: &'ast syn::AngleBracketedGenericArguments,
    ) {
        visit::visit_angle_bracketed_generic_arguments(self, of);
        let gone = |arg: &GenericArgument| {
            matches!(arg, GenericArgument::Lifetime(name)
                if self.names.contains(&name.ident.to_string()))
        };
        let count = of.args.iter().filter(|arg| gone(arg)).count();
        if count == 0 {
            return;
        }
        if count == of.args.len() {
            self.bounds.edits.replace(range(of), "");
            return;
        }
        let places: Vec<(Range<usize>, bool)> =
            of.args.iter().map(|arg| (range(arg), gone(arg))).collect();
        for (at, (place, gone)) in places.iter().enumerate() {
            if *gone {
                // Lifetimes come first, so one that stays follows.
                let end = places.get(at + 1).map_or(place.end, |next| next.0.start);
                self.bounds.edits.replace(place.start..end, "");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    #[test]
    fn a_row_that_is_not_borrowed_has_its_own_trait() {
        let mut crates = Crate::default();
        crates.standing.insert("sqlx".into());
        crates.crates.insert("sqlx".into(), "sqlx".into());
        let rust = "fn f<T: for<'r> FromRow<'r, PgRow> + Send>() {}\n";
        let made = crate::rules::rewrite(rust, &crates).unwrap().unwrap().text;
        assert_eq!(made, "fn f<T: sqlx::FromRowOwned + Send>() {}\n");
    }

    #[test]
    fn a_bound_loses_what_shiba_leaves_out() {
        for (rust, wanted) in [
            (
                "fn f<T>(t: T) where T: for<'r> Row<'r, Pg> + Unpin + Send {}\n",
                "fn f<T>(t: T) where T: Row<Pg> + Send {}\n",
            ),
            (
                "fn f<T: for<'de> Deserialize<'de>>() {}\n",
                "fn f<T: Deserialize>() {}\n",
            ),
            (
                "fn f<'a, T: Deserialize<'a>>() {}\n",
                "fn f<'a, T: Deserialize>() {}\n",
            ),
            (
                "fn f<'c, T: Row<'c>>(t: T) {}\n",
                "fn f<'c, T: Row<'c>>(t: T) {}\n",
            ),
            (
                "fn f<F>(f: F) where for<'a> F: Fn(&'a mut A<'a, 'b>) -> &'a str {}\n",
                "fn f<F>(f: F) where F: Fn(&mut A<'b>) -> &str {}\n",
            ),
            (
                "type F = Box<dyn for<'a> Fn(&'a str, A<'a>) + Unpin + Send>;\n",
                "type F = Box<dyn Fn(&str, A) + Send>;\n",
            ),
            (
                "type F = for<'a> fn(&'a str) -> &'a str;\n",
                "type F = fn(&str) -> &str;\n",
            ),
            (
                "trait K: Unpin { fn k(&self); }\n",
                "trait K { fn k(&self); }\n",
            ),
            (
                "type F = Box<dyn for<'a> Fn(&'a str) -> Box<dyn G + 'a>>;\n",
                "type F = Box<dyn Fn(&str) -> Box<dyn G + '_>>;\n",
            ),
            (
                "fn f<T: Unpin>(t: T, u: impl Send + Unpin) {}\n",
                "fn f<T: Sized>(t: T, u: impl Send) {}\n",
            ),
        ] {
            let made = crate::rules::rewrite(rust, &Crate::default());
            let made = made.expect("Rust").expect(rust);
            assert_eq!(made.text.replace(";\n", "\n"), wanted.replace(";\n", "\n"));
        }
    }
}
