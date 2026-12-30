//! Literals, paths and associated items.

use super::{
    codes, probe, Checker, DefId, DefKind, ExprKind, FloatTy, Folder, GenericArg, HirExpr, HirType,
    ImplSource, InferCtxt, ItemKind, Lit, Mutability, Paths, Pick, Region, Res, SelectionError,
    Span, StructKind, Substs, Symbol, TraitRef, Ty, TyCtxt, TyKind, UintTy, VarKind, VariantKind,
    Visitor,
};
use shiba_types::{fold_ty, TyFlags};

impl Checker<'_, '_> {
    // ---- literals and names -----------------------------------------------

    pub(super) fn lit_ty(&mut self, lit: &Lit, span: Span, expected: Option<Ty>) -> Ty {
        let neg = matches!(lit, Lit::NegInt { .. });
        match lit {
            Lit::Int { value, suffix } | Lit::NegInt { value, suffix } => {
                if let Some(suffix) = suffix {
                    let ty = if let Some(ty) = self.suffix_ty(*suffix) {
                        ty
                    } else {
                        let message = format!("`{suffix}` is not a numeric type");
                        self.emit(codes::E0701, span, message);
                        return self.error_ty();
                    };
                    self.int_lits.push((ty, *value, neg, span));
                    ty
                } else {
                    let ty = match expected.map(|ty| self.infcx.shallow(ty)) {
                        Some(expected)
                            if matches!(
                                self.tcx().kind_ref(expected),
                                TyKind::Int(_) | TyKind::Uint(_)
                            ) =>
                        {
                            expected
                        }
                        _ => self.infcx.int_literal(span),
                    };
                    self.int_lits.push((ty, *value, neg, span));
                    ty
                }
            }
            Lit::Float { suffix, .. } => match suffix {
                Some(suffix) => {
                    if let Some(ty) = self.suffix_ty(*suffix) {
                        ty
                    } else {
                        let message = format!("`{suffix}` is not a numeric type");
                        self.emit(codes::E0701, span, message);
                        self.error_ty()
                    }
                }
                None => self.infcx.var_at(VarKind::Float, span),
            },
            Lit::Str(_) | Lit::RawStr(_) => {
                let inner = self.tcx().str();
                self.tcx()
                    .intern(TyKind::Ref(Region::Static, Mutability::Not, inner))
            }
            Lit::ByteStr(_) => {
                let byte = self.tcx().uint(UintTy::U8);
                let slice = self.tcx().intern(TyKind::Slice(byte));
                self.tcx()
                    .intern(TyKind::Ref(Region::Static, Mutability::Not, slice))
            }
            Lit::Char(_) => self.tcx().intern(TyKind::Char),
            Lit::Bool(_) => self.bool_ty(),
        }
    }

    pub(super) fn suffix_ty(&self, suffix: Symbol) -> Option<Ty> {
        let prim = shiba_hir::PrimTy::from_name(suffix.as_str())?;
        Some(match prim {
            shiba_hir::PrimTy::Int(int) => self.tcx().int(crate::lower::int_ty(int)),
            shiba_hir::PrimTy::Uint(uint) => self.tcx().uint(crate::lower::uint_ty(uint)),
            shiba_hir::PrimTy::Float(float) => self.tcx().float(crate::lower::float_ty(float)),
            _ => return None,
        })
    }

    pub(super) fn res_ty(&mut self, res: Res, args: &Option<Vec<HirType>>, span: Span) -> Ty {
        match res {
            Res::Local(id) => {
                self.note_capture(id);
                self.results.local(id)
            }
            Res::SelfValue => {
                if let Some(ty) = self.self_ty {
                    if let Some(id) = self.self_local {
                        self.note_capture(id);
                    }
                    ty
                } else {
                    self.emit(codes::E0710, span, "`self` is only valid in a method");
                    self.error_ty()
                }
            }
            Res::Def(id) => {
                self.check_deprecated(id, span);
                self.def_ty(id, args, span)
            }
            Res::Prim(_) => {
                self.emit(codes::E0710, span, "a type is not a value");
                self.error_ty()
            }
            Res::SelfTy => {
                self.emit(codes::E0710, span, "`Self` is not a value");
                self.error_ty()
            }
            Res::Err => self.error_ty(),
        }
    }

    /// An array length or const argument in `ty` that names an
    /// ambiguous `H::S`; each is E0724 (the length evaluator would say E0703/E0202).
    pub(super) fn ambiguous_lens(&mut self, ty: &HirType) -> bool {
        let mut paths = Paths(Vec::new());
        paths.walk_type(ty);
        self.ambiguous_paths(paths.0)
    }

    pub(super) fn ambiguous_len(&mut self, expr: &HirExpr) -> bool {
        let mut paths = Paths(Vec::new());
        paths.walk_expr(expr);
        self.ambiguous_paths(paths.0)
    }

    pub(super) fn ambiguous_paths(&mut self, paths: Vec<&HirExpr>) -> bool {
        let mut found = false;
        for expr in paths {
            if let ExprKind::Res(Res::Def(id), Some(args)) = &expr.kind {
                found |= matches!(self.pick_const(*id, args, expr.span), Pick::Ambiguous);
            }
        }
        found
    }

    /// The resolver's candidate list alone: no argument was written.
    pub(super) fn only_candidates(args: &[HirType]) -> bool {
        matches!(args, [only] if matches!(only.kind, shiba_hir::TypeKind::Candidates(..)))
    }

