//! Patterns.

use super::{
    codes, exhaust, is_rest_pat, object_violation, probe, BindingMode, ByRef, Checker, DefId,
    DefKind, Diagnostic, Fix, HirPat, Lit, Mutability, PatKind, Region, Res, Span, Symbol, Ty,
    TyKind, UintTy, VarKind,
};

impl Checker<'_, '_> {
    // ---- patterns ---------------------------------------------------------

    pub(super) fn check_pat(&mut self, pat: &HirPat, expected: Ty) {
        self.check_pat_mode(pat, expected, BindingMode::default());
    }

    /// Check a pattern in a position that must match every value.
    pub(super) fn check_pat_irrefutable(&mut self, pat: &HirPat, expected: Ty, context: &str) {
        self.check_pat_irrefutable_mode(pat, expected, BindingMode::default(), context);
    }

    pub(super) fn check_pat_irrefutable_mode(
        &mut self,
        pat: &HirPat,
        expected: Ty,
        mode: BindingMode,
        context: &str,
    ) {
        // `!` coerces to any type, so a diverging initializer
        // (`(a, b) = return 5`) types as a fresh variable, as rustc's does and
        // not as `!` the pattern could not match. A destructuring assignment
        // already has its places typed, so rustc accepts it outright.
        let diverges = matches!(
            self.tcx().kind_ref(self.infcx.resolve(expected)),
            TyKind::Never
        );
        // A bare binding or `_` constrains nothing, so `let x = return 5` and
        // `let _ = return 5` need no annotation; rustc accepts both.
        if diverges && (mode.exact || !Self::structural(pat)) {
            return;
        }
        let expected = if diverges {
            self.infcx.var_at(VarKind::General, pat.span)
        } else {
            expected
        };
        let before = self.sink.diagnostics().len();
        self.check_pat_mode(pat, expected, mode);
        // A pattern that already failed to check would only double-report.
        if self.sink.diagnostics().len() > before {
            return;
        }
        // Nothing the pattern names gives the variable its type (`let (a, b) =
        // return 5`), so rustc asks for an annotation (E0284).
        if diverges && self.infcx.resolve(expected).has_infer(self.tcx()) {
            self.emit(
                codes::E0722,
                pat.span,
                "this type is never constrained; annotate it or use turbofish",
            );
            return;
        }
        // A type that has its own error says nothing of its patterns.
        let unknown = self.infcx.resolve(expected).has_error(self.tcx());
        if !unknown && !self.pat_irrefutable(pat, expected) {
            let message = format!("this {context} pattern can fail to match; use `match` instead");
            self.emit(codes::E0336, pat.span, message);
        }
    }

