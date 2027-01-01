//! What is known to outlive what.

use rustc_hash::FxHashSet;
use shiba_ast::Symbol;
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use crate::global::GlobalCtxt;

/// How many types are looked at for each method, and where that was not enough.
pub(super) const FEW: usize = 512;
pub(super) const MANY: usize = 1 << 13;

/// `'a: 'b`, `T: 'a` by parameter index, and `<T as Tr>::Out: 'a`, which says nothing of `T`.
#[derive(Default)]
pub(super) struct Facts {
    pub(super) regions: FxHashSet<(Region, Region)>,
    pub(super) params: FxHashSet<(u32, Region)>,
    pub(super) aliases: FxHashSet<(Ty, Region)>,
    /// Types were left out, as there are too many: more may be known, or relied on.
    pub(super) cut: bool,
}

impl Facts {
    /// What the bounds `env` say: `T: 'static`, and `T: Tr<'r>` with `trait Tr<'a>: 'a`.
    pub(super) fn said(&mut self, ctxt: &GlobalCtxt<'_>, env: &[TraitRef]) {
        let tcx = ctxt.tcx();
        for bound in env {
            if ctxt.lang_name(bound.trait_) == Some("Static") {
                self.add(tcx, bound.self_ty, Region::Static);
            }
            for index in ctxt.trait_self_outlives(bound.trait_) {
                if let Some(region) = bound.substs.region(index as usize) {
                    self.add(tcx, bound.self_ty, region);
                }
            }
        }
    }

    /// `ty: long` gives each of its parts `: long`.
    pub(super) fn add(&mut self, tcx: &TyCtxt<'_>, ty: Ty, long: Region) {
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

    /// What the well-formed `types` give, and `most` types in them: `&'a T` says that `T: 'a`.
    pub(super) fn implied(&mut self, ctxt: &GlobalCtxt<'_>, types: Vec<Ty>, most: usize) {
        let tcx = ctxt.tcx();
        let std = ctxt.lang_item("Copy").map(|id| ctxt.pkg().package_of(id));
        // Bounded: a polymorphically recursive struct expands without end.
        let mut seen = FxHashSet::default();
        let mut stack = types;
        let open = TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::PARAM | TyFlags::PROJECTION;
        while let Some(ty) = stack.pop() {
            // One without lifetimes and parameters says nothing.
            if !tcx.flags(ty).intersects(open) || !seen.insert(ty) {
                continue;
            }
            if seen.len() > most {
                self.cut = true;
                return;
            }
            match tcx.kind(ty) {
                TyKind::Ref(region, _, inner) => self.add(tcx, inner, region),
                TyKind::Adt(def, substs) => {
                    // Its declared `T: 'a` and `'a: 'b` hold where it is well-formed. One that a
                    // `fn` type binds is nobody's.
                    let region = |index: u32| {
                        (substs.region(index as usize)).filter(|&region| region != Region::Erased)
                    };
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
                    let fields: Vec<Ty> = (ctxt.adt_def(def).iter())
                        .flat_map(|adt| &adt.variants)
                        .flat_map(|variant| &variant.fields)
                        .map(|field| substs.subst(tcx, field.ty))
                        .collect();
                    // `Ref<'b, T>` of std holds its `T` by a raw pointer and does not say `T: 'b`.
                    if std == Some(ctxt.pkg().package_of(def)) {
                        for &field in &fields {
                            let TyKind::Ptr(_, inner) = tcx.kind(field) else {
                                continue;
                            };
                            for region in &substs.0 {
                                if let GenericArg::Region(region) = *region {
                                    self.add(tcx, inner, region);
                                }
                            }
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
                    stack.extend(fields);
                }
                _ => {}
            }
            stack.extend(ty.walk(tcx));
        }
    }
}

/// The associated types in `ty`, those in the arguments of another left out.
pub(super) fn aliases(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Ty>) {
    // A type that has a part many times is long to look through.
    let mut seen = FxHashSet::default();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match tcx.kind_ref(ty) {
            TyKind::Projection { .. } => out.push(ty),
            TyKind::Opaque(..) | TyKind::Closure(..) => {}
            _ => stack.extend(ty.walk(tcx)),
        }
    }
}

/// The regions and type parameters `ty: 'r` asks `: 'r` of. A projection's
/// or an opaque type's are not known here and are left out. An elided region
/// is bound by a `fn` type or not known, and asks nothing.
pub(super) fn parts(tcx: &TyCtxt<'_>, ty: Ty) -> (Vec<Region>, Vec<(u32, Symbol)>) {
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