    /// `H::S` where more than one trait in scope gives `H` an `S`
    /// (rustc E0034). The resolver lists those traits; each counts whose impl
    /// may apply at the path's type, so a bound the type does not meet, or
    /// another instantiation, rules its trait out.
    /// One survivor whose impl is not the resolver's pick is read
    /// through its trait, for mono to select the impl.
    pub(super) fn pick_const(&mut self, id: DefId, args: &[HirType], span: Span) -> Pick {
        let Some(shiba_hir::TypeKind::Candidates(alias, traits)) = args.last().map(|arg| &arg.kind)
        else {
            return Pick::Keep;
        };
        // An inherent fn wins over every trait's (rustc),
        // and the resolver already picked it; re-checking the trait list
        // here would call `I::f()` ambiguous. Inherent consts still go
        // through: the applicable inherent impl must be selected below.
        {
            let pkg = self.ctxt.pkg();
            if pkg.def(id).kind != DefKind::AssocConst
                && pkg.def(id).parent.is_some_and(|imp| {
                    pkg.def(imp).kind == DefKind::Impl && self.ctxt.impl_trait_ref(imp).is_none()
                })
            {
                return Pick::Keep;
            }
        }
        let written = match args.first().map(|arg| &arg.kind) {
            Some(shiba_hir::TypeKind::Qualifier(inner)) => Some(&**inner),
            _ => alias.as_deref(),
        };
        let through = if let Some(written) = written {
            self.lower(written)
        } else {
            let Some(imp) = self.ctxt.pkg().def(id).parent else {
                return Pick::Keep;
            };
            let Some(self_ty) = self.ctxt.type_of(imp) else {
                return Pick::Keep;
            };
            match self.tcx().kind(self_ty) {
                // A written turbofish (`G::<u32>::S`) pins
                // the type; fresh variables would match the first impl.
                TyKind::Adt(adt, _) => {
                    let turbo: Option<Vec<HirType>> = Self::split_turbofish(&Some(args.to_vec()))
                        .1
                        .map(<[HirType]>::to_vec);
                    if turbo.is_some() {
                        self.fresh_adt_ty(adt, &turbo, span)
                    } else {
                        self.fresh_adt_ty(adt, &None, span)
                    }
                }
                TyKind::Int(_)
                | TyKind::Uint(_)
                | TyKind::Float(_)
                | TyKind::Bool
                | TyKind::Char
                | TyKind::Str => self_ty,
                _ => return Pick::Keep,
            }
        };
        let mut applies = Vec::new();
        for &trait_ in traits {
            let generics = self.ctxt.generics_of(trait_);
            let (lifetimes, params) = (generics.lifetimes.len(), generics.params.len());
            let vars: Vec<Ty> = (0..params)
                .map(|_| self.infcx.var_at(VarKind::General, span))
                .collect();
            let mut substs = vec![GenericArg::Region(Region::Erased); lifetimes];
            substs.extend(vars.iter().map(|&var| GenericArg::Ty(var)));
            let obligation = TraitRef {
                trait_,
                self_ty: through,
                substs: Substs::new(substs),
            };
            let may = match self.solver().select(&obligation, &self.param_env) {
                Ok(ImplSource::Impl(imp, _)) => Some(Some(imp)),
                Ok(_) | Err(SelectionError::Ambiguous) => Some(None),
                Err(SelectionError::NotImplemented | SelectionError::Overflow) => None,
            };
            // Used by this question alone.
            for var in vars {
                self.infcx.bind_error(var);
            }
            if let Some(imp) = may {
                applies.push((trait_, imp));
            }
        }
        // The resolver's item, unless another impl applies.
        let pkg = self.ctxt.pkg();
        let name = pkg.def(id).name;
        let parent = pkg.def(id).parent;
        // An inherent const wins over any trait's (rustc), and the
        // inherent impl that applies at `through` is the one whose const
        // this reads -- the resolver took the first inherent impl.
        let kind = pkg.def(id).kind;
        let own = parent.is_some_and(|imp| {
            pkg.def(imp).kind == DefKind::Impl && self.ctxt.impl_trait_ref(imp).is_none()
        });
        let is_adt = matches!(self.tcx().kind_ref(through), TyKind::Adt(..));
        let mut inherent = if own && !is_adt && kind == DefKind::AssocConst {
            // A primitive has one inherent impl.
            vec![id]
        } else {
            self.applicable_inherent(name, kind, through)
        };
        if kind == DefKind::AssocFn {
            inherent.retain(|&item| self.visible_from_here(item));
            // [`Self::pick_fn`] takes it.
            if !inherent.is_empty() {
                self.settle_open(through);
                return Pick::Keep;
            }
        }
        let picked = match inherent[..] {
            [item] if item != id => Some(Pick::Item(item)),
            // The resolver's own inherent const applies: it wins over any
            // trait, so keep it outright.
            [_] => Some(Pick::Keep),
            _ => match applies[..] {
                [(trait_, imp)]
                    if imp.is_none_or(|imp| Some(imp) != parent) && parent != Some(trait_) =>
                {
                    (pkg.children(trait_).iter().copied())
                        .find(|&c| {
                            pkg.def(c).kind == DefKind::AssocConst && pkg.def(c).name == name
                        })
                        .map(|item| Pick::Through(item, through))
                }
                _ => None,
            },
        };
        // `through` was lowered for this question alone; its open arguments
        // are no "never constrained" of their own. A `Through` pick keeps it
        // live in `trait_consts`, so only bind-error the rest.
        if !matches!(picked, Some(Pick::Through(..))) {
            self.settle_open(through);
        }
        if let Some(pick) = picked {
            return pick;
        }
        if matches!(inherent[..], [_]) {
            return Pick::Keep;
        }
        if inherent.is_empty()
            && applies.is_empty()
            && pkg.def(id).kind == DefKind::AssocConst
            && matches!(
                self.tcx().kind_ref(self.infcx.resolve(through)),
                TyKind::Adt(..)
            )
            && (!traits.is_empty() || {
                let through = self.infcx.resolve(through);
                !through.has_infer(self.tcx()) && !through.has_params(self.tcx())
            })
        {
            // No impl applies at `through` -- rustc E0599. (An
            // undecided `through` selects `Deferred`, counted above, so
            // this is a concrete miss.)
            let message = format!(
                "no associated constant named `{name}` found for `{}`",
                self.show(through)
            );
            self.emit(codes::E0715, span, message);
            return Pick::Ambiguous;
        }
        if let ([(trait_, _)], DefKind::AssocFn) = (&applies[..], kind) {
            // The resolver's fn is of a trait that is not in scope, or not of this type.
            let of = parent.map(|at| self.ctxt.impl_trait_ref(at).map_or(at, |of| of.trait_));
            if of != Some(*trait_) {
                let trait_ = pkg.def(*trait_).name;
                let message = format!(
                    "`{name}` is the one of `{trait_}` here; write `<Type as {trait_}>::{name}` to call it"
                );
                self.emit(codes::E0724, span, message);
                return Pick::Ambiguous;
            }
        }
        if applies.len() < 2 {
            return Pick::Keep;
        }
        let of: Vec<DefId> = applies.iter().map(|&(trait_, _)| trait_).collect();
        let names: Vec<String> = (self.trait_paths(&of).iter())
            .map(|name| format!("`{name}`"))
            .collect();
        let message = format!(
            "`{name}` is ambiguous: {} each give this type one; write `<Type as Trait>::{name}` to pick one",
            names.join(" and ")
        );
        self.emit(codes::E0724, span, message);
        Pick::Ambiguous
    }

    /// A path that surely names the trait `id` in this body: its name in the module, else its
    /// path from a root if all of it is visible. `other` may have the same name in a block.
    pub(super) fn callable(&self, id: DefId, other: DefId) -> Option<String> {
        let pkg = self.ctxt.pkg();
        let name = |id: DefId| pkg.def(id).name;
        let block = |id: DefId| pkg.def(id).parent.is_some_and(|at| pkg.def(at).is_block());
        if block(id) {
            return Some(name(id).to_string());
        }
        let home = probe::module_of(pkg, self.owner)?;
        let hidden = |here: Symbol| block(other) && name(other) == here;
        if pkg.def(id).parent == Some(home) && !hidden(name(id)) {
            return Some(name(id).to_string());
        }
        let imported = (pkg.trait_names.get(&home).into_iter().flatten())
            .find(|&&(here, of)| of == id && !hidden(here));
        if let Some((here, _)) = imported {
            return Some(here.to_string());
        }
        let package = pkg.package_of(self.owner);
        let of = pkg.package_of(id);
        let mut path = Vec::new();
        let mut at = id;
        while at != of {
            if !probe::visible_in(pkg, self.owner, at) {
                return None;
            }
            path.push(name(at).to_string());
            at = pkg.def(at).parent?;
        }
        let root = if of == package {
            "pkg".to_string()
        } else if name(of).as_str() == "std" {
            "std".to_string()
        } else {
            let deps = &pkg.sees.get(&package)?.deps;
            deps.iter().find(|&&(_, dep)| dep == of)?.0.to_string()
        };
        path.push(root);
        path.reverse();
        Some(path.join("::"))
    }

