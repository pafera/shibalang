//! A `Drop` impl is for every value of its type, as nothing checks its bounds where
//! a value is made (rustc's E0366, E0367).

use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{opaque_assoc_method, DefId, DefKind, ItemKind};
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyFlags, TyKind};

use super::prove::bounded;
use super::solve::faults_of;
use super::ty::erase;
use super::Build;

pub(super) fn check(ctxt: &GlobalCtxt<'_>, id: DefId, self_ty: Ty, sink: &mut ErrorSink) {
    let TyKind::Adt(def, args) = ctxt.tcx().kind(self_ty) else {
        return;
    };
    let name = ctxt.tcx().def_name(def);
    let what = match own_params(ctxt, id, def, &args) {
        None => format!(
            "is for some `{name}` only: give each parameter of `{name}` its own in the impl"
        ),
        Some(substs) if asks_more(ctxt, id, def, &substs) => {
            format!("has a bound that `{name}` does not: put it on `{name}` too")
        }
        Some(_) => return,
    };
    let span = match ctxt.pkg().item(id) {
        Some(ItemKind::Impl(def)) => def.self_ty.span,
        _ => ctxt.pkg().def(id).span,
    };
    let message = format!("this impl of `Drop` {what}");
    sink.emit(Diagnostic::error(codes::E0756, span, message));
}

/// The parameters of the type `def` for those of the impl `id`, if `args` are the
/// impl's own, each once.
fn own_params(ctxt: &GlobalCtxt<'_>, id: DefId, def: DefId, args: &Substs) -> Option<Substs> {
    let tcx = ctxt.tcx();
    let theirs = ctxt.generics_of(def).identity(tcx);
    let mut own = ctxt.generics_of(id).identity(tcx);
    let lifetimes = own.0.len() - own.tys().count();
    let mut seen = Vec::new();
    for (arg, their) in args.0.iter().zip(&theirs.0) {
        let at = match *arg {
            GenericArg::Region(Region::Param(at)) => at as usize,
            GenericArg::Region(Region::Static) => return None,
            GenericArg::Region(_) => continue,
            GenericArg::Ty(ty) => match tcx.kind(ty) {
                TyKind::Param(at, _) => lifetimes + at as usize,
                _ => return None,
            },
        };
        if seen.contains(&at) {
            return None;
        }
        seen.push(at);
        *own.0.get_mut(at)? = *their;
    }
    Some(own)
}

/// Whether a bound of the impl `id` does not follow from those of the type `def`.
fn asks_more(ctxt: &GlobalCtxt<'_>, id: DefId, def: DefId, substs: &Substs) -> bool {
    let tcx = ctxt.tcx();
    let (own, theirs) = (ctxt.generics_of(id), ctxt.generics_of(def));
    for (param, arg) in own.params.iter().zip(substs.tys()) {
        let TyKind::Param(at, _) = tcx.kind(arg) else {
            continue;
        };
        let Some(their) = theirs.params.get(at as usize) else {
            continue;
        };
        if ctxt.relaxes_sized(their.def_id) && !ctxt.relaxes_sized(param.def_id) {
            return true;
        }
    }
    let Some(trait_) = ctxt.lang_item("Drop") else {
        return false;
    };
    let header = TraitRef {
        trait_,
        self_ty: tcx.intern(TyKind::Adt(def, theirs.identity(tcx))),
        substs: Substs::empty(),
    };
    let demand = |build: &mut Build<'_, '_>, _: &TraitRef| bounds(build, id, substs);
    // As `check_header` does.
    let (faults, missed) = faults_of(ctxt, &header, def, def, false, &demand);
    if faults.is_empty() && !missed {
        return false;
    }
    !faults_of(ctxt, &header, def, def, true, &demand)
        .0
        .is_empty()
}

/// `E0805` unless each field of the type `def` has a type with the bounds that it declares:
/// nothing that names `def` tells what is in it.
pub fn check_fields(ctxt: &GlobalCtxt<'_>, def: DefId, sink: &mut ErrorSink) {
    let (Some(adt), Some(trait_)) = (ctxt.adt_def(def), ctxt.lang_item("Drop")) else {
        return;
    };
    let header = TraitRef {
        trait_,
        self_ty: ctxt
            .tcx()
            .intern(TyKind::Adt(def, ctxt.generics_of(def).identity(ctxt.tcx()))),
        substs: Substs::empty(),
    };
    let fields = adt.variants.iter().flat_map(|variant| &variant.fields);
    for field in fields.filter(|field| bounded(ctxt, field.ty)) {
        let demand = |build: &mut Build<'_, '_>, _: &TraitRef| {
            let ty = build.own(field.ty);
            build.formed(ty);
        };
        formed(ctxt, &header, (def, field.def_id), field.ty, &demand, sink);
    }
}

