//! An impl's self type meets its trait's `Self: 'x` (`trait K<'x>:
//! 'x`), supertraits' included, under the impl's bounds and the bounds its
//! header's types imply (rustc's E0309/E0478 on the impl's trait ref).

use rustc_hash::FxHashSet;
use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, ItemKind};
use shiba_types::{fold_ty, Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use crate::global::GlobalCtxt;

/// What the impl may assume: `'a: 'b`, and `T: 'a` by parameter index.
#[derive(Default)]
pub(crate) struct Facts {
    pub(crate) regions: FxHashSet<(Region, Region)>,
    pub(crate) params: FxHashSet<(u32, Region)>,
    /// `<T as Tr>::Out: 'a`, which says nothing of `T`.
    pub(crate) aliases: FxHashSet<(Ty, Region)>,
}

impl Facts {
    /// Whether `long: short` follows. An unnamed region proves nothing wrong.
    fn region(&self, long: Region, short: Region) -> bool {
        // An elided region left after `Fresh` is bound: nothing is asked.
        if !matches!(short, Region::Static | Region::Param(_)) {
            return true;
        }
        let mut seen = vec![long];
        let mut at = 0;
        while let Some(&r) = seen.get(at) {
            if r == short || r == Region::Static {
                return true;
            }
            for &(a, b) in &self.regions {
                if a == r && !seen.contains(&b) {
                    seen.push(b);
                }
            }
            at += 1;
        }
        false
    }

    fn param(&self, param: u32, short: Region) -> bool {
        (self.params.iter()).any(|&(p, long)| p == param && self.region(long, short))
    }

    /// `ty: long` gives each of its parts `: long`.
    pub(crate) fn add(&mut self, tcx: &TyCtxt<'_>, ty: Ty, long: Region) {
        // One that a `fn` type binds is nobody's.
        if long == Region::Erased {
            return;
        }
        let (regions, params) = parts(tcx, ty);
        self.regions.extend(regions.into_iter().map(|r| (r, long)));
        let mut inner = Vec::new();
        aliases(tcx, ty, &mut inner);
        self.aliases.extend(inner.into_iter().map(|ty| (ty, long)));
        self.params
            .extend(params.into_iter().map(|(p, _)| (p, long)));
    }

    /// What the well-formed `types` give: `&'a T` says that `T: 'a`.
    pub(crate) fn implied(&mut self, ctxt: &GlobalCtxt<'_>, types: Vec<Ty>) {
        let tcx = ctxt.tcx();
        // Bounded: a polymorphically recursive struct expands without end.
        let mut seen = FxHashSet::default();
        let mut stack = types;
        while let Some(ty) = stack.pop() {
            if seen.len() > 512 || !seen.insert(ty) {
                continue;
            }
            match tcx.kind(ty) {
                TyKind::Ref(region, _, inner) => self.add(tcx, inner, region),
                TyKind::Adt(def, substs) => {
                    // Its declared `T: 'a` and `'a: 'b` hold where it is well-formed.
                    let region = |index: u32| substs.region(index as usize);
                    for (long, short) in ctxt.declared_outlives(def) {
                        if let (Some(long), Some(short)) = (region(long), region(short)) {
                            self.regions.insert((long, short));
                        }
                    }
                    for long in ctxt.declared_static(def).into_iter().filter_map(region) {
                        self.regions.insert((long, Region::Static));
                    }
                    for (p, short) in ctxt.declared_param_outlives(def) {
                        if let (Some(arg), Some(short)) = (substs.ty(p as usize), region(short)) {
                            self.add(tcx, arg, short);
                        }
                    }
                    let statics = (ctxt.predicates_of(def).iter())
                        .filter(|bound| ctxt.lang_name(bound.trait_) == Some("Static"))
                        .map(|bound| substs.subst(tcx, bound.self_ty));
                    for arg in statics.collect::<Vec<_>>() {
                        self.add(tcx, arg, Region::Static);
                    }
                    let params = ctxt.declared_param_static(def).into_iter();
                    for arg in params.filter_map(|p| substs.ty(p as usize)) {
                        self.add(tcx, arg, Region::Static);
                    }
                    for variant in ctxt.adt_def(def).map_or(&[][..], |adt| &adt.variants) {
                        stack.extend(
                            variant
                                .fields
                                .iter()
                                .map(|field| substs.subst(tcx, field.ty)),
                        );
                    }
                }
                _ => {}
            }
            stack.extend(ty.walk(tcx));
        }
    }
}

/// The associated types in `ty`, those in the arguments of another left out.
pub(crate) fn aliases(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Ty>) {
    match tcx.kind_ref(ty) {
        TyKind::Projection { .. } => out.push(ty),
        TyKind::Opaque(..) | TyKind::Closure(..) => {}
        _ => ty.walk(tcx).for_each(|part| aliases(tcx, part, out)),
    }
}

/// The regions and type parameters `ty: 'r` asks `: 'r` of. A projection's
/// or an opaque type's are not known here and are left out. An elided region
/// left after [`Fresh`] is bound by a `fn` type and asks nothing.
pub(crate) fn parts(tcx: &TyCtxt<'_>, ty: Ty) -> (Vec<Region>, Vec<(u32, Symbol)>) {
    let (mut regions, mut params) = (Vec::new(), Vec::new());
    let mut seen = FxHashSet::default();
    let mut stack = vec![ty];
    let push = |args: &Substs, regions: &mut Vec<Region>| {
        for arg in &args.0 {
            if let GenericArg::Region(region) = arg {
                regions.push(*region);
            }
        }
    };
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) => regions.push(region),
            TyKind::Dyn(refs, bindings, region) => {
                regions.push(region);
                for reference in &refs {
                    push(&reference.substs, &mut regions);
                    stack.extend(reference.substs.tys());
                }
                stack.extend(bindings.iter().map(|&(_, value)| value));
                continue;
            }
            TyKind::Adt(_, substs) | TyKind::FnDef(_, substs) => push(&substs, &mut regions),
            TyKind::Param(index, name) => params.push((index, name)),
            TyKind::Projection { .. } | TyKind::Opaque(..) | TyKind::Closure(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    regions.retain(|&region| region != Region::Erased);
    (regions, params)
}

/// Each elided region of the header is its own fresh lifetime, numbered past
/// any declared one; one a `fn` type or a `dyn Fn(..)` binds stays elided.
struct Fresh<'c, 'pkg> {
    ctxt: &'c GlobalCtxt<'pkg>,
    next: u32,
    bound: bool,
}

/// The first index [`Fresh`] gives.
const FRESH: u32 = 1 << 29;

impl Folder for Fresh<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let bound = self.bound;
        self.bound |= match tcx.kind(ty) {
            TyKind::FnPtr(..) => true,
            TyKind::Dyn(refs, ..) => refs.iter().any(|r| {
                matches!(
                    self.ctxt.lang_name(r.trait_),
                    Some("Fn" | "FnMut" | "FnOnce")
                )
            }),
            _ => false,
        };
        let ty = fold_ty(self, tcx, ty);
        self.bound = bound;
        ty
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if region != Region::Erased || self.bound {
            return region;
        }
        self.next += 1;
        Region::Param(self.next - 1)
    }
}

