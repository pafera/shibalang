//! Coercing one type to another, and the type of a place or an operand.

use shiba_hir::{DefId, DefKind};
use shiba_sir::{ConstKind, Local, Operand, Place, Proj};
use shiba_types::{GenericArg, Region, RegionVar, Substs, TraitRef, Ty, TyFlags, TyKind};

use super::ty::{erase, is_fn_trait, map, variances, vars_of, Site, Var};
use super::{hides_any, infer, same_head, split, unsizes, var, Build, STATIC};

impl Build<'_, '_> {
    /// A closure's signature, what its body needs required.
    pub(super) fn closure(&mut self, def: DefId, substs: &Substs) -> Option<(Vec<Ty>, Ty)> {
        // A closure whose *signature* names no region loses no relation when
        // its summary is missing or numbered against another body; one whose
        // signature does names one. The `substs` are the captures, not the
        // signature, so they are the wrong set to ask.
        let tcx = self.tcx();
        let has_regions = (self.ctxt.closure_info(def))
            .is_none_or(|(_, ins, out)| ins.iter().chain([&out]).any(|&ty| hides_any(tcx, ty)));
        let Some(summary) = self.summaries.get(&def).cloned() else {
            if has_regions {
                self.gap();
            }
            return None;
        };
        let named = self.named;
        if summary.named != named {
            if has_regions {
                self.gap();
            }
            return None;
        }
        let base = self.next;
        self.next += summary.count;
        // A parameter the closure's own build numbered maps back to this
        // body's variable for the same parameter — `T` is the same type inside
        // the closure, so a `T: 'r` need there is this body's `T: 'r` — rather
        // than to a fresh variable that nothing reports.
        let params: Vec<(u32, u32)> = summary
            .params
            .iter()
            .filter_map(|&(var, index)| Some((var, *self.param_vars.get(&index)?)))
            .chain(
                (summary.projs.iter())
                    .filter_map(|&(var, ty)| Some((var, *self.proj_vars.get(&ty)?))),
            )
            .collect();
        let at = |v: u32| {
            if v <= named {
                v
            } else if let Some(&(_, parent)) = params.iter().find(|(var, _)| *var == v) {
                parent
            } else {
                base + v
            }
        };
        let put = |ty: Ty| {
            map(
                self.ctxt,
                ty,
                Site::Plain,
                false,
                &mut |region| match region {
                    Region::Infer(RegionVar(v)) => infer(at(v)),
                    other => other,
                },
            )
        };
        let env = put(summary.env);
        let inputs: Vec<Ty> = summary.inputs.iter().map(|&ty| put(ty)).collect();
        let output = put(summary.output);
        if let Some(have) = substs.ty(0) {
            // Equal: what the body writes to a capture stays there after the call.
            self.eq(have, env);
        }
        for &(long, short) in &summary.needs {
            self.outlives(at(long), at(short));
        }
        Some((inputs, output))
    }

