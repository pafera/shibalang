//! The lifetime rules of SPEC §4.2: `E0704`, `E0705` and `E0706`.
//!
//! Lifetimes are elided from most code, so the rules are checked on the
//! declaration rather than during inference: a type that holds a reference
//! declares exactly one lifetime, and a function returning a reference has one
//! input reference to borrow it from.

use shiba_ast::{Lit, Mutability};
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{
    DefId, DefKind, ExprKind, HirExpr, HirTraitRef, HirType, ItemKind, Package, Res, TypeKind,
    WhereBound,
};
use shiba_span::Span;

use crate::global::{GlobalCtxt, Scope};

/// The lifetime every fix introduces; SPEC §4.2 says a type has at most one.
const LIFETIME: &str = "'a";

pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    let defs = || scope.defs(pkg);
    for (id, _) in defs() {
        check_outlives(ctxt, id, sink);
    }
    for (id, data) in defs() {
        check_elided_trait_lifetimes(ctxt, id, sink);
        check_ambiguous_bounds(ctxt, id, sink);
        match data.kind {
            DefKind::Struct | DefKind::Enum => check_adt(pkg, id, sink),
            DefKind::Fn | DefKind::AssocFn | DefKind::ExternFn => check_sig(pkg, id, sink),
            _ => {}
        }
    }
}

/// [`check`] for one definition that is not a struct or enum.
pub(crate) fn check_def(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    check_outlives(ctxt, id, sink);
    check_elided_trait_lifetimes(ctxt, id, sink);
    check_ambiguous_bounds(ctxt, id, sink);
    if matches!(
        ctxt.pkg().def(id).kind,
        DefKind::Fn | DefKind::AssocFn | DefKind::ExternFn
    ) {
        check_sig(ctxt.pkg(), id, sink);
    }
}

/// A trait with a lifetime parameter never has it elided. Rust writes
/// every one: `impl G for X` is E0726 and `fn go<T: G>()` is E0106, and a path
/// that names such a trait must write the lifetime too.
fn check_elided_trait_lifetimes(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    let impl_header = match pkg.item(id) {
        Some(ItemKind::Impl(def)) => def.trait_ref.as_ref(),
        _ => None,
    };
    let supertraits = match pkg.item(id) {
        Some(ItemKind::Trait(def)) => def.supertraits.as_slice(),
        _ => &[],
    };
    if let Some(reference) = impl_header {
        report_elided_trait(ctxt, reference, Place::ImplHeader, sink);
    }
    for reference in supertraits {
        report_elided_trait(ctxt, reference, Place::Bound, sink);
    }
    let where_bounds = match pkg.item(id) {
        Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => sig.where_.as_slice(),
        Some(ItemKind::Impl(def)) => def.where_.as_slice(),
        _ => &[],
    };
    for bound in where_bounds {
        for reference in &bound.traits {
            report_elided_trait(ctxt, reference, Place::Bound, sink);
        }
    }
}

/// One item bounding one type by one trait twice, where the two bounds
/// differ only in a lifetime, is Rust's E0283. Neither bound implies the
/// other, so an associated type read through it has no single answer.
/// `T: C<'a> + C<'a>` names the same bound twice and is fine; `T: C<'a> +
/// G<u8>` names two traits and is fine; `T: C<'a> + C<'b>` is not.
fn check_ambiguous_bounds(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    let bounds: &[WhereBound] = match pkg.item(id) {
        Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => &sig.where_,
        Some(ItemKind::Impl(def)) => &def.where_,
        _ => return,
    };
    let mut seen: Vec<(DefId, DefId, &HirTraitRef)> = Vec::new();
    for bound in bounds {
        // `where T::Item: Trait` bounds a projection and `where Self: Trait`
        // the item's own type: neither is the parameter form this reports.
        if bound.proj.is_some() || bound.self_ty {
            continue;
        }
        for reference in &bound.traits {
            // An argument naming a type alias hides what the alias stands for,
            // so the written form cannot decide this pair.
            if reference.args.iter().any(|arg| names_alias(pkg, arg)) {
                continue;
            }
            let earlier = seen.iter().find(|&&(param, trait_, earlier)| {
                param == bound.param
                    && trait_ == reference.trait_
                    && same_args(&earlier.args, &reference.args, false)
                    && !same_args(&earlier.args, &reference.args, true)
            });
            if let Some(&(_, _, earlier)) = earlier {
                let name = pkg.def(reference.trait_).name;
                let message = format!(
                    "`{}` is bounded by `{name}` twice with lifetimes that differ, so neither bound implies the other",
                    pkg.def(bound.param).name,
                );
                sink.emit(
                    Diagnostic::error(codes::E0817, reference.span, message)
                        .with_span(earlier.span, "the other bound"),
                );
            }
            seen.push((bound.param, reference.trait_, reference));
        }
    }
}