/// The same for the associated types of the impl `id`: a method of it relies on their bounds,
/// and a caller that knows only the trait names none.
pub fn check_types(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let Some(header) = ctxt.impl_trait_ref(id) else {
        return;
    };
    let (tcx, pkg) = (ctxt.tcx(), ctxt.pkg());
    for &wanted in pkg.children(header.trait_) {
        let data = pkg.def(wanted);
        if data.kind != DefKind::AssocType || opaque_assoc_method(data.name).is_some() {
            continue;
        }
        // Its own, or the trait's default for it.
        let Some(ty) = ctxt.impl_assoc_ty(id, data.name) else {
            continue;
        };
        // With no lifetime in it, and no bound of a struct, there is nothing to ask.
        let lifetimes = TyFlags::REGION | TyFlags::ERASED | TyFlags::RE_PARAM;
        if !tcx.flags(ty).intersects(lifetimes) && !bounded(ctxt, ty) {
            continue;
        }
        let same = |&&item: &&DefId| pkg.def(item).name == data.name;
        let at = pkg.children(id).iter().find(same).map_or(id, |&item| item);
        let demand = |build: &mut Build<'_, '_>, own: &TraitRef| {
            let given = build.lifetimes_given(id, own, wanted);
            let ty = given.map_or_else(|| build.own(ty), |given| given.ty);
            build.universals = build.next;
            build.lenient = true;
            let ty = build.normalize(ty);
            build.well_formed(ty, false);
            build.formed(ty);
        };
        formed(ctxt, header, (id, at), ty, &demand, sink);
    }
}

/// `E0805` at `at` unless `demand`, that `ty` has the bounds it declares, follows from the
/// header of `id`.
fn formed<'pkg>(
    ctxt: &GlobalCtxt<'pkg>,
    header: &TraitRef,
    (id, at): (DefId, DefId),
    ty: Ty,
    demand: &impl Fn(&mut Build<'_, 'pkg>, &TraitRef),
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    if ty.has_error(tcx) || header.self_ty.has_error(tcx) {
        return;
    }
    // As `check_header` does.
    let (faults, missed) = faults_of(ctxt, header, id, id, false, demand);
    if faults.is_empty() && !missed {
        return;
    }
    let (faults, _) = faults_of(ctxt, header, id, id, true, demand);
    let Some(fault) = faults.first() else {
        return;
    };
    let why = (fault.message.split_once("long enough: "))
        .map_or_else(String::new, |(_, why)| format!(": {why}"));
    let message = format!(
        "`{}` does not meet the bounds that it or a type in it declares{why}",
        ty.display(tcx)
    );
    sink.emit(Diagnostic::error(
        codes::E0805,
        ctxt.pkg().def(at).span,
        message,
    ));
}

/// Asks for the bounds of the impl `id` at `substs`.
fn bounds(build: &mut Build<'_, '_>, id: DefId, substs: &Substs) {
    let (ctxt, tcx) = (build.ctxt, build.ctxt.tcx());
    let substs = &Substs(
        (substs.0.iter())
            .map(|arg| match *arg {
                GenericArg::Ty(ty) => GenericArg::Ty(ty),
                GenericArg::Region(region) => GenericArg::Region(build.own_region(region)),
            })
            .collect(),
    );
    build.require(id, substs, 0);
    for bound in ctxt.predicates_of(id) {
        let self_ty = build.put(bound.self_ty, substs);
        let self_ty = build.normalize(self_ty);
        let mut args = Vec::new();
        for ty in bound.substs.tys() {
            let ty = build.put(ty, substs);
            args.push(build.normalize(ty));
        }
        if build.select(bound.trait_, self_ty, &args).is_none() {
            build.gap();
        }
    }
    for binding in ctxt.own_bindings(id) {
        let binding = binding.subst(tcx, substs);
        let mut args = vec![GenericArg::Ty(binding.bound.self_ty)];
        args.extend(binding.bound.substs.0.iter().copied());
        let name = ctxt.pkg().def(binding.assoc).name;
        let have = ctxt.projection(binding.bound.trait_, args, name);
        let (have, want) = (build.normalize(have), build.normalize(binding.value));
        if erase(tcx, have) != erase(tcx, want) {
            build.gap();
        }
    }
}
