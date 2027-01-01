//! Generic arguments, bounds and the obligations left for the end of a body.

use super::{
    codes, elaborate, int_bounds, probe, replace_ty, trait_self, Checker, ClosureKind, DefId,
    DefKind, Diagnostic, ExprKind, Fix, GenericArg, HirExpr, HirType, ItemKind, Mutability, Region,
    SelectionError, Span, Substs, Symbol, TraitRef, Ty, TyFlags, TyKind, VarKind,
};
use crate::binding::Binding;

impl Checker<'_, '_> {
    pub(super) fn instantiate(
        &mut self,
        def: DefId,
        args: &Option<Vec<HirType>>,
        span: Span,
    ) -> Substs {
        let (through, args) = Self::split_turbofish(args);
        let substs = self.instantiate_own(def, args, span);
        let Some(through) = through else {
            return substs;
        };
        self.unify_qualifier(def, &substs, through);
        // `<T as Tr<'a>>::m` pins the trait's lifetimes; they lead the
        // arguments, as an ADT's do, for borrowck to relate.
        let shiba_hir::TypeKind::QSelf(_, written) = &through.kind else {
            return substs;
        };
        let mut out = self.qualifier_regions(def, written, span);
        out.extend(substs.0.iter().copied());
        Substs::new(out)
    }

    /// The lifetimes written in `<T as Tr<'a>>`, arity-checked and lowered
    /// (an undeclared name is E0701); fn and const paths share this.
    pub(super) fn qualifier_regions(
        &mut self,
        def: DefId,
        written: &[HirType],
        span: Span,
    ) -> Vec<GenericArg> {
        self.check_trait_lifetime_arity(def, written, span);
        let mut out = Vec::new();
        for arg in written {
            let Some(region) = self.ctxt.lower_body_region(self.owner, arg, self.sink) else {
                continue;
            };
            out.push(GenericArg::Region(region));
        }
        out
    }

    /// The lifetimes written in `<T as Tr<..>>` against `Tr`'s own.
    pub(super) fn check_trait_lifetime_arity(
        &mut self,
        def: DefId,
        written: &[HirType],
        span: Span,
    ) {
        let pkg = self.ctxt.pkg();
        let trait_ = pkg
            .def(def)
            .parent
            .filter(|&p| pkg.def(p).kind == DefKind::Trait);
        let given = (written.iter())
            .filter(|a| matches!(a.kind, shiba_hir::TypeKind::Lifetime(_)))
            .count();
        let want = trait_.map_or(given, |t| self.ctxt.generics_of(t).lifetimes.len());
        if given != 0 && given != want {
            let plural = if want == 1 { "" } else { "s" };
            let message = format!("expected {want} lifetime argument{plural}, found {given}");
            self.emit(codes::E0702, span, message);
        }
    }