    /// `have` implements `refs` with `bindings`, of a `dyn` or (`own`) of the
    /// body's opaque type.
    pub(super) fn satisfies(
        &mut self,
        have: Ty,
        refs: &[TraitRef],
        bindings: &[(DefId, Ty)],
        own: bool,
    ) {
        let tcx = self.tcx();
        let names: Vec<u32> = (1..=self.named).collect();
        for reference in refs {
            if is_fn_trait(self.ctxt, reference.trait_) {
                if let Some((inputs, output)) = split(tcx, reference) {
                    let names = if own { &names[..] } else { &[] };
                    let (wants, out) = self.instantiate(&inputs, output, false, true, names);
                    self.call_with(have, &wants, out, false, false);
                }
                continue;
            }
            match self.ctxt.lang_name(reference.trait_) {
                Some("Static") if own => {
                    for long in vars_of(tcx, have) {
                        self.outlives(long, STATIC);
                    }
                    // `T` may hold a borrow, so `T: 'static` is asked.
                    for long in self.owed_by(have) {
                        self.outlives(long, STATIC);
                    }
                    continue;
                }
                Some("Send" | "Sync") => {
                    self.auto_holds(reference.trait_, have, 0);
                    continue;
                }
                Some("Static" | "Sized") => continue,
                _ => {}
            }
            let mut args = Vec::new();
            for ty in reference.substs.tys() {
                args.push(if own { self.own(ty) } else { ty });
            }
            let mut region_args: Vec<shiba_types::Region> = Vec::new();
            for arg in &reference.substs.0 {
                if let shiba_types::GenericArg::Region(region) = arg {
                    region_args.push(match *region {
                        shiba_types::Region::Erased
                        | shiba_types::Region::UNNAMED
                        | shiba_types::Region::HERE => infer(self.fresh()),
                        region => region,
                    });
                }
            }
            self.holds(reference.trait_, have, &args, &region_args, 0);
            for &(assoc, value) in bindings {
                let data = self.ctxt.pkg().def(assoc);
                if data.parent == Some(reference.trait_) {
                    let value = if own { self.own(value) } else { value };
                    let mut list = vec![GenericArg::Ty(have)];
                    list.extend(region_args.iter().map(|&region| GenericArg::Region(region)));
                    list.extend(args.iter().map(|&ty| GenericArg::Ty(ty)));
                    if let Some(found) = self.project(reference.trait_, &Substs(list), data.name) {
                        let found = self.normalize(found);
                        self.eq(found, value);
                    }
                }
            }
        }
    }

    /// `have` becomes `want` by a coercion.
    pub(super) fn coerce(&mut self, have: Ty, want: Ty) {
        let tcx = self.tcx();
        match (tcx.kind(have), tcx.kind(want)) {
            (TyKind::Dyn(..), TyKind::Dyn(..)) => self.sub(have, want),
            (_, TyKind::Dyn(refs, bindings, region)) => {
                // `T` becomes `dyn Tr + 'r` only if `T: 'r`.
                if region != Region::Erased {
                    let short = var(region);
                    for long in vars_of(tcx, have) {
                        self.outlives(long, short);
                    }
                }
                // `vars_of` is empty for a parameter, so
                // `T -> Box<dyn Tr + 'r>` would demand nothing without this.
                if region != Region::Erased {
                    let short = var(region);
                    for long in self.owed_by(have) {
                        self.outlives(long, short);
                    }
                }
                // Its impl takes what `have` asks as given.
                self.well_formed(have, false);
                self.satisfies(have, &refs, &bindings, false);
                // `dyn Sub<Out = &'a str>` binds an associated type of a supertrait.
                for &(assoc, value) in &bindings {
                    let parent = self.ctxt.pkg().def(assoc).parent;
                    if refs.iter().any(|own| Some(own.trait_) == parent) {
                        continue;
                    }
                    for own in &refs {
                        let bound = TraitRef {
                            self_ty: have,
                            ..own.clone()
                        };
                        let binding = shiba_typeck::Binding {
                            bound,
                            assoc,
                            value,
                        };
                        if let Some(of) = binding.reference(self.ctxt) {
                            self.satisfies(have, &[of], &[(assoc, value)], false);
                        }
                    }
                }
            }
            (TyKind::Ref(x, m, p), TyKind::Ref(y, n, q)) => {
                self.region(x, y, Var::Co);
                if unsizes(tcx, p, q) {
                    self.coerce(p, q);
                } else {
                    let at = if m.is_mut() && n.is_mut() {
                        Var::Inv
                    } else {
                        Var::Co
                    };
                    self.relate(p, q, at);
                }
            }
            (TyKind::Ref(_, _, p) | TyKind::Ptr(_, p), TyKind::Ptr(m, q)) => {
                if unsizes(tcx, p, q) {
                    self.coerce(p, q);
                } else {
                    // The lifetime of a `dyn` may get shorter behind a `*mut` too.
                    let object = matches!(tcx.kind_ref(q), TyKind::Dyn(..));
                    let at = if m.is_mut() && !object {
                        Var::Inv
                    } else {
                        Var::Co
                    };
                    let (p, q, at) = match (tcx.kind(p), tcx.kind(q)) {
                        (TyKind::Array(x, _), TyKind::Slice(y)) => (x, y, at),
                        // `&[T; 3] as *const T`, where Rust lets a `*mut T` be shorter.
                        (TyKind::Array(x, _), _) if erase(tcx, x) == erase(tcx, q) => {
                            (x, q, Var::Co)
                        }
                        _ => (p, q, at),
                    };
                    if same_head(tcx, p, q) {
                        self.relate(p, q, at);
                    }
                }
            }
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y => {
                for (x, y) in xs.tys().zip(ys.tys()) {
                    if unsizes(tcx, x, y) {
                        self.coerce(x, y);
                    } else {
                        self.sub(x, y);
                    }
                }
            }
            (_, TyKind::FnPtr(..)) => self.sub(have, want),
            (_, TyKind::Opaque(..)) => self.sub(have, want),
            _ => {
                if same_head(tcx, have, want) {
                    self.sub(have, want);
                }
            }
        }
    }