    /// The type `pats` match a value of type `ty` as. What never gives a value is of any type,
    /// so the patterns say which.
    pub(super) fn matched_ty<'p>(
        &mut self,
        ty: Ty,
        pats: impl IntoIterator<Item = &'p HirPat>,
    ) -> Ty {
        let any = |pat: &&HirPat| matches!(pat.kind, PatKind::Wild | PatKind::Bind(_, _, _, None));
        match pats.into_iter().find(|pat| !any(pat)) {
            Some(pat) if self.is_never(ty) => self.infcx.var_at(VarKind::General, pat.span),
            _ => ty,
        }
    }

    /// Whether `pat` has a shape of its own (a tuple, struct, slice …), so its
    /// parts give an inferred type something to unify with.
    pub(super) fn structural(pat: &HirPat) -> bool {
        match &pat.kind {
            PatKind::Bind(_, _, _, None) | PatKind::Wild | PatKind::Rest => false,
            PatKind::Bind(_, _, _, Some(inner)) => Self::structural(inner),
            PatKind::Ref(_, inner) => Self::structural(inner),
            _ => true,
        }
    }

    pub(super) fn check_pat_mode(&mut self, pat: &HirPat, expected: Ty, mode: BindingMode) {
        let mut expected = expected;
        let mut mode = mode;
        // Match ergonomics: a pattern that is not a `&` pattern against a
        // reference peels every reference layer and binds by reference, as
        // Rust's default binding modes do.
        let resolved = self.infcx.resolve(expected);
        // A string literal is itself a `&str`, so it matches one unpeeled,
        // but peels to a `String`; each or-alternative peels for
        // itself; a plain binding binds the outermost reference itself.
        let peel = match pat.kind {
            PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => {
                self.is_string(Some(self.peel_refs(resolved)))
            }
            // A `&str` constant matches exactly as a string literal
            // does — it is itself the `&str`, so it peels no reference.
            PatKind::Res(_) if self.str_const(pat) => {
                self.is_string(Some(self.peel_refs(resolved)))
            }
            _ => !matches!(
                pat.kind,
                PatKind::Ref(..)
                    | PatKind::Wild
                    | PatKind::Rest
                    | PatKind::Bind(..)
                    | PatKind::Or(_)
                    | PatKind::Lit(Lit::ByteStr(_))
            ),
        };
        // A shape needs the type, which a pending bound may give (`collect` into
        // `Vec<_>`).
        let resolved = if peel && self.settle_open_receiver(resolved) {
            self.infcx.resolve(expected)
        } else {
            resolved
        };
        if peel && !mode.exact {
            let mut shared = false;
            let mut peeled = 0;
            let mut static_ref = false;
            let mut resolved = resolved;
            for _ in 0..8 {
                let TyKind::Ref(region, mutability, inner) = self.tcx().kind(resolved) else {
                    break;
                };
                shared |= matches!(mutability, Mutability::Not);
                // Only a shared peel: a binding into `&'static mut` is a
                // reborrow that must not outlive the borrow it came from.
                static_ref = peeled == 0
                    && matches!(region, Region::Static)
                    && matches!(mutability, Mutability::Not);
                peeled += 1;
                expected = inner;
                resolved = self.infcx.resolve(inner);
            }
            if peeled > 0 {
                // Rust's rule: `&mut &T` binds `&`.
                mode = BindingMode {
                    by_ref: Some(if shared {
                        Mutability::Not
                    } else {
                        Mutability::Mut
                    }),
                    static_ref,
                    exact: false,
                };
            }
        }
        let key = self.hir(pat.id);
        self.results.pat_ty.insert(key, expected);
        match &pat.kind {
            PatKind::Wild | PatKind::Rest => {}
            // A `String` matches a string literal by its text.
            PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)) if self.is_string(Some(expected)) => {}
            PatKind::Lit(lit) => {
                let mut ty = self.lit_ty(lit, pat.span, Some(expected));
                // `b"…"` against `&[u8; N]` is that array.
                if let (Lit::ByteStr(bytes), TyKind::Ref(_, Mutability::Not, inner)) =
                    (lit, self.tcx().kind(self.infcx.resolve(expected)))
                {
                    if let TyKind::Array(..) = self.tcx().kind(self.infcx.resolve(inner)) {
                        let byte = self.tcx().uint(UintTy::U8);
                        let len = self.tcx().const_usize(bytes.len() as u64);
                        let array = self.tcx().intern(TyKind::Array(byte, len));
                        ty = self
                            .tcx()
                            .intern(TyKind::Ref(Region::Static, Mutability::Not, array));
                    }
                }
                self.pat_expect(expected, ty, pat.span);
            }
            PatKind::Range(low, high, _) => {
                for bound in [low, high] {
                    let key = self.hir(bound.id);
                    self.results.pat_ty.insert(key, expected);
                    let ty = match &bound.kind {
                        PatKind::Wild => continue,
                        PatKind::Lit(
                            Lit::Bool(_) | Lit::Str(_) | Lit::RawStr(_) | Lit::ByteStr(_),
                        ) => {
                            let message = "a range bound must be a number or a `char`";
                            self.emit(codes::E0710, bound.span, message);
                            self.error_ty()
                        }
                        PatKind::Lit(lit) => self.lit_ty(lit, bound.span, Some(expected)),
                        PatKind::Res(res)
                            if res.def().is_some_and(|id| {
                                matches!(
                                    self.ctxt.pkg().def(id).kind,
                                    DefKind::Const | DefKind::AssocConst
                                )
                            }) =>
                        {
                            self.pat_res_ty(*res, bound.span)
                        }
                        PatKind::Res(Res::Err) => self.error_ty(),
                        _ => {
                            let message = "a range bound must be a literal or a constant";
                            self.emit(codes::E0710, bound.span, message);
                            self.error_ty()
                        }
                    };
                    self.pat_expect(expected, ty, bound.span);
                }
            }
            PatKind::Bind(by_ref, _, local, sub) => {
                // An explicit `ref` under a by-ref default binds one reference
                // (Rust 2021); `ref mut` behind `&` is borrowck's.
                let by_ref = match (*by_ref, mode.by_ref) {
                    (ByRef::Yes(Mutability::Not), Some(Mutability::Not)) | (ByRef::No, _) => {
                        mode.by_ref
                    }
                    (ByRef::Yes(mutability), _) => Some(mutability),
                };
                let bound = match by_ref {
                    Some(mutability) if by_ref != mode.by_ref => {
                        self.tcx()
                            .intern(TyKind::Ref(Region::Erased, mutability, expected))
                    }
                    Some(mutability) => {
                        let region = if mode.static_ref {
                            Region::Static
                        } else {
                            Region::Erased
                        };
                        self.tcx().intern(TyKind::Ref(region, mutability, expected))
                    }
                    None => expected,
                };
                // A `dyn` of a trait that is not object safe is `E0743` already.
                let reported = match self.tcx().kind(self.infcx.resolve(bound)) {
                    TyKind::Dyn(bounds, bindings, ..) => {
                        let bound: Vec<DefId> = bindings.iter().map(|&(assoc, _)| assoc).collect();
                        bounds.iter().any(|reference| {
                            object_violation(self.ctxt, reference.trait_, &bound).is_some()
                        })
                    }
                    _ => false,
                };
                if !reported && self.is_unsized(bound) {
                    let message = format!(
                        "a local cannot have the unsized type `{}`",
                        self.show(bound)
                    );
                    self.emit(codes::E0726, pat.span, message);
                }
                self.set_local(*local, bound);
                if let Some(sub) = sub {
                    self.check_pat_mode(sub, expected, mode);
                }
            }
            PatKind::Res(res) => {
                if self.option_pat_on_result(expected, pat).is_some() {
                    return;
                }
                let ty = self.pat_res_ty(*res, pat.span);
                self.pat_expect(expected, ty, pat.span);
            }
            PatKind::TupleStruct(res, pats) => {
                // The payload is the `Ok` one, so nothing cascades.
                if let Some(ok) = self.option_pat_on_result(expected, pat) {
                    for sub in pats {
                        self.check_pat_mode(sub, ok, mode);
                    }
                    return;
                }
                if matches!(res, Res::Err) {
                    // Unresolved path: its fields are unknown, not wrong.
                    for sub in pats {
                        let error = self.error_ty();
                        self.check_pat_mode(sub, error, mode);
                    }
                    return;
                }
                let ty = self.pat_res_ty(*res, pat.span);
                self.pat_expect(expected, ty, pat.span);
                let defs = self.pat_variant_field_defs(*res);
                let fields: Vec<(Option<DefId>, Ty)> = self
                    .pat_variant_fields(*res, ty)
                    .into_iter()
                    .enumerate()
                    .map(|(index, (_, ty))| (defs.get(index).copied(), ty))
                    .collect();
                self.check_fields(pats, &fields, pat.span, mode);
            }
            PatKind::Struct(Res::Err, fields, _) => {
                for (_, sub) in fields {
                    let error = self.error_ty();
                    self.check_pat_mode(sub, error, mode);
                }
            }
            PatKind::Struct(res, fields, rest) => {
                let ty = self.pat_res_ty(*res, pat.span);
                self.pat_expect(expected, ty, pat.span);
                let declared = self.pat_variant_fields(*res, ty);
                for (name, sub) in fields {
                    if let Some((_, field_ty)) =
                        declared.iter().find(|(field, _)| *field == name.name)
                    {
                        if let Some(field) = self.field_def(*res, name.name) {
                            self.check_visible(field, name.span);
                        }
                        self.check_pat_mode(sub, *field_ty, mode);
                    } else {
                        let message = format!("`{}` has no field `{}`", self.show(ty), name.name);
                        self.emit(codes::E0721, name.span, message);
                    }
                }
                if !rest {
                    for (field, _) in &declared {
                        if fields.iter().any(|(name, _)| name.name == *field) {
                            continue;
                        }
                        let message = format!("the field `{field}` is missing from this pattern");
                        self.emit(codes::E0720, pat.span, message);
                    }
                }
            }
            PatKind::Tuple(pats) => {
                let resolved = self.infcx.resolve(expected);
                let rest = self.one_rest(pats);
                if pats.is_empty() {
                    // `()` is `TyKind::Unit`, never an empty tuple.
                    let unit = self.tcx().unit();
                    self.pat_expect(expected, unit, pat.span);
                } else if let TyKind::Tuple(items) = self.tcx().kind(resolved) {
                    // `..` stands for the missing middle fields.
                    let fixed = pats.len() - usize::from(rest);
                    if rest && fixed > items.len() {
                        self.arity_error(fixed, items.len(), expected, pat.span);
                        for sub in pats {
                            let error = self.error_ty();
                            self.check_pat_mode(sub, error, mode);
                        }
                    } else if rest {
                        for (index, sub) in shiba_hir::positional(pats, items.len()) {
                            self.check_pat_mode(sub, items[index], mode);
                        }
                    } else {
                        if items.len() != pats.len() {
                            self.arity_error(pats.len(), items.len(), expected, pat.span);
                        }
                        for (sub, item) in pats.iter().zip(items) {
                            self.check_pat_mode(sub, item, mode);
                        }
                    }
                } else if rest {
                    let message =
                        "`..` in a tuple pattern needs the tuple's type known here; annotate it";
                    self.emit(codes::E0334, pat.span, message.to_string());
                    for sub in pats {
                        let error = self.error_ty();
                        self.check_pat_mode(sub, error, mode);
                    }
                } else {
                    let mut items = Vec::with_capacity(pats.len());
                    for _ in pats {
                        items.push(self.infcx.var_at(VarKind::General, pat.span));
                    }
                    let ty = self.tcx().intern(TyKind::Tuple(items.clone()));
                    self.pat_expect(expected, ty, pat.span);
                    for (sub, item) in pats.iter().zip(items) {
                        self.check_pat_mode(sub, item, mode);
                    }
                }
            }
            PatKind::Slice(pats) => {
                let resolved = self.infcx.resolve(expected);
                let rest = pats.iter().any(is_rest_pat);
                let fixed = pats.len() - usize::from(rest);
                // The skipped part's type: `[T; N-k]` of an array, `[T]` of a slice.
                let (elem, skipped) = match self.tcx().kind(resolved) {
                    TyKind::Array(inner, len) => {
                        let known = self.tcx().const_value(len);
                        // A length still inferred is the pattern's.
                        let fits = match known {
                            Some(len) if rest => fixed as u64 <= len,
                            Some(len) => pats.len() as u64 == len,
                            // Rust's E0730: no `..` on an array of generic length.
                            None if rest => {
                                let message = format!(
                                    "`..` needs an array of known length, not `{}`; match a slice (`&a[..]`) instead",
                                    self.show(resolved)
                                );
                                self.emit(codes::E0334, pat.span, message);
                                true
                            }
                            None => self
                                .infcx
                                .unify(len, self.tcx().const_usize(pats.len() as u64)),
                        };
                        if !fits {
                            let len = known.unwrap_or(0) as usize;
                            self.arity_error(fixed, len, expected, pat.span);
                        }
                        let skipped = known.filter(|_| fits).map(|len| {
                            let left = self.tcx().const_usize(len - fixed as u64);
                            self.tcx().intern(TyKind::Array(inner, left))
                        });
                        (inner, skipped)
                    }
                    TyKind::Slice(inner) => (inner, Some(resolved)),
                    _ => {
                        let elem = self.infcx.var_at(VarKind::General, pat.span);
                        let ty = self.tcx().intern(TyKind::Slice(elem));
                        self.pat_expect(expected, ty, pat.span);
                        (elem, Some(ty))
                    }
                };
                for sub in pats {
                    // `rest @ ..` binds the elements `..` skips, by the pattern's mode.
                    if let (true, PatKind::Bind(_, _, local, _)) = (is_rest_pat(sub), &sub.kind) {
                        let ty = self.rest_ty(skipped, mode, sub.span);
                        let key = self.hir(sub.id);
                        self.results.pat_ty.insert(key, ty);
                        self.set_local(*local, ty);
                        continue;
                    }
                    self.check_pat_mode(sub, elem, mode);
                }
            }
            PatKind::Ref(mutability, sub) => {
                let resolved = self.infcx.resolve(expected);
                let (held, inner) = match self.tcx().kind(resolved) {
                    TyKind::Ref(_, held, inner) => (Some(held), inner),
                    _ => (None, self.infcx.var_at(VarKind::General, pat.span)),
                };
                if held != Some(*mutability) {
                    let ty = self
                        .tcx()
                        .intern(TyKind::Ref(Region::Erased, *mutability, inner));
                    self.pat_expect(expected, ty, pat.span);
                }
                self.check_pat_mode(sub, inner, BindingMode::default());
            }
            PatKind::Or(alts) => {
                for alt in alts {
                    self.check_pat_mode(alt, expected, mode);
                }
                self.check_or_bindings(alts, pat.span);
            }
        }
    }

    /// The type `rest @ ..` binds: the skipped part (`[T; N-k]` or `[T]`),
    /// by value or behind the peeled reference, as in Rust; `E0334` for a
    /// by-value `[T]`, which Rust cannot bind either.
    pub(super) fn rest_ty(&mut self, skipped: Option<Ty>, mode: BindingMode, span: Span) -> Ty {
        // `None` after a length error.
        let Some(skipped) = skipped else {
            return self.error_ty();
        };
        let Some(mutability) = mode.by_ref else {
            if matches!(self.tcx().kind_ref(skipped), TyKind::Slice(_)) {
                let message = "`rest @ ..` on a slice by value would bind an unsized `[T]`; match a reference to the slice";
                self.emit(codes::E0334, span, message.to_string());
                return self.error_ty();
            }
            return skipped;
        };
        let region = if mode.static_ref {
            Region::Static
        } else {
            Region::Erased
        };
        self.tcx().intern(TyKind::Ref(region, mutability, skipped))
    }

    /// Check the sub-patterns of a tuple or tuple-struct pattern.
    /// Check each positional sub-pattern of a tuple-struct pattern against its
    /// field, reporting a private field it names (`E0407`).
    pub(super) fn check_fields(
        &mut self,
        pats: &[HirPat],
        fields: &[(Option<DefId>, Ty)],
        span: Span,
        mode: BindingMode,
    ) {
        self.one_rest(pats);
        let rest = pats
            .iter()
            .position(|pat| matches!(pat.kind, PatKind::Rest));
        let fixed = pats.len() - usize::from(rest.is_some());
        if if rest.is_some() {
            fixed > fields.len()
        } else {
            fixed != fields.len()
        } {
            let message = format!(
                "this pattern has {fixed} fields, but the type has {}",
                fields.len()
            );
            self.emit(codes::E0334, span, message);
        }
        let Some(rest) = rest else {
            for (sub, &(field, field_ty)) in pats.iter().zip(fields) {
                self.check_field_visible(field, sub);
                self.check_pat_mode(sub, field_ty, mode);
            }
            return;
        };
        // Patterns before `..` count from the front, those after from the end.
        let tail = pats.len() - rest - 1;
        for (sub, &(field, field_ty)) in pats[..rest].iter().zip(fields) {
            self.check_field_visible(field, sub);
            self.check_pat_mode(sub, field_ty, mode);
        }
        for (offset, sub) in pats[rest + 1..].iter().enumerate() {
            let index = fields.len().checked_sub(tail - offset);
            let (field, field_ty) = index
                .and_then(|index| fields.get(index))
                .copied()
                .unwrap_or((None, self.error_ty()));
            self.check_field_visible(field, sub);
            self.check_pat_mode(sub, field_ty, mode);
        }
    }

    /// `E0407` when a sub-pattern names a field that is private here. `_` and
    /// `..` name no field, so `W(_)` and `W(..)` stay legal.
    pub(super) fn check_field_visible(&mut self, field: Option<DefId>, pat: &HirPat) {
        if matches!(pat.kind, PatKind::Wild | PatKind::Rest) {
            return;
        }
        if let Some(field) = field {
            self.check_visible(field, pat.span);
        }
    }

    /// Whether a tuple or tuple-struct pattern has a `..`; `E0334` on
    /// a second, as Rust.
    pub(super) fn one_rest(&mut self, pats: &[HirPat]) -> bool {
        let mut rests = pats.iter().filter(|pat| matches!(pat.kind, PatKind::Rest));
        let rest = rests.next().is_some();
        for extra in rests {
            let message = "`..` can be used only once in a tuple or tuple-struct pattern";
            self.emit(codes::E0334, extra.span, message.to_string());
        }
        rest
    }

    pub(super) fn has_rest(&self, pats: &[HirPat]) -> bool {
        pats.iter().any(|pat| matches!(pat.kind, PatKind::Rest))
    }

    /// Report a pattern that names a different number of fields than its type.
    pub(super) fn arity_error(&mut self, found: usize, expected: usize, ty: Ty, span: Span) {
        let message = format!(
            "this pattern has {found} fields, but `{}` has {expected}",
            self.show(ty)
        );
        self.emit(codes::E0334, span, message);
    }

    /// `E0333` with its fix for `Some(x)` or `None` matched against a
    /// `Result`: `Ok(x)` and `Err(_)` (`env::var` gave an `Option` once).
    pub(super) fn option_pat_on_result(&mut self, expected: Ty, pat: &HirPat) -> Option<Ty> {
        let resolved = self.infcx.resolve(expected);
        let mut scrutinee = resolved;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(scrutinee) {
            scrutinee = self.infcx.resolve(inner);
        }
        let TyKind::Adt(adt, substs) = self.tcx().kind(scrutinee) else {
            return None;
        };
        if !self.ctxt.is_lang(adt, "Result") {
            return None;
        }
        let (res, written) = match &pat.kind {
            PatKind::Res(res) => (res, pat.span.len()),
            PatKind::TupleStruct(res, pats) => match pats.as_slice() {
                [only] => (res, only.span.lo.saturating_sub(pat.span.lo + 1)),
                _ => return None,
            },
            _ => return None,
        };
        let variant = res.def()?;
        let data = self.ctxt.pkg().def(variant);
        let of_option = data.kind == DefKind::Variant
            && data
                .parent
                .is_some_and(|parent| self.ctxt.is_lang(parent, "Option"));
        let fix = match data.name.as_str() {
            "Some" => "Ok",
            "None" => "Err(_)",
            _ => return None,
        };
        // Only the bare name: a qualified path keeps its error unfixed.
        if !of_option || written != data.name.as_str().len() as u32 {
            return None;
        }
        let name = Span::new(pat.span.file, pat.span.lo, pat.span.lo + written);
        let message = format!(
            "expected `{}`, found `Option<_>`; a `Result` is matched with `Ok` and `Err`",
            self.show(resolved)
        );
        let diag =
            Diagnostic::error(codes::E0333, pat.span, message).with_fix(Fix::replace(name, fix));
        self.sink.emit(diag);
        Some(substs.ty(0).unwrap_or_else(|| self.error_ty()))
    }

    /// Unify a pattern's type with the scrutinee's, reporting `E0333`.
    pub(super) fn pat_expect(&mut self, expected: Ty, actual: Ty, span: Span) -> Ty {
        let expected = self.normalize(expected);
        let actual = self.normalize(actual);
        if !self.infcx.unify(expected, actual) {
            let message = format!(
                "expected `{}`, found `{}`",
                self.show(expected),
                self.show(actual)
            );
            self.emit(codes::E0333, span, message);
        }
        actual
    }

    /// Report `E0335` when the alternatives of an or-pattern bind differently.
    pub(super) fn check_or_bindings(&mut self, alts: &[HirPat], span: Span) {
        let Some((first, rest)) = alts.split_first() else {
            return;
        };
        // As Rust, by name (`(x, y) | (y, x)` is fine): each name in
        // every alternative (E0408), with one mode (E0409) and type (E0308).
        let expected = self.pat_bindings(first);
        for alt in rest {
            let actual = self.pat_bindings(alt);
            let missing = (expected.iter().map(|(name, ..)| name))
                .chain(actual.iter().map(|(name, ..)| name))
                .find(|name| {
                    !expected.iter().any(|(n, ..)| n == *name)
                        || !actual.iter().any(|(n, ..)| n == *name)
                });
            let message = if let Some(name) = missing {
                format!("`{name}` is not bound in every alternative of this pattern")
            } else if let Some((name, ..)) = actual
                .iter()
                .find(|(name, _, mode)| expected.iter().any(|(n, _, m)| n == name && m != mode))
            {
                format!(
                    "`{name}` is bound with a different mode (`ref`, `ref mut`, `mut` or by value) in the alternatives of this pattern"
                )
            } else if let Some((name, ..)) = actual.iter().find(|(name, ty, _)| {
                expected
                    .iter()
                    .any(|(n, t, _)| n == name && !self.infcx.unify(*t, *ty))
            }) {
                format!("`{name}` has a different type in the alternatives of this pattern")
            } else {
                continue;
            };
            self.emit(codes::E0335, span, message);
            return;
        }
    }

    /// The names a pattern binds, in source order, with their types and
    /// written modes; a nested or-pattern counts its first alternative.
    pub(super) fn pat_bindings(&self, pat: &HirPat) -> Vec<(Symbol, Ty, (ByRef, Mutability))> {
        let mut out = Vec::new();
        self.collect_bindings(pat, &mut out);
        out
    }

    pub(super) fn collect_bindings(
        &self,
        pat: &HirPat,
        out: &mut Vec<(Symbol, Ty, (ByRef, Mutability))>,
    ) {
        match &pat.kind {
            PatKind::Bind(by_ref, mutability, local, sub) => {
                if let Some(name) = self.ctxt.pkg().body(self.owner).local(*local).name {
                    out.push((
                        name,
                        self.results.local_ty[local.index()],
                        (*by_ref, *mutability),
                    ));
                }
                if let Some(sub) = sub {
                    self.collect_bindings(sub, out);
                }
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) | PatKind::TupleStruct(_, pats) => {
                for sub in pats {
                    self.collect_bindings(sub, out);
                }
            }
            PatKind::Struct(_, fields, _) => {
                for (_, sub) in fields {
                    self.collect_bindings(sub, out);
                }
            }
            PatKind::Ref(_, sub) => self.collect_bindings(sub, out),
            PatKind::Or(alts) => {
                if let Some(alt) = alts.first() {
                    self.collect_bindings(alt, out);
                }
            }
            _ => {}
        }
    }

    /// Whether a pattern matches every value of its type.
    pub(super) fn pat_irrefutable(&self, pat: &HirPat, expected: Ty) -> bool {
        let mut expected = self.infcx.resolve(expected);
        // A structural pattern peels the references `check_pat_mode` peels,
        // so `(a, b)` against `&(A, B)` is as irrefutable as against `(A, B)`.
        if matches!(
            pat.kind,
            PatKind::Tuple(_) | PatKind::TupleStruct(..) | PatKind::Struct(..) | PatKind::Slice(_)
        ) {
            while let TyKind::Ref(_, _, inner) = self.tcx().kind(expected) {
                expected = self.infcx.resolve(inner);
            }
        }
        match &pat.kind {
            PatKind::Wild | PatKind::Rest => true,
            PatKind::Bind(_, _, _, sub) => sub
                .as_ref()
                .is_none_or(|sub| self.pat_irrefutable(sub, expected)),
            PatKind::Ref(_, sub) => match self.tcx().kind(expected) {
                TyKind::Ref(_, _, inner) => self.pat_irrefutable(sub, inner),
                _ => false,
            },
            PatKind::Tuple(pats) => match self.tcx().kind(expected) {
                TyKind::Unit => pats.is_empty(),
                // `..` covers the fields it stands for.
                TyKind::Tuple(items) if items.len() == pats.len() || self.has_rest(pats) => {
                    shiba_hir::positional(pats, items.len()).all(|(index, sub)| {
                        items
                            .get(index)
                            .is_some_and(|&item| self.pat_irrefutable(sub, item))
                    })
                }
                _ => false,
            },
            PatKind::TupleStruct(res, pats) => {
                if !self.single_variant(*res) {
                    return false;
                }
                let field_tys: Vec<Ty> = self
                    .pat_variant_fields(*res, expected)
                    .into_iter()
                    .map(|(_, ty)| ty)
                    .collect();
                // `..` covers every field it stands for, so only the patterns it
                // does not absorb have to be irrefutable.
                let rest = pats
                    .iter()
                    .position(|pat| matches!(pat.kind, PatKind::Rest));
                let tail = rest.map_or(0, |rest| pats.len() - rest - 1);
                let mut irrefutable = true;
                for (position, sub) in pats.iter().enumerate() {
                    if matches!(sub.kind, PatKind::Rest) {
                        continue;
                    }
                    let index = match rest {
                        Some(rest) if position > rest => {
                            field_tys.len().checked_sub(tail - (position - rest - 1))
                        }
                        _ => Some(position),
                    };
                    let found = index.and_then(|index| field_tys.get(index).copied());
                    if !found.is_some_and(|ty| self.pat_irrefutable(sub, ty)) {
                        irrefutable = false;
                    }
                }
                irrefutable
            }
            PatKind::Struct(res, fields, rest) => {
                if !self.single_variant(*res) {
                    return false;
                }
                let declared = self.pat_variant_fields(*res, expected);
                let bound = fields.iter().all(|(name, sub)| {
                    declared
                        .iter()
                        .find(|(field, _)| field == &name.name)
                        .is_none_or(|(_, field_ty)| self.pat_irrefutable(sub, *field_ty))
                });
                let complete = *rest
                    || declared
                        .iter()
                        .all(|(field, _)| fields.iter().any(|(name, _)| name.name == *field));
                bound && complete
            }
            PatKind::Res(res) => self.single_variant(*res),
            // An array pattern whose fixed elements fit the known length; a
            // slice only as `[..]` or `[rest @ ..]`.
            PatKind::Slice(pats) => {
                let rest = pats.iter().any(is_rest_pat);
                let (elem, fits) = match self.tcx().kind(expected) {
                    TyKind::Array(elem, len) => {
                        let fixed = (pats.len() - usize::from(rest)) as u64;
                        let fits = self.tcx().const_value(len).is_some_and(|len| {
                            if rest {
                                fixed <= len
                            } else {
                                fixed == len
                            }
                        });
                        (elem, fits)
                    }
                    TyKind::Slice(elem) => (elem, rest && pats.len() == 1),
                    _ => return false,
                };
                fits && pats
                    .iter()
                    .all(|sub| is_rest_pat(sub) || self.pat_irrefutable(sub, elem))
            }
            // An inference variable is open to `exhaust`, never wrongly covered.
            PatKind::Or(alts) => {
                alts.iter().any(|alt| self.pat_irrefutable(alt, expected))
                    || exhaust::exhaustive(self.ctxt, pat, expected)
            }
            PatKind::Lit(_) | PatKind::Range(..) => false,
        }
    }

    /// Whether `pat` is a constant whose type is `&str` — a pattern
    /// that compares text, as a string literal does.
    pub(super) fn str_const(&self, pat: &HirPat) -> bool {
        let PatKind::Res(res) = &pat.kind else {
            return false;
        };
        let Some(id) = res.def() else {
            return false;
        };
        if !matches!(
            self.ctxt.pkg().def(id).kind,
            DefKind::Const | DefKind::AssocConst
        ) {
            return false;
        }
        self.ctxt.type_of(id).is_some_and(|ty| {
            matches!(
                self.tcx().kind(self.infcx.resolve(ty)),
                TyKind::Ref(_, _, inner) if matches!(self.tcx().kind(inner), TyKind::Str)
            )
        })
    }

    /// Whether `res` names the only variant of its type.
    pub(super) fn single_variant(&self, res: Res) -> bool {
        let Some(id) = res.def() else {
            return false;
        };
        let data = self.ctxt.pkg().def(id);
        match data.kind {
            DefKind::Struct => true,
            DefKind::Variant => data.parent.is_some_and(|parent| {
                self.ctxt
                    .adt_def(parent)
                    .is_some_and(|adt| adt.variants.len() == 1)
            }),
            _ => false,
        }
    }

    pub(super) fn pat_res_ty(&mut self, res: Res, span: Span) -> Ty {
        let Some(id) = res.def() else {
            if res == Res::SelfTy {
                self.emit(codes::E0701, span, "`Self` is not a struct");
            }
            return self.error_ty();
        };
        let data = self.ctxt.pkg().def(id);
        match data.kind {
            DefKind::Variant => {
                let parent = data.parent.expect("a variant has a parent");
                self.fresh_adt_ty(parent, &None, span)
            }
            DefKind::Struct => self.fresh_adt_ty(id, &None, span),
            DefKind::Const | DefKind::AssocConst => {
                let ty = self.ctxt.type_of(id).unwrap_or_else(|| self.error_ty());
                if let TyKind::Array(..) = self.tcx().kind(ty) {
                    let message = format!(
                        "`{}` is a constant array, which is not a pattern; match its elements with `[a, b]`",
                        data.name
                    );
                    self.emit(codes::E0710, span, message);
                    return self.error_ty();
                }
                let aggregate =
                    matches!(self.tcx().kind_ref(ty), TyKind::Tuple(_) | TyKind::Adt(..));
                let value = crate::consts::eval_declared(self.ctxt, id);
                if value.as_ref().is_err_and(|error| error.waits) {
                    let message = format!(
                        "the value of `{}` depends on the type it is read through, so it is not a pattern; read it in a `const` item and match that, or compare with `==` in a guard",
                        data.name
                    );
                    self.emit(codes::E0710, span, message);
                    return self.error_ty();
                }
                if aggregate && value.is_ok_and(|value| !crate::consts::pattern_value(&value)) {
                    let message = format!(
                        "`{}` holds a slice, array or `fn` pointer, which is not a pattern; match its variant or fields",
                        data.name
                    );
                    self.emit(codes::E0710, span, message);
                    return self.error_ty();
                }
                ty
            }
            _ => {
                let message = format!("`{}` is not a pattern", data.name);
                self.emit(codes::E0710, span, message);
                self.error_ty()
            }
        }
    }

    /// The fields of the variant `res` names, at type `ty`.
    pub(super) fn pat_variant_fields(&self, res: Res, ty: Ty) -> Vec<(Symbol, Ty)> {
        let Some(id) = res.def() else {
            return Vec::new();
        };
        let Some((adt, substs)) = probe::adt_of(self.ctxt, ty) else {
            return Vec::new();
        };
        let Some(def) = self.ctxt.adt_def(adt) else {
            return Vec::new();
        };
        let Some(variant) = def.variants.iter().find(|variant| variant.def_id == id) else {
            return Vec::new();
        };
        variant
            .fields
            .iter()
            .map(|field| (field.name, self.ctxt.field_ty(field, &substs)))
            .collect()
    }

    /// The field definitions of the struct or variant `res` names, in
    /// declaration order.
    pub(super) fn pat_variant_field_defs(&self, res: Res) -> Vec<DefId> {
        let Some(id) = res.def() else {
            return Vec::new();
        };
        let data = self.ctxt.pkg().def(id);
        let adt = match data.kind {
            DefKind::Variant => match data.parent {
                Some(parent) => parent,
                None => return Vec::new(),
            },
            _ => id,
        };
        let Some(def) = self.ctxt.adt_def(adt) else {
            return Vec::new();
        };
        let Some(variant) = def.variants.iter().find(|variant| variant.def_id == id) else {
            return Vec::new();
        };
        variant.fields.iter().map(|field| field.def_id).collect()
    }
}
