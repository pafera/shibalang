//! Diagnostics, mismatches and coercions.

use super::{
    binders_differ, codes, elaborate, idiom, object_violation, probe, Checker, DefId, DefKind,
    Diagnostic, ExprKind, Fix, FnSig, Folder, HirExpr, ImplSource, LateBound, LocalId, Mutability,
    SelectionError, Shape, Span, Substs, TraitRef, Ty, TyKind, VarKind, Visitor, FN_REF_NOTE,
    OS_TEXT_NOTE, UNSAFE_FN_NOTE,
};
use crate::binding::Binding;

impl Checker<'_, '_> {
    pub(super) fn record(&mut self, id: shiba_ast::NodeId, ty: Ty) {
        let key = self.hir(id);
        self.results.expr_ty.insert(key, ty);
    }

    pub(super) fn set_local(&mut self, local: LocalId, ty: Ty) {
        self.results.local_ty[local.index()] = ty;
    }

    pub(super) fn emit(&mut self, code: shiba_diag::Code, span: Span, message: impl Into<String>) {
        let diag = Diagnostic::error(code, span, message);
        self.sink.emit(diag);
    }

    pub(super) fn warn(&mut self, code: shiba_diag::Code, span: Span, message: impl Into<String>) {
        self.sink.warning(code, span, message);
    }

    /// Whether `def` carries the attribute `name`.
    pub(super) fn has_attr(&self, def: DefId, name: &str) -> bool {
        self.ctxt
            .pkg()
            .def(def)
            .attrs
            .iter()
            .any(|attr| attr.name.name.as_str() == name)
    }

    pub(super) fn mismatch(&mut self, expected: Ty, actual: Ty, span: Span) {
        // The arity mismatch at this span already says what is wrong.
        if self.arity_spans.contains(&span) {
            return;
        }
        // So does the `!` output mismatch, when the expected type is
        // the `dyn` it was reported against and the found one is the bare
        // closure. Two different `dyn` targets are a mismatch of their own.
        if self.never_output_spans.contains(&span)
            && self.mentions_dyn(expected)
            && !self.mentions_dyn(actual)
        {
            return;
        }
        let message = format!(
            "expected `{}`, found `{}`",
            self.show(expected),
            self.show(actual)
        );
        let mut diag = Diagnostic::error(codes::E0710, span, message);
        if let Some(fix) = self.mismatch_fix(expected, actual, span) {
            diag = diag.with_fix(fix);
        }
        if let Some(note) = self.mismatch_note(expected, actual) {
            diag = diag.with_extra("note", note);
        }
        self.sink.emit(diag);
    }

    /// `#[derive(Trait)]` for a struct or enum of this package (not
    /// std) whose fields all implement `Trait` already, as a fix.
    pub(super) fn derive_fix(&self, ty: Ty, trait_name: &str) -> Option<Fix> {
        const DERIVABLE: [&str; 9] = [
            "Clone",
            "Copy",
            "Debug",
            "Default",
            "PartialEq",
            "Eq",
            "Hash",
            "PartialOrd",
            "Ord",
        ];
        if !DERIVABLE.contains(&trait_name) {
            return None;
        }
        let ty = self.peel_refs(self.infcx.resolve(ty));
        let TyKind::Adt(id, substs) = self.tcx().kind(ty) else {
            return None;
        };
        if self.idiom_std_def(id) {
            return None;
        }
        let adt = self.ctxt.adt_def(id)?;
        // A type with a destructor is never `Copy` (E0184).
        if trait_name == "Copy"
            && self
                .ctxt
                .lang_item("Drop")
                .is_some_and(|drop| !self.ctxt.impls_of_trait_for(drop, id).is_empty())
        {
            return None;
        }
        for variant in &adt.variants {
            for field in &variant.fields {
                let field_ty = self.ctxt.field_ty(field, &substs);
                if field_ty.has_params(self.tcx()) {
                    continue;
                }
                let rhs: &[Ty] = if matches!(trait_name, "PartialEq" | "PartialOrd") {
                    &[field_ty]
                } else {
                    &[]
                };
                let obligation = self.obligation(trait_name, field_ty, rhs)?;
                if self.solver().select(&obligation, &self.param_env).is_err() {
                    return None;
                }
            }
        }
        let pkg = self.ctxt.pkg();
        let data = pkg.def(id);
        let derived: Vec<&str> = data
            .attrs
            .iter()
            .filter(|attr| attr.name.name.as_str() == "derive")
            .flat_map(|attr| &attr.args)
            .map(|arg| arg.name.name.as_str())
            .collect();
        // Only what the list lacks (a derived `Clone` whose bound a
        // type parameter misses is not fixed by deriving it again), and
        // `Copy` brings its supertrait `Clone`.
        if derived.contains(&trait_name) {
            return None;
        }
        let wanted: Vec<&str> = if trait_name == "Copy" && !derived.contains(&"Clone") {
            vec!["Clone", "Copy"]
        } else {
            vec![trait_name]
        };
        let wanted = wanted.join(", ");
        let listed = data
            .attrs
            .iter()
            .filter(|attr| attr.name.name.as_str() == "derive")
            .find_map(|attr| attr.args.last());
        if let Some(last) = listed {
            return Some(Fix::insert(
                Span::new(last.span.file, last.span.hi, last.span.hi),
                format!(", {wanted}"),
            ));
        }
        let start = (data.attrs.iter().map(|attr| attr.span.lo))
            .chain([data.span.lo])
            .min()
            .unwrap_or(data.span.lo);
        Some(Fix::insert(
            Span::new(data.span.file, start, start),
            format!("#[derive({wanted})]\n"),
        ))
    }