    pub(super) fn place_ty(&mut self, place: &Place) -> Ty {
        let tcx = self.tcx();
        let mut ty = self.locals[place.local.index()];
        let mut variant: Option<u32> = None;
        for proj in &place.proj {
            ty = match *proj {
                Proj::Deref => match tcx.kind(ty) {
                    TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => inner,
                    TyKind::Adt(_, substs) => match substs.ty(0) {
                        Some(inner) => inner,
                        None => self.error_ty(ty),
                    },
                    _ => self.error_ty(ty),
                },
                Proj::Field(index) => match tcx.kind(ty) {
                    TyKind::Tuple(items) => match items.get(index as usize) {
                        Some(&item) => item,
                        None => self.error_ty(ty),
                    },
                    TyKind::Adt(adt, substs) => {
                        let field = self.ctxt.adt_def(adt).and_then(|def| {
                            let chosen = match variant.take() {
                                Some(index) => def.variants.get(index as usize),
                                None => def.variants.first(),
                            };
                            chosen?.fields.get(index as usize).map(|f| f.ty)
                        });
                        match field {
                            Some(field) => {
                                let field = self.put(field, &substs);
                                self.normalize(field)
                            }
                            None => self.error_ty(ty),
                        }
                    }
                    _ => self.error_ty(ty),
                },
                Proj::Index(_) | Proj::ConstIndex(_) => {
                    let base = match tcx.kind(ty) {
                        TyKind::Ref(_, _, inner) => inner,
                        _ => ty,
                    };
                    match tcx.kind(base) {
                        TyKind::Array(inner, _) | TyKind::Slice(inner) => inner,
                        _ => self.error_ty(base),
                    }
                }
                Proj::Downcast(index) => {
                    variant = Some(index);
                    ty
                }
            };
        }
        ty
    }

    /// Which written type arguments of `def` at `substs` are pinned:
    /// their regions must stay as written. A type argument pins when the
    /// parameter it fills occurs invariantly in `def`'s signature: inputs
    /// contravariant, output covariant, joined. Flat parameter indices
    /// already run over the enclosing chain, so an impl's parameter is
    /// reached through the receiver/`Self` type in the signature (for
    /// `Vec::new` that is covariant and does not pin). `written` aligns
    /// from the end of the type arguments, as SIR records it.
    fn written_keeps(&mut self, def: DefId, substs: &Substs, written: &[bool]) -> Vec<bool> {
        let total = substs.tys().count();
        let base = total.saturating_sub(written.len());
        let mut keeps = vec![false; total];
        let Some(sig) = self.ctxt.fn_sig(def).cloned() else {
            return keeps;
        };
        let mut uses = vec![Var::Bi; total];
        for ty in &sig.inputs {
            self.param_uses(*ty, Var::Contra, &mut uses);
        }
        self.param_uses(sig.output, Var::Co, &mut uses);
        for index in base..total {
            if written[index - base] && uses[index] == Var::Inv {
                keeps[index] = true;
            }
        }
        keeps
    }