/// The impl's declared bounds, its elaborated where-clauses' `T: Tr<'r>` with
/// `trait Tr<'a>: 'a`, and what its header's types imply: `&'r T` gives
/// `T: 'r`, and so does a struct with such a field (RFC 2093).
fn facts(ctxt: &GlobalCtxt<'_>, id: DefId, header: Vec<Ty>) -> Facts {
    let tcx = ctxt.tcx();
    let mut facts = Facts::default();
    let param = Region::Param;
    for (long, short) in ctxt.declared_outlives(id) {
        facts.regions.insert((param(long), param(short)));
    }
    facts.regions.extend(
        ctxt.declared_static(id)
            .into_iter()
            .map(|r| (param(r), Region::Static)),
    );
    for (p, short) in ctxt.declared_param_outlives(id) {
        facts.params.insert((p, param(short)));
    }
    facts.params.extend(
        ctxt.declared_param_static(id)
            .into_iter()
            .map(|p| (p, Region::Static)),
    );
    for bound in crate::check::param_env(ctxt, id) {
        let TyKind::Param(p, _) = tcx.kind(bound.self_ty) else {
            continue;
        };
        if ctxt.lang_name(bound.trait_) == Some("Static") {
            facts.params.insert((p, Region::Static));
        }
        for index in ctxt.trait_self_outlives(bound.trait_) {
            if let Some(region) = bound.substs.region(index as usize) {
                facts.params.insert((p, region));
            }
        }
    }
    facts.implied(ctxt, header);
    facts
}

fn show(ctxt: &GlobalCtxt<'_>, id: DefId, region: Region) -> String {
    match region {
        Region::Param(index) => ctxt.lifetime_name(id, index).map_or_else(
            || "'_".to_string(),
            |name| format!("'{}", name.as_str().trim_start_matches('\'')),
        ),
        _ => "'static".to_string(),
    }
}

/// `E0805` unless impl `id`'s self type outlives each region its trait, or a
/// supertrait, asks of `Self`.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let tcx = ctxt.tcx();
    let Some(reference) = ctxt.impl_trait_ref(id) else {
        return;
    };
    if reference.self_ty.has_error(tcx) {
        return;
    }
    let mut fresh = Fresh {
        ctxt,
        next: FRESH,
        bound: false,
    };
    let reference = TraitRef {
        trait_: reference.trait_,
        self_ty: fresh.fold_ty(tcx, reference.self_ty),
        substs: fresh.fold_substs(tcx, reference.substs.clone()),
    };
    let mut wanted = Vec::new();
    for bound in crate::check::elaborate(ctxt, vec![reference.clone()]) {
        for index in ctxt.trait_self_outlives(bound.trait_) {
            if let Some(region) = bound.substs.region(index as usize) {
                wanted.push((bound.trait_, bound.self_ty, region));
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let facts = facts(
        ctxt,
        id,
        std::iter::once(reference.self_ty)
            .chain(reference.substs.tys())
            .collect(),
    );
    for (trait_, self_ty, short) in wanted {
        let (regions, params) = parts(tcx, self_ty);
        let what = if let Some((_, name)) = params.iter().find(|&&(p, _)| !facts.param(p, short)) {
            format!("the parameter type `{name}` may not live long enough")
        } else if let Some(&long) = regions.iter().find(|&&r| !facts.region(r, short)) {
            format!(
                "lifetime bound not satisfied: `{}` does not outlive `{}`",
                show(ctxt, id, long),
                show(ctxt, id, short)
            )
        } else {
            continue;
        };
        let span = match ctxt.pkg().item(id) {
            Some(ItemKind::Impl(def)) => def.self_ty.span,
            _ => ctxt.pkg().def(id).span,
        };
        let message = format!(
            "{what}: `{}` requires `Self: {}` of the impl's type (add the bound to the impl)",
            tcx.def_name(trait_),
            show(ctxt, id, short)
        );
        sink.emit(Diagnostic::error(codes::E0805, span, message));
        return;
    }
}