    /// The rule a Rust habit behind this mismatch missed.
    pub(super) fn mismatch_note(&self, expected: Ty, actual: Ty) -> Option<&'static str> {
        let tcx = self.tcx();
        let expected = self.infcx.resolve(expected);
        let actual = self.infcx.resolve(actual);
        let named = |ty: Ty, names: &[&str]| matches!(tcx.kind(ty), TyKind::Adt(id, _) if names.contains(&tcx.def_name(id).as_str()));
        let str_ref = |ty: Ty| matches!(tcx.kind(ty), TyKind::Ref(_, _, inner) if tcx.kind(inner) == TyKind::Str);
        // `&T` and `Option<&T>` both name `T`.
        let inner = |ty: Ty| {
            let ty = self.peel_refs(ty);
            match tcx.kind(ty) {
                TyKind::Adt(id, substs) if tcx.def_name(id).as_str() == "Option" => {
                    substs.tys().next().unwrap_or(ty)
                }
                _ => ty,
            }
        };
        let os = |ty: Ty| named(self.peel_refs(inner(ty)), &["OsStr", "OsString"]);
        let text = |ty: Ty| {
            let ty = self.peel_refs(inner(ty));
            tcx.kind(ty) == TyKind::Str || named(ty, &["String"])
        };
        let number = |ty: Ty| {
            matches!(
                tcx.kind_ref(ty),
                TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_)
            )
        };
        if named(expected, &["String"]) && str_ref(actual) {
            Some(
                "a string literal is a `String` where one is expected; \
                 any other `&str` needs `.to_string()`",
            )
        } else if str_ref(expected) && named(actual, &["String"]) {
            Some("a `String` passes as `&str` with `&s`")
        } else if os(actual) && text(expected) || os(expected) && text(actual) {
            Some(OS_TEXT_NOTE)
        } else if number(expected) && number(actual) {
            Some(
                "no implicit numeric conversion: `x as T`, `T::from(x)` \
                 or `T::try_from(x)?`",
            )
        } else if matches!(tcx.kind(actual), TyKind::FnDef(id, _)
            if self.ctxt.fn_sig(id).is_some_and(|sig| sig.is_unsafe)
                || self.ctxt.pkg().def(id).kind == DefKind::ExternFn)
        {
            Some(UNSAFE_FN_NOTE)
        } else if matches!(tcx.kind_ref(self.peel_refs(expected)), TyKind::FnPtr(..))
            && matches!(
                tcx.kind_ref(self.peel_refs(actual)),
                TyKind::FnDef(..) | TyKind::Closure(..)
            )
        {
            Some(FN_REF_NOTE)
        } else {
            None
        }
    }

    /// The mechanical remedy for a mismatch, when its shape names one: a
    /// `.to_string()`, a missing `&`/`&mut`, a `*` or `.clone()` for a value
    /// behind a reference, `.into()`/`T::try_from(x)` between integers, or `as T` between other primitives.
    ///
    /// `likely`, but for a shared `&` of the expected type: whether the edit
    /// compiles depends on the expression around it (a `&mut` over a
    /// temporary does not), so `shibac fix` leaves it for the writer to confirm.
    pub(super) fn mismatch_fix(&mut self, expected: Ty, actual: Ty, span: Span) -> Option<Fix> {
        let tcx = self.tcx();
        let expected = self.infcx.resolve(expected);
        let actual = self.infcx.resolve(actual);
        if expected == actual {
            return None;
        }
        // A trailing `.m()` or a leading `&`/`*` binds all of a loose expression
        // only in parentheses.
        let (loose, low, borrowable) = {
            let mut shape = Shape {
                pkg: self.ctxt.pkg(),
                span,
                loose: false,
                low: false,
                place: false,
                arg: false,
            };
            shape.walk_expr(&self.ctxt.pkg().body(self.owner).value);
            (shape.loose, shape.low, shape.place && shape.arg)
        };
        let marked = |text: String| shiba_diag::relative_source_marks(&text, span.lo);
        let before = Span::new(span.file, span.lo, span.lo);
        let after = Span::new(span.file, span.hi, span.hi);
        let call = |text: &str| {
            if loose {
                Fix::replace(
                    span,
                    marked(format!("{}{text}", shiba_diag::receiver_mark(span))),
                )
            } else {
                Fix::insert(after, text)
            }
        };
        let prefix = |text: &str| {
            if low {
                Fix::replace(
                    span,
                    marked(format!("{text}{}", shiba_diag::receiver_mark(span))),
                )
            } else {
                Fix::insert(before, text)
            }
        };
        let expected_kind = tcx.kind(expected);
        let actual_kind = tcx.kind(actual);
        // `String` from a `&str`: one call, and it allocates.
        let is_string =
            matches!(expected_kind, TyKind::Adt(id, _) if tcx.def_name(id).as_str() == "String");
        let is_str = matches!(actual_kind, TyKind::Ref(_, _, inner) if matches!(tcx.kind(inner), TyKind::Str));
        if is_string && is_str {
            return Some(call(".to_string()").likely());
        }
        // A reference the value is not: borrow it.
        if let TyKind::Ref(_, mutability, inner) = expected_kind {
            if !matches!(actual_kind, TyKind::Ref(..)) {
                // `&` of a closure or of a function item is not a
                // `&fn(..)` — the coercion to a `fn` pointer happens by value,
                // so the borrow compiles only around an explicit cast.
                if matches!(tcx.kind_ref(inner), TyKind::FnPtr(..))
                    && matches!(actual_kind, TyKind::FnDef(..) | TyKind::Closure(..))
                {
                    return None;
                }
                let text = if mutability.is_mut() { "&mut " } else { "&" };
                // `&` of the very type, or `String`/`Vec<T>` as
                // `&str`/`&[T]`, compiles wherever the value did: certain.
                // Only a place passed straight to a call is certain (a
                // borrowed temporary, or a reference that must outlive the
                // statement, does not compile), and a `Vec<T>` needs the
                // slice's element type.
                let named = |name: &str| matches!(actual_kind, TyKind::Adt(id, _) if tcx.def_name(id).as_str() == name);
                let element = |inner: Ty| match (tcx.kind(inner), &actual_kind) {
                    (TyKind::Slice(elem), TyKind::Adt(_, substs)) => substs
                        .tys()
                        .next()
                        .is_some_and(|ty| self.could_unify(elem, ty)),
                    _ => false,
                };
                let exact = self.could_unify(inner, actual)
                    || (tcx.kind(inner) == TyKind::Str && named("String"))
                    || (named("Vec") && element(inner));
                let exact = exact && borrowable;
                return Some(if mutability.is_mut() || !exact {
                    prefix(text).likely()
                } else {
                    prefix(text)
                });
            }
        }
        // A value behind a reference: `*` when it is `Copy`, else `clone`.
        // A pointee of another type (`&str` for `i32`) is no deref.
        let pointee_fits = match actual_kind {
            TyKind::Ref(_, _, pointee) => self.could_unify(pointee, expected),
            _ => false,
        };
        if pointee_fits && !matches!(expected_kind, TyKind::Ref(..)) {
            return if self.is_primitive(expected) {
                Some(prefix("*").likely())
            } else {
                Some(call(".clone()").likely())
            };
        }
        // Two concrete primitives: `as` is the conversion the language has, but
        // only when the cast compiles — `{integer}` is an unresolved variable,
        // not a type a fix can write.
        let concrete = |kind: &TyKind| !matches!(kind, TyKind::Infer(_) | TyKind::Error);
        if concrete(&expected_kind)
            && concrete(&actual_kind)
            && self.is_primitive(expected)
            && self.is_primitive(actual)
            && self.castable(actual, expected)
        {
            // Never a truncating `as`: `.into()` where `From` exists, else
            // `try_from` between integers; `as` is left to float and char.
            let from = self
                .obligation("From", expected, &[actual])
                .is_some_and(|obligation| {
                    self.solver().select(&obligation, &self.param_env).is_ok()
                });
            if from {
                return Some(call(".into()").likely());
            }
            let int = |kind: &TyKind| matches!(kind, TyKind::Int(_) | TyKind::Uint(_));
            if int(&expected_kind) && int(&actual_kind) {
                let owner = self.ctxt.pkg().def(self.owner).kind;
                if matches!(owner, DefKind::Const | DefKind::Static) {
                    return None;
                }
                let tail = if self.captures.is_empty()
                    && self.idiom_try_converts() == idiom::TryConverts::Yes
                {
                    "?"
                } else {
                    ".unwrap()"
                };
                let text = format!(
                    "{}::try_from({}){tail}",
                    self.show(expected),
                    shiba_diag::source_mark(span)
                );
                return Some(Fix::replace(span, marked(text)).likely());
            }
            let text = format!(" as {}", self.show(expected));
            return Some(call(&text).likely());
        }
        None
    }

    /// `actual` as a raw pointer of `mutability`, when it already is one.
    ///
    /// A mutable raw pointer relaxes to a constant one, and a reference
    /// becomes a raw pointer, a mutable one only if it is `&mut`.
    pub(super) fn pointer(&self, mutability: Mutability, actual: Ty) -> Option<Ty> {
        let tcx = self.tcx();
        let inner = match tcx.kind(actual) {
            TyKind::Ptr(Mutability::Mut, inner) | TyKind::Ref(_, Mutability::Mut, inner) => inner,
            TyKind::Ref(_, Mutability::Not, inner) if !mutability.is_mut() => inner,
            _ => return None,
        };
        Some(tcx.intern(TyKind::Ptr(mutability, inner)))
    }

    /// Unify two types, coercing a function item to a pointer and reporting a
    /// mismatch at `span`.
    pub(super) fn unify_expect(&mut self, expected: Ty, actual: Ty, span: Span) -> Ty {
        let expected = self.normalize(expected);
        let actual = self.normalize(actual);
        let coerced = self.coerce(expected, actual, span);
        if coerced != actual {
            self.check_object_safe(coerced, span);
        }
        let actual = coerced;
        if !self.infcx.accepts(expected, actual) && !self.unify_renormalized(expected, actual) {
            self.mismatch(expected, actual, span);
        }
        actual
    }

    /// A failed unify may have bound the self type of a projection it then
    /// met (`Result<u16, E>` against `Result<?U, <?U as TryFrom<u32>>::Error>`);
    /// normalized again, the pair may now agree.
    pub(super) fn unify_renormalized(&mut self, expected: Ty, actual: Ty) -> bool {
        let (again_expected, again_actual) = (self.normalize(expected), self.normalize(actual));
        (again_expected, again_actual) != (expected, actual)
            && self.infcx.unify(again_expected, again_actual)
    }

    /// Turn a function item into a function pointer when one is expected, and
    /// relax a mutable raw pointer to a constant one.
    pub(super) fn coerce(&mut self, expected: Ty, actual: Ty, span: Span) -> Ty {
        let expected_ty = self.infcx.resolve(expected);
        let actual_ty = self.infcx.resolve(actual);
        match self.tcx().kind(expected_ty) {
            TyKind::FnPtr(..) => {}
            TyKind::Ptr(mutability, _) => {
                return self.pointer(mutability, actual_ty).unwrap_or(actual);
            }
            // `&[T; N]` and `&mut [T; N]` coerce to a slice of their elements,
            // and `&T` to a trait object that `T` implements.
            TyKind::Ref(region, mutability, inner) => {
                // An element type still open when `&w[0]` meets a `&str`
                // parameter settles from its pending `FromIterator` obligation
                // first, as rustc resolves pending obligations before unifying.
                if self.settle_open_bounds(actual_ty) {
                    return self.coerce(expected, actual, span);
                }
                if let TyKind::Ref(_, actual_mutability, actual_inner) = self.tcx().kind(actual_ty)
                {
                    // A `&` never becomes a `&mut`.
                    if mutability.is_mut() && !actual_mutability.is_mut() {
                        return actual;
                    }
                    if let (TyKind::Array(item, _), TyKind::Slice(want)) =
                        (self.tcx().kind(actual_inner), self.tcx().kind(inner))
                    {
                        if self.infcx.unify(want, item) {
                            let slice = self.tcx().intern(TyKind::Slice(want));
                            return self.tcx().intern(TyKind::Ref(region, mutability, slice));
                        }
                    }
                    if self.dyn_drops_markers(actual_inner, inner)
                        || (mutability == actual_mutability
                            && self.dyn_upcasts(actual_inner, inner))
                    {
                        return expected_ty;
                    }
                    if let TyKind::Dyn(bounds, bindings, region) = self.tcx().kind(inner) {
                        let bounds = self.with_static(bounds, region);
                        if self.dyn_coercion(actual_inner, &bounds, &bindings, span) {
                            return expected_ty;
                        }
                    }
                    // Deref coercion: `&String` as `&str`, `&Box<String>` as
                    // `&str`, `&mut Vec<i32>` as `&mut [i32]`. A `&mut` may be
                    // used as a shared reference; a `&mut` needs `DerefMut`
                    // at every step.
                    if self.deref_chain(actual_inner, inner, mutability) {
                        return expected_ty;
                    }
                    if actual_mutability.is_mut()
                        && !mutability.is_mut()
                        && self.infcx.unify(inner, actual_inner)
                    {
                        return expected_ty;
                    }
                }
                return actual;
            }
            // `Box<T>` to `Box<dyn Trait>` that `T` implements (`Arc`, `Rc`).
            TyKind::Adt(want_id, _) => {
                // `Box<[T; N]>` is a `Box<[T]>` — the array unsizes to
                // its slice, as `&[T; N]` to `&[T]` already does.
                if let (TyKind::Adt(id, substs), Some(want)) =
                    (self.tcx().kind(actual_ty), self.boxed_inner(expected_ty))
                {
                    if id == want_id {
                        if let (Some(TyKind::Array(item, _)), TyKind::Slice(elem)) = (
                            substs
                                .ty(0)
                                .map(|ty| self.tcx().kind(self.infcx.resolve(ty))),
                            self.tcx().kind(want),
                        ) {
                            if self.infcx.unify(elem, item) {
                                return expected_ty;
                            }
                        }
                    }
                }
                if let (Some((bounds, bindings)), TyKind::Adt(id, substs)) =
                    (self.boxed_dyn(expected_ty), self.tcx().kind(actual_ty))
                {
                    if id == want_id {
                        let inner = substs.ty(0).map(|ty| self.infcx.resolve(ty));
                        let want = self.boxed_inner(expected_ty);
                        if let (Some(inner), Some(want)) = (inner, want) {
                            if self.dyn_drops_markers(inner, want) || self.dyn_upcasts(inner, want)
                            {
                                return expected_ty;
                            }
                        }
                        if let Some(inner) = inner {
                            if !matches!(self.tcx().kind_ref(inner), TyKind::Dyn(..))
                                && self.dyn_coercion(inner, &bounds, &bindings, span)
                            {
                                return expected_ty;
                            }
                        }
                    }
                }
                return actual;
            }
            _ => return actual,
        }
        // A closure that captures nothing is the function it lowers to, so it
        // may be used where a `fn` pointer of the same signature is wanted.
        let fn_ptr = match self.tcx().kind(expected_ty) {
            TyKind::FnPtr(inputs, output) => Some((inputs, output)),
            _ => None,
        };
        let closure = match self.tcx().kind(actual_ty) {
            TyKind::Closure(id, _) => Some(id),
            _ => None,
        };
        if let (Some((inputs, output)), Some(id)) = (fn_ptr, closure) {
            return self.closure_to_fn_ptr(id, &inputs, output, expected_ty, actual);
        }
        let TyKind::FnDef(id, substs) = self.tcx().kind(actual_ty) else {
            return actual;
        };
        let Some(sig) = self.ctxt.fn_sig(id).cloned() else {
            return actual;
        };
        // The pointer is a safe one.
        if sig.is_unsafe || self.ctxt.pkg().def(id).kind == DefKind::ExternFn {
            return actual;
        }
        let mut pointer = self.reified(id, &substs, &sig);
        // Where the parameters choose the impl, they come first: the output may
        // be a type of that impl, as in `i32::try_from`.
        if actual_ty.has_infer(self.tcx()) {
            let kinds = (self.tcx().kind(expected_ty), self.tcx().kind(pointer));
            if let (TyKind::FnPtr(want, _), TyKind::FnPtr(have, _)) = kinds {
                let same = want.len() == have.len();
                if same && (want.iter().zip(&have)).all(|(&w, &h)| self.infcx.unify(w, h)) {
                    pointer = self.normalize(pointer);
                }
            }
        }
        if self.infcx.unify(expected, pointer) {
            // The coercion's type is its target, as Rust's: `id` as
            // `fn(&'a str) -> &'a str` is that instance, not `for<'x>`.
            // An early-bound lifetime is checked where the item is related to
            // it (the region check's outer variables).
            expected_ty
        } else {
            actual
        }
    }

    /// The `fn` pointer an item reifies to: its late-bound lifetimes bound.
    pub(super) fn reified(&self, id: DefId, substs: &Substs, sig: &FnSig) -> Ty {
        let tcx = self.tcx();
        let mut bound = LateBound::of(self.ctxt, id, &sig.inputs);
        let mut put = |ty: Ty| substs.subst(tcx, bound.fold_ty(tcx, ty));
        let inputs: Vec<Ty> = sig.inputs.iter().map(|&ty| put(ty)).collect();
        let output = put(sig.output);
        tcx.intern(TyKind::FnPtr(inputs, output))
    }

    /// An expression's type before a reifying coercion.
    pub(super) fn natural(&mut self, id: shiba_ast::NodeId) -> Option<Ty> {
        let key = self.hir(id);
        let found = self.results.reified_from.get(&key);
        found.or_else(|| self.results.expr_ty.get(&key)).copied()
    }

    /// A later array element or match arm (`natural`, before its
    /// coercion) meets `merged` as a least upper bound, as in Rust: a `fn`
    /// pointer binding a lifetime where the other names one has none.
    pub(super) fn lub_binders(&mut self, merged: Ty, natural: Ty, span: Span) -> bool {
        let tcx = self.tcx();
        let merged = self.infcx.resolve(merged);
        if !matches!(tcx.kind_ref(merged), TyKind::FnPtr(..)) {
            return false;
        }
        let natural = self.infcx.resolve(natural);
        let pointer = match tcx.kind(natural) {
            TyKind::FnPtr(..) => natural,
            TyKind::FnDef(id, substs) => {
                let Some(sig) = self.ctxt.fn_sig(id).cloned() else {
                    return false;
                };
                if sig.is_unsafe || self.ctxt.pkg().def(id).kind == DefKind::ExternFn {
                    return false;
                }
                self.reified(id, &substs, &sig)
            }
            _ => return false,
        };
        let joined = |ty| !binders_differ(tcx, merged, ty);
        if !joined(pointer) && !self.item_pointer(natural, false).is_some_and(joined) {
            let message = format!(
                "mismatched types: one type is more general than the other: `{}` and `{}`",
                self.show(pointer),
                self.show(merged)
            );
            self.emit(codes::E0710, span, message);
            return true;
        }
        false
    }

    /// `actual`, a closure, as `expected`, a `fn` pointer, when the closure
    /// captures nothing and the signatures agree; `actual` otherwise.
    ///
    /// A capturing closure is a value with an environment, so it cannot be a
    /// `fn` pointer: it stays `E0710`, as in Rust.
    pub(super) fn closure_to_fn_ptr(
        &mut self,
        id: DefId,
        inputs: &[Ty],
        output: Ty,
        expected: Ty,
        actual: Ty,
    ) -> Ty {
        let empty = self
            .results
            .closure_captures
            .get(&id)
            .is_some_and(Vec::is_empty);
        let Some((params, ret)) = self.results.closure_sigs.get(&id).cloned() else {
            return actual;
        };
        if !empty || params.len() != inputs.len() {
            return actual;
        }
        for (param, want) in params.iter().zip(inputs) {
            if !self.infcx.unify(*param, *want) {
                return actual;
            }
        }
        if self.infcx.unify(ret, output) {
            return expected;
        }
        actual
    }

    /// `dyn A + Send` as `dyn A`: the same principal trait and
    /// bindings, fewer marker traits; the vtable is the same.
    pub(super) fn dyn_drops_markers(&self, actual: Ty, expected: Ty) -> bool {
        let tcx = self.tcx();
        let (TyKind::Dyn(have, have_bindings, ..), TyKind::Dyn(want, want_bindings, ..)) = (
            tcx.kind(self.infcx.resolve(actual)),
            tcx.kind(self.infcx.resolve(expected)),
        ) else {
            return false;
        };
        let marker = |bound: &TraitRef| {
            matches!(
                self.ctxt.lang_name(bound.trait_),
                Some("Send" | "Sync" | "Static")
            )
        };
        let principal = |bounds: &[TraitRef]| bounds.iter().find(|b| !marker(b)).cloned();
        // The region check compares the lifetimes.
        let known = |ty: Ty| crate::impls::Erase.fold_ty(tcx, self.infcx.resolve(ty));
        let same = |a: &TraitRef, b: &TraitRef| {
            a.trait_ == b.trait_
                && a.substs.tys().count() == b.substs.tys().count()
                && (a.substs.tys().zip(b.substs.tys())).all(|(a, b)| known(a) == known(b))
        };
        let bindings = have_bindings.len() == want_bindings.len()
            && (have_bindings.iter().zip(&want_bindings))
                .all(|(a, b)| a.0 == b.0 && known(a.1) == known(b.1));
        let (Some(have_principal), Some(want_principal)) = (principal(&have), principal(&want))
        else {
            return false;
        };
        // Other markers, or the same in another order; not other lifetimes only.
        (have.iter().map(|b| b.trait_)).ne(want.iter().map(|b| b.trait_))
            && bindings
            && same(&have_principal, &want_principal)
            && have
                .first()
                .is_some_and(|first| same(first, &have_principal))
            && want
                .first()
                .is_some_and(|first| same(first, &want_principal))
            && want
                .iter()
                .filter(|b| marker(b))
                .all(|b| have.iter().any(|h| h.trait_ == b.trait_))
    }

    /// `actual` is a `dyn` that upcasts to the `dyn` `expected`.
    pub(super) fn dyn_upcasts(&self, actual: Ty, expected: Ty) -> bool {
        let tcx = self.tcx();
        let (TyKind::Dyn(have, have_bindings, ..), TyKind::Dyn(want, want_bindings, ..)) = (
            tcx.kind(self.infcx.resolve(actual)),
            tcx.kind(self.infcx.resolve(expected)),
        ) else {
            return false;
        };
        let principal = |bounds: &[TraitRef]| {
            bounds
                .iter()
                .find(|reference| !self.is_auto_trait(reference.trait_))
                .map(|reference| reference.trait_)
        };
        principal(&have) != principal(&want)
            && principal(&want).is_some()
            && self.dyn_upcast(&have, &have_bindings, &want, &want_bindings)
    }

    /// `ty` is a `Box<[T]>` (`Arc`, `Rc`).
    pub(super) fn boxed_slice(&self, ty: Ty) -> bool {
        self.boxed_inner(ty)
            .is_some_and(|inner| matches!(self.tcx().kind_ref(inner), TyKind::Slice(_)))
    }

    /// A `Box` of `from` becomes a `Box` of `want` by an unsizing the
    /// backends lower: `T` to `dyn`, `[T; N]` to `[T]`, `dyn` to its supertrait.
    pub(super) fn boxed_unsizing(&self, want: Ty, from: Ty) -> bool {
        let inner = self.boxed_inner(from);
        if self.boxed_dyn(want).is_some() {
            return match (self.boxed_dyn(from), self.boxed_inner(want), inner) {
                (None, ..) => true,
                (Some(_), Some(want), Some(from)) => self.dyn_upcasts(from, want),
                _ => false,
            };
        }
        self.boxed_slice(want)
            && inner.is_some_and(|inner| matches!(self.tcx().kind_ref(inner), TyKind::Array(..)))
    }

    /// The `T` of a `Box<T>` (`Arc<T>`, `Rc<T>`).
    pub(super) fn boxed_inner(&self, ty: Ty) -> Option<Ty> {
        match self.tcx().kind(ty) {
            TyKind::Adt(id, substs) if probe::is_unsize_ptr(self.ctxt, id) => {
                substs.ty(0).map(|ty| self.infcx.resolve(ty))
            }
            _ => None,
        }
    }

    /// Report `E0743` when a value is turned into a `dyn` of a trait whose
    /// methods a vtable cannot hold.
    pub(super) fn check_object_safe(&mut self, ty: Ty, span: Span) {
        let (bounds, bindings) = match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) => match self.tcx().kind(inner) {
                TyKind::Dyn(bounds, bindings, ..) => (bounds, bindings),
                _ => return,
            },
            // A cast's target is the bare `dyn G`.
            TyKind::Dyn(bounds, bindings, _) => (bounds, bindings),
            _ => match self.boxed_dyn(ty) {
                Some(found) => found,
                None => return,
            },
        };
        let bound: Vec<DefId> = bindings.iter().map(|&(assoc, _)| assoc).collect();
        for reference in bounds {
            if let Some(reason) = object_violation(self.ctxt, reference.trait_, &bound) {
                let name = self.tcx().def_name(reference.trait_);
                let message = format!("`{name}` cannot be used as `dyn {name}`: {reason}");
                self.emit(codes::E0743, span, message);
            }
        }
    }

    /// Whether every bound of a `dyn` type may be a trait object.
    pub(super) fn dyn_object_safe(&self, ty: Ty) -> bool {
        let Some((bounds, bindings)) = self.boxed_dyn(ty) else {
            return true;
        };
        let bound: Vec<DefId> = bindings.iter().map(|&(assoc, _)| assoc).collect();
        bounds
            .iter()
            .all(|reference| object_violation(self.ctxt, reference.trait_, &bound).is_none())
    }

    /// Whether `concrete` implements every trait of a trait object. What is not certain yet is
    /// asked again at the end of the body.
    fn unsizes_to(&mut self, concrete: Ty, bounds: &[TraitRef], span: Span) -> bool {
        if bounds.is_empty() {
            return false;
        }
        // `|x: u8| 5` gives what the impl wants, or something that does not fit.
        let is_open = self.has_open_closure(concrete);
        let mut unsure = Vec::new();
        let holds = bounds.iter().all(|reference| {
            let obligation = TraitRef {
                trait_: reference.trait_,
                self_ty: concrete,
                substs: reference.substs.clone(),
            };
            let solver = self.solver();
            match solver.select(&obligation, &self.param_env) {
                Err(SelectionError::NotImplemented) => false,
                // The impl this obligation selects carries the
                // same implicit `Sized` its parameters have, so `W<dyn Both>`
                // through `impl<T> Speak for W<T>` is rustc's E0277 — the
                // parameter `T` would be a `dyn`, and the coercion is the only
                // place that is decided.
                Ok(ImplSource::Impl(id, substs)) => {
                    if is_open {
                        unsure.push(reference);
                    }
                    solver.params_are_sized(id, &substs, &self.param_env)
                }
                Ok(_) if !is_open => true,
                Ok(_) | Err(_) => {
                    unsure.push(reference);
                    true
                }
            }
        });
        if holds {
            for reference in unsure {
                // One with an associated type is asked for already.
                let asked = self.obligations.iter().any(|(bound, at, ..)| {
                    *at == span && bound.trait_ == reference.trait_ && bound.self_ty == concrete
                });
                if !asked {
                    self.push_dyn_bound(concrete, reference, span);
                }
            }
        }
        holds
    }

    /// Whether `concrete` may be coerced to a `dyn` of `bounds`, recording the
    /// bounds it has to meet as obligations when they cannot be decided here: an
    /// inference variable is unknown until the body ends, and a closure's
    /// captures are only settled then, where a `Send`/`Sync`/`Static` failure
    /// reads better as `E0747`/`E0748` than as a type mismatch.
    pub(super) fn dyn_coercion(
        &mut self,
        concrete: Ty,
        bounds: &[TraitRef],
        bindings: &[(DefId, Ty)],
        span: Span,
    ) -> bool {
        // `dyn Iterator<Item = u32>`: the concrete type's `Item` must be
        // `u32`, checked (and inferred) as a where-clause binding is. That of a
        // `dyn DoubleEndedIterator<Item = u32>` is its supertrait's.
        if !bindings.is_empty() {
            let of_concrete = |reference: &TraitRef| TraitRef {
                self_ty: concrete,
                ..reference.clone()
            };
            let all = elaborate(self.ctxt, bounds.iter().map(of_concrete).collect());
            for reference in all.iter().filter(|one| one.self_ty == concrete) {
                let pkg = self.ctxt.pkg();
                let bound: Vec<Binding> = bindings
                    .iter()
                    .filter(|&&(assoc, _)| pkg.def(assoc).parent == Some(reference.trait_))
                    .map(|&(assoc, value)| Binding {
                        bound: reference.clone(),
                        assoc,
                        value,
                    })
                    .collect();
                if !bound.is_empty() {
                    (self.obligations).push((reference.clone(), span, bound, None));
                }
            }
            self.bind_new_associated();
        }
        // A callable's signature is the `dyn Fn*(A) -> B`'s.
        for reference in bounds {
            if !self.is_fn_family(reference.trait_) {
                continue;
            }
            let Some(sig) = self.solver().callable_sig(concrete) else {
                continue;
            };
            let wanted: Vec<Ty> = reference.substs.tys().collect();
            // An arity mismatch is its own error (rustc's E0593), not a
            // lifetime relation that could not be made. Both sides hold
            // `(Args, Output)`, so the arity is the first element's tuple.
            let arity = |ty: Ty| match self.tcx().kind(self.infcx.resolve(ty)) {
                TyKind::Tuple(items) => items.len(),
                TyKind::Unit => 0,
                _ => 1,
            };
            let (Some(&have_args), Some(&want_args)) = (sig.first(), wanted.first()) else {
                continue;
            };
            let (have, want_n) = (arity(have_args), arity(want_args));
            // Only a concrete closure or `fn` has an arity of its own;
            // a `dyn Fn()` source is a type mismatch (rustc's E0308).
            let concrete_kind = self.tcx().kind(self.normalize(concrete));
            let callable = matches!(
                concrete_kind,
                TyKind::Closure(..) | TyKind::FnPtr(..) | TyKind::FnDef(..)
            );
            if have != want_n && callable {
                let name = self.show(concrete);
                let message = format!(
                    "`{name}` takes {have} argument(s), but the `dyn` bound needs {want_n}"
                );
                self.emit(codes::E0814, span, message);
                self.arity_spans.push(span);
                return false;
            }
            // A `!` output is not `Fn(A) -> B`'s `Output`: that is an
            // associated-type equality, which `!` does not coerce into (rustc's
            // E0271). An unknown output is still an inference variable.
            let never_output = sig.last().zip(wanted.last()).is_some_and(|(&have, &want)| {
                self.is_never(have)
                    && !self.is_never(want)
                    && !matches!(
                        self.tcx().kind_ref(self.infcx.resolve(want)),
                        TyKind::Infer(_)
                    )
            });
            if never_output {
                let name = self.show(concrete);
                let want = wanted.last().map(|&ty| self.show(ty)).unwrap_or_default();
                let message =
                    format!("`{name}` never returns, but the `dyn` bound promises `{want}`");
                self.emit(codes::E0815, span, message);
                self.never_output_spans.push(span);
                return false;
            }
            if !sig
                .iter()
                .zip(&wanted)
                .all(|(&have, &want)| self.infcx.unify(want, have))
            {
                return false;
            }
        }
        if concrete.has_infer(self.tcx()) {
            for reference in bounds {
                self.push_dyn_bound(concrete, reference, span);
            }
            return true;
        }
        if !matches!(self.tcx().kind_ref(concrete), TyKind::Closure(..)) {
            // The source of an unsizing must be `Sized`; `[u8]`, `str`
            // and `dyn` are already unsized, so there is nothing to erase.
            if matches!(
                self.tcx().kind_ref(self.normalize(concrete)),
                TyKind::Slice(_) | TyKind::Str | TyKind::Dyn(..)
            ) {
                return false;
            }
            // A `?Sized` parameter may be unsized, so erasing it
            // to a `dyn` would run the wrong method — rustc's E0277.
            if self.param_is_relaxed(concrete) {
                let message = format!(
                    "`{}` may be unsized, so it cannot be erased to a `dyn` here",
                    self.show(concrete)
                );
                self.emit(codes::E0744, span, message);
                return false;
            }
            return self.unsizes_to(concrete, bounds, span);
        }
        // The other bounds decide now; the auto traits wait for the end of the
        // body, where the closure's captures are known.
        let (autos, others): (Vec<TraitRef>, Vec<TraitRef>) = bounds
            .iter()
            .cloned()
            .partition(|reference| self.is_auto_trait(reference.trait_));
        if !others.is_empty() && !self.unsizes_to(concrete, &others, span) {
            return false;
        }
        for reference in &autos {
            self.push_dyn_bound(concrete, reference, span);
        }
        true
    }

    /// Record `concrete: bound` for the end of the body.
    pub(super) fn push_dyn_bound(&mut self, concrete: Ty, reference: &TraitRef, span: Span) {
        let obligation = TraitRef {
            trait_: reference.trait_,
            self_ty: concrete,
            substs: reference.substs.clone(),
        };
        self.obligations.push((obligation, span, Vec::new(), None));
        self.dyn_spans.push(span);
    }

    /// Require `ty: Copy` at the end of the body, for a repeat's
    /// operand. Deferred, not answered here: `[None; 3]`'s element type is
    /// still open.
    pub(super) fn push_copy_bound(&mut self, ty: Ty, span: Span) {
        let Some(copy) = self.obligation("Copy", ty, &[]) else {
            return;
        };
        self.obligations.push((copy, span, Vec::new(), None));
    }

    /// Whether `expr` is a path to a `const` item, which `[C; N]`
    /// copies whatever its type.
    pub(super) fn is_const_path(&self, expr: &HirExpr) -> bool {
        let ExprKind::Res(res, _) = &expr.kind else {
            return false;
        };
        res.def().is_some_and(|id| {
            matches!(
                self.ctxt.pkg().def(id).kind,
                DefKind::Const | DefKind::AssocConst
            )
        })
    }

    /// Whether `trait_` is `Fn`, `FnMut` or `FnOnce`.
    pub(super) fn is_fn_family(&self, trait_: DefId) -> bool {
        matches!(self.ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
    }

    /// Whether `trait_` is one of the auto traits.
    pub(super) fn is_auto_trait(&self, trait_: DefId) -> bool {
        matches!(
            self.ctxt.lang_name(trait_),
            Some("Send" | "Sync" | "Static")
        )
    }

    pub(super) fn is_primitive(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Int(_)
                | TyKind::Uint(_)
                | TyKind::Float(_)
                | TyKind::Bool
                | TyKind::Char
                | TyKind::Infer(_)
        )
    }

    /// Whether `a` and `b` have the same outermost shape (or one is unknown).
    pub(super) fn same_head(&self, a: Ty, b: Ty) -> bool {
        let (a, b) = (self.infcx.resolve(a), self.infcx.resolve(b));
        match (self.tcx().kind(a), self.tcx().kind(b)) {
            // A literal is never a struct (`p * 3`).
            (TyKind::Infer(_), other) | (other, TyKind::Infer(_))
                if matches!(other, TyKind::Adt(..) | TyKind::Ref(..) | TyKind::Tuple(_)) =>
            {
                let var = if matches!(self.tcx().kind_ref(a), TyKind::Infer(_)) {
                    a
                } else {
                    b
                };
                !matches!(
                    self.infcx.var_kind_of(var),
                    Some(VarKind::Int | VarKind::Float)
                )
            }
            (TyKind::Infer(_), _) | (_, TyKind::Infer(_)) => true,
            (TyKind::Adt(x, _), TyKind::Adt(y, _)) => x == y,
            (TyKind::Ref(_, _, x), TyKind::Ref(_, _, y)) => self.same_head(x, y),
            (x, y) => std::mem::discriminant(&x) == std::mem::discriminant(&y),
        }
    }

    /// Two type parameters that are not the same one: `A == B` does not make
    /// them one type, it asks for `A: PartialEq<B>`.
    pub(super) fn distinct_params(&self, a: Ty, b: Ty) -> bool {
        match (
            self.tcx().kind(self.infcx.resolve(a)),
            self.tcx().kind(self.infcx.resolve(b)),
        ) {
            (TyKind::Param(x, _), TyKind::Param(y, _)) => x != y,
            _ => false,
        }
    }

    pub(super) fn is_numeric(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) | TyKind::Infer(_)
        )
    }

    pub(super) fn is_unit(&self, ty: Ty) -> bool {
        matches!(self.tcx().kind_ref(self.infcx.resolve(ty)), TyKind::Unit)
    }

    pub(super) fn is_never(&self, ty: Ty) -> bool {
        matches!(self.tcx().kind_ref(self.infcx.resolve(ty)), TyKind::Never)
    }

    /// Whether `ty` is or holds a `dyn` anywhere.
    pub(super) fn mentions_dyn(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        let mut stack = vec![self.infcx.resolve(ty)];
        while let Some(ty) = stack.pop() {
            if matches!(tcx.kind_ref(ty), TyKind::Dyn(..)) {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    }

    pub(super) fn is_unsized(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..)
        )
    }
}
