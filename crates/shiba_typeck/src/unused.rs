//! A struct's or enum's parameters are used by its fields, and not
//! only to name itself: rustc's E0392.

use rustc_hash::FxHashMap;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, EnumDef, ItemKind, StructDef};
use shiba_types::{Folder, GenericArg, Region, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use crate::check::elaborate;
use crate::global::{AdtDef, GlobalCtxt, Scope};
use crate::lower::Lowerer;

/// Which lifetimes and which type parameters are used.
type Used = (Vec<bool>, Vec<bool>);

/// Marks what the types it folds use; an argument of a type in `known` counts
/// only where that type uses its parameter.
struct Uses<'a> {
    known: &'a FxHashMap<DefId, Used>,
    found: Used,
    /// What a projection's value tells of its parameters is nothing.
    gives: bool,
}

fn set(flags: &mut [bool], index: u32) {
    if let Some(flag) = flags.get_mut(index as usize) {
        *flag = true;
    }
}

impl Folder for Uses<'_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        match tcx.kind_ref(ty) {
            TyKind::Param(index, _) => set(&mut self.found.1, *index),
            TyKind::Adt(id, substs) if self.known.contains_key(id) => {
                let known = self.known;
                let (mut regions, mut tys) = (known[id].0.iter(), known[id].1.iter());
                for arg in &substs.0 {
                    match arg {
                        GenericArg::Region(region) if regions.next() != Some(&false) => {
                            self.fold_region(tcx, *region);
                        }
                        GenericArg::Ty(ty) if tys.next() != Some(&false) => {
                            self.fold_ty(tcx, *ty);
                        }
                        _ => {}
                    }
                }
            }
            TyKind::Projection { .. } if self.gives => {}
            _ => return shiba_types::fold_ty(self, tcx, ty),
        }
        ty
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if let Region::Param(index) = region {
            set(&mut self.found.0, index);
        }
        region
    }
}

fn uses(
    ctxt: &GlobalCtxt<'_>,
    args: impl Iterator<Item = GenericArg>,
    none: Used,
    known: &FxHashMap<DefId, Used>,
) -> Used {
    let mut uses = Uses {
        known,
        found: none,
        gives: false,
    };
    for arg in args {
        match arg {
            GenericArg::Ty(ty) => {
                uses.fold_ty(ctxt.tcx(), ty);
            }
            GenericArg::Region(region) => {
                uses.fold_region(ctxt.tcx(), region);
            }
        }
    }
    uses.found
}

fn fields(adt: &AdtDef) -> impl Iterator<Item = GenericArg> + '_ {
    let fields = adt.variants.iter().flat_map(|variant| &variant.fields);
    fields.map(|field| GenericArg::Ty(field.ty))
}

/// What the bounds of `id` give, each with what must be used first:
/// `T: Tr<A, Out = U>` gives `U` for `T` and `A`, and `F: Fn(A) -> R` gives `R`
/// for `F` and `A`.
fn given(ctxt: &GlobalCtxt<'_>, id: DefId) -> Vec<(Vec<GenericArg>, Ty)> {
    let pkg = ctxt.pkg();
    let Some(ItemKind::Struct(StructDef { where_, .. }) | ItemKind::Enum(EnumDef { where_, .. })) =
        pkg.item(id)
    else {
        return Vec::new();
    };
    // Its errors are reported where the bounds are first lowered.
    let mut sink = ErrorSink::new();
    let mut lower = Lowerer::new(ctxt, &mut sink);
    let needs = |bound: &TraitRef| {
        let mut args = vec![GenericArg::Ty(bound.self_ty)];
        args.extend_from_slice(&bound.substs.0);
        args
    };
    let mut out = Vec::new();
    for bound in where_ {
        let Some(self_ty) = lower.bound_self_ty(id, bound) else {
            continue;
        };
        for written in &bound.traits {
            let reference = lower.trait_ref(id, written, self_ty);
            if let Some("Fn" | "FnMut" | "FnOnce") = ctxt.lang_name(reference.trait_) {
                let mut args = needs(&reference);
                if let Some(GenericArg::Ty(output)) = args.pop() {
                    out.push((args, output));
                }
            }
            if written.bindings.is_empty() {
                continue;
            }
            let all = elaborate(ctxt, vec![reference]);
            for binding in &written.bindings {
                let owner = pkg.def(binding.assoc).parent;
                if let Some(bound) = all.iter().find(|bound| Some(bound.trait_) == owner) {
                    out.push((needs(bound), lower.ty(id, &binding.ty)));
                }
            }
        }
    }
    out
}

/// `E0760` for each parameter no field uses.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    let none = |id: DefId| {
        let generics = ctxt.generics_of(id);
        let (lifetimes, params) = (generics.lifetimes.len(), generics.params.len());
        (vec![false; lifetimes], vec![false; params])
    };
    let mut adts = Vec::new();
    // What it leaves out is std's.
    for (id, _) in scope.defs(pkg) {
        let Some(adt) = ctxt.adt_def(id) else {
            continue;
        };
        if none(id) != Used::default() && !crate::export::in_std(ctxt, id) {
            adts.push((id, adt));
        }
    }
    let mut known: FxHashMap<DefId, Used> = adts.iter().map(|&(id, _)| (id, none(id))).collect();
    loop {
        let mut changed = false;
        // Both ways in turn, so a long chain takes few rounds.
        adts.reverse();
        for &(id, adt) in &adts {
            let found = uses(ctxt, fields(adt), none(id), &known);
            if known[&id] != found {
                known.insert(id, found);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    adts.sort_unstable_by_key(|(id, _)| id.index);
    let everywhere = FxHashMap::default();
    for (id, adt) in adts {
        // A field's own error is enough.
        let error = |ty: Ty| ctxt.tcx().flags(ty).intersects(TyFlags::ERROR);
        if fields(adt).any(|arg| matches!(arg, GenericArg::Ty(ty) if error(ty))) {
            continue;
        }
        let mut found = known[&id].clone();
        let given = given(ctxt, id);
        for _ in 0..given.len() {
            for (from, value) in &given {
                let needs = uses(ctxt, from.iter().copied(), none(id), &everywhere);
                let has = |(need, has): (&bool, &bool)| !need || *has;
                if needs.0.iter().zip(&found.0).all(has) && needs.1.iter().zip(&found.1).all(has) {
                    let mut given = Uses {
                        known: &everywhere,
                        found,
                        gives: true,
                    };
                    given.fold_ty(ctxt.tcx(), *value);
                    found = given.found;
                }
            }
        }
        let named = uses(ctxt, fields(adt), none(id), &everywhere);
        let generics = ctxt.generics_of(id);
        let lifetimes =
            (generics.lifetimes.iter().zip(&found.0).zip(&named.0)).map(|((name, used), named)| {
                (
                    format!("lifetime parameter `'{name}`"),
                    generics.span,
                    *used,
                    *named,
                )
            });
        let params = (generics.params.iter().zip(&found.1).zip(&named.1))
            .filter(|((param, _), _)| !param.is_const)
            .map(|((param, used), named)| {
                let what = format!("type parameter `{}`", param.name);
                (what, pkg.def(param.def_id).span, *used, *named)
            });
        for (what, span, used, named) in lifetimes.chain(params) {
            if used {
                continue;
            }
            let how = if named {
                "only used recursively"
            } else {
                "never used"
            };
            let help = "remove it, or use it in a field, as `PhantomData<T>` does";
            sink.emit(
                Diagnostic::error(codes::E0760, span, format!("{what} is {how}"))
                    .with_extra("note", help),
            );
        }
    }
}