/// Whether two written types are the same, ignoring every lifetime unless
/// `named` is set.
fn same_type(a: &HirType, b: &HirType, named: bool) -> bool {
    match (&a.kind, &b.kind) {
        (TypeKind::Lifetime(x), TypeKind::Lifetime(y)) => !named || x == y,
        (TypeKind::Res(x, xs), TypeKind::Res(y, ys)) => x == y && same_args(xs, ys, named),
        (TypeKind::Ref(x, mx, ix), TypeKind::Ref(y, my, iy)) => {
            (!named || x == y) && mx == my && same_type(ix, iy, named)
        }
        (TypeKind::Ptr(mx, ix), TypeKind::Ptr(my, iy)) => mx == my && same_type(ix, iy, named),
        (TypeKind::Array(x, xl), TypeKind::Array(y, yl)) => {
            same_type(x, y, named) && same_len(xl, yl)
        }
        (TypeKind::Slice(x), TypeKind::Slice(y)) => same_type(x, y, named),
        (TypeKind::Tuple(xs), TypeKind::Tuple(ys)) => same_args(xs, ys, named),
        (TypeKind::Never, TypeKind::Never) => true,
        _ => false,
    }
}

/// Whether two array lengths are the same written value.
/// `[u8; 3]` and `[u8; 4]` are different types whatever their lifetimes do,
/// so they never make two bounds ambiguous. A length that is neither a literal
/// nor a path is not compared, which can only suppress a report.
fn same_len(a: &HirExpr, b: &HirExpr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Lit(Lit::Int { value: x, .. }), ExprKind::Lit(Lit::Int { value: y, .. })) => {
            x == y
        }
        (ExprKind::Res(x, _), ExprKind::Res(y, _)) => x == y,
        _ => false,
    }
}

/// Whether any type named in `ty` is a type alias. `type U<'x> = u8` makes
/// `H<U<'a>>` and `H<U<'b>>` one bound, which a comparison of the written form
/// cannot see, so a bound whose arguments name an alias is never
/// reported.
fn names_alias(pkg: &Package, ty: &HirType) -> bool {
    match &ty.kind {
        TypeKind::Res(res, args) => {
            let alias = matches!(res, Res::Def(id) if pkg.def(*id).kind == DefKind::TypeAlias);
            alias || args.iter().any(|arg| names_alias(pkg, arg))
        }
        TypeKind::Tuple(args) => args.iter().any(|arg| names_alias(pkg, arg)),
        TypeKind::Ref(_, _, inner) | TypeKind::Ptr(_, inner) | TypeKind::Slice(inner) => {
            names_alias(pkg, inner)
        }
        TypeKind::Array(inner, _) => names_alias(pkg, inner),
        _ => false,
    }
}

/// [`same_type`] over a list of type arguments. Ignoring lifetimes drops the
/// lifetime arguments first, so `C<'a>` and `C<'b>` compare equal there and
/// only there.
fn same_args(xs: &[HirType], ys: &[HirType], named: bool) -> bool {
    if named {
        return xs.len() == ys.len() && xs.iter().zip(ys).all(|(a, b)| same_type(a, b, true));
    }
    let live = |args: &[HirType]| -> Vec<HirType> {
        args.iter()
            .filter(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)))
            .cloned()
            .collect()
    };
    let (xs, ys) = (live(xs), live(ys));
    xs.len() == ys.len() && xs.iter().zip(&ys).all(|(a, b)| same_type(a, b, false))
}