    /// The names of `traits`, with their modules if two have one name.
    pub(super) fn trait_paths(&self, traits: &[DefId]) -> Vec<String> {
        let pkg = self.ctxt.pkg();
        let name = |id: DefId| pkg.def(id).name;
        let twice = |id| {
            traits
                .iter()
                .filter(|&&other| name(other) == name(id))
                .count()
                > 1
        };
        let path = |id: DefId| {
            let mut path = vec![name(id).to_string()];
            let up = pkg.def(id).parent;
            let mut at = up.filter(|&up| twice(id) && !pkg.def(up).is_block());
            while let Some(up) = at {
                at = pkg.def(up).parent;
                let dep = pkg.deps.contains(&up) || name(up).as_str() == "std";
                if at.is_none() {
                    path.push("pkg".to_string());
                } else if !pkg.def(up).is_block() {
                    path.push(name(up).to_string());
                }
                if dep {
                    break;
                }
            }
            path.reverse();
            path.join("::")
        };
        traits.iter().map(|&id| path(id)).collect()
    }

    /// The inherent impls of `through` that declare a `kind` item
    /// `name` and apply at `through` -- header matches and every predicate
    /// holds -- as the items themselves.
    pub(super) fn applicable_inherent(
        &mut self,
        name: Symbol,
        kind: DefKind,
        through: Ty,
    ) -> Vec<DefId> {
        let tcx = self.tcx();
        let through = self.infcx.resolve(through);
        let pkg = self.ctxt.pkg();
        let impls = match tcx.kind(through) {
            TyKind::Adt(adt, _) => self.ctxt.inherent_impls_of(adt).to_vec(),
            // `[T]`, `str`, a number: only a fn is looked for.
            _ if kind == DefKind::AssocFn => (probe::impls(self.ctxt).iter().copied())
                .filter(|&imp| self.ctxt.impl_trait_ref(imp).is_none())
                .collect(),
            _ => return Vec::new(),
        };
        let mut found = Vec::new();
        for imp in impls {
            let Some(item) = (pkg.children(imp).iter().copied()).find(|&child| {
                let data = pkg.def(child);
                data.kind == kind && data.name == name
            }) else {
                continue;
            };
            // As in rustc, one that is private to another module is passed over.
            if pkg.def(item).vis == shiba_ast::Vis::Private && !self.visible_from_here(item) {
                continue;
            }
            let Some(self_ty) = self.ctxt.type_of(imp) else {
                continue;
            };
            // `impl P<<u8 as Tr>::Out>`.
            let self_ty = self.normalize(self_ty);
            let params = self.ctxt.generics_of(imp).params.len();
            let mut bindings = vec![None; params];
            if !probe::match_ty(self.ctxt, self_ty, through, &mut bindings) {
                continue;
            }
            let solver = self.solver();
            let substs = solver.impl_substs(imp, bindings, &self.param_env.clone());
            if !solver.params_end_sized(imp, &substs, &self.param_env) {
                continue;
            }
            let holds = self.ctxt.predicates_of(imp).iter().all(|predicate| {
                let reference = TraitRef {
                    trait_: predicate.trait_,
                    self_ty: substs.subst(tcx, predicate.self_ty),
                    substs: Substs::new(
                        predicate
                            .substs
                            .0
                            .iter()
                            .map(|arg| match arg {
                                GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, *ty)),
                                region @ GenericArg::Region(_) => *region,
                            })
                            .collect(),
                    ),
                };
                solver.select(&reference, &self.param_env).is_ok()
            });
            if holds {
                found.push(item);
            }
        }
        found
    }

    /// The fn the path to `id` calls, which the resolver found by its name
    /// alone: of several inherent impls with that fn, the one that applies at the
    /// path's type; and for `Self::f` in a trait's impl, the type's own `f`
    /// before the trait's (rustc). `None` when more than one may apply, reported.
    pub(super) fn pick_fn(
        &mut self,
        id: DefId,
        args: &Option<Vec<HirType>>,
        span: Span,
    ) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let (name, Some(parent)) = (pkg.def(id).name, pkg.def(id).parent) else {
            return Some(id);
        };
        let own =
            pkg.def(parent).kind == DefKind::Impl && self.ctxt.impl_trait_ref(parent).is_none();
        let written = Self::split_turbofish(args).0;
        if written.is_some_and(|ty| matches!(ty.kind, shiba_hir::TypeKind::QSelf(..))) {
            return Some(id);
        }
        if own {
            let several = match self.ctxt.type_of(parent).map(|ty| self.tcx().kind(ty)) {
                Some(TyKind::Adt(adt, _)) => {
                    let has = |&&imp: &&DefId| {
                        (pkg.children(imp).iter()).any(|&child| {
                            pkg.def(child).kind == DefKind::AssocFn && pkg.def(child).name == name
                        })
                    };
                    self.ctxt.inherent_impls_of(adt).iter().filter(has).count() > 1
                }
                _ => false,
            };
            if !several {
                return Some(id);
            }
        } else if !written
            .is_some_and(|ty| matches!(ty.kind, shiba_hir::TypeKind::Res(Res::SelfTy, _)))
        {
            return Some(id);
        }
        let through = match (written, self.ctxt.type_of(parent)) {
            (Some(written), _) => self.lower(written),
            (None, Some(ty)) => match self.tcx().kind(ty) {
                TyKind::Adt(adt, _) => self.fresh_adt_ty(adt, &None, span),
                _ => return Some(id),
            },
            _ => return Some(id),
        };
        let through = self.infcx.resolve(through);
        if matches!(self.tcx().kind_ref(through), TyKind::Param(..)) {
            return Some(id);
        }
        let mut found = self.applicable_inherent(name, DefKind::AssocFn, through);
        found.retain(|&item| self.visible_from_here(item));
        let open = through.has_infer(self.tcx());
        let shown = self.show(through);
        self.settle_open(through);
        match found[..] {
            [only] => Some(only),
            [_, _, ..] if open => {
                let message = format!(
                    "`{name}` is ambiguous: {} impls of `{shown}` have one; write the type's arguments to pick one",
                    found.len()
                );
                self.emit(codes::E0724, span, message);
                None
            }
            _ => Some(id),
        }
    }

    /// Settle the open variables of `ty`, which one question used alone.
    fn settle_open(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            let ty = self.infcx.resolve(ty);
            if let TyKind::Infer(_) = tcx.kind(ty) {
                self.infcx.bind_error(ty);
            } else {
                stack.extend(ty.walk(tcx));
            }
        }
    }

    /// `item`, a trait's const, read at `Self` = `through`.
    pub(super) fn picked_const_ty(&mut self, expr: &HirExpr, item: DefId, through: Ty) -> Ty {
        let ty = self.trait_const_ty(expr, item, &None);
        let key = self.hir(expr.id);
        if let Some(self_ty) =
            (self.results.trait_consts.get(&key)).and_then(|(_, substs)| substs.tys().last())
        {
            self.infcx.unify(self_ty, through);
        }
        ty
    }

    /// `item`, another inherent impl's const: record it as the
    /// inherent path does, so mono and the interpreter read its value.
    pub(super) fn picked_item_ty(&mut self, expr: &HirExpr, item: DefId, args: &[HirType]) -> Ty {
        if self.generic_const_impl(item).is_some() {
            return self.generic_const_ty(expr, item, &Some(args.to_vec()));
        }
        if self.inherent_const_impl(item).is_some() {
            return self.inherent_const_ty(expr, item, &Some(args.to_vec()), false);
        }
        let span = expr.span;
        let imp = self.ctxt.pkg().def(item).parent.expect("an impl's const");
        let generics = self.ctxt.generics_of(imp).clone();
        let declared = self.ctxt.type_of(item).unwrap_or_else(|| self.error_ty());
        let mut substs: Vec<GenericArg> =
            vec![GenericArg::Region(Region::Erased); generics.lifetimes.len()];
        substs.extend(
            (0..generics.params.len())
                .map(|_| GenericArg::Ty(self.infcx.var_at(VarKind::General, span))),
        );
        let substs = Substs::new(substs);
        let ty = substs.subst(self.tcx(), declared);
        self.results
            .trait_consts
            .insert(self.hir(expr.id), (item, substs));
        ty
    }

    /// The trait const an impl's const implements, when the trait has lifetimes:
    /// they are what the impl must relate to the path's.
    pub(super) fn trait_const_of_impl(&self, id: DefId) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(id);
        let imp = data.parent.filter(|_| data.kind == DefKind::AssocConst)?;
        let head = self
            .ctxt
            .impl_trait_ref(imp)
            .filter(|_| pkg.def(imp).kind == DefKind::Impl)?;
        if self.ctxt.generics_of(head.trait_).lifetimes.is_empty() {
            return None;
        }
        (pkg.children(head.trait_).iter().copied())
            .find(|&c| pkg.def(c).kind == DefKind::AssocConst && pkg.def(c).name == data.name)
    }

    pub(super) fn is_trait_const(&self, id: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(id);
        data.kind == DefKind::AssocConst
            && data
                .parent
                .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait)
    }

    /// The impl an inherent const belongs to, when the const's type names one of the
    /// lifetimes of the impl. `impl<'b> H<'b> { const S: &'b str }` relates the impl's
    /// lifetime to the path's, as the trait-const path does for a trait's. A const whose
    /// type names none (`const N: usize`) has nothing to relate and keeps the plain path.
    pub(super) fn inherent_const_impl(&self, id: DefId) -> Option<DefId> {
        let (tcx, pkg) = (self.tcx(), self.ctxt.pkg());
        let data = pkg.def(id);
        let imp = data.parent.filter(|_| data.kind == DefKind::AssocConst)?;
        if pkg.def(imp).kind != DefKind::Impl {
            return None;
        }
        let declared = self.ctxt.type_of(id)?;
        // With type parameters: a scalar is `generic_const_impl`'s, and a type that names
        // one is not read through them.
        let generic =
            crate::consts::is_scalar(tcx, declared) || crate::consts::is_open(tcx, declared);
        let names_one = tcx.flags(declared).intersects(TyFlags::RE_PARAM);
        (names_one && (self.ctxt.generics_of(imp).params.is_empty() || !generic)).then_some(imp)
    }

    /// The impl with type parameters the const `id` belongs to: they may
    /// decide its value or be in its type.
    pub(super) fn generic_const_impl(&self, id: DefId) -> Option<DefId> {
        let (pkg, tcx) = (self.ctxt.pkg(), self.tcx());
        let decides = |ty| crate::consts::is_scalar(tcx, ty) || crate::consts::is_open(tcx, ty);
        let data = pkg.def(id);
        let imp = data.parent.filter(|_| data.kind == DefKind::AssocConst)?;
        (pkg.def(imp).kind == DefKind::Impl
            && !self.ctxt.generics_of(imp).params.is_empty()
            && self.ctxt.type_of(id).is_some_and(decides))
        .then_some(imp)
    }

    /// `H::<T>::S` for a const of [`Self::generic_const_impl`]: records the
    /// arguments it is read at.
    pub(super) fn generic_const_ty(
        &mut self,
        expr: &HirExpr,
        id: DefId,
        args: &Option<Vec<HirType>>,
    ) -> Ty {
        self.check_deprecated(id, expr.span);
        let tcx = self.tcx();
        let imp = self.generic_const_impl(id).expect("checked by the caller");
        let params = self.ctxt.generics_of(imp).params.len();
        let mut substs = self.const_regions(imp, Self::split_turbofish(args).0);
        substs.extend(
            (0..params).map(|_| GenericArg::Ty(self.infcx.var_at(VarKind::General, expr.span))),
        );
        let substs = Substs::new(substs);
        let alias = args.iter().flatten().find_map(|arg| match &arg.kind {
            shiba_hir::TypeKind::Candidates(alias, _) => alias.as_deref(),
            _ => None,
        });
        let written = match Self::split_turbofish(args).0.map(|through| &through.kind) {
            Some(shiba_hir::TypeKind::Qualifier(inner) | shiba_hir::TypeKind::QSelf(inner, _)) => {
                Some(&**inner)
            }
            Some(_) => Self::split_turbofish(args).0,
            None => alias,
        };
        if let (Some(written), Some(self_ty)) = (written, self.ctxt.type_of(imp)) {
            let written = self.lower(written);
            self.infcx.unify(substs.subst(tcx, self_ty), written);
        }
        let declared = self.ctxt.type_of(id).unwrap_or_else(|| self.error_ty());
        let ty = substs.subst(tcx, declared);
        if !crate::consts::is_open(tcx, declared) {
            // The resolver may have named another impl's.
            let named = matches!(&expr.kind, ExprKind::Res(Res::Def(named), _) if *named == id);
            self.generic_consts.push((expr.id, named));
        }
        self.results
            .trait_consts
            .insert(self.hir(expr.id), (id, substs));
        ty
    }

    /// Forget the types a const is read at when they do not decide its value:
    /// they may stay open then.
    pub(super) fn settle_generic_consts(&mut self) {
        let tcx = self.tcx();
        for (id, named) in std::mem::take(&mut self.generic_consts) {
            let key = self.hir(id);
            let Some((def, substs)) = self.results.trait_consts.get(&key).cloned() else {
                continue;
            };
            if crate::consts::eval_declared(self.ctxt, def).is_err_and(|error| error.waits) {
                continue;
            }
            let open: Vec<Ty> = substs.tys().collect();
            self.results.trait_consts.remove(&key);
            // The lifetimes stay, as the type may name them, and the types with them if they
            // are known: the region check proves what the impl asks of both.
            let mut kept = Substs::empty();
            let names_one = |ty| tcx.flags(ty).intersects(TyFlags::RE_PARAM);
            if self.ctxt.type_of(def).is_some_and(names_one) {
                let known = !(open.iter()).any(|&ty| self.infcx.resolve(ty).has_infer(tcx));
                let stays = |arg: &GenericArg| known || matches!(arg, GenericArg::Region(_));
                kept.0.extend(substs.0.iter().copied().filter(stays));
            }
            if !named || !kept.is_empty() {
                self.results.trait_consts.insert(key, (def, kept));
            }
            let mut stack = open;
            while let Some(ty) = stack.pop() {
                let ty = self.infcx.resolve(ty);
                if let TyKind::Infer(_) = tcx.kind(ty) {
                    self.infcx.bind_error(ty);
                } else {
                    stack.extend(ty.walk(tcx));
                }
            }
        }
    }

    /// `H::<'b>::S` for an inherent const of `impl<'b> H<'b>`: the impl's
    /// lifetimes from the path, then its type parameters.
    pub(super) fn inherent_const_ty(
        &mut self,
        expr: &HirExpr,
        id: DefId,
        args: &Option<Vec<HirType>>,
        named: bool,
    ) -> Ty {
        let imp = self.inherent_const_impl(id).expect("checked by the caller");
        let generics = self.ctxt.generics_of(imp).clone();
        let declared = self.ctxt.type_of(id).unwrap_or_else(|| self.error_ty());
        let through = Self::split_turbofish(args).0;
        let params: Vec<GenericArg> = (generics.params.iter())
            .map(|_| GenericArg::Ty(self.infcx.var_at(VarKind::General, expr.span)))
            .collect();
        if let Some(through) = through {
            self.unify_qualifier(id, &Substs::new(params.clone()), through);
        }
        if !params.is_empty() {
            self.generic_consts.push((expr.id, named));
        }
        let mut substs = self.const_regions(imp, through);
        substs.extend(params);
        let substs = Substs::new(substs);
        let ty = substs.subst(self.tcx(), declared);
        self.results
            .trait_consts
            .insert(self.hir(expr.id), (id, substs));
        ty
    }

    /// The lifetimes that a const of `imp` is read at through the type `through`.
    fn const_regions(&mut self, imp: DefId, through: Option<&HirType>) -> Vec<GenericArg> {
        // Not `Erased`, which makes a `fn(&'b str)` in the type a `fn(&str)`.
        let mut regions = vec![Region::UNNAMED; self.ctxt.generics_of(imp).lifetimes.len()];
        if let Some(through) = through {
            let written = match &through.kind {
                shiba_hir::TypeKind::Qualifier(inner) | shiba_hir::TypeKind::QSelf(inner, _) => {
                    &**inner
                }
                _ => through,
            };
            self.written_regions(imp, written, &mut regions);
        }
        regions.into_iter().map(GenericArg::Region).collect()
    }

    /// Puts the lifetimes `written` names in the places of those of `imp`, by where the
    /// type of the impl has them: `G::<'static, &'x str>` says that the `'a` of
    /// `impl<'a> G<'static, &'a str>` is `'x`. Those not written, and those of a type
    /// written another way, such as through an alias, stay as they are.
    fn written_regions(&mut self, imp: DefId, written: &HirType, out: &mut [Region]) {
        use shiba_hir::TypeKind;
        let pkg = self.ctxt.pkg();
        let self_ty = |imp: DefId| match pkg.item(imp) {
            Some(ItemKind::Impl(def)) => Some(&def.self_ty),
            _ => None,
        };
        // `Self` is the type of the impl it is in, with that impl's lifetimes.
        let written = match written.kind {
            TypeKind::Res(Res::SelfTy, _) => {
                std::iter::successors(Some(self.owner), |&id| pkg.scope_parent(id))
                    .find_map(self_ty)
            }
            _ => Some(written),
        };
        let (Some(pattern), Some(written)) = (self_ty(imp), written) else {
            return;
        };
        let generics = self.ctxt.generics_of(imp);
        let mut found = Vec::new();
        let mut stack = vec![(pattern, written)];
        while let Some((pattern, written)) = stack.pop() {
            match (&pattern.kind, &written.kind) {
                (TypeKind::Lifetime(name), TypeKind::Lifetime(as_)) => {
                    found.push((*name, *as_, written));
                }
                (TypeKind::Ref(name, _, pattern), TypeKind::Ref(as_, _, inner)) => {
                    if let (Some(name), Some(as_)) = (name, as_) {
                        found.push((*name, *as_, written));
                    }
                    stack.push((pattern, inner));
                }
                (TypeKind::Res(head, patterns), TypeKind::Res(other, args)) if head == other => {
                    let is_lifetime = |ty: &&HirType| matches!(ty.kind, TypeKind::Lifetime(_));
                    let (lifetimes, types): (Vec<_>, Vec<_>) =
                        patterns.iter().partition(is_lifetime);
                    let (as_, others): (Vec<_>, Vec<_>) = args.iter().partition(is_lifetime);
                    // Left out, all of them, or as many as there are.
                    if lifetimes.len() == as_.len() {
                        stack.extend(lifetimes.into_iter().zip(as_));
                    }
                    stack.extend(types.into_iter().zip(others));
                }
                (TypeKind::Tuple(patterns), TypeKind::Tuple(args)) => {
                    stack.extend(patterns.iter().zip(args));
                }
                (TypeKind::Ptr(_, pattern), TypeKind::Ptr(_, inner))
                | (TypeKind::Slice(pattern), TypeKind::Slice(inner))
                | (TypeKind::Array(pattern, _), TypeKind::Array(inner, _)) => {
                    stack.push((pattern, inner));
                }
                (TypeKind::FnPtr(patterns, output), TypeKind::FnPtr(args, result)) => {
                    stack.extend(patterns.iter().zip(args));
                    stack.extend(output.as_deref().zip(result.as_deref()));
                }
                _ => {}
            }
        }
        for (name, as_, written) in found {
            let Some(index) = generics.lifetime_index(name) else {
                continue;
            };
            let at = HirType {
                id: written.id,
                span: written.span,
                kind: TypeKind::Lifetime(as_),
            };
            // `'_` is as if unwritten.
            let region = self.ctxt.lower_body_region(self.owner, &at, self.sink);
            if let Some(region) = region.filter(|&region| region != Region::Erased) {
                out[index as usize] = region;
            }
        }
    }

    /// `T::N`: the trait's const at the type it is read through; mono reads
    /// the impl's value, or the trait's default.
    pub(super) fn trait_const_ty(
        &mut self,
        expr: &HirExpr,
        id: DefId,
        args: &Option<Vec<HirType>>,
    ) -> Ty {
        let span = expr.span;
        self.check_deprecated(id, span);
        let Some(declared) = self.ctxt.type_of(id) else {
            return self.error_ty();
        };
        if !crate::consts::is_scalar(self.tcx(), declared) {
            let message = format!(
                "`{}` is a trait's associated const of a type other than a number, `bool`, `char` or `&str`, which is not readable through a type parameter or `Self` yet; name the implementing type",
                self.ctxt.pkg().def(id).name
            );
            self.emit(codes::E0710, span, message);
            return self.error_ty();
        }
        // A const has no generics of its own: the trait's arguments, then `Self`.
        let trait_ = self.ctxt.pkg().def(id).parent.expect("a trait's const");
        let count = self.ctxt.generics_of(trait_).params.len() + 1;
        let substs = Substs::new(
            (0..count)
                .map(|_| GenericArg::Ty(self.infcx.var_at(VarKind::General, span)))
                .collect(),
        );
        let mut regions = Vec::new();
        if let (Some(through), _) = Self::split_turbofish(args) {
            self.unify_qualifier(id, &substs, through);
            if let shiba_hir::TypeKind::QSelf(_, written) = &through.kind {
                regions = self.qualifier_regions(id, written, span);
            }
        }
        // `T::N` with `T: Tr<'a>`: the bound's lifetimes.
        if regions.is_empty() && !self.ctxt.generics_of(trait_).lifetimes.is_empty() {
            if let Some(self_ty) = substs.tys().last() {
                let self_ty = self.infcx.resolve(self_ty);
                let mut bounds =
                    (self.param_env.iter()).filter(|b| b.trait_ == trait_ && b.self_ty == self_ty);
                if let (Some(bound), None) = (bounds.next(), bounds.next()) {
                    regions = (bound.substs.0.iter())
                        .filter(|a| matches!(a, GenericArg::Region(_)))
                        .copied()
                        .collect();
                }
            }
        }
        self.register_predicates(id, &substs, span);
        // Unnamed lifetimes are inferred (`Hh::<'b>::S`), proved by borrowck.
        if regions.is_empty() {
            let count = self.ctxt.generics_of(trait_).lifetimes.len();
            regions = vec![GenericArg::Region(Region::Erased); count];
        }
        let mut full = regions;
        full.extend(substs.0.iter().copied());
        let substs = Substs::new(full);
        let ty = substs.subst(self.tcx(), declared);
        self.results
            .trait_consts
            .insert(self.hir(expr.id), (id, substs));
        ty
    }

    pub(super) fn def_ty(&mut self, id: DefId, args: &Option<Vec<HirType>>, span: Span) -> Ty {
        let id = if self.ctxt.pkg().def(id).kind == DefKind::AssocFn {
            match self.pick_fn(id, args, span) {
                Some(id) => id,
                None => return self.error_ty(),
            }
        } else {
            id
        };
        let data = self.ctxt.pkg().def(id);
        match data.kind {
            DefKind::AssocFn if self.overlapping_impl_item(id, span).is_some() => {
                let found = self.overlapping_impl_item(id, span);
                let (method, self_ty) = found.expect("checked above");
                self.trait_item_through(id, method, self_ty, args, span)
            }
            DefKind::Fn | DefKind::AssocFn | DefKind::ExternFn => {
                let substs = self.instantiate(id, args, span);
                self.register_predicates(id, &substs, span);
                // The destructor may not be named at all — as a callee
                // or as a value (`let g: fn(&mut S) = Drop::drop`), which
                // would otherwise still drop twice (rustc's E0040).
                if self.is_drop_method(id) {
                    self.destructor_named(span);
                }
                if crate::export::is_intrinsic(self.ctxt, id)
                    && !crate::export::in_std(self.ctxt, self.owner)
                {
                    self.intrinsics.push((id, substs.clone(), span));
                }
                if data.kind == DefKind::AssocFn {
                    self.check_item_visible(id, span);
                }
                self.tcx().intern(TyKind::FnDef(id, substs))
            }
            DefKind::Const | DefKind::AssocConst => {
                self.ctxt.type_of(id).unwrap_or_else(|| self.error_ty())
            }
            DefKind::ConstParam => crate::lower::const_param_ty(self.ctxt, id),
            DefKind::Static | DefKind::ExternStatic => {
                let foreign = data.kind == DefKind::ExternStatic;
                if self.unsafe_depth == 0 && (foreign || self.is_mut_static(id)) {
                    let message = format!(
                        "using the {} static `{}` needs an `unsafe` block",
                        if foreign { "foreign" } else { "mutable" },
                        data.name
                    );
                    self.emit(codes::E0719, span, message);
                }
                self.ctxt.type_of(id).unwrap_or_else(|| self.error_ty())
            }
            DefKind::Variant => {
                let parent = data.parent.expect("a variant has a parent");
                if let Some(VariantKind::Unit) = self.variant_kind(parent, id) {
                    let ty = self.fresh_adt_ty(parent, args, span);
                    self.register_written(ty, span);
                    ty
                } else {
                    let substs = self.instantiate(parent, args, span);
                    self.register_adt_predicates(parent, &substs, span);
                    self.tcx().intern(TyKind::FnDef(id, substs))
                }
            }
            DefKind::Struct => match self.ctxt.adt_def(id).map(|adt| adt.kind) {
                Some(crate::AdtKind::Struct(StructKind::Unit)) => {
                    let ty = self.fresh_adt_ty(id, args, span);
                    self.register_written(ty, span);
                    ty
                }
                Some(crate::AdtKind::Struct(StructKind::Tuple)) => {
                    let substs = self.instantiate(id, args, span);
                    self.register_adt_predicates(id, &substs, span);
                    self.tcx().intern(TyKind::FnDef(id, substs))
                }
                _ => {
                    let message = format!(
                        "`{}` is a struct type, not a value; write a struct literal",
                        data.name
                    );
                    self.emit(codes::E0710, span, message);
                    self.error_ty()
                }
            },
            _ => {
                let message = format!("`{}` is a {}, not a value", data.name, data.kind.describe());
                self.emit(codes::E0710, span, message);
                self.error_ty()
            }
        }
    }

    /// `Object::from` where the resolver named the first of several impls of
    /// one trait for that type: the trait's item and the type, so selection
    /// picks the impl from the arguments, as `<Object as From<_>>::from`.
    /// `i32::try_from(x)` too, where the program adds an impl to those of `std`.
    /// Not called, or without one, it stays the first: `i32::add` is a
    /// `fn(i32, i32) -> i32`.
    fn overlapping_impl_item(&self, id: DefId, span: Span) -> Option<(DefId, Ty)> {
        let pkg = self.ctxt.pkg();
        let name = pkg.def(id).name;
        let imp = pkg.def(id).parent?;
        let head = self.ctxt.impl_trait_ref(imp)?;
        let has = |imp: DefId| pkg.children(imp).iter().any(|&c| pkg.def(c).name == name);
        let impls = self.impls_for_head(head.trait_, head.self_ty);
        if impls.iter().filter(|&&imp| has(imp)).count() < 2 {
            return None;
        }
        let of_std = |&imp: &DefId| crate::export::in_std(self.ctxt, imp);
        let primitive = !matches!(self.tcx().kind_ref(head.self_ty), TyKind::Adt(..));
        if primitive && (self.callee != Some(span) || impls.iter().all(of_std)) {
            return None;
        }
        let method = pkg.children(head.trait_).iter().copied().find(|&child| {
            let data = pkg.def(child);
            data.kind == DefKind::AssocFn && data.name == name
        })?;
        Some((method, head.self_ty))
    }

    /// The impls of `trait_` for the struct, enum or primitive type `self_ty`,
    /// whatever its arguments.
    fn impls_for_head(&self, trait_: DefId, self_ty: Ty) -> Vec<DefId> {
        match self.tcx().kind(self_ty) {
            TyKind::Adt(adt, _) => self.ctxt.impls_of_trait_for(trait_, adt).to_vec(),
            TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Char
            | TyKind::Str => (self.ctxt.impls_of_trait(trait_).iter().copied())
                .filter(|&imp| {
                    (self.ctxt.impl_trait_ref(imp)).is_some_and(|head| head.self_ty == self_ty)
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The trait method `method` at `Self` = the type of `head`, with fresh
    /// arguments.
    pub(super) fn trait_item_through(
        &mut self,
        named: DefId,
        method: DefId,
        head: Ty,
        args: &Option<Vec<HirType>>,
        span: Span,
    ) -> Ty {
        let substs = self.instantiate(method, args, span);
        let trait_ = self
            .ctxt
            .pkg()
            .def(method)
            .parent
            .expect("a trait's method");
        let own = self.ctxt.generics_of(trait_).params.len();
        let self_ty = if let TyKind::Adt(adt, _) = self.tcx().kind(head) {
            let generics = self.ctxt.generics_of(adt);
            let mut adt_args: Vec<GenericArg> = (0..generics.lifetimes.len())
                .map(|_| GenericArg::Region(Region::Erased))
                .collect();
            for _ in 0..generics.params.len() {
                adt_args.push(GenericArg::Ty(self.infcx.var_at(VarKind::General, span)));
            }
            self.tcx().intern(TyKind::Adt(adt, Substs::new(adt_args)))
        } else {
            head
        };
        if let Some(slot) = substs.tys().nth(own) {
            self.infcx.unify(slot, self_ty);
        }
        self.register_predicates(method, &substs, span);
        let reference = TraitRef {
            trait_,
            self_ty,
            substs: Substs::new(substs.0[..own].to_vec()),
        };
        // After the trait's and `Self` come the method's own.
        let method_args = substs.tys().skip(own + 1).collect();
        self.overlap_calls
            .push((reference, span, named, method_args));
        self.tcx().intern(TyKind::FnDef(method, substs))
    }

    /// The output of a call through [`Self::trait_item_through`] with the trait's
    /// `output`, once its arguments are checked. Until something says what they are, the
    /// call waits ([`Self::settle_waiting_calls`]); it is an error if nothing does
    /// ([`Self::check_overlap_calls`]).
    pub(super) fn settle_overlap(&mut self, callee: &HirExpr, output: Ty) -> Ty {
        let known = self.normalize(output);
        if self.awaits_argument(callee.span, known) {
            let open = self.open_output(known, callee.span);
            self.waiting_calls.push((callee.clone(), output, open));
            return open;
        }
        self.settle_impl(callee, output)
    }

    /// Settle the calls that waited for the type of an argument and wait no more. Whether
    /// there was one.
    pub(super) fn settle_waiting_calls(&mut self) -> bool {
        let count = self.waiting_calls.len();
        loop {
            // One call's result may be another's argument, in any order.
            let mut found = false;
            for call in std::mem::take(&mut self.waiting_calls) {
                let known = self.normalize(call.1);
                if self.awaits_argument(call.0.span, known) {
                    self.waiting_calls.push(call);
                } else {
                    self.settle_waiting_call(call);
                    found = true;
                }
            }
            if !found {
                return self.waiting_calls.len() < count;
            }
        }
    }

    /// Settle the calls whose result is in `ty` and that wait no more.
    pub(super) fn settle_ready_result(&mut self, ty: Ty) {
        if self.waiting_calls.is_empty() {
            return;
        }
        let mut waiting = Vec::new();
        self.settle_ready(ty, &mut waiting);
        self.waiting_calls.append(&mut waiting);
    }

    /// The same; those that still wait go to `waiting`, so each is looked at once.
    fn settle_ready(&mut self, ty: Ty, waiting: &mut Vec<(HirExpr, Ty, Ty)>) {
        for var in self.open_vars(ty) {
            let Some(call) = self.take_waiting(var) else {
                continue;
            };
            for arg in self.waiting_args(&call) {
                self.settle_ready(arg, waiting);
            }
            let known = self.normalize(call.1);
            if self.awaits_argument(call.0.span, known) {
                waiting.push(call);
            } else {
                self.settle_waiting_call(call);
            }
        }
    }

    /// The waiting call that gives the variable `var`, out of the list: one that takes
    /// its own result is then not found again.
    fn take_waiting(&mut self, var: Ty) -> Option<(HirExpr, Ty, Ty)> {
        let gives = |call: &(HirExpr, Ty, Ty)| self.open_vars(call.2).contains(&var);
        let index = self.waiting_calls.iter().position(gives)?;
        Some(self.waiting_calls.remove(index))
    }

    /// The trait arguments of a waiting call.
    fn waiting_args(&self, call: &(HirExpr, Ty, Ty)) -> Vec<Ty> {
        let mut calls = self.overlap_calls.iter().rev();
        let reference = calls.find(|other| other.1 == call.0.span);
        reference.map_or_else(Vec::new, |found| found.0.substs.tys().collect())
    }

    fn settle_waiting_call(&mut self, (callee, output, open): (HirExpr, Ty, Ty)) {
        let settled = self.settle_impl(&callee, output);
        let settled = self.normalize(settled);
        if !self.infcx.unify(open, settled) {
            self.mismatch(open, settled, callee.span);
        }
    }

    /// Settle the call that gave the open `ty`, which is needed now: a literal without
    /// a type takes its default.
    pub(super) fn settle_waiting_result(&mut self, ty: Ty) {
        for var in self.open_vars(ty) {
            let Some(call) = self.take_waiting(var) else {
                continue;
            };
            for arg in self.waiting_args(&call) {
                // Another call's result, or a literal.
                self.settle_waiting_result(arg);
                for var in self.open_vars(arg) {
                    match self.infcx.var_kind_of(var) {
                        Some(VarKind::Int) => self.infcx.default_int(var),
                        Some(VarKind::Float) => {
                            self.infcx.unify(var, self.tcx().float(FloatTy::F64))
                        }
                        _ => continue,
                    };
                }
            }
            let known = self.normalize(call.1);
            if self.awaits_argument(call.0.span, known) {
                self.waiting_calls.push(call);
            } else {
                self.settle_waiting_call(call);
            }
        }
    }

    /// The variables in `ty`.
    pub(super) fn open_vars(&self, ty: Ty) -> Vec<Ty> {
        let mut found = Vec::new();
        let mut stack = vec![self.infcx.resolve(ty)];
        while let Some(ty) = stack.pop() {
            if matches!(self.tcx().kind_ref(ty), TyKind::Infer(_)) {
                if !found.contains(&ty) {
                    found.push(ty);
                }
            } else {
                stack.extend(ty.walk(self.tcx()));
            }
        }
        found
    }

    /// Whether the impl of this call, and with it `output`, depends on what is not known
    /// yet of its arguments.
    fn awaits_argument(&self, callee: Span, output: Ty) -> bool {
        if !self.is_opaque(output) && !self.is_unsettled(output) {
            return false;
        }
        let mut calls = self.overlap_calls.iter().rev();
        let Some((reference, ..)) = calls.find(|call| call.1 == callee) else {
            return false;
        };
        let self_ty = reference.self_ty;
        !matches!(self.tcx().kind_ref(self_ty), TyKind::Adt(..))
            && (reference.substs.tys()).any(|ty| self.infcx.resolve(ty).has_infer(self.tcx()))
            && (self.solver())
                .source_fitting(reference, self_ty, &self.param_env)
                .is_none()
    }

    /// `output` with a variable for each part the impl decides.
    fn open_output(&mut self, output: Ty, span: Span) -> Ty {
        struct Open<'a, 'tcx, 'pkg>(&'a InferCtxt<'tcx, 'pkg>, Span);
        impl Folder for Open<'_, '_, '_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                let ty = self.0.resolve(ty);
                let decided = match tcx.kind(ty) {
                    TyKind::Projection { .. } => !ty.has_infer(tcx),
                    TyKind::Opaque(..) => false,
                    _ => return fold_ty(self, tcx, ty),
                };
                if decided {
                    ty
                } else {
                    self.0.var_at(VarKind::General, self.1)
                }
            }
        }
        let tcx = self.tcx();
        Open(&self.infcx, span).fold_ty(tcx, output)
    }

    fn settle_impl(&mut self, callee: &HirExpr, output: Ty) -> Ty {
        let known = self.normalize(output);
        let settled = self.settled_impl_method(callee.span, known);
        let Some((id, reference, method_args)) = settled else {
            return output;
        };
        let pkg = self.ctxt.pkg();
        let head = (pkg.def(id).parent).and_then(|imp| self.ctxt.impl_trait_ref(imp));
        let (Some(head), Some(sig)) = (head, self.ctxt.fn_sig(id)) else {
            return output;
        };
        let substs = self.instantiate(id, &None, callee.span);
        // The method's own are those of the call, written or not.
        let given = substs.tys().count().saturating_sub(method_args.len());
        for (own, ty) in substs.tys().skip(given).zip(method_args) {
            self.infcx.unify(own, ty);
        }
        self.register_predicates(id, &substs, callee.span);
        for (open, ty) in reference.substs.tys().zip(head.substs.tys()) {
            let ty = substs.subst(self.tcx(), ty);
            self.infcx.unify(open, ty);
        }
        if self.is_opaque(output) {
            // The impl's type is another than the trait's, so its method is the callee.
            let ty = self.tcx().intern(TyKind::FnDef(id, substs.clone()));
            self.record(callee.id, ty);
        }
        let output = self.instantiate_ty(id, &substs, sig.output);
        self.normalize(output)
    }

    /// The impl's method [`Self::settle_overlap`] takes, the trait and the method's
    /// own arguments.
    fn settled_impl_method(&self, callee: Span, output: Ty) -> Option<(DefId, TraitRef, Vec<Ty>)> {
        let mut calls = self.overlap_calls.iter().rev();
        let (reference, _, first, method_args) = calls.find(|call| call.1 == callee)?;
        if matches!(self.tcx().kind_ref(reference.self_ty), TyKind::Adt(..)) {
            return None;
        }
        let id = if self.is_opaque(output) || self.is_unsettled(output) {
            let pkg = self.ctxt.pkg();
            let solver = self.solver();
            let (self_ty, env) = (reference.self_ty, &self.param_env);
            match solver.source_fitting(reference, self_ty, env) {
                Some(ImplSource::Impl(imp, _)) => {
                    let name = pkg.def(*first).name;
                    (pkg.children(imp).iter().copied())
                        .find(|&child| pkg.def(child).name == name)?
                }
                Some(_) | None => return None,
            }
        } else {
            return None;
        };
        Some((id, reference.clone(), method_args.clone()))
    }

    /// Whether `ty` has an associated type of an impl not decided yet.
    fn is_unsettled(&self, ty: Ty) -> bool {
        let ty = self.infcx.resolve(ty);
        self.tcx()
            .flags(ty)
            .intersects(shiba_types::TyFlags::PROJECTION)
            && ty.has_infer(self.tcx())
    }

    fn is_opaque(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Opaque(..)
        )
    }

    /// `E0722` for an [`Self::overlapping_impl_item`] call whose arguments
    /// never decided the impl; its open variables become errors, so the
    /// generic "never constrained" does not repeat it.
    pub(super) fn check_overlap_calls(&mut self) {
        let tcx = self.tcx();
        let waiting = std::mem::take(&mut self.waiting_calls);
        for (reference, span, ..) in std::mem::take(&mut self.overlap_calls) {
            let mut open: Vec<Ty> = (reference.substs.tys())
                .map(|ty| self.infcx.resolve(ty))
                .filter(|ty| ty.has_infer(tcx))
                .collect();
            // What the call gives is open with them; no other error names it.
            open.extend((waiting.iter().filter(|call| call.0.span == span)).map(|call| call.2));
            if open.is_empty() {
                continue;
            }
            let self_ty = self.infcx.resolve(reference.self_ty);
            let impls: Vec<String> = (self.impls_for_head(reference.trait_, self_ty).iter())
                .filter_map(|&imp| self.ctxt.impl_trait_ref(imp))
                .map(|head| format!("`{}`", head.display(tcx)))
                .collect();
            let message = format!(
                "cannot tell which `{}` impl of `{}` this call uses: the argument's type is never decided; annotate it (impls: {})",
                tcx.def_name(reference.trait_),
                self.show(self_ty),
                impls.join(", ")
            );
            self.emit(codes::E0722, span, message);
            for var in open.into_iter().flat_map(|ty| self.open_vars(ty)) {
                self.infcx.bind_error(var);
            }
        }
    }

    pub(super) fn is_mut_static(&self, id: DefId) -> bool {
        match self.ctxt.pkg().item(id) {
            Some(ItemKind::Static(data)) => data.is_mut,
            _ => false,
        }
    }

    pub(super) fn variant_kind(&self, parent: DefId, variant: DefId) -> Option<VariantKind> {
        let adt = self.ctxt.adt_def(parent)?;
        adt.variants
            .iter()
            .find(|candidate| candidate.def_id == variant)
            .map(|candidate| candidate.kind)
    }
}