    pub(super) fn instantiate_own(
        &mut self,
        def: DefId,
        args: Option<&[HirType]>,
        span: Span,
    ) -> Substs {
        let generics = self.ctxt.generics_of(def).clone();
        let mut out = Vec::with_capacity(generics.chain_len() as usize);
        // The enclosing chain — an impl's or a trait's parameters, and a
        // trait's `Self` — is always inferred at a use site.
        for _ in 0..generics.offset {
            out.push(GenericArg::Ty(self.infcx.var_at(VarKind::General, span)));
        }
        let Some(args) = args else {
            // An inferred argument is a fresh variable, one per type parameter.
            for _ in 0..generics.params.len() {
                out.push(GenericArg::Ty(self.infcx.var_at(VarKind::General, span)));
            }
            return Substs::new(out);
        };
        let mut lowered = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            lowered.push(self.lower_arg(def, index, arg));
        }
        let expected = generics.params.len();
        let named = named_params(&generics);
        if lowered.len() == named {
            lowered.extend((named..expected).map(|_| self.infcx.var_at(VarKind::General, span)));
        }
        if lowered.len() != expected {
            let plural = if expected == 1 { "" } else { "s" };
            let message = format!(
                "expected {expected} generic argument{plural}, found {}",
                lowered.len()
            );
            let span = args.first().map_or(Span::DUMMY, |arg| arg.span);
            self.emit(codes::E0702, span, message);
        }
        for index in 0..expected {
            let ty = lowered
                .get(index)
                .copied()
                .unwrap_or_else(|| self.error_ty());
            out.push(GenericArg::Ty(ty));
        }
        Substs::new(out)
    }

    /// The `where` clause of the struct or enum `adt` at `substs`,
    /// which a value or a written type of it needs (rustc's E0277).
    pub(super) fn register_adt_predicates(&mut self, adt: DefId, substs: &Substs, span: Span) {
        for (reference, bindings) in crate::adt_where::instantiate(self.ctxt, adt, substs) {
            let bindings = (bindings.into_iter())
                .map(|(assoc, value)| Binding {
                    bound: reference.clone(),
                    assoc,
                    value,
                })
                .collect();
            self.obligations.push((reference, span, bindings, None));
        }
    }

    /// Every struct or enum a written type names, as [`Self::register_adt_predicates`].
    pub(super) fn register_written(&mut self, ty: Ty, span: Span) {
        if let TyKind::Adt(def, substs) = self.tcx().kind(ty) {
            self.register_adt_predicates(def, &substs, span);
        }
        for child in ty.walk(self.tcx()) {
            self.register_written(child, span);
        }
    }

    /// Record the where-clauses `def` needs at `substs`: its own, its impl's,
    /// and `Self: Trait` for a trait's method. They are checked at the end.
    pub(super) fn register_predicates(&mut self, def: DefId, substs: &Substs, span: Span) {
        let tcx = self.tcx();
        let pkg = self.ctxt.pkg();
        let mut predicates = self.ctxt.predicates_of(def).to_vec();
        let mut trait_ = None;
        if let Some(parent) = pkg.def(def).parent {
            match pkg.def(parent).kind {
                DefKind::Impl => predicates.extend_from_slice(self.ctxt.predicates_of(parent)),
                DefKind::Trait => {
                    trait_ = Some(parent);
                    predicates.push(TraitRef {
                        trait_: parent,
                        self_ty: trait_self(self.ctxt, parent),
                        substs: self.ctxt.generics_of(parent).identity(tcx),
                    });
                }
                _ => {}
            }
        }
        // The associated types this def's where-clauses bind, at the call's
        // arguments: `I: Iterator<Item = T>` decides `T` once `I` is known.
        // They travel with the obligation because the binding lives on the
        // callee while the obligation is checked in the caller's body.
        let bindings: Vec<Binding> = self
            .ctxt
            .bindings_of(def)
            .into_iter()
            .map(|binding| binding.subst(tcx, substs))
            .collect();
        // The bounds this def's own `where Self: …` clause states, so a
        // failure says which method needed what.
        let self_traits: Vec<DefId> = self
            .ctxt
            .pkg()
            .item(def)
            .and_then(|item| match item {
                ItemKind::Fn(sig) | ItemKind::ExternFn(sig) => Some(&sig.where_),
                _ => None,
            })
            .map(|where_| {
                (where_)
                    .iter()
                    .filter(|bound| bound.self_ty)
                    .flat_map(|bound| bound.traits.iter().map(|tr| tr.trait_))
                    .collect()
            })
            .unwrap_or_default();
        let method = (!self_traits.is_empty()).then(|| pkg.def(def).name);
        'predicates: for predicate in predicates {
            let mut args = Vec::with_capacity(predicate.substs.len() + 1);
            let mut tys = vec![predicate.self_ty];
            tys.extend(predicate.substs.tys());
            for ty in tys {
                // `Self::Item` in a trait gets its impl's value, or the bound is dropped.
                let Some(ty) = self.subst_projections(trait_, substs, ty) else {
                    continue 'predicates;
                };
                args.push(substs.subst(tcx, ty));
            }
            let self_ty = args.remove(0);
            let reference = TraitRef {
                trait_: predicate.trait_,
                self_ty,
                substs: Substs::new(args.into_iter().map(GenericArg::Ty).collect()),
            };
            // A binding written on a subtrait names a supertrait's associated
            // type: the supertrait's obligation carries it too.
            for sup in elaborate(self.ctxt, vec![reference.clone()])
                .into_iter()
                .skip(1)
            {
                if bindings
                    .iter()
                    .any(|binding| pkg.def(binding.assoc).parent == Some(sup.trait_))
                {
                    self.obligations.push((sup, span, bindings.clone(), None));
                }
            }
            self.obligations.push((
                reference,
                span,
                bindings.clone(),
                method.filter(|_| self_traits.contains(&predicate.trait_)),
            ));
        }
        // rustc gives every type parameter an implicit `Sized` bound, so
        // `fn up<T: Speak>(x: &T) -> &dyn Speak` cannot take a `&dyn Both`.
        // `T: ?Sized` drops it, which is what `Formatter::write_debug` needs.
        if let Some(sized) = self.ctxt.lang_item("Sized") {
            let own = self.ctxt.generics_of(def).params.len();
            // A method's `substs` starts with its impl's or
            // trait's parameters (`offset`), so `index` 0 is not the first
            // parameter the method itself declares.
            let offset = self.ctxt.generics_of(def).offset as usize;
            for at in 0..own {
                let index = offset + at;
                // Already in the caller's terms: its `T` is not the callee's.
                let Some(ty) = substs.ty(index) else { continue };
                if self.param_relaxes_sized(def, index) {
                    continue;
                }
                // A `Param` is this body's own parameter. It is
                // `Sized` by this rule unless the caller said `?Sized`, and
                // then passing it here is the error — `outer<T: ?Sized>`
                // handing its `&T` to a `Sized` callee.
                if matches!(tcx.kind_ref(ty), TyKind::Param(..)) && !self.param_is_relaxed(ty) {
                    continue;
                }
                self.obligations.push((
                    TraitRef {
                        trait_: sized,
                        self_ty: ty,
                        substs: Substs::empty(),
                    },
                    span,
                    Vec::new(),
                    None,
                ));
            }
            // An impl's parameters are the method's too —
            // `impl<T> W<T> { fn up(x: &T) }` needs `T: Sized`. A *trait*'s
            // are not: its `Self` is `?Sized` by rustc's own rule (that is
            // what makes `dyn Trait` work), and its methods are checked
            // through the impl that supplies them.
            let mut parent = pkg.def(def).parent;
            while let Some(id) = parent {
                if pkg.def(id).kind != DefKind::Impl {
                    break;
                }
                let generics = self.ctxt.generics_of(id);
                let count = generics.params.len();
                for at in 0..count {
                    let index = generics.offset as usize + at;
                    let Some(ty) = substs.ty(index) else { continue };
                    if self.param_relaxes_sized(def, index) {
                        continue;
                    }
                    if matches!(tcx.kind_ref(ty), TyKind::Param(..)) && !self.param_is_relaxed(ty) {
                        continue;
                    }
                    self.obligations.push((
                        TraitRef {
                            trait_: sized,
                            self_ty: ty,
                            substs: Substs::empty(),
                        },
                        span,
                        Vec::new(),
                        None,
                    ));
                }
                parent = pkg.def(id).parent;
            }
        }
    }

    /// Whether `ty` is a `?Sized` `Param` of this body (a trait's
    /// `Self` is) or a `type A: ?Sized` projection — so requiring `Sized` of
    /// it is the error.
    pub(super) fn param_is_relaxed(&self, ty: Ty) -> bool {
        self.solver().is_relaxed(ty, &self.param_env)
    }

    /// Whether `def`'s parameter at `index` says `?Sized`; the table
    /// is filled while lowering, where the where-clauses are.
    pub(super) fn param_relaxes_sized(&self, def: DefId, index: usize) -> bool {
        let pkg = self.ctxt.pkg();
        let mut current = Some(def);
        while let Some(id) = current {
            let generics = self.ctxt.generics_of(id);
            let own = generics.params.len();
            // `offset` is the number of the enclosing items' parameters, so it
            // is this item's first index in the chain.
            let base = generics.offset as usize;
            if let Some(at) = index.checked_sub(base).filter(|&at| at < own) {
                let params = &generics.params;
                let Some(param) = params.get(at) else {
                    return false;
                };
                return self.ctxt.relaxes_sized(param.def_id);
            }
            current = pkg.scope_parent(id);
        }
        false
    }

    /// Whether `def`'s own `where Self: …` clause holds at `substs`. `true`
    /// when it states none, or when the receiver is not yet known: the
    /// obligation `register_predicates` records reports it either way, so this
    /// only decides whether the call's result stays known.
    pub(super) fn self_bounds_hold(&mut self, def: DefId, substs: &Substs) -> bool {
        let pkg = self.ctxt.pkg();
        let Some(ItemKind::Fn(sig)) = pkg.item(def) else {
            return true;
        };
        // The trait of each non-projection bound, and whether it is a `Self`
        // one, in the order `where_clauses` lowered them.
        let declared: Vec<(DefId, bool)> = (sig.where_)
            .iter()
            .filter(|bound| bound.proj.is_none())
            .flat_map(|bound| {
                (bound.traits)
                    .iter()
                    .map(move |tr| (tr.trait_, bound.self_ty))
            })
            .collect();
        if !declared.iter().any(|&(_, self_ty)| self_ty) {
            return true;
        }
        let tcx = self.tcx();
        let predicates = self.ctxt.predicates_of(def).to_vec();
        for (index, &(trait_, self_ty)) in declared.iter().enumerate() {
            if !self_ty {
                continue;
            }
            let Some(reference) = predicates.get(index) else {
                continue;
            };
            if reference.trait_ != trait_ {
                continue;
            }
            let self_ty = self.normalize(self.infcx.resolve(substs.subst(tcx, reference.self_ty)));
            if self_ty.has_error(tcx) || self_ty.has_infer(tcx) {
                continue;
            }
            let obligation = TraitRef {
                trait_,
                self_ty,
                substs: Substs::new(
                    (reference.substs.tys())
                        .map(|ty| GenericArg::Ty(substs.subst(tcx, ty)))
                        .collect(),
                ),
            };
            if matches!(
                self.solver().select(&obligation, &self.param_env),
                Err(SelectionError::NotImplemented)
            ) {
                return false;
            }
        }
        true
    }

    /// `ty`, a type in the signature of `def`, at `substs`; a trait item's
    /// associated types take their impl's values.
    pub(super) fn instantiate_ty(&self, def: DefId, substs: &Substs, ty: Ty) -> Ty {
        let pkg = self.ctxt.pkg();
        let trait_ = pkg
            .def(def)
            .parent
            .filter(|&parent| pkg.def(parent).kind == DefKind::Trait);
        let ty = self.subst_projections(trait_, substs, ty).unwrap_or(ty);
        crate::solve::placed(self.ctxt, substs.subst(self.tcx(), ty))
    }

    /// `ty` with each associated type of `trait_` replaced by its value for
    /// the `Self` in `substs`, or `None` when that value is not known.
    pub(super) fn subst_projections(
        &self,
        trait_: Option<DefId>,
        substs: &Substs,
        ty: Ty,
    ) -> Option<Ty> {
        let Some(trait_) = trait_ else {
            return Some(ty);
        };
        let tcx = self.tcx();
        let own = self.ctxt.generics_of(trait_).params.len();
        let assoc = crate::lower::assoc_params(self.ctxt, trait_);
        if !assoc.iter().any(|&param| ty.mentions(tcx, param)) {
            return Some(ty);
        }
        let self_ty = self.infcx.resolve(substs.ty(own)?);
        let reference = TraitRef {
            trait_,
            self_ty,
            substs: Substs::new(
                (0..own)
                    .filter_map(|index| substs.ty(index))
                    .map(GenericArg::Ty)
                    .collect(),
            ),
        };
        let mut out = ty;
        for param in assoc {
            if !ty.mentions(tcx, param) {
                continue;
            }
            let TyKind::Param(_, name) = tcx.kind(param) else {
                continue;
            };
            let value = self
                .solver()
                .assoc_type_of(&reference, name.as_str(), &self.param_env)?;
            out = replace_ty(tcx, out, param, value);
        }
        Some(out)
    }

    /// Unify each `Fn`-family bound's signature with the callable it is
    /// instantiated with, so `fn(String) -> String` is no `Fn(i32) -> i32`.
    /// `report: false` only infers, leaving `E0744` to the end of the body.
    pub(super) fn match_fn_bounds(&mut self, report: bool) {
        self.match_fn_bounds_from(report, false);
    }

    /// [`Self::match_fn_bounds`]; `bounded` takes only a parameter's, opaque
    /// type's or fn item's/pointer's, whose signature no closure check unifies.
    pub(super) fn match_fn_bounds_from(&mut self, report: bool, bounded: bool) {
        let tcx = self.tcx();
        if self.fn_seen > self.obligations.len() {
            (self.fn_bounds, self.fn_seen) = (Vec::new(), 0);
        }
        for index in self.fn_seen..self.obligations.len() {
            let trait_ = self.obligations[index].0.trait_;
            if matches!(self.ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce")) {
                self.fn_bounds.push(index);
            }
        }
        self.fn_seen = self.obligations.len();
        // All: one recorded before its call's arguments were checked binds only now.
        let obligations: Vec<_> = (self.fn_bounds.iter())
            .map(|&index| &self.obligations[index])
            .filter(|(o, _, _, _)| {
                !bounded
                    || matches!(
                        tcx.kind_ref(self.infcx.resolve(o.self_ty)),
                        TyKind::Param(..)
                            | TyKind::Opaque(..)
                            | TyKind::FnDef(..)
                            | TyKind::FnPtr(..)
                    )
            })
            .cloned()
            .collect();
        for (obligation, span, _, _) in obligations {
            if !matches!(
                self.ctxt.lang_name(obligation.trait_),
                Some("Fn" | "FnMut" | "FnOnce")
            ) {
                continue;
            }
            let tcx = self.tcx();
            let mut callee = self.infcx.resolve(obligation.self_ty);
            // `&F`, `&mut F` and `Box<F>` call as `F`; a boxed `dyn` is below.
            let mut peeled = false;
            loop {
                let inner = match tcx.kind(callee) {
                    TyKind::Ref(_, _, inner) => Some(inner),
                    TyKind::Adt(id, substs) if self.ctxt.lang_item("Box") == Some(id) => {
                        let held = substs.ty(0).map(|ty| self.infcx.resolve(ty));
                        held.filter(|&ty| !matches!(tcx.kind_ref(ty), TyKind::Dyn(..)))
                    }
                    _ => None,
                };
                let Some(inner) = inner.map(|ty| self.infcx.resolve(ty)) else {
                    break;
                };
                callee = inner;
                peeled = true;
            }
            let (inputs, output) = match tcx.kind(callee) {
                TyKind::Closure(id, _) => match self.results.closure_sigs.get(&id) {
                    Some(sig) => sig.clone(),
                    None => continue,
                },
                TyKind::FnPtr(inputs, output) => (inputs, output),
                TyKind::FnDef(id, substs) => match self.ctxt.fn_sig(id) {
                    Some(sig) => (
                        sig.inputs.iter().map(|&ty| substs.subst(tcx, ty)).collect(),
                        substs.subst(tcx, sig.output),
                    ),
                    None => continue,
                },
                // A parameter (or opaque type) bounded `Fn(A) -> B`: its bound's signature.
                TyKind::Param(..) | TyKind::Opaque(..) => {
                    let fits = |b: &TraitRef| {
                        b.self_ty == callee
                            && (b.trait_ == obligation.trait_
                                || peeled
                                    && matches!(
                                        self.ctxt.lang_name(b.trait_),
                                        Some("Fn" | "FnMut" | "FnOnce")
                                    ))
                    };
                    let found = match tcx.kind(callee) {
                        TyKind::Param(..) => self.param_env.iter().find(|b| fits(b)).cloned(),
                        _ => self.solver().opaque_env(callee).into_iter().find(fits),
                    };
                    let Some(found) = found else {
                        continue;
                    };
                    let mut tys = found.substs.tys();
                    let (Some(args), Some(output)) = (tys.next(), tys.next()) else {
                        continue;
                    };
                    let inputs = match tcx.kind(args) {
                        TyKind::Tuple(items) => items,
                        TyKind::Unit => Vec::new(),
                        _ => vec![args],
                    };
                    (inputs, output)
                }
                // A `Box<dyn Fn(A) -> B>` or `dyn Fn(A) -> B`: the `dyn`'s signature.
                TyKind::Dyn(..) => match self.fn_bound_sig(tcx.intern(TyKind::Ref(
                    Region::Erased,
                    Mutability::Not,
                    callee,
                ))) {
                    Some((inputs, output, _)) => (inputs, output),
                    None => continue,
                },
                TyKind::Adt(..) => match self.fn_bound_sig(callee) {
                    Some((inputs, output, _)) => (inputs, output),
                    None => continue,
                },
                _ => continue,
            };
            let mut bound = obligation.substs.tys();
            let (Some(args), Some(want_output)) = (bound.next(), bound.next()) else {
                continue;
            };
            let want: Vec<Ty> = match tcx.kind(self.infcx.resolve(args)) {
                TyKind::Tuple(items) => items,
                TyKind::Unit => Vec::new(),
                _ => vec![args],
            };
            let matches = want.len() == inputs.len()
                && want.iter().zip(&inputs).all(|(&want, &input)| {
                    let (want, input) = (self.normalize(want), self.normalize(input));
                    self.infcx.unify(want, input)
                })
                && {
                    let want = self.normalize(want_output);
                    let have = self.normalize(output);
                    self.infcx.unify(want, have)
                };
            if !matches && report {
                // The unsizing path already reported the arity or the `!` here.
                if self.arity_spans.contains(&span) || self.never_output_spans.contains(&span) {
                    continue;
                }
                // An arity mismatch is its own error (rustc's E0593),
                // but only for a concrete closure or `fn`; a `dyn Fn()` source
                // is a type mismatch (rustc's E0308).
                let arity_differs = want.len() != inputs.len()
                    && matches!(
                        tcx.kind_ref(callee),
                        TyKind::Closure(..) | TyKind::FnPtr(..) | TyKind::FnDef(..)
                    );
                let message = if arity_differs {
                    format!(
                        "expected a callable that takes {} argument(s), found `{}`",
                        want.len(),
                        self.show_sig(&inputs, output)
                    )
                } else {
                    format!(
                        "expected a callable `{}`, found `{}`",
                        self.show_sig(&want, want_output),
                        self.show_sig(&inputs, output)
                    )
                };
                let code = if arity_differs {
                    codes::E0814
                } else {
                    codes::E0744
                };
                self.emit(code, span, message);
            }
        }
    }

    /// Infer the open trait arguments of a recorded where-clause from the
    /// one bound or impl its known self type has: `fn f<T, I>(it: I) where
    /// I: IterExt<T>` called with an `IntoIter<i32>` gives `T = i32`.
    pub(super) fn solve_open_bounds(&mut self) {
        self.match_fn_bounds_from(false, true);
        let tcx = self.tcx();
        for index in self.bounds_seen..self.obligations.len() {
            let (obligation, _, _, _) = &self.obligations[index];
            let into = self.ctxt.lang_name(obligation.trait_) == Some("Into")
                && self.infcx.resolve(obligation.self_ty).has_infer(tcx);
            if (into || obligation.substs.tys().any(|ty| ty.has_infer(tcx)))
                && !matches!(
                    self.ctxt.lang_name(obligation.trait_),
                    Some("Fn" | "FnMut" | "FnOnce")
                )
            {
                self.open_bounds.push(index);
            }
        }
        self.bounds_seen = self.obligations.len();
        let open = std::mem::take(&mut self.open_bounds);
        for index in open {
            let obligation = self.obligations[index].0.clone();
            let self_ty = self.infcx.resolve(obligation.self_ty);
            let args: Vec<Ty> = obligation
                .substs
                .tys()
                .map(|ty| self.infcx.resolve(ty))
                .collect();
            // `X: Into<U>` and `U: From<X>` are one question.
            let conversion = match (self.ctxt.lang_name(obligation.trait_), args.first()) {
                (Some("Into"), Some(&target)) => Some((self_ty, target)),
                (Some("From"), Some(&source)) => Some((source, self_ty)),
                _ => None,
            };
            if let Some((source, target)) = conversion {
                if source.has_infer(tcx) || target.has_infer(tcx) {
                    let span = self.obligations[index].1;
                    if !self.solve_into(source, target, span) {
                        self.open_bounds.push(index);
                    }
                    continue;
                }
            }
            if !args.iter().any(|ty| ty.has_infer(tcx)) {
                continue;
            }
            if self_ty.has_infer(tcx) {
                self.open_bounds.push(index);
                continue;
            }
            let solver = self.solver();
            let actual = solver
                .trait_args_of(&obligation, self_ty, &self.param_env)
                .or_else(|| solver.trait_args_fitting(&obligation, self_ty, &self.param_env));
            let Some(actual) = actual.filter(|actual| actual.len() == args.len()) else {
                self.open_bounds.push(index);
                continue;
            };
            for (want, have) in args.into_iter().zip(actual) {
                if want.has_infer(tcx) && !have.has_error(tcx) {
                    self.infcx.unify(want, have);
                }
            }
        }
    }

    /// `v.extend(["a".into()])`: std's collections take items and references
    /// to them. What nothing has said is an item. Whether there was one. If `sure`, only
    /// where the items are not `Copy`, for which there is no `Extend` by reference.
    pub(super) fn extend_by_value(&mut self, sure: bool) -> bool {
        let mut any = false;
        for index in 0..self.obligations.len() {
            let obligation = self.obligations[index].0.clone();
            if !self
                .ctxt
                .pkg()
                .is_std_item(obligation.trait_, "iter_ext", "Extend")
            {
                continue;
            }
            let Some(item) = obligation.substs.ty(0).map(|ty| self.infcx.resolve(ty)) else {
                continue;
            };
            let TyKind::Adt(id, substs) = self.tcx().kind(self.infcx.resolve(obligation.self_ty))
            else {
                continue;
            };
            let [GenericArg::Ty(own)] = substs.0[..] else {
                continue;
            };
            let own = self.infcx.resolve(own);
            if crate::solve::in_std(self.ctxt, id)
                && matches!(self.infcx.var_kind_of(item), Some(VarKind::General))
                && own != item
                && !(sure && (own.has_infer(self.tcx()) || self.copies(own)))
            {
                any |= self.infcx.unify(item, own);
            }
        }
        any
    }

    /// `x: Into<Vec<_>>`: the one `From` impl of the target's type that takes
    /// `x` decides the rest of both (`vec![1, 2, 3]`, and the
    /// literals of `let v: Vec<u8> = [1, 2].into()`).
    pub(super) fn solve_into(&mut self, source: Ty, target: Ty, span: Span) -> bool {
        let Some((pattern, id, substs)) = self.source_for_into(source, target) else {
            return false;
        };
        let found = self.infcx.unify(source, pattern);
        // `SocketAddr: From<(I, u16)>` leaves `I: Into<IpAddr>` to decide `I`.
        if found && self.infcx.resolve(source).has_infer(self.tcx()) {
            self.register_predicates(id, &substs, span);
        }
        found
    }

    /// What an array literal passed as `S: Into<Target>` is checked against,
    /// so its elements coerce (`Vec::from(&[f])` as `Vec<fn(i32) -> i32>`).
    pub(super) fn hint_for_into(&mut self, param: Ty, arg: &HirExpr) -> Option<Ty> {
        let tcx = self.tcx();
        let param = self.infcx.resolve(param);
        if !matches!(tcx.kind_ref(param), TyKind::Infer(_)) {
            return None;
        }
        let by_ref = match &arg.kind {
            ExprKind::Array(_) => false,
            ExprKind::Ref(Mutability::Not, inner) if matches!(inner.kind, ExprKind::Array(_)) => {
                true
            }
            _ => return None,
        };
        let target = self.obligations.iter().find_map(|(obligation, _, _, _)| {
            (self.ctxt.lang_name(obligation.trait_) == Some("Into")
                && self.infcx.resolve(obligation.self_ty) == param)
                .then(|| obligation.substs.ty(0))
                .flatten()
        })?;
        let target = self.infcx.resolve(target);
        let elem = self.infcx.var_at(VarKind::General, arg.span);
        let len = self.infcx.var_at(VarKind::General, arg.span);
        let mut shape = tcx.intern(TyKind::Array(elem, len));
        if by_ref {
            shape = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, shape));
        }
        let (pattern, ..) = self.source_for_into(shape, target)?;
        self.infcx.unify(shape, pattern).then_some(pattern)
    }

    /// The type an `Into` obligation on the unbound `param` converts
    /// to, when it is a known type.
    pub(super) fn target_of_into(&mut self, param: Ty) -> Option<Ty> {
        let param = self.infcx.resolve(param);
        if !matches!(self.tcx().kind_ref(param), TyKind::Infer(_)) {
            return None;
        }
        // `From::from(g)` has no `Into` obligation — the callee's
        // where-clause is `Self: From<T>`, so the parameter `T` is the *source*
        // and the target to check the argument against is `Self`.
        let from = probe::named(self.ctxt, "From", DefKind::Trait);
        let target = self.obligations.iter().find_map(|(obligation, _, _, _)| {
            let into = self.ctxt.lang_name(obligation.trait_) == Some("Into")
                && self.infcx.resolve(obligation.self_ty) == param;
            let from = from == Some(obligation.trait_)
                && obligation
                    .substs
                    .ty(0)
                    .is_some_and(|ty| self.infcx.resolve(ty) == param);
            if from {
                return Some(obligation.self_ty);
            }
            into.then(|| obligation.substs.ty(0)).flatten()
        })?;
        let target = self.infcx.resolve(target);
        matches!(self.tcx().kind_ref(target), TyKind::Adt(..)).then_some(target)
    }

    pub(super) fn holds_fn_ptr(&self, ty: Ty) -> bool {
        let ty = self.infcx.resolve(ty);
        matches!(self.tcx().kind_ref(ty), TyKind::FnPtr(..))
            || ty.walk(self.tcx()).any(|part| self.holds_fn_ptr(part))
    }

    /// The source type of the one `From` impl of `target`'s type that takes
    /// `source`, with `target` unified into it, and that impl.
    pub(super) fn source_for_into(
        &mut self,
        source: Ty,
        target: Ty,
    ) -> Option<(Ty, DefId, Substs)> {
        let tcx = self.tcx();
        let TyKind::Adt(adt, _) = tcx.kind(self.infcx.shallow(target)) else {
            return None;
        };
        // `impl<T> From<T> for T` also takes an unknown source: not one impl.
        if self.infcx.var_kind_of(source) == Some(VarKind::General) {
            return None;
        }
        let from = probe::named(self.ctxt, "From", DefKind::Trait)?;
        let mut found = None;
        for &id in self.ctxt.impls_of_trait_for(from, adt) {
            let Some(reference) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            let Some(pattern) = reference.substs.ty(0) else {
                continue;
            };
            // Each side by its shape; unifying below joins the two.
            let params = self.ctxt.generics_of(id).params.len();
            if !probe::match_ty(self.ctxt, pattern, source, &mut vec![None; params])
                || !probe::match_ty(
                    self.ctxt,
                    reference.self_ty,
                    target,
                    &mut vec![None; params],
                )
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some((pattern, reference.self_ty, params, id));
        }
        let (pattern, self_ty, params, id) = found?;
        let args = (0..params)
            .map(|_| GenericArg::Ty(self.infcx.var_at(VarKind::General, Span::DUMMY)))
            .collect();
        let substs = Substs::new(args);
        (self.infcx.unify(target, substs.subst(tcx, self_ty)))
            .then(|| (substs.subst(tcx, pattern), id, substs))
    }

    /// Infer the placeholders of a partly written self type from the one
    /// impl that fits: `let v: Vec<_> = it.collect()` has `Vec<_>:
    /// FromIterator<i64>`, so `_` is `i64`.
    pub(super) fn solve_open_selves(&mut self) {
        let tcx = self.tcx();
        for index in 0..self.obligations.len() {
            let mut obligation = self.obligations[index].0.clone();
            let self_ty = self.normalize(self.infcx.resolve(obligation.self_ty));
            let bare = matches!(tcx.kind_ref(self.infcx.shallow(self_ty)), TyKind::Infer(_));
            if bare || !self_ty.has_infer(tcx) {
                continue;
            }
            // `<S as Stream>::Item` would become the element's type as it is.
            obligation.substs = Substs::new(
                (obligation.substs.tys())
                    .map(|ty| GenericArg::Ty(self.normalize(ty)))
                    .collect(),
            );
            // A literal's variable still picks one impl
            // (`Vec<_>: FromIterator<JoinHandle<{integer}>>`).
            if (obligation.substs.tys()).any(|ty| {
                let ty = self.infcx.resolve(ty);
                ty.has_infer(tcx) && !self.only_literal_vars(ty)
            }) {
                continue;
            }
            if let Some(found) = self
                .solver()
                .self_ty_of(&obligation, self_ty, &self.param_env)
            {
                self.infcx.unify(self_ty, found);
            }
        }
    }

    /// `Result<F, _>: PartialEq<Result<bool, E>>`: the one impl whose header fits decides
    /// what is still open, as rustc's selection does. Whether any did.
    pub(super) fn solve_only_impls(&mut self) -> bool {
        let tcx = self.tcx();
        let mut any = false;
        // The bounds of a chosen impl come after, up to a limit for each of the first ones:
        // they may have no end.
        let mut first: Vec<usize> = (0..self.obligations.len()).collect();
        let mut added = vec![0; first.len()];
        let mut next = 0;
        while next < self.obligations.len() {
            let index = next;
            next += 1;
            let obligation = self.normalize_trait(&self.obligations[index].0.clone());
            let span = self.obligations[index].1;
            let TyKind::Adt(adt, _) = tcx.kind(obligation.self_ty) else {
                continue;
            };
            let general = |ty: Ty| ty.has_infer(tcx) && !self.only_literal_vars(ty);
            if !(general(obligation.self_ty) || obligation.substs.tys().any(general))
                || (self.param_env.iter()).any(|bound| bound.trait_ == obligation.trait_)
            {
                continue;
            }
            // `impl<T> From<T> for T` is one of the impls of every type.
            let blanket = (self.ctxt.impls_of_trait(obligation.trait_).iter()).filter(|&&id| {
                (self.ctxt.impl_trait_ref(id))
                    .is_some_and(|head| !matches!(tcx.kind_ref(head.self_ty), TyKind::Adt(..)))
            });
            let mut fitting = (self.ctxt.impls_of_trait_for(obligation.trait_, adt).iter())
                .chain(blanket)
                .filter_map(|&id| {
                    let head = self.ctxt.impl_trait_ref(id)?;
                    let params = self.solver().header_fits(id, head, &obligation)?;
                    Some((id, head, params))
                });
            let (Some((id, head, params)), None) = (fitting.next(), fitting.next()) else {
                continue;
            };
            let open = |ty: Ty| tcx.flags(ty).intersects(TyFlags::PROJECTION);
            if open(head.self_ty) || head.substs.tys().any(open) {
                continue;
            }
            let head = head.clone();
            // A parameter is the type it met first, so that one stays open under its own span.
            let args = (params.into_iter())
                .map(|met| {
                    let open = || self.infcx.var_at(VarKind::General, span);
                    GenericArg::Ty(met.unwrap_or_else(open))
                })
                .collect();
            let substs = Substs::new(args);
            let have = std::iter::once(head.self_ty).chain(head.substs.tys());
            let want = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
            let mut found = false;
            for (have, want) in have.zip(want) {
                let have = substs.subst(tcx, have);
                found |= self.infcx.resolve(want) != self.infcx.resolve(have)
                    && self.infcx.unify(want, have);
            }
            // `Result<Vec<u8>, _>: FromIterator<Result<A, E>>` leaves its impl's
            // `Vec<u8>: FromIterator<A>` to decide `A`.
            let mut parts = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
            let root = first[index];
            if found && added[root] < 64 && parts.any(|ty| general(self.infcx.resolve(ty))) {
                self.register_predicates(id, &substs, span);
                added[root] += self.obligations.len() - first.len();
                first.resize(self.obligations.len(), root);
            }
            any |= found;
        }
        any
    }

    /// Before literals take their defaults: one whose bounds hold for rustc's `i32`, and one
    /// of them not for `i64`, is an `i32` (`f64::from(2)`).
    pub(super) fn solve_i32_literals(&mut self) {
        let tcx = self.tcx();
        let (small, wide) = (shiba_types::IntTy::I32, shiba_types::IntTy::I64);
        let mut bounds: Vec<(TraitRef, Vec<Ty>)> = Vec::new();
        let mut of = rustc_hash::FxHashMap::<Ty, Vec<usize>>::default();
        for index in 0..self.obligations.len() {
            let obligation = self.obligations[index].0.clone();
            let obligation = self.normalize_trait(&obligation);
            let mut literals = Vec::new();
            let mut parts: Vec<Ty> = (obligation.substs.tys())
                .chain([obligation.self_ty])
                .collect();
            while let Some(ty) = parts.pop() {
                let ty = self.infcx.resolve(ty);
                if self.infcx.var_kind_of(ty) == Some(VarKind::Int) {
                    literals.push(ty);
                }
                parts.extend(ty.walk(tcx));
            }
            if literals.is_empty() {
                continue;
            }
            for &literal in &literals {
                of.entry(literal).or_default().push(bounds.len());
            }
            bounds.push((obligation, literals));
        }
        // Whether every bound on a literal may hold for `i32`.
        let mut may = rustc_hash::FxHashMap::<Ty, bool>::default();
        for (obligation, literals) in &bounds {
            let never = |bound: &TraitRef, int| {
                let Some(at) = self.solver().with_ints(bound, int) else {
                    return false;
                };
                // `<i32 as Tr>::Out: Display` says nothing where `i32` has no `Out`.
                let at = self.normalize_trait(&at);
                matches!(tcx.kind_ref(at.self_ty), TyKind::Projection { .. })
                    || matches!(
                        self.solver().select(&at, &self.param_env),
                        Err(SelectionError::NotImplemented)
                    )
            };
            let mut may_be_small = |literal: &Ty| {
                *may.entry(*literal)
                    .or_insert_with(|| of[literal].iter().all(|&at| !never(&bounds[at].0, small)))
            };
            if never(obligation, wide) && literals.iter().all(&mut may_be_small) {
                for &literal in literals {
                    self.infcx.unify(literal, tcx.int(small));
                }
            }
        }
    }

    /// `bound` with each type in it normalized.
    fn normalize_trait(&self, bound: &TraitRef) -> TraitRef {
        let args = (bound.substs.0.iter()).map(|arg| match *arg {
            GenericArg::Ty(ty) => GenericArg::Ty(self.normalize(ty)),
            region @ GenericArg::Region(_) => region,
        });
        TraitRef {
            self_ty: self.normalize(bound.self_ty),
            substs: Substs::new(args.collect()),
            ..bound.clone()
        }
    }

    /// Whether every open variable in `ty` is a literal's, and there is one.
    pub(super) fn only_literal_vars(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        let mut found = false;
        let mut stack = vec![self.infcx.resolve(ty)];
        while let Some(ty) = stack.pop() {
            if let TyKind::Infer(_) = tcx.kind(ty) {
                match self.infcx.var_kind_of(ty) {
                    Some(VarKind::Int | VarKind::Float) => found = true,
                    _ => return false,
                }
            }
            stack.extend(ty.walk(tcx));
        }
        found
    }

    /// A local of an ADT type holding a literal variable lets the one
    /// `Copy` impl that fits decide it (`C<(u8, {integer})>` under
    /// `impl<T> Copy for C<(T, i32)>`), as rustc's selection does at the copy.
    pub(super) fn solve_literal_copies(&mut self) {
        let tcx = self.tcx();
        for index in 0..self.results.local_ty.len() {
            let ty = self.infcx.resolve(self.results.local_ty[index]);
            if matches!(tcx.kind_ref(ty), TyKind::Adt(..)) && self.only_literal_vars(ty) {
                self.copies_with(ty, true);
            }
        }
    }

    /// Redo the captures of closures whose `Copy` verdicts waited on
    /// literals, now those have their types, and fix their environments.
    pub(super) fn settle_closures(&mut self) {
        for (def, used, is_move, has_wanted, sig, hole) in
            std::mem::take(&mut self.deferred_closures)
        {
            let env = self.close_captures(def, used, is_move, has_wanted, sig, false);
            self.infcx.unify(hole, env);
            // Later closures read this one's kind: re-set its calls now.
            let calls = self.deferred_calls.iter().filter(|c| c.0 == def);
            for &(def, key) in calls {
                if let Some(&kind) = self.results.closure_kinds.get(&def) {
                    self.results.call_kinds.insert(key, kind);
                }
            }
        }
        self.deferred_calls.clear();
        for (def, flags, span) in std::mem::take(&mut self.deferred_kind_checks) {
            let kind = self.results.closure_kinds.get(&def).copied();
            let ty = self
                .tcx()
                .intern(TyKind::Closure(def, Substs::new(Vec::new())));
            if let Some(kind) = kind {
                self.callee_kind_error(ty, kind, flags, span);
            }
        }
    }

    /// `E0313`: a tail led by `-`, `*` or `&` under a value.
    pub(super) fn check_continued_tails(&mut self) {
        for (ty, span) in std::mem::take(&mut self.continued_tails) {
            let ty = self.infcx.resolve(ty);
            if !matches!(
                self.tcx().kind_ref(ty),
                TyKind::Unit | TyKind::Never | TyKind::Error
            ) {
                self.sink.emit(shiba_diag::continued_line(
                    span,
                    "this line starts a new expression, so the value of the line above is dropped",
                ));
            }
        }
    }

    /// Whether `ty` holds a closure that waits on settling.
    pub(super) fn mentions_deferred(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        let mut stack = vec![self.infcx.resolve(ty)];
        while let Some(ty) = stack.pop() {
            if let TyKind::Closure(id, _) = tcx.kind(ty) {
                if self.deferred_closures.iter().any(|d| d.0 == id) {
                    return true;
                }
            }
            stack.extend(ty.walk(tcx));
        }
        false
    }

    /// Let the impl a closure is passed for say what is open in its signature: where
    /// `impl<F: Fn() -> Vec<u16>> Make for F` is the one, `|| vec![1, 2]` gives a `Vec<u16>`.
    pub(super) fn solve_closures_by_impls(&mut self) {
        let tcx = self.tcx();
        let is_open = |ty: &Ty| self.infcx.resolve(*ty).has_infer(tcx);
        let sigs = self.results.closure_sigs.values();
        if !sigs
            .into_iter()
            .any(|(inputs, output)| inputs.iter().any(is_open) || is_open(output))
        {
            return;
        }
        let mut asked = std::collections::HashSet::new();
        let passed: Vec<TraitRef> = (self.obligations.iter())
            .map(|(obligation, _, _, _)| obligation.clone())
            .filter(|obligation| !self.is_fn_family(obligation.trait_))
            .collect();
        for obligation in passed {
            let mut waiting = vec![obligation];
            // An impl may ask for more and more.
            for _ in 0..128 {
                let Some(obligation) = waiting.pop() else {
                    break;
                };
                let obligation = self.normalize_trait(&obligation);
                let mut types = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
                if !types.any(|ty| self.mentions_closure(ty)) || !asked.insert(obligation.clone()) {
                    continue;
                }
                if self.is_fn_family(obligation.trait_) {
                    self.take_signature(&obligation);
                    continue;
                }
                let selected = self.solver().select(&obligation, &self.param_env);
                if let Ok(crate::ImplSource::Impl(id, substs)) = selected {
                    let solver = self.solver();
                    let bounds = self.ctxt.predicates_of(id).iter().rev();
                    waiting.extend(bounds.map(|bound| solver.substitute(bound, &substs)));
                }
            }
        }
    }

    fn mentions_closure(&self, ty: Ty) -> bool {
        self.any_closure(ty, |_| true)
    }

    /// Whether what a closure in `ty` takes or gives is not known yet.
    pub(super) fn has_open_closure(&self, ty: Ty) -> bool {
        let is_open = |ty: &Ty| self.infcx.resolve(*ty).has_infer(self.tcx());
        self.any_closure(ty, |id| {
            (self.results.closure_sigs.get(&id))
                .is_some_and(|(inputs, output)| inputs.iter().any(is_open) || is_open(output))
        })
    }

    fn any_closure(&self, ty: Ty, holds: impl Fn(DefId) -> bool) -> bool {
        let tcx = self.tcx();
        let mut stack = vec![self.infcx.resolve(ty)];
        while let Some(ty) = stack.pop() {
            if matches!(tcx.kind_ref(ty), TyKind::Closure(id, _) if holds(*id)) {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    }

    /// Unify what is open in a closure's signature with the `Fn` bound `wanted` of it.
    fn take_signature(&mut self, wanted: &TraitRef) {
        let tcx = self.tcx();
        let mut callee = self.infcx.resolve(wanted.self_ty);
        let id = loop {
            let inner = match tcx.kind(callee) {
                TyKind::Closure(id, _) => break id,
                TyKind::Ref(_, _, inner) => Some(inner),
                TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => substs.ty(0),
                _ => None,
            };
            let Some(inner) = inner else {
                return;
            };
            callee = self.infcx.resolve(inner);
        };
        let Some((mut have, output)) = self.results.closure_sigs.get(&id).cloned() else {
            return;
        };
        let mut args = wanted.substs.tys();
        let (Some(inputs), Some(result)) = (args.next(), args.next()) else {
            return;
        };
        let mut want = match tcx.kind(self.infcx.resolve(inputs)) {
            TyKind::Tuple(items) => items,
            TyKind::Unit => Vec::new(),
            _ => return,
        };
        if want.len() != have.len() {
            return;
        }
        have.push(output);
        want.push(result);
        for (have, want) in have.into_iter().zip(want) {
            let (have, want) = (self.normalize(have), self.normalize(want));
            if have.has_infer(tcx) && !want.has_error(tcx) && self.could_unify(have, want) {
                self.infcx.unify(have, want);
            }
        }
    }

    /// Before literals take their defaults, let a where-clause decide them:
    /// `v.extend(vec![1, 2])` on a `Vec<i32>` makes the literals `i32`
    /// through the one impl `Vec<{integer}>` has for `IntoVec`.
    pub(super) fn solve_literal_bounds(&mut self) {
        let tcx = self.tcx();
        let obligations = self.obligations.clone();
        for (obligation, _, _, _) in obligations {
            if matches!(
                self.ctxt.lang_name(obligation.trait_),
                Some("Fn" | "FnMut" | "FnOnce")
            ) {
                continue;
            }
            let obligation = self.compared_items(obligation);
            let self_ty = self.normalize(self.infcx.resolve(obligation.self_ty));
            let args: Vec<Ty> = obligation
                .substs
                .tys()
                .map(|ty| self.normalize(self.infcx.resolve(ty)))
                .collect();
            // `set.contains(&3)`: a literal compares with its own type.
            if let (TyKind::Infer(_), [arg]) = (tcx.kind(self_ty), args.as_slice()) {
                let compares = matches!(
                    self.ctxt.lang_name(obligation.trait_),
                    Some("PartialEq" | "PartialOrd")
                );
                if compares
                    && self.only_literal_vars(self_ty)
                    && (matches!(tcx.kind_ref(*arg), TyKind::Infer(_)) || self.is_numeric(*arg))
                    && self.could_unify(*arg, self_ty)
                {
                    self.infcx.unify(*arg, self_ty);
                }
                // `{integer}: Add<u8>` is `u8: Add<u8>`.
                let arithmetic = matches!(
                    self.ctxt.lang_name(obligation.trait_),
                    Some("Add" | "Sub" | "Mul" | "Div" | "Rem" | "BitAnd" | "BitOr" | "BitXor")
                );
                let number = match tcx.kind(*arg) {
                    TyKind::Ref(_, _, inner) => self.infcx.resolve(inner),
                    _ => *arg,
                };
                if arithmetic
                    && self.only_literal_vars(self_ty)
                    && self.is_numeric(number)
                    && self.could_unify(number, self_ty)
                {
                    self.infcx.unify(number, self_ty);
                }
                continue;
            }
            if matches!(tcx.kind_ref(self_ty), TyKind::Infer(_))
                || (self_ty.has_infer(tcx) && !self.only_literal_vars(self_ty))
                || !(self_ty.has_infer(tcx) || args.iter().any(|ty| ty.has_infer(tcx)))
            {
                continue;
            }
            if args.is_empty() {
                // No argument to read: the one impl's own self type decides.
                let reference = TraitRef {
                    trait_: obligation.trait_,
                    self_ty,
                    substs: obligation.substs.clone(),
                };
                let selected = self.solver().select(&reference, &self.param_env);
                if let Ok(crate::ImplSource::Impl(id, substs)) = selected {
                    if let Some(head) = self.ctxt.impl_trait_ref(id) {
                        let have = substs.subst(tcx, head.self_ty);
                        if !have.has_infer(tcx) && self.could_unify(self_ty, have) {
                            self.infcx.unify(self_ty, have);
                        }
                    }
                }
                continue;
            }
            let actual = self
                .solver()
                .trait_args_of(&obligation, self_ty, &self.param_env)
                // Several impls: the one the open arguments still fit
                // (`let n: u64 = it.sum()` is `Sum<u64>`, not `Sum<&u64>`).
                .or_else(|| self.literal_impl_args(&obligation, self_ty));
            let Some(actual) = actual.filter(|actual| actual.len() == args.len()) else {
                continue;
            };
            for (want, have) in args.into_iter().zip(actual) {
                if !have.has_error(tcx) && self.could_unify(want, have) {
                    self.infcx.unify(want, have);
                }
            }
            // The one impl left also decides the literals inside the self
            // type: `(Bound<{integer}>, Bound<{integer}>): RangeBounds<i32>`.
            if self.only_literal_vars(self_ty) {
                let reference = TraitRef {
                    trait_: obligation.trait_,
                    self_ty,
                    substs: obligation.substs.clone(),
                };
                if let Ok(crate::ImplSource::Impl(id, substs)) =
                    self.solver().select(&reference, &self.param_env)
                {
                    if let Some(head) = self.ctxt.impl_trait_ref(id) {
                        let have = substs.subst(tcx, head.self_ty);
                        if !have.has_infer(tcx) && self.could_unify(self_ty, have) {
                            self.infcx.unify(self_ty, have);
                        }
                    }
                }
            }
        }
    }

    /// `Vec<u8>: PartialEq<[{integer}; 2]>` is `u8: PartialEq<{integer}>`:
    /// sequences compare as their items do.
    fn compared_items(&self, mut obligation: TraitRef) -> TraitRef {
        if !matches!(
            self.ctxt.lang_name(obligation.trait_),
            Some("PartialEq" | "PartialOrd")
        ) {
            return obligation;
        }
        let tcx = self.tcx();
        while let Some(other) = obligation.substs.ty(0) {
            let mut sides = (
                self.infcx.resolve(obligation.self_ty),
                self.infcx.resolve(other),
            );
            if !sides.0.has_infer(tcx) && !sides.1.has_infer(tcx) {
                break;
            }
            while let (TyKind::Ref(_, _, left), TyKind::Ref(_, _, right)) =
                (tcx.kind(sides.0), tcx.kind(sides.1))
            {
                sides = (self.infcx.resolve(left), self.infcx.resolve(right));
            }
            if let (Some(left), Some(right)) =
                (self.sequence_item(sides.0), self.sequence_item(sides.1))
            {
                sides = (left, right);
            }
            if sides.0 == self.infcx.resolve(obligation.self_ty) {
                break;
            }
            obligation.self_ty = sides.0;
            obligation.substs = Substs::new(vec![GenericArg::Ty(sides.1)]);
        }
        obligation
    }

    /// The trait arguments of the one impl `obligation` selects as it
    /// stands, its literal variables still open.
    pub(super) fn literal_impl_args(&self, obligation: &TraitRef, self_ty: Ty) -> Option<Vec<Ty>> {
        let tcx = self.tcx();
        let reference = TraitRef {
            trait_: obligation.trait_,
            self_ty,
            substs: Substs::new(
                self.infcx
                    .resolve_substs(&obligation.substs)
                    .0
                    .iter()
                    .map(|arg| match *arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(self.normalize(ty)),
                        region @ GenericArg::Region(_) => region,
                    })
                    .collect(),
            ),
        };
        if !reference
            .substs
            .tys()
            .all(|ty| !ty.has_infer(tcx) || self.only_literal_vars(ty))
        {
            return None;
        }
        match self.solver().select(&reference, &self.param_env) {
            Ok(crate::ImplSource::Impl(id, substs)) => {
                let head = self.ctxt.impl_trait_ref(id)?;
                return Some(head.substs.tys().map(|ty| substs.subst(tcx, ty)).collect());
            }
            Err(SelectionError::Ambiguous) => {}
            _ => return None,
        }
        // One bare literal: the one primitive of its kind an impl takes
        // (`u64: Sum<{integer}>` is `Sum<u64>`, not `Sum<&u64>`).
        let args: Vec<Ty> = reference.substs.tys().collect();
        let [arg] = args.as_slice() else {
            return None;
        };
        let options = self
            .infcx
            .var_kind_of(*arg)
            .and_then(|kind| self.literal_types(kind))?;
        let mut fitting = options.into_iter().filter(|&option| {
            let reference = TraitRef {
                trait_: reference.trait_,
                self_ty,
                substs: Substs::new(vec![GenericArg::Ty(option)]),
            };
            self.solver().select(&reference, &self.param_env).is_ok()
        });
        let only = fitting.next()?;
        fitting.next().is_none().then(|| vec![only])
    }

    /// The types an open literal of `kind` can take.
    pub(super) fn literal_types(&self, kind: VarKind) -> Option<Vec<Ty>> {
        probe::literal_types(self.tcx(), kind)
    }

    /// The inherent method `name` every type of the open literal `ty` has
    /// with one signature up to that type (`n.max(1)`, `n.pow(2)`): its
    /// argument types and output at `ty`, with `i64`'s method until
    /// [`Self::resolve_open_methods`] picks the right one.
    pub(super) fn open_literal_inherent(
        &self,
        ty: Ty,
        name: Symbol,
    ) -> Option<(probe::Candidate, Vec<Ty>, Ty)> {
        let options = self.literal_types(self.infcx.var_kind_of(ty)?)?;
        let tcx = self.tcx();
        let mut sigs = Vec::with_capacity(options.len());
        let mut first = None;
        for &option in &options {
            let found = self
                .solver()
                .method_candidates(option, name, &self.param_env);
            let [only] = found.as_slice() else {
                return None;
            };
            if only.trait_.is_some() || only.substs.tys().next().is_some() {
                return None;
            }
            let sig = self.ctxt.fn_sig(only.def)?;
            if !sig.has_self || !self.ctxt.generics_of(only.def).params.is_empty() {
                return None;
            }
            let mut tys = sig.inputs.clone();
            tys.push(sig.output);
            if tys[0] != option
                || sigs
                    .first()
                    .is_some_and(|seen: &Vec<Ty>| seen.len() != tys.len())
            {
                return None;
            }
            sigs.push(tys);
            first.get_or_insert_with(|| only.clone());
        }
        // Each position is the literal's type in every signature, or one type.
        let shape: Option<Vec<Ty>> = (0..sigs[0].len())
            .map(|at| {
                let column: Vec<Ty> = sigs.iter().map(|tys| tys[at]).collect();
                if column.iter().all(|&t| t == column[0]) {
                    Some(column[0])
                } else if column.iter().zip(&options).all(|(t, o)| t == o) {
                    Some(ty)
                } else {
                    None
                }
            })
            .collect();
        let mut shape = shape?;
        if shape
            .iter()
            .any(|&t| tcx.flags(t).intersects(TyFlags::PROJECTION))
        {
            return None;
        }
        let output = shape.pop()?;
        shape.remove(0);
        Some((first?, shape, output))
    }

    /// The fix that suffixes a numeric literal's receiver with the
    /// type rustc would need; `None` when the receiver is not a plain literal.
    pub(super) fn suffix_literal(&self, receiver: &HirExpr, ty: Ty) -> Option<Fix> {
        if !matches!(receiver.kind, ExprKind::Lit(_)) {
            return None;
        }
        let suffix = match self.tcx().kind(ty) {
            TyKind::Infer(_) => match self.infcx.var_kind_of(ty) {
                Some(VarKind::Int) => "i64",
                Some(VarKind::Float) => "f64",
                _ => return None,
            },
            _ => return None,
        };
        Some(Fix::insert(
            Span::new(receiver.span.file, receiver.span.hi, receiver.span.hi),
            suffix,
        ))
    }

    /// Whether a method call on an open numeric literal is rustc's
    /// E0689 — inherent on several primitive types, with no expected type
    /// naming one (`let x: u32 = 1.shl(5)` names `u32` and is accepted).
    pub(super) fn ambiguous_literal_method(
        &self,
        ty: Ty,
        name: Symbol,
        _expected: Option<Ty>,
    ) -> bool {
        // rustc probes the method before the expected type reaches the
        // literal: `let x: u32 = 1.shl(5)` is E0689 too, so an expected type
        // does not settle it.
        // A trait that provides the method for the open variable itself
        // (`Ord::min`, `Clone::clone`) settles it: rustc probes the trait
        // first and the call is fine. A name only the primitives define
        // (`wrapping_add`, `abs`) cannot be probed on `{integer}`, which is
        // what rustc reports.
        // A type that is known has no such method, which is what to say.
        let ty = self.peel_refs(ty);
        if !matches!(self.tcx().kind_ref(ty), TyKind::Infer(_)) {
            return false;
        }
        let Some(options) = self.literal_types(self.infcx.var_kind_of(ty).unwrap_or(VarKind::Int))
        else {
            return false;
        };
        // rustc's rule, measured: a trait that provides the method for an
        // option (`Ord::min`, `Clone::clone`) settles the call; a name no
        // trait provides, that at least one primitive defines inherently
        // (`wrapping_add`, `abs` — signed integers only), is E0689.
        let mut inherent = false;
        for option in options {
            if self
                .solver()
                .has_trait_method(option, name, &self.param_env)
            {
                return false;
            }
            inherent |= !self
                .solver()
                .method_candidates(option, name, &self.param_env)
                .is_empty();
        }
        inherent
    }

    /// Point each [`Self::open_literal_inherent`] call at its literal's
    /// type's method.
    pub(super) fn resolve_open_methods(&mut self) {
        for (key, name, ty, span) in std::mem::take(&mut self.open_methods) {
            let ty = self.infcx.resolve(ty);
            let found = self.solver().method_candidates(ty, name, &self.param_env);
            match found.as_slice() {
                [only] => {
                    if let Some(resolution) = self.results.method_resolutions.get_mut(&key) {
                        resolution.def = only.def;
                        resolution.substs = only.substs.clone();
                    }
                }
                // `i128`/`u128` lack what the other integers share.
                _ if !ty.has_error(self.tcx()) => {
                    let message = format!("no method `{name}` applies to `{}`", self.show(ty));
                    self.emit(codes::E0715, span, message);
                }
                _ => {}
            }
        }
    }

    /// The trait method `name` that every type of the open literal `ty` has
    /// through one impl of the same trait (`n.to_string()`, `n.max(1)`):
    /// `Self` stays open, as in Rust.
    pub(super) fn open_literal_method(
        &self,
        ty: Ty,
        name: Symbol,
        span: Span,
    ) -> Option<probe::Candidate> {
        let options = self.literal_types(self.infcx.var_kind_of(ty)?)?;
        let mut trait_ = None;
        let mut near = true;
        for option in options {
            let found = self
                .solver()
                .method_candidates(option, name, &self.param_env);
            let [only] = found.as_slice() else {
                return None;
            };
            let this = only.trait_?;
            near &= only.near;
            if trait_.is_some_and(|seen| seen != this) {
                return None;
            }
            trait_ = Some(this);
        }
        let trait_ = trait_?;
        let pkg = self.ctxt.pkg();
        let def = pkg.children(trait_).iter().copied().find(|&child| {
            let data = pkg.def(child);
            data.kind == DefKind::AssocFn && data.name == name
        })?;
        let sig = self.ctxt.fn_sig(def)?;
        let tcx = self.tcx();
        // `<Self as Tr>::Out` needs `Self`.
        if sig
            .inputs
            .iter()
            .chain([&sig.output])
            .any(|&ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
        {
            return None;
        }
        let generics = self.ctxt.generics_of(trait_);
        let mut args: Vec<GenericArg> = (0..generics.lifetimes.len())
            .map(|_| GenericArg::Region(Region::Erased))
            .collect();
        for _ in 0..generics.params.len() {
            args.push(GenericArg::Ty(self.infcx.var_at(VarKind::General, span)));
        }
        args.push(GenericArg::Ty(ty));
        Some(probe::Candidate {
            def,
            substs: Substs::new(args),
            trait_: Some(trait_),
            near,
        })
    }

    /// A signature written as a function pointer type.
    pub(super) fn show_sig(&self, inputs: &[Ty], output: Ty) -> String {
        let inputs: Vec<String> = inputs.iter().map(|&ty| self.show(ty)).collect();
        format!("fn({}) -> {}", inputs.join(", "), self.show(output))
    }

    /// `bind_associated_obligations` for the where-clauses recorded since the
    /// last call, so `it.peek()` on a `Peekable<Chars>` knows its `char`
    /// (`impl<T, I> Peekable<I> where I: Iterator<Item = T>`) before the
    /// next expression reads it.
    pub(super) fn bind_new_associated(&mut self) {
        let from = self.bindings_seen.min(self.obligations.len());
        self.bindings_seen = self.obligations.len();
        for index in from..self.obligations.len() {
            if !self.obligations[index].2.is_empty() {
                self.open_bindings.push(index);
            }
        }
        // An outer call's where-clause waits for its arguments: the inner
        // calls come through here first.
        let tcx = self.tcx();
        let mut open = std::mem::take(&mut self.open_bindings);
        open.retain(|&index| {
            let Some((obligation, _, bindings, _)) = self.obligations.get(index).cloned() else {
                return false;
            };
            self.solver()
                .bind_associated(&obligation, &bindings, &self.param_env);
            bindings
                .iter()
                .any(|binding| self.infcx.resolve(binding.value).has_infer(tcx))
        });
        self.open_bindings = open;
    }

    /// Decide the parameters a callee's where-clause binds an associated type
    /// to, before `finalize` reports anything still open.
    pub(super) fn bind_associated_obligations(&mut self) {
        let obligations = self.obligations.clone();
        for (obligation, _, bindings, _) in obligations {
            if !bindings.is_empty() {
                self.solver()
                    .bind_associated(&obligation, &bindings, &self.param_env);
            }
        }
    }

    /// The message for a bound's `Name = Type` the obligation's own
    /// associated type contradicts: `Range<i64>` is no `Iterator<Item = i32>`.
    pub(super) fn binding_mismatch(
        &self,
        obligation: &TraitRef,
        bindings: &[Binding],
    ) -> Option<String> {
        let tcx = self.tcx();
        let pkg = self.ctxt.pkg();
        for binding in bindings {
            if !(self.solver()).binds(binding, obligation, &self.param_env) {
                continue;
            }
            let (data, value) = (pkg.def(binding.assoc), binding.value);
            // When the caller's bounds do not decide the
            // associated type, the actual side is the projection itself
            // (`<T as Tr>::It`); a concrete required type (`It = i32`) does
            // not follow from `T: Tr`, so it mismatches (rustc E0271). A
            // projection can still unify with an inference variable.
            let actual = self
                .solver()
                .assoc_type_of(obligation, data.name.as_str(), &self.param_env)
                .unwrap_or_else(|| {
                    let mut args = vec![GenericArg::Ty(obligation.self_ty)];
                    args.extend(obligation.substs.0.iter().copied());
                    (self.ctxt).projection(obligation.trait_, args, data.name)
                });
            let actual = self.normalize(self.infcx.resolve(actual));
            let value = self.normalize(self.infcx.resolve(value));
            if tcx.flags(actual).intersects(TyFlags::ERROR)
                || tcx.flags(value).intersects(TyFlags::ERROR)
            {
                continue;
            }
            if actual != value && !self.infcx.unify(actual, value) {
                return Some(format!(
                    "`{}` is `{}<{} = {}>`, but `{} = {}` is needed",
                    self.show(obligation.self_ty),
                    pkg.def(obligation.trait_).name,
                    data.name,
                    self.show(actual),
                    data.name,
                    self.show(value),
                ));
            }
        }
        None
    }

    /// Report every recorded where-clause that does not hold.
    pub(super) fn check_obligations(&mut self) {
        let obligations = std::mem::take(&mut self.obligations);
        for (obligation, span, bindings, method) in obligations {
            let tcx = self.tcx();
            let self_ty = self.normalize(self.infcx.resolve(obligation.self_ty));
            let substs: Vec<GenericArg> = self
                .infcx
                .resolve_substs(&obligation.substs)
                .0
                .iter()
                .map(|arg| match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(self.normalize(ty)),
                    GenericArg::Region(region) => GenericArg::Region(region),
                })
                .collect();
            let obligation = TraitRef {
                trait_: obligation.trait_,
                self_ty,
                substs: Substs::new(substs),
            };
            // Read in the same way, so that a binding finds its own bound.
            let bindings: Vec<Binding> = (bindings.iter())
                .map(|binding| {
                    let mut binding = binding.clone();
                    binding.bound = binding.reference(self.ctxt).unwrap_or(binding.bound);
                    let read = |ty: Ty| self.normalize(self.infcx.resolve(ty));
                    binding.bound.self_ty = read(binding.bound.self_ty);
                    let args = (binding.bound.substs.0.iter()).map(|arg| match *arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(read(ty)),
                        region @ GenericArg::Region(_) => region,
                    });
                    binding.bound.substs = Substs::new(args.collect());
                    binding
                })
                .collect();
            // `I: Iterator<Item = T>` decides `T` once `I` is known; without
            // this a binding could only check a type that was already known.
            self.solver()
                .bind_associated(&obligation, &bindings, &self.param_env);
            let erroneous = std::iter::once(obligation.self_ty)
                .chain(obligation.substs.tys())
                .any(|ty| ty.has_error(tcx) || ty.has_infer(tcx));
            if erroneous {
                continue;
            }
            // A trait that is not met binds nothing: that is the error to report.
            let missing = matches!(
                self.solver().select(&obligation, &self.param_env),
                Err(SelectionError::NotImplemented | SelectionError::Overflow)
            );
            if !missing {
                if let Some(message) = self.binding_mismatch(&obligation, &bindings) {
                    self.emit(codes::E0744, span, message);
                    continue;
                }
            }
            // The solver answers `Sized` for every `Param`, which is
            // right for one the body declared itself and wrong for a
            // `?Sized` one — `outer<T: ?Sized>` handing its `&T` to a
            // `Sized` callee is the error rustc reports.
            if tcx.def_name(obligation.trait_).as_str() == "Sized"
                && self.param_is_relaxed(obligation.self_ty)
            {
                let message = format!(
                    "`{}` may be unsized, so it does not implement `Sized`",
                    self.show(obligation.self_ty)
                );
                self.emit(codes::E0744, span, message);
                continue;
            }
            let message = match self.solver().select(&obligation, &self.param_env) {
                Ok(_) | Err(SelectionError::Ambiguous) => continue,
                Err(SelectionError::Overflow) => {
                    let message = crate::solve::endless_bound(self.ctxt, &obligation);
                    self.emit(codes::E0723, span, message);
                    continue;
                }
                Err(SelectionError::NotImplemented) => {
                    let closure = match tcx.kind(obligation.self_ty) {
                        TyKind::Closure(id, _) => self.results.closure_kinds.get(&id).copied(),
                        _ => None,
                    };
                    let lang = self.ctxt.lang_name(obligation.trait_);
                    if let Some(name @ ("Send" | "Sync" | "Static")) = lang {
                        if let ("Static", TyKind::Closure(id, _)) =
                            (name, tcx.kind(obligation.self_ty))
                        {
                            if self.captures_statics(id, obligation.trait_) {
                                continue;
                            }
                        }
                        self.report_auto_trait(&obligation, name, span);
                        continue;
                    }
                    // A closure that is only `FnMut` because it assigns
                    // an upvar is rustc's E0594 at each assigned place, not one
                    // E0744 at the call.
                    if let (Some("Fn"), Some(ClosureKind::FnMut), TyKind::Closure(id, _)) =
                        (lang, closure, tcx.kind(obligation.self_ty))
                    {
                        if let Some(writes) = self.results.closure_writes.get(&id) {
                            let writes = writes.clone();
                            for (place, at) in writes {
                                let name = self.capture_name(&place);
                                let message = format!(
                                    "cannot assign to `{name}`, as it is a captured variable in a \
                                     `Fn` closure"
                                );
                                self.emit(codes::E0809, at, message);
                            }
                            continue;
                        }
                    }
                    let why = match (lang, closure) {
                        (Some("Fn"), Some(ClosureKind::FnMut)) => {
                            "; the closure changes a captured value, so it is only `FnMut`"
                        }
                        (Some("Fn" | "FnMut"), Some(ClosureKind::FnOnce)) => {
                            "; the closure moves a captured value, so it is only `FnOnce`"
                        }
                        _ => "",
                    };
                    // A method's own `where Self: Trait` names the
                    // method, not just the type that missed the bound.
                    match method {
                        Some(name) => format!(
                            "the method `{name}` needs `{}: {}`{why}",
                            self.show(obligation.self_ty),
                            obligation.display(tcx)
                        ),
                        None => format!(
                            "`{}` does not implement `{}`{why}",
                            self.show(obligation.self_ty),
                            obligation.display(tcx)
                        ),
                    }
                }
            };
            let mut diag = Diagnostic::error(codes::E0744, span, message);
            if let Some(fix) = self.idiom_into_value_fix(&obligation, span) {
                diag = diag.with_fix(fix);
            } else if let Some(fix) =
                self.derive_fix(obligation.self_ty, tcx.def_name(obligation.trait_).as_str())
            {
                diag = diag
                    .with_extra(
                        "note",
                        format!("add `#[derive({})]`", tcx.def_name(obligation.trait_)),
                    )
                    .with_fix(fix);
            }
            // `AsRef<Path>` is `AsPath`.
            let trait_name = tcx.def_name(obligation.trait_);
            if trait_name.as_str() == "AsPath"
                || trait_name.as_str() == "AsRef"
                    && obligation.display(tcx).to_string().contains("Path")
            {
                diag = diag.with_extra(
                    "note",
                    "a path parameter is `P: AsPath`, not `AsRef<Path>`; `&str`, `String`, \
                     `&Path` and `PathBuf` implement it",
                );
            }
            self.sink.emit(diag);
        }
    }

    /// `E0747` (`Send`, `Sync`) or `E0748` (`Static`) for an obligation that
    /// fails, naming the captured value that makes a closure fail.
    pub(super) fn report_auto_trait(&mut self, obligation: &TraitRef, name: &str, span: Span) {
        let tcx = self.tcx();
        let self_ty = obligation.self_ty;
        let culprit = match tcx.kind(self_ty) {
            TyKind::Closure(_, substs) => substs.ty(0).and_then(|env| {
                let parts = match tcx.kind(env) {
                    TyKind::Tuple(items) => items,
                    _ => vec![env],
                };
                parts.into_iter().find(|&part| {
                    let part_obligation = TraitRef {
                        trait_: obligation.trait_,
                        self_ty: part,
                        substs: Substs::empty(),
                    };
                    self.solver()
                        .select(&part_obligation, &self.param_env)
                        .is_err()
                })
            }),
            _ => None,
        };
        let subject = match culprit {
            Some(part) => format!("the closure captures `{}`, which", self.show(part)),
            None => format!("`{}`", self.show(self_ty)),
        };
        let note = (name == "Static" && self.dyn_spans.contains(&span)).then_some(
            "`Box<dyn Trait>` is `Box<dyn Trait + Static>`, as in Rust; \
             write `Box<dyn Trait + '_>` to let it borrow",
        );
        let (code, message) = match name {
            "Send" => (
                codes::E0747,
                format!("{subject} is not `Send`, so it cannot be moved to another thread"),
            ),
            "Sync" => (
                codes::E0747,
                format!("{subject} is not `Sync`, so it cannot be shared between threads"),
            ),
            _ if note.is_some() => (
                codes::E0748,
                format!(
                    "{subject} may hold a borrow, so it cannot become a `Static` `dyn`; \
                     capture owned values with `move fn` or share them with `Arc`"
                ),
            ),
            _ => (
                codes::E0748,
                format!(
                    "{subject} may hold a borrow, but a spawned thread may outlive it; \
                     capture owned values with `move fn` or share them with `Arc`"
                ),
            ),
        };
        let mut diag = Diagnostic::error(code, span, message);
        if let Some(note) = note {
            diag = diag.with_extra("note", note);
        }
        self.sink.emit(diag);
    }

    /// Report each integer literal that does not fit its inferred type.
    pub(super) fn check_int_lits(&mut self) {
        for (ty, value, negated, span) in std::mem::take(&mut self.int_lits) {
            let ty = self.infcx.resolve(ty);
            let Some((low, high)) = int_bounds(self.tcx().kind(ty), self.ctxt.pointer_size())
            else {
                continue;
            };
            let fits = if negated {
                value <= low.unsigned_abs()
            } else {
                value <= high
            };
            if !fits {
                let sign = if negated { "-" } else { "" };
                let message = format!(
                    "the literal `{sign}{value}` does not fit in `{}`",
                    self.show(ty)
                );
                self.emit(codes::E0101, span, message);
            }
        }
    }

    /// Report a negation whose operand turned out unsigned.
    pub(super) fn check_negations(&mut self) {
        for (ty, span) in std::mem::take(&mut self.negations) {
            let ty = self.infcx.resolve(ty);
            if matches!(self.tcx().kind_ref(ty), TyKind::Uint(_)) {
                let message = format!(
                    "cannot negate a value of the unsigned type `{}`",
                    self.show(ty)
                );
                self.emit(codes::E0710, span, message);
            }
        }
    }

    /// A `?` whose error nothing has said converts it into itself.
    pub(super) fn settle_open_tries(&mut self) {
        for &(target, source, _) in &self.try_converts {
            let source = self.infcx.resolve(source);
            if self.infcx.var_kind_of(source) == Some(VarKind::General) {
                self.infcx.unify(source, target);
            }
        }
    }

    /// The `?` conversions whose error was an open projection when seen.
    pub(super) fn check_try_converts(&mut self) {
        let seen = std::mem::take(&mut self.try_converts);
        self.settle_tries(seen);
    }

    /// Those after the first `before`, at the end of a closure's body.
    pub(super) fn check_closure_tries(&mut self, before: usize) {
        let seen = self
            .try_converts
            .split_off(before.min(self.try_converts.len()));
        let (later, now): (Vec<_>, _) = seen.into_iter().partition(|(_, source, _)| {
            matches!(
                self.tcx().kind_ref(self.infcx.resolve(*source)),
                TyKind::Projection { .. } | TyKind::Infer(_)
            )
        });
        self.settle_tries(now);
        self.try_converts.extend(later);
    }

    fn settle_tries(&mut self, tries: Vec<(Ty, Ty, Span)>) {
        for (target, source, span) in tries {
            let source = self.normalize(source);
            // Still open: the unmet `FromStr` bound is the error to report.
            let open = matches!(self.tcx().kind_ref(source), TyKind::Projection { .. });
            if open || source.has_error(self.tcx()) || self.converts(target, source) {
                continue;
            }
            let message = format!(
                "`{}` does not convert into `{}`",
                self.show(source),
                self.show(target)
            );
            self.emit(codes::E0717, span, message);
        }
    }

    /// A `&T as *mut _` whose `_` nothing else decided points at `T`.
    pub(super) fn open_ref_casts(&mut self) {
        for &(_, from, to, _) in &self.casts.clone() {
            let (from, to) = (self.infcx.resolve(from), self.infcx.resolve(to));
            if let (TyKind::Ref(_, have, pointee), TyKind::Ptr(want, open)) =
                (self.tcx().kind(from), self.tcx().kind(to))
            {
                let open_var = matches!(
                    self.tcx().kind_ref(self.infcx.resolve(open)),
                    TyKind::Infer(_)
                );
                if open_var && (have.is_mut() || !want.is_mut()) {
                    self.infcx.unify(open, pointee);
                }
            }
            // `*mut T as *const _` keeps the pointee.
            if let (TyKind::Ptr(_, pointee), TyKind::Ptr(_, open)) =
                (self.tcx().kind(from), self.tcx().kind(to))
            {
                if matches!(
                    self.tcx().kind_ref(self.infcx.resolve(open)),
                    TyKind::Infer(_)
                ) {
                    self.infcx.unify(open, pointee);
                }
            }
        }
    }

    /// Check the casts whose source or target was a variable when they were seen.
    pub(super) fn check_casts(&mut self) {
        for (inner, from, to, span) in std::mem::take(&mut self.casts) {
            let (from, to) = (self.infcx.resolve(from), self.infcx.resolve(to));
            if matches!(self.tcx().kind_ref(to), TyKind::FnPtr(..)) {
                self.reify_cast(inner, from, to, span);
                continue;
            }
            if !self.cast_ok(from, to, span) {
                let message = format!("cannot cast `{}` to `{}`", self.show(from), self.show(to));
                self.emit(codes::E0718, span, message);
            }
        }
    }

    /// Report an `int_*` or `float_*` intrinsic used outside `std` on a type
    /// it has no lowering for.
    pub(super) fn check_intrinsics(&mut self) {
        for (id, substs, span) in std::mem::take(&mut self.intrinsics) {
            let name = self.ctxt.pkg().def(id).name;
            let (want, fits): (&str, fn(&TyKind) -> bool) = if name.as_str().starts_with("int_") {
                ("an integer", |kind| {
                    matches!(kind, TyKind::Int(_) | TyKind::Uint(_))
                })
            } else if name.as_str().starts_with("float_") {
                ("a float", |kind| matches!(kind, TyKind::Float(_)))
            } else {
                continue;
            };
            let Some(ty) = substs.tys().next().map(|ty| self.infcx.resolve(ty)) else {
                continue;
            };
            if ty.has_error(self.tcx()) || ty.has_infer(self.tcx()) || fits(&self.tcx().kind(ty)) {
                continue;
            }
            let message = format!("`{name}` needs {want} type, found `{}`", self.show(ty));
            self.emit(codes::E0745, span, message);
        }
    }

    /// A struct or enum applied to its turbofish (`S::<u8> { .. }`,
    /// `None::<u8>`), else to fresh variables the context unifies.
    pub(super) fn fresh_adt_ty(
        &mut self,
        def: DefId,
        args: &Option<Vec<HirType>>,
        span: Span,
    ) -> Ty {
        let substs = self.instantiate(def, args, span);
        // Its lifetimes too, as a written type has them, so borrowck sees
        // that the value may hold a borrow.
        let lifetimes = self.ctxt.generics_of(def).lifetimes.len();
        let mut args = vec![GenericArg::Region(Region::Erased); lifetimes];
        args.extend(substs.0);
        let substs = Substs::new(args);
        self.tcx().intern(TyKind::Adt(def, substs))
    }

    /// `substs` with `def`'s own parameters after them: the turbofish's
    /// types, or a fresh variable each.
    pub(super) fn method_substs(
        &mut self,
        def: DefId,
        substs: Substs,
        turbofish: &Option<Vec<HirType>>,
        span: Span,
    ) -> Substs {
        let generics = self.ctxt.generics_of(def);
        let own = generics.params.len();
        let named = named_params(generics);
        // A parameter the candidate left unbound (the receiver was still an
        // inference variable there) is inferred from the receiver.
        let mut args = Vec::with_capacity(substs.0.len() + own);
        for arg in substs.0 {
            args.push(match arg {
                GenericArg::Ty(ty) if matches!(self.tcx().kind_ref(ty), TyKind::Error) => {
                    GenericArg::Ty(self.infcx.var_at(VarKind::General, span))
                }
                other => other,
            });
        }
        match turbofish {
            Some(types) => {
                let mut lowered: Vec<Ty> = (types.iter().enumerate())
                    .map(|(index, ty)| self.lower_arg(def, index, ty))
                    .collect();
                if lowered.len() == named {
                    lowered.extend((named..own).map(|_| self.infcx.var_at(VarKind::General, span)));
                }
                if lowered.len() != own {
                    let plural = if own == 1 { "" } else { "s" };
                    let message = format!(
                        "expected {own} generic argument{plural}, found {}",
                        lowered.len()
                    );
                    self.emit(codes::E0702, span, message);
                }
                for index in 0..own {
                    let ty = lowered
                        .get(index)
                        .copied()
                        .unwrap_or_else(|| self.error_ty());
                    args.push(GenericArg::Ty(ty));
                }
            }
            None => {
                for _ in 0..own {
                    args.push(GenericArg::Ty(self.infcx.var_at(VarKind::General, span)));
                }
            }
        }
        Substs::new(args)
    }
}

/// How many parameters a turbofish must name: a parameter typed `impl Trait` adds one at
/// the end that is inferred.
fn named_params(generics: &crate::global::Generics) -> usize {
    let is_named = |param: &&crate::global::GenericParam| !param.name.as_str().starts_with("impl ");
    generics.params.iter().filter(is_named).count()
}