/// Where the elided reference is written. Only an impl header may repair to
/// `'_`: in a bound rustc rejects `'_` (`E0637`) and in a supertrait it reads
/// as a fresh object lifetime (`E0106`), so those get no fix at all.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    ImplHeader,
    Bound,
}

/// `reference` names a trait whose definition declares a lifetime parameter;
/// writing none of them is rustc's `E0726`.
fn report_elided_trait(
    ctxt: &GlobalCtxt<'_>,
    reference: &HirTraitRef,
    place: Place,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    let Some(generics) = crate::global::hir_generics(pkg, reference.trait_) else {
        return;
    };
    let declared = generics.lifetimes.len();
    let written = reference
        .args
        .iter()
        .filter(|arg| matches!(arg.kind, TypeKind::Lifetime(_)))
        .count();
    if declared == 0 || written != 0 {
        return;
    }
    let name = pkg.def(reference.trait_).name;
    let plural = if declared == 1 { "" } else { "s" };
    let message = format!(
        "`{name}` declares {declared} lifetime parameter{plural}; write {}",
        if declared == 1 { "it" } else { "them" }
    );
    let mut diag = Diagnostic::error(codes::E0726, reference.span, message)
        .with_label("an elided trait lifetime is never inferred here");
    match place {
        // `impl G for X` -> `impl G<'_> for X`, which is the repair rustc
        // makes. Written type arguments hide where `<` is, so the edit is
        // offered only where the reference writes none.
        Place::ImplHeader if reference.args.is_empty() => {
            let names = vec!["'_"; declared];
            diag = diag.with_fix(Fix::insert(
                Span::new(reference.span.file, reference.span.hi, reference.span.hi),
                format!("<{}>", names.join(", ")),
            ));
        }
        Place::ImplHeader => {
            diag = diag.with_extra("note", "write the lifetime first in the trait's arguments");
        }
        // rustc also offers `for<'a> G<'a>`, which shiba has no syntax for, so
        // the note names only the form a shiba program can write.
        Place::Bound => {
            diag = diag.with_extra(
                "note",
                "a bound takes a named lifetime, declared by the item (`fn f<'a, T>` with `where T: G<'a>`); `'_` is not allowed in a bound",
            );
        }
    }
    sink.emit(diag);
}

/// Each lifetime of a `'long: 'short` bound is `'static` or declared
/// by the item or one above it.
fn check_outlives(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let generics = crate::global::hir_generics(ctxt.pkg(), id);
    let bounds = generics.into_iter().flat_map(|own| &own.outlives);
    // And of `type Item: 'a`.
    let of_item = match ctxt.pkg().item(id) {
        Some(ItemKind::TypeAlias(alias)) => alias.lifetimes.as_slice(),
        _ => &[],
    };
    for lifetime in bounds
        .flat_map(|(long, short)| [long, short])
        .chain(of_item)
    {
        let declared = lifetime.name.as_str() == "static"
            || std::iter::successors(Some(id), |&at| ctxt.pkg().scope_parent(at))
                .any(|at| ctxt.generics_of(at).lifetime_index(lifetime.name).is_some());
        if !declared {
            sink.emit(Diagnostic::error(
                codes::E0701,
                lifetime.span,
                format!("the lifetime `'{}` is not declared here", lifetime.name),
            ));
        }
    }
}

/// One lifetime a type writes without naming it: an elided `&T` or a `'_`.
#[derive(Clone, Copy)]
enum Elided {
    /// `&T`; the span is the whole reference.
    Ref(Span),
    /// `'_` written as a type argument, which a fix replaces.
    Underscore(Span),
    /// `'_` written as a `dyn` bound. HIR keeps only its name, so there is no
    /// span to rewrite; a declared lifetime makes the `'_` legal as it stands.
    DynUnderscore(Span),
    /// `&'_ T`: the `&`'s span, the pointee's, and the reference's mutability,
    /// so the fix rewrites the region between them (a `'_` has no span of its
    /// own in HIR) and keeps the `mut` that region holds.
    RefUnderscore(Span, Span, Mutability),
}