    /// Join, into `uses` (flat type-argument positions), the variance of
    /// each parameter as `ty` uses it, at `at`. A parameter's flat index
    /// is its position in the enclosing chain, as substs are ordered.
    fn param_uses(&mut self, ty: Ty, at: Var, uses: &mut [Var]) {
        let tcx = self.tcx();
        match tcx.kind(ty) {
            TyKind::Param(index, _) => {
                if let Some(use_) = uses.get_mut(index as usize) {
                    *use_ = use_.join(at);
                }
            }
            TyKind::Ref(_, m, inner) => {
                let inner_at = if m.is_mut() { Var::Inv } else { at };
                self.param_uses(inner, inner_at, uses);
            }
            TyKind::Ptr(m, inner) => {
                let inner_at = if m.is_mut() { Var::Inv } else { at };
                self.param_uses(inner, inner_at, uses);
            }
            TyKind::Adt(id, args) => {
                let variance = variances(self.ctxt, id);
                let mut t = 0usize;
                for arg in &args.0 {
                    match arg {
                        GenericArg::Region(_) => {}
                        GenericArg::Ty(inner) => {
                            let own = variance.1.get(t).copied().unwrap_or(Var::Inv);
                            t += 1;
                            self.param_uses(*inner, at.then(own), uses);
                        }
                    }
                }
            }
            TyKind::Tuple(items) => {
                for item in items {
                    self.param_uses(item, at, uses);
                }
            }
            TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                self.param_uses(inner, at, uses);
            }
            TyKind::FnPtr(inputs, output) => {
                for input in inputs {
                    self.param_uses(input, at.then(Var::Contra), uses);
                }
                self.param_uses(output, at, uses);
            }
            _ => {
                for part in ty.walk(tcx) {
                    if let TyKind::Param(index, _) = tcx.kind(part) {
                        if let Some(use_) = uses.get_mut(index as usize) {
                            *use_ = use_.join(Var::Inv);
                        }
                    }
                }
            }
        }
    }

    /// A lifetime that the function `def` is called with. One of an impl is from the type of the
    /// receiver, which may have the name that another function gave it: the receiver itself tells
    /// which it is.
    fn callee_region(&mut self, def: DefId, region: Region) -> Region {
        let pkg = self.ctxt.pkg();
        let parent = pkg.def(def).parent;
        if parent.is_some_and(|id| pkg.def(id).kind == DefKind::Impl) {
            return infer(self.fresh());
        }
        self.own_region(region)
    }

    pub(super) fn operand_ty(&mut self, operand: &Operand) -> Ty {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.place_ty(place),
            Operand::Const(constant) => match &constant.kind {
                ConstKind::FnItem(def, substs) => {
                    // A written type argument keeps its regions only
                    // where its parameter is invariant in the fn's signature
                    // (through an impl's, for a method); a covariant or
                    // contravariant written region may shorten, as rustc
                    // allows `Vec::<&'static str>::new()` to fill short.
                    if let Some(written) = &constant.written {
                        let keep = self.written_keeps(*def, substs, written);
                        let mut out = Vec::with_capacity(substs.0.len());
                        let mut ty_index = 0usize;
                        for arg in &substs.0 {
                            out.push(match *arg {
                                GenericArg::Region(r) => {
                                    GenericArg::Region(self.callee_region(*def, r))
                                }
                                GenericArg::Ty(ty) => {
                                    let index = ty_index;
                                    ty_index += 1;
                                    if keep.get(index) == Some(&true) {
                                        GenericArg::Ty(self.own(ty))
                                    } else {
                                        GenericArg::Ty(self.renumber(ty))
                                    }
                                }
                            });
                        }
                        let kind = if self.ctxt.pkg().def(*def).kind == DefKind::Closure {
                            TyKind::Closure(*def, Substs(out))
                        } else {
                            TyKind::FnDef(*def, Substs(out))
                        };
                        return self.tcx().intern(kind);
                    }
                    if self.ctxt.pkg().def(*def).kind != DefKind::Closure
                        && substs.0.iter().any(|a| matches!(a, GenericArg::Region(_)))
                    {
                        // `<T as Tr<'a>>::m` names the trait's lifetimes.
                        let mut out = Vec::new();
                        for arg in &substs.0 {
                            out.push(match *arg {
                                GenericArg::Region(r) => {
                                    GenericArg::Region(self.callee_region(*def, r))
                                }
                                GenericArg::Ty(ty) => GenericArg::Ty(self.renumber(ty)),
                            });
                        }
                        return self.tcx().intern(TyKind::FnDef(*def, Substs(out)));
                    }
                    let kind = if self.ctxt.pkg().def(*def).kind == DefKind::Closure {
                        TyKind::Closure(*def, substs.clone())
                    } else {
                        TyKind::FnDef(*def, substs.clone())
                    };
                    let ty = self.tcx().intern(kind);
                    self.renumber(ty)
                }
                ConstKind::Static(def) => {
                    let inner = self.ctxt.type_of(*def).unwrap_or(constant.ty);
                    let ty = match self.tcx().kind(constant.ty) {
                        TyKind::Ptr(m, _) => self.tcx().intern(TyKind::Ptr(m, inner)),
                        _ => constant.ty,
                    };
                    map(self.ctxt, ty, Site::Plain, false, &mut |_| infer(STATIC))
                }
                ConstKind::AssocConst(def, substs) => self
                    .const_ty(*def, substs)
                    .unwrap_or_else(|| self.renumber(constant.ty)),
                ConstKind::ConstData(def, substs) => self.const_data_ty(*def, substs, constant.ty),
                ConstKind::Promoted(index) => {
                    let promoted = &self.body.promoted[*index as usize];
                    if let (Some(like), TyKind::Ptr(m, _)) =
                        (promoted.like.clone().next(), self.tcx().kind(constant.ty))
                    {
                        let ty = self.place_ty(&Place::new(Local(like)));
                        return self.tcx().intern(TyKind::Ptr(m, ty));
                    }
                    match promoted.read.clone() {
                        Some((def, substs)) => self.const_data_ty(def, &substs, constant.ty),
                        None => self.renumber(constant.ty),
                    }
                }
                _ => self.renumber(constant.ty),
            },
        }
    }

    /// [`Self::const_ty`] behind the pointer `ptr` to the copy of the const.
    fn const_data_ty(&mut self, def: DefId, substs: &Substs, ptr: Ty) -> Ty {
        match (self.const_ty(def, substs), self.tcx().kind(ptr)) {
            (Some(ty), TyKind::Ptr(m, _)) => self.tcx().intern(TyKind::Ptr(m, ty)),
            _ => self.renumber(ptr),
        }
    }

    /// The type of the const `def` of an impl or a trait, read at `substs`: one region for
    /// each lifetime, so that every place that names it stays tied to the others.
    fn const_ty(&mut self, def: DefId, substs: &Substs) -> Option<Ty> {
        let declared = self.ctxt.type_of(def)?;
        // Typeck did not record what it is read at.
        let open = TyFlags::PARAM | TyFlags::RE_PARAM;
        if substs.0.is_empty() && self.tcx().flags(declared).intersects(open) {
            return None;
        }
        let mut out = Vec::new();
        for arg in &substs.0 {
            out.push(match *arg {
                // `<T as Tr<'a>>::N` carries the trait's lifetimes.
                GenericArg::Region(r) => GenericArg::Region(self.own_region(r)),
                // The written `Self` keeps its own regions.
                GenericArg::Ty(ty) => GenericArg::Ty(self.own(ty)),
            });
        }
        let substs = Substs(out);
        let ctxt = self.ctxt;
        match ctxt.pkg().def(def).parent {
            // The trait obligation with those lifetimes, as the fn path proves it.
            Some(trait_) if ctxt.pkg().def(trait_).kind == DefKind::Trait => {
                let bound = TraitRef {
                    trait_,
                    self_ty: shiba_typeck::trait_self(ctxt, trait_),
                    substs: ctxt.generics_of(trait_).identity(self.tcx()),
                };
                self.prove(&bound, &substs, 0);
            }
            Some(imp) => self.const_impl_applies(imp, &substs),
            None => {}
        }
        Some(substs.subst(self.tcx(), declared))
    }

    /// Leaves out the edges from `from` on.
    pub(super) fn forget(&mut self, from: usize) {
        self.edges.truncate(from);
        self.spans.truncate(from);
        self.noted.retain(|range| range.end <= from);
    }

    /// The types `parts` of a const's impl are well formed where the const is read. What
    /// the impl around the body says holds for that: `T: 'b` in `impl<'b, T> H<'b, T>` with a
    /// `&'b T` in `H`. The rest of the body may not use it, nor the bounds a const's impl
    /// declares, as calls of the impl's functions do not ask for it.
    fn const_parts_formed(&mut self, parts: &[Ty]) {
        let asked = self.edges.len();
        for &part in parts {
            let part = self.normalize(part);
            self.well_formed(part, false);
        }
        if self.edges.len() == asked {
            return;
        }
        let Some(around) = self.impl_around() else {
            return;
        };
        let demands = self.edges.split_off(asked);
        let spans = self.spans.split_off(asked);
        // Whatever names a projection from here on would change later checks.
        let known = self.known.clone();
        let vars = (self.proj_vars.clone(), self.proj_parts.clone());
        let (names, elided) = (self.param_names.clone(), self.elided.clone());
        let (gaps, missed) = (self.gaps.len(), self.missed);
        self.proved.clear();
        self.formed.clear();
        let around = self.own(around);
        let around = self.normalize(around);
        self.assume_formed(around);
        self.forget(asked);
        self.close();
        // Asked again, as a projection has a name now: `T::I: 'b`, not `T: 'b`.
        for &part in parts {
            let part = self.normalize(part);
            self.well_formed(part, false);
        }
        let holds = (self.edges[asked..].iter()).all(|demand| self.known.contains(demand));
        self.forget(asked);
        // One without an end is not looked for again.
        if !self.endless {
            self.gaps.truncate(gaps);
        }
        self.missed = missed;
        self.proved.clear();
        self.formed.clear();
        self.known = known;
        (self.proj_vars, self.proj_parts) = vars;
        (self.param_names, self.elided) = (names, elided);
        if !holds {
            self.edges.extend(demands);
            self.spans.extend(spans);
        }
    }

    /// The type of the impl the body is directly in, as a closure there is. An item in a
    /// function is in none: it has its own generics.
    fn impl_around(&self) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        let mut owner = self.owner?;
        while pkg.def(owner).kind == DefKind::Closure {
            owner = pkg.def(owner).parent?;
        }
        let imp = pkg.def(owner).parent?;
        (pkg.def(imp).kind == DefKind::Impl)
            .then(|| self.ctxt.type_of(imp))
            .flatten()
    }

    /// The bounds the impl `imp` of a const declares hold where it is read, and its type is
    /// well formed there (`impl<'a, 'b> H<&'a &'b str>` has `'b: 'a`).
    fn const_impl_applies(&mut self, imp: DefId, substs: &Substs) {
        let (tcx, ctxt) = (self.tcx(), self.ctxt);
        self.require_lifetimes(imp, substs);
        let Some(self_ty) = ctxt.type_of(imp) else {
            return;
        };
        // `G::S` may leave types open that decide neither the type nor the value of `S`.
        // The parts of the type of the impl that do not name them are asked all the same.
        let params = ctxt.generics_of(imp).params.len();
        if substs.tys().count() < params || substs.tys().any(|ty| ty.has_error(tcx)) {
            let mut parts = vec![self_ty];
            let mut named = Vec::new();
            while let Some(part) = parts.pop() {
                if shiba_typeck::is_open(tcx, part) {
                    parts.extend(part.walk(tcx));
                } else {
                    named.push(substs.subst(tcx, part));
                }
            }
            self.const_parts_formed(&named);
            return;
        }
        self.require(imp, substs, 0);
        let self_ty = substs.subst(tcx, self_ty);
        self.formed(self_ty);
        self.const_parts_formed(&[self_ty]);
    }
}