impl Elided {
    fn span(self) -> Span {
        match self {
            Elided::Ref(span)
            | Elided::Underscore(span)
            | Elided::DynUnderscore(span)
            | Elided::RefUnderscore(span, _, _) => span,
        }
    }
}

/// A `fn(..) -> &T` field elides its result's lifetime from its one
/// input reference, as Rust does; with none or several it is `E0706`.
fn check_fn_ptrs(pkg: &Package, ty: &HirType, sink: &mut ErrorSink) {
    match &ty.kind {
        TypeKind::FnPtr(inputs, output) => {
            let mut returned = Vec::new();
            if let Some(output) = output {
                unnamed_refs(output, &mut returned);
            }
            let taken: usize = inputs.iter().map(|ty| lifetime_positions(pkg, ty)).sum();
            if !returned.is_empty() && taken != 1 {
                sink.emit(
                    Diagnostic::error(
                        codes::E0706,
                        ty.span,
                        "this `fn` type returns a reference but there is no single input reference to elide from",
                    )
                    .with_span(returned[0].span(), "this reference needs a lifetime"),
                );
            }
            for item in inputs.iter().chain(output.as_deref()) {
                check_fn_ptrs(pkg, item, sink);
            }
        }
        TypeKind::Ref(_, _, inner)
        | TypeKind::Ptr(_, inner)
        | TypeKind::Slice(inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayInfer(inner) => check_fn_ptrs(pkg, inner, sink),
        TypeKind::Tuple(items) | TypeKind::Res(_, items) => {
            for item in items {
                check_fn_ptrs(pkg, item, sink);
            }
        }
        _ => {}
    }
}

fn check_adt(pkg: &Package, id: DefId, sink: &mut ErrorSink) {
    let mut refs = Vec::new();
    let generics = match pkg.item(id) {
        Some(ItemKind::Struct(def)) => {
            for field in &def.fields {
                check_fn_ptrs(pkg, &field.ty, sink);
                unnamed_refs(&field.ty, &mut refs);
            }
            &def.generics
        }
        Some(ItemKind::Enum(def)) => {
            for variant in &def.variants {
                for field in &variant.fields {
                    check_fn_ptrs(pkg, &field.ty, sink);
                    unnamed_refs(&field.ty, &mut refs);
                }
            }
            &def.generics
        }
        _ => return,
    };
    let name = pkg.def(id).name;
    let declared = pkg.def(id).span;
    if generics.lifetimes.len() > 1 {
        let count = generics.lifetimes.len();
        let diag = Diagnostic::error(
            codes::E0705,
            generics.span,
            format!("`{name}` declares {count} lifetime parameters; a type may have at most one"),
        )
        .with_span(declared, format!("`{name}` is defined here"));
        sink.emit(diag);
        return;
    }
    if refs.is_empty() || !generics.lifetimes.is_empty() {
        return;
    }
    let mut diag = Diagnostic::error(
        codes::E0704,
        declared,
        format!("`{name}` holds a reference but declares no lifetime parameter"),
    )
    .with_span(refs[0].span(), "this reference needs a lifetime");
    for fix in lifetime_fixes(generics, &refs) {
        diag = diag.with_fix(fix);
    }
    sink.emit(diag);
}

fn check_sig(pkg: &Package, id: DefId, sink: &mut ErrorSink) {
    let Some(sig) = pkg.fn_sig(id) else {
        return;
    };
    let mut output_refs = Vec::new();
    unnamed_refs(&sig.output, &mut output_refs);
    if output_refs.is_empty() {
        return;
    }
    // Rust's method rule is about `self`, not about the first input happening
    // to be a reference: `impl M { fn g(x: &str, y: &str) -> &str }` is E0106.
    let receiver = pkg
        .def(id)
        .parent
        .is_some_and(|parent| matches!(pkg.def(parent).kind, DefKind::Impl | DefKind::Trait))
        && sig.has_self
        // A by-value `self` carries no lifetime, so it is not an input the
        // result can elide from (`fn m(self, x: &str, y: &str) -> &str` is
        // E0106); only `&self` and `&mut self` are.
        && matches!(
            sig.inputs.first().map(|ty| &ty.kind),
            Some(TypeKind::Ref(..))
        );
    // An elided `&` and a written `'_` are one lifetime position each,
    // as in Rust: exactly one input position lets the result elide from it.
    let input_refs: usize = sig
        .inputs
        .iter()
        .map(|ty| lifetime_positions(pkg, ty))
        .sum();
    if receiver || input_refs == 1 {
        return;
    }
    let name = pkg.def(id).name;
    // With no input reference at all, a lifetime has nothing to name,
    // so the repair is an owned return value, and only a likely one.
    let no_inputs = input_refs == 0;
    if no_inputs {
        let mut diag = Diagnostic::error(
            codes::E0706,
            pkg.def(id).span,
            format!("`{name}` returns a reference but has no input reference to borrow it from"),
        )
        .with_span(
            output_refs[0].span(),
            "this reference points at nothing the caller owns",
        );
        match &sig.output.kind {
            TypeKind::Ref(None, _, inner) => {
                diag = diag.with_extra(
                    "note",
                    "return an owned value instead (`String` for `&String` or `&str`); `&'static` only fits data that lives for the whole program",
                );
                let owned = match &inner.kind {
                    TypeKind::Res(shiba_hir::Res::Prim(shiba_hir::PrimTy::Str), _) => {
                        Some(Fix::replace(sig.output.span, "String").likely())
                    }
                    TypeKind::Res(..) => {
                        let span =
                            Span::new(sig.output.span.file, sig.output.span.lo, inner.span.lo);
                        Some(Fix::delete(span).likely())
                    }
                    _ => None,
                };
                if let Some(fix) = owned {
                    diag = diag.with_fix(fix);
                }
            }
            _ => {
                // A `dyn '_` keeps only its name in HIR, so the edits below
                // would leave it `'_` and rustc would still reject it.
                if !output_refs
                    .iter()
                    .any(|elided| matches!(elided, Elided::DynUnderscore(_)))
                {
                    for fix in lifetime_fixes(&sig.generics, &output_refs) {
                        diag = diag.with_fix(fix.likely());
                    }
                }
            }
        }
        sink.emit(diag);
        return;
    }
    let mut spans = output_refs;
    for input in &sig.inputs {
        unnamed_refs(input, &mut spans);
    }
    let mut diag = Diagnostic::error(
        codes::E0706,
        pkg.def(id).span,
        format!(
            "`{name}` returns a reference but there is no single input reference to elide from"
        ),
    )
    .with_span(spans[0].span(), "this reference needs a lifetime");
    // A `dyn '_` keeps only its name in HIR, so no edit can rewrite it;
    // naming the inputs leaves it `'_` and rustc still rejects that, so offer
    // no fix rather than a certain one that does not repair the program.
    if !spans
        .iter()
        .any(|elided| matches!(elided, Elided::DynUnderscore(_)))
    {
        // A `fn` that already declares one lifetime gets it named in
        // the result, which is rustc's own repair (`-> &'a str`); adding a
        // second `<'a>` would leave the ambiguity it complains about.
        match sig.generics.lifetimes.as_slice() {
            [declared] => {
                let name = declared.name;
                // `spans` is the result's references and the elided inputs'
                // together: naming only the result leaves the inputs unnamed
                // and rustc still rejects the body (`E0621`). A written `'_`
                // is replaced, not preceded, or the edit gives `&'a '_
                // str`.
                for elided in &spans {
                    diag = diag.with_fix(match *elided {
                        Elided::Ref(span) => Fix::insert(
                            Span::new(span.file, span.lo + 1, span.lo + 1),
                            format!("'{name} "),
                        ),
                        Elided::Underscore(span) | Elided::DynUnderscore(span) => {
                            Fix::replace(span, format!("'{name}"))
                        }
                        Elided::RefUnderscore(outer, inner, mutability) => Fix::replace(
                            Span::new(outer.file, outer.lo + 1, inner.lo),
                            format!("'{name} {}", if mutability.is_mut() { "mut " } else { "" }),
                        ),
                    });
                }
            }
            [] => {
                for fix in lifetime_fixes(&sig.generics, &spans) {
                    diag = diag.with_fix(fix);
                }
                // A path written without its lifetime argument (`H` for
                // `H<'a>`) is one of the positions, so naming only the `&`
                // would leave the same ambiguity (rustc writes `H<'a>`).
                for span in elided_path_spans(pkg, &sig.inputs) {
                    diag = diag.with_fix(Fix::insert(
                        Span::new(span.file, span.hi, span.hi),
                        format!("<{LIFETIME}>"),
                    ));
                }
            }
            _ => {}
        }
    }
    sink.emit(diag);
}

/// The spans of every `&T` written without a lifetime and every `'_` written
/// as a type argument or a `dyn` bound.
fn unnamed_refs(ty: &HirType, out: &mut Vec<Elided>) {
    match &ty.kind {
        TypeKind::Ref(None, _, inner) => {
            out.push(Elided::Ref(ty.span));
            unnamed_refs(inner, out);
        }
        // `&'_ T` is the same elision as `&T` (rustc E0106 in a result), but
        // its fix replaces the `'_` rather than adding a name before it.
        TypeKind::Ref(Some(name), mutability, inner) if name.as_str() == "_" => {
            out.push(Elided::RefUnderscore(ty.span, inner.span, *mutability));
            unnamed_refs(inner, out);
        }
        TypeKind::Lifetime(name) if name.as_str() == "_" => {
            out.push(Elided::Underscore(ty.span));
        }
        TypeKind::Dyn(_, Some(name)) if name.as_str() == "_" => {
            out.push(Elided::DynUnderscore(ty.span));
        }
        TypeKind::Ref(Some(_), _, inner)
        | TypeKind::Ptr(_, inner)
        | TypeKind::Slice(inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayInfer(inner) => unnamed_refs(inner, out),
        TypeKind::Tuple(items) | TypeKind::Res(_, items) => {
            for item in items {
                unnamed_refs(item, out);
            }
        }
        TypeKind::QPath(inner, reference, _, args) => {
            unnamed_refs(inner, out);
            for item in reference.args.iter().chain(args) {
                unnamed_refs(item, out);
            }
        }
        // `fn(&A) -> &B` binds its own elided lifetimes, as Rust's
        // higher-ranked `for<'a> fn(&'a A) -> &'a B`.
        TypeKind::FnPtr(..) => {}
        _ => {}
    }
}

/// Every lifetime position of a type: a `&` with or without a name, and a
/// written `'_`. Rust elides a result from exactly one of them.
fn lifetime_positions(pkg: &Package, ty: &HirType) -> usize {
    match &ty.kind {
        TypeKind::Ref(_, _, inner) => 1 + lifetime_positions(pkg, inner),
        // A written lifetime argument is a position too — rustc's
        // elision counts `&'a str`, `'_`, `H<'a>` and a path whose lifetime
        // argument is elided (`H`), not only the unnamed `&`.
        TypeKind::Lifetime(_) => 1,
        TypeKind::Dyn(_, Some(_)) => 1,
        TypeKind::Ptr(_, inner)
        | TypeKind::Slice(inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayInfer(inner) => lifetime_positions(pkg, inner),
        TypeKind::Tuple(items) | TypeKind::Res(_, items) => {
            let written = items
                .iter()
                .filter(|item| matches!(item.kind, TypeKind::Lifetime(_)));
            let elided_path = elided_path_lifetimes(pkg, ty);
            let inner: usize = items.iter().map(|item| lifetime_positions(pkg, item)).sum();
            inner + elided_path.saturating_sub(written.count())
        }
        TypeKind::QPath(inner, reference, _, args) => {
            let items = reference.args.iter().chain(args);
            let written = args
                .iter()
                .filter(|item| matches!(item.kind, TypeKind::Lifetime(_)));
            lifetime_positions(pkg, inner)
                + items
                    .map(|item| lifetime_positions(pkg, item))
                    .sum::<usize>()
                + elided_path_lifetimes(pkg, ty).saturating_sub(written.count())
        }
        TypeKind::FnPtr(..) => 0,
        _ => 0,
    }
}

/// The span of every path in `types` that writes no lifetime argument while
/// its definition declares one: the `H` of `x: &H`.
fn elided_path_spans(pkg: &Package, types: &[HirType]) -> Vec<Span> {
    fn walk(pkg: &Package, ty: &HirType, out: &mut Vec<Span>) {
        match &ty.kind {
            TypeKind::Res(res, items) => {
                let written = items
                    .iter()
                    .any(|item| matches!(item.kind, TypeKind::Lifetime(_)));
                if !written && elided_path_lifetimes(pkg, ty) > 0 {
                    out.push(ty.span);
                }
                for item in items {
                    walk(pkg, item, out);
                }
                let _ = res;
            }
            TypeKind::Ref(_, _, inner)
            | TypeKind::Ptr(_, inner)
            | TypeKind::Slice(inner)
            | TypeKind::Array(inner, _)
            | TypeKind::ArrayInfer(inner) => walk(pkg, inner, out),
            TypeKind::Tuple(items) => {
                for item in items {
                    walk(pkg, item, out);
                }
            }
            TypeKind::QPath(inner, reference, _, args) => {
                if args.is_empty() && elided_path_lifetimes(pkg, ty) > 0 {
                    out.push(ty.span);
                }
                walk(pkg, inner, out);
                for item in reference.args.iter().chain(args) {
                    walk(pkg, item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for ty in types {
        walk(pkg, ty, &mut out);
    }
    out
}

/// How many lifetime parameters the path `ty` declares, or 0 when it is not a
/// path with one: `H` written without `<..>` elides its lifetime.
fn elided_path_lifetimes(pkg: &Package, ty: &HirType) -> usize {
    let (TypeKind::Res(Res::Def(id), _) | TypeKind::QPath(_, _, id, _)) = &ty.kind else {
        return 0;
    };
    match pkg.item(*id) {
        Some(ItemKind::Struct(def)) => def.generics.lifetimes.len(),
        Some(ItemKind::Enum(def)) => def.generics.lifetimes.len(),
        Some(ItemKind::TypeAlias(def)) => def.generics.lifetimes.len(),
        _ => 0,
    }
}

/// The fixes that add a lifetime to the declaration and to every reference.
fn lifetime_fixes(generics: &shiba_hir::Generics, refs: &[Elided]) -> Vec<Fix> {
    let mut fixes = vec![generics_fix(generics)];
    for &elided in refs {
        match elided {
            Elided::Ref(span) => fixes.push(Fix::insert(
                Span::new(span.file, span.lo + 1, span.lo + 1),
                format!("{LIFETIME} "),
            )),
            Elided::Underscore(span) => fixes.push(Fix::replace(span, LIFETIME)),
            Elided::RefUnderscore(outer, inner, mutability) => fixes.push(Fix::replace(
                Span::new(outer.file, outer.lo + 1, inner.lo),
                format!(
                    "{LIFETIME} {}",
                    if mutability.is_mut() { "mut " } else { "" }
                ),
            )),
            Elided::DynUnderscore(_) => {}
        }
    }
    fixes
}

fn generics_fix(generics: &shiba_hir::Generics) -> Fix {
    if generics.params.is_empty() && generics.lifetimes.is_empty() {
        let at = Span::new(generics.span.file, generics.span.lo, generics.span.lo);
        Fix::insert(at, format!("<{LIFETIME}>"))
    } else {
        let at = Span::new(
            generics.span.file,
            generics.span.lo + 1,
            generics.span.lo + 1,
        );
        Fix::insert(at, format!("{LIFETIME}, "))
    }
}
