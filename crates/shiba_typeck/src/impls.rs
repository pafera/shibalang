//! Each trait impl against its trait: `E0740` for a missing item, `E0741`
//! for an extra one, `E0742` for a method whose signature, or a constant whose
//! type, differs once `Self` is the implementing type.

use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind, ItemKind};
use shiba_span::Span;
use shiba_types::{
    fold_ty, Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind,
};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::binding::Binding;
use crate::global::{GenericParam, GlobalCtxt, Scope};
use crate::infer::InferCtxt;
use crate::lower::OwnLifetimes;
use crate::method_regions::{Mark, Regions};
use crate::solve::{ImplSource, SelectionError, Solver};

mod clauses;

/// Check every impl of the package `scope` visits. The associated types without an end.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) -> Vec<DefId> {
    let mut endless = Vec::new();
    for &id in ctxt.impls().iter().filter(|&&id| scope.visits_impl(id)) {
        if let Some(reference) = ctxt.impl_trait_ref(id) {
            check_decided(ctxt, id, reference, sink);
            check_impl(ctxt, id, reference, &mut endless, sink);
        } else {
            check_own_consts(ctxt, id, sink);
        }
    }
    endless
}

/// `E0729` for a `const` without a value in an impl of no trait.
fn check_own_consts(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    // One of a trait that was not found has been reported.
    if matches!(pkg.item(id), Some(ItemKind::Impl(block)) if block.trait_ref.is_some()) {
        return;
    }
    for &item in pkg.children(id) {
        let data = pkg.def(item);
        if data.kind == DefKind::AssocConst && !has_default(ctxt, item) {
            let message = format!("`{}` has no value: write `= ..` after its type", data.name);
            sink.emit(Diagnostic::error(codes::E0729, data.span, message));
        }
    }
}

/// `E0757` for a trait that is its own supertrait, directly or through
/// others (Rust's E0391); one report per loop, at its first trait.
pub(crate) fn supertrait_cycles(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    for (id, data) in scope.defs(pkg) {
        if data.kind != DefKind::Trait || ctxt.predicates_of(id).is_empty() {
            continue;
        }
        let Some(path) = supertrait_path(ctxt, id, id) else {
            continue;
        };
        // The loop's other traits report it too; the lowest id speaks.
        if path.iter().any(|&other| other < id) {
            continue;
        }
        let names: Vec<String> = std::iter::once(id)
            .chain(path)
            .map(|trait_| format!("`{}`", pkg.def(trait_).name))
            .collect();
        let message = format!(
            "the trait `{}` is its own supertrait: {}",
            data.name,
            names.join(" requires ")
        );
        sink.emit(Diagnostic::error(codes::E0757, data.span, message));
    }
}

/// The traits from `from`'s supertraits on to `to` (`to` last), when
/// `from` reaches `to` through supertraits.
pub(crate) fn supertrait_path(ctxt: &GlobalCtxt<'_>, from: DefId, to: DefId) -> Option<Vec<DefId>> {
    let mut seen = FxHashSet::default();
    let mut stack = vec![(from, vec![])];
    while let Some((at, path)) = stack.pop() {
        for bound in ctxt.predicates_of(at) {
            let next = bound.trait_;
            let mut path = path.clone();
            path.push(next);
            if next == to {
                return Some(path);
            }
            if seen.insert(next) {
                stack.push((next, path));
            }
        }
    }
    None
}

thread_local! {
    /// Whether the impl being checked asked the solver.
    static SOLVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn solved() {
    SOLVED.set(true);
}

/// The trait impls whose check asks the solver, which any impl may
/// answer: the rest depend only on their impl's and trait's entries.
pub(crate) fn solver_impls(ctxt: &GlobalCtxt<'_>) -> FxHashSet<DefId> {
    let mut found = FxHashSet::default();
    for &id in ctxt.impls() {
        if let Some(reference) = ctxt.impl_trait_ref(id) {
            SOLVED.set(false);
            check_impl(ctxt, id, reference, &mut Vec::new(), &mut ErrorSink::new());
            if SOLVED.get() {
                found.insert(id);
            }
        }
    }
    found
}

fn is_item(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::AssocFn | DefKind::AssocType | DefKind::AssocConst
    )
}

/// `E0744` when an impl instantiates a trait parameter the trait
/// does not declare `?Sized` at an unsized type (rustc E0277: `impl
/// Conv<str>`).
fn check_trait_args_sized(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    reference: &TraitRef,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_owner(id);
    let param_env = crate::check::param_env(ctxt, id);
    for (at, param) in ctxt.generics_of(reference.trait_).params.iter().enumerate() {
        if param.is_const || ctxt.relaxes_sized(param.def_id) {
            continue;
        }
        let Some(ty) = reference.substs.ty(at) else {
            continue;
        };
        if solver.is_unsized(ty, &param_env) {
            let message = format!(
                "`{}` is not `Sized`, which `{}`'s parameter `{}` requires (write `{}<{}: ?Sized>`)",
                ty.display(ctxt.tcx()),
                pkg.def(reference.trait_).name,
                param.name,
                pkg.def(reference.trait_).name,
                param.name,
            );
            sink.emit(Diagnostic::error(codes::E0744, pkg.def(id).span, message));
            return;
        }
    }
}

fn check_impl(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    reference: &TraitRef,
    endless: &mut Vec<DefId>,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    let trait_name = pkg.def(reference.trait_).name;
    check_trait_args_sized(ctxt, id, reference, sink);
    let declared: Vec<DefId> = pkg
        .children(reference.trait_)
        .iter()
        .copied()
        .filter(|&item| is_item(pkg.def(item).kind))
        .collect();
    let defined: Vec<DefId> = pkg
        .children(id)
        .iter()
        .copied()
        .filter(|&item| is_item(pkg.def(item).kind))
        .collect();
    for &item in &defined {
        let data = pkg.def(item);
        let Some(&wanted) = declared.iter().find(|&&wanted| {
            let other = pkg.def(wanted);
            other.name == data.name && other.kind == data.kind
        }) else {
            let message = format!(
                "`{}` is not a {} of the trait `{trait_name}`",
                data.name,
                data.kind.describe()
            );
            sink.emit(Diagnostic::error(codes::E0741, data.span, message));
            continue;
        };
        if data.kind == DefKind::AssocFn {
            let before = sink.error_count();
            check_method(ctxt, id, reference, wanted, item, sink);
            if sink.error_count() == before {
                clauses::check(ctxt, (id, wanted, item), reference, sink);
            }
        }
        // What `has_default` finds in a trait is the value in an impl.
        if data.kind != DefKind::AssocFn && !has_default(ctxt, item) {
            let name = data.name;
            let message = format!(
                "this impl of `{trait_name}` gives `{name}` no value: write `= ..` after it"
            );
            sink.emit(Diagnostic::error(codes::E0740, data.span, message));
            continue;
        }
        if data.kind == DefKind::AssocConst {
            clauses::consts::check(ctxt, (id, wanted, item), reference, sink);
        }
        if data.kind == DefKind::AssocType {
            if let Some(message) = other_params(ctxt, wanted, item) {
                sink.emit(Diagnostic::error(codes::E0742, data.span, message));
                continue;
            }
            if let Some(value) = ctxt.type_of(item) {
                if !check_assoc_ends(ctxt, id, item, value, sink) {
                    endless.push(item);
                    continue;
                }
                check_assoc_sized(ctxt, id, wanted, value, data.span, sink);
                let what = format!("`type {}: …`", data.name);
                check_assoc_bounds(ctxt, id, reference, wanted, value, &what, data.span, sink);
            }
        }
    }
    // A trait method's `-> impl B`: the impl's method returns a type that meets `B`.
    for &wanted in &declared {
        let Some(method) = shiba_hir::opaque_assoc_method(pkg.def(wanted).name) else {
            continue;
        };
        let Some(&item) = defined.iter().find(|&&item| {
            let data = pkg.def(item);
            data.kind == DefKind::AssocFn && data.name == method
        }) else {
            continue;
        };
        if let Some(value) = ctxt.impl_assoc_ty(id, pkg.def(wanted).name) {
            let what = format!("`-> impl …` of `{method}`");
            let span = pkg.def(item).span;
            check_assoc_bounds(ctxt, id, reference, wanted, value, &what, span, sink);
        }
    }
    let mut missing: Vec<String> = declared
        .iter()
        .filter(|&&wanted| {
            let data = pkg.def(wanted);
            !has_default(ctxt, wanted)
                && !defined.iter().any(|&item| {
                    let other = pkg.def(item);
                    other.name == data.name && other.kind == data.kind
                })
        })
        .map(|&wanted| format!("`{}`", pkg.def(wanted).name))
        .collect();
    // Each of the two has a default that calls the other.
    if trait_name.as_str() == "FromIterator"
        && crate::solve::in_std(ctxt, reference.trait_)
        && !(defined.iter())
            .any(|&item| matches!(pkg.def(item).name.as_str(), "from_iter" | "from_items"))
    {
        missing.push("`from_iter`".to_string());
    }
    if !missing.is_empty() {
        let message = format!(
            "this impl of `{trait_name}` is missing {}",
            missing.join(", ")
        );
        sink.emit(Diagnostic::error(codes::E0740, pkg.def(id).span, message));
    }
}

/// What is wrong with the parameters of the impl's `type Name<T>`, if they are not the trait's.
fn other_params(ctxt: &GlobalCtxt<'_>, wanted: DefId, item: DefId) -> Option<String> {
    let want = ctxt.generics_of(wanted).params.len();
    let have = ctxt.generics_of(item).params.len();
    if want != have {
        let name = ctxt.pkg().def(item).name;
        return Some(format!(
            "`{name}` has {have} generic parameter(s), but the trait declares {want}"
        ));
    }
    other_param(ctxt, wanted, item)
}

/// The first parameter of the impl's item that takes another kind of argument, or a const of
/// another type, than the trait's.
fn other_param(ctxt: &GlobalCtxt<'_>, wanted: DefId, item: DefId) -> Option<String> {
    let kind = |param: &GenericParam| {
        (param.is_const).then(|| crate::lower::const_param_ty(ctxt, param.def_id))
    };
    let shown = |kind: Option<Ty>| {
        kind.map_or_else(
            || "a type".to_string(),
            |ty| format!("a const `{}`", ty.display(ctxt.tcx())),
        )
    };
    let (want, have) = (ctxt.generics_of(wanted), ctxt.generics_of(item));
    (want.params.iter().zip(&have.params)).find_map(|(w, h)| {
        let (want, have) = (kind(w), kind(h));
        (want != have).then(|| {
            format!(
                "the parameter `{}` of `{}` is {}, but the trait declares {}",
                h.name,
                ctxt.pkg().def(item).name,
                shown(have),
                shown(want)
            )
        })
    })
}

/// Whether a trait item has a default the impl may leave out.
fn has_default(ctxt: &GlobalCtxt<'_>, item: DefId) -> bool {
    let pkg = ctxt.pkg();
    match pkg.def(item).kind {
        DefKind::AssocFn => pkg.bodies.contains_key(&item),
        // A method's hidden `-> impl Trait` type is its return type.
        DefKind::AssocType => {
            shiba_hir::opaque_assoc_method(pkg.def(item).name).is_some()
                || matches!(pkg.item(item), Some(ItemKind::TypeAlias(alias)) if alias.ty.is_some())
        }
        DefKind::AssocConst => {
            matches!(pkg.item(item), Some(ItemKind::Const(constant)) if constant.value.is_some())
        }
        _ => true,
    }
}

/// `E0723` when the impl gives its `type Name` as that of another type, which an impl gives
/// as that of a further one, and so on, too far to follow (rustc E0275). Whether it has an end.
fn check_assoc_ends(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    item: DefId,
    value: Ty,
    sink: &mut ErrorSink,
) -> bool {
    if !(ctxt.tcx().flags(value)).intersects(shiba_types::TyFlags::PROJECTION) {
        return true;
    }
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_owner(id);
    let param_env = crate::check::param_env(ctxt, id);
    let data = ctxt.pkg().def(item);
    if let Some((trait_, name)) = solver.no_end(value, &param_env) {
        let message = crate::solve::no_end_message(ctxt.pkg().def(trait_).name, name);
        sink.emit(Diagnostic::error(codes::E0723, data.span, message));
        return false;
    }
    // One that an impl gives is replaced by what it gives, unless that is the type itself.
    // (`Self::Out` is found when the type is read.)
    let TyKind::Projection { trait_, substs, .. } =
        ctxt.tcx().kind(solver.normalize(value, &param_env))
    else {
        return true;
    };
    let Some(self_ty) = substs.ty(0) else {
        return true;
    };
    let given = TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(substs.0.iter().skip(1).copied().collect()),
    };
    if !matches!(solver.select(&given, &param_env), Ok(ImplSource::Impl(..))) {
        return true;
    }
    let message = format!("`{}` is defined in terms of itself", data.name);
    sink.emit(Diagnostic::error(codes::E0701, data.span, message));
    false
}

/// `E0744` when the trait's `type Name` is implicitly `Sized` and the
/// impl's value is not: `type A = dyn Both` (rustc E0277).
fn check_assoc_sized(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    wanted: DefId,
    value: Ty,
    span: Span,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    if matches!(pkg.item(wanted), Some(ItemKind::TypeAlias(alias)) if alias.unsized_) {
        return;
    }
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_owner(id);
    let param_env = crate::check::param_env(ctxt, id);
    if solver.is_unsized(value, &param_env) {
        let message = format!(
            "`{}` is not `Sized`, which `type {}` requires (write `type {}: ?Sized`)",
            value.display(ctxt.tcx()),
            pkg.def(wanted).name,
            pkg.def(wanted).name,
        );
        sink.emit(Diagnostic::error(codes::E0744, span, message));
    }
}

/// `E0744` unless the impl's `type Name = T` (`value`) meets the trait's
/// `type Name: B` (`what`), and `E0710` unless it has the types `B` binds.
#[allow(clippy::too_many_arguments)]
fn check_assoc_bounds(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    reference: &TraitRef,
    wanted: DefId,
    value: Ty,
    what: &str,
    span: Span,
    sink: &mut ErrorSink,
) {
    // The trait's parameters, then `Self`, as the impl gives them.
    let substs = crate::check::trait_substs(ctxt, reference);
    let wanted = (
        ctxt.predicates_of(wanted),
        ctxt.own_bindings(wanted),
        substs,
    );
    check_bounds(ctxt, id, reference, wanted, value, None, what, span, sink);
}

/// Bounds, their bindings, and the arguments they are read at.
type Wanted<'a> = (&'a [TraitRef], &'a [Binding], shiba_types::Substs);

/// [`check_assoc_bounds`] for given bounds and bindings, in terms of
/// `substs`' parameters, under `env`'s where-clauses. `own` is the `impl Trait` that `value`
/// stands for, if any.
#[allow(clippy::too_many_arguments)]
fn check_bounds(
    ctxt: &GlobalCtxt<'_>,
    env: DefId,
    reference: &TraitRef,
    (bounds, bindings, substs): Wanted<'_>,
    value: Ty,
    own: Option<Ty>,
    what: &str,
    span: Span,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    if bounds.is_empty() || value.has_error(tcx) {
        return;
    }
    solved();
    let pkg = ctxt.pkg();
    let param_env = crate::check::param_env(ctxt, env);
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let known = crate::check::body_bindings(ctxt, env);
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    // `-> impl PartialEq` is `PartialEq` of the type itself.
    let own = own.map(|own| substs.subst(tcx, own));
    let put = |ty: Ty| match own {
        Some(own) => crate::global::put_for_opaque(tcx, substs.subst(tcx, ty), own, value),
        None => substs.subst(tcx, ty),
    };
    for bound in bounds {
        let obligation = TraitRef {
            trait_: bound.trait_,
            self_ty: value,
            substs: shiba_types::Substs::new(
                bound
                    .substs
                    .tys()
                    .map(|ty| shiba_types::GenericArg::Ty(solver.normalize(put(ty), &param_env)))
                    .collect(),
            ),
        };
        let (code, message) = match solver.select(&obligation, &param_env) {
            Err(SelectionError::NotImplemented) => (
                codes::E0744,
                format!(
                    "`{}` does not implement `{}`, which {what} in `{}` requires",
                    value.display(tcx),
                    obligation.display(tcx),
                    pkg.def(reference.trait_).name,
                ),
            ),
            Err(SelectionError::Overflow) => {
                (codes::E0723, crate::solve::endless_bound(ctxt, &obligation))
            }
            // That it can be called says nothing of the types: `fn(i32) -> i64` is not
            // `Fn(i32) -> u64`.
            Ok(_) if solver.call_differs(&obligation, &param_env) => (
                codes::E0744,
                format!(
                    "`{}` does not implement `{}`, which {what} in `{}` requires",
                    value.display(tcx),
                    obligation.display(tcx),
                    pkg.def(reference.trait_).name,
                ),
            ),
            _ => continue,
        };
        sink.emit(Diagnostic::error(code, span, message));
        return;
    }
    // `Iterator<Item = u32>`: the value's `Item` is `u32`.
    for binding in bindings {
        let data = pkg.def(binding.assoc);
        let bound = binding.value;
        let Some(obligation) = binding.reference(ctxt) else {
            continue;
        };
        let obligation = TraitRef {
            trait_: obligation.trait_,
            self_ty: value,
            substs: shiba_types::Substs::new(
                obligation
                    .substs
                    .tys()
                    .map(|ty| shiba_types::GenericArg::Ty(solver.normalize(put(ty), &param_env)))
                    .collect(),
            ),
        };
        let found = solver.assoc_type_of(&obligation, data.name.as_str(), &param_env);
        // Of a type parameter whose bounds do not say it, it is no other type.
        let actual = match found {
            Some(actual) => actual,
            None if solver.select(&obligation, &param_env).is_ok() => {
                let args = std::iter::once(shiba_types::GenericArg::Ty(value));
                let args = args.chain(obligation.substs.0.iter().copied()).collect();
                ctxt.projection(obligation.trait_, args, data.name)
            }
            None => continue,
        };
        let actual = Erase.fold_ty(tcx, solver.normalize(actual, &param_env));
        let bound = Erase.fold_ty(tcx, solver.normalize(substs.subst(tcx, bound), &param_env));
        if !actual.has_error(tcx) && !bound.has_error(tcx) && !infcx.unify(actual, bound) {
            let message = format!(
                "`{}` has `{} = {}`, but {what} in `{}` requires `{}`",
                value.display(tcx),
                data.name,
                actual.display(tcx),
                pkg.def(reference.trait_).name,
                bound.display(tcx),
            );
            sink.emit(Diagnostic::error(codes::E0744, span, message));
        }
    }
}

/// Compare an impl's method with the trait's declaration of it.
fn check_method(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    reference: &TraitRef,
    wanted: DefId,
    method: DefId,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    let tcx = ctxt.tcx();
    let (Some(want), Some(have)) = (ctxt.fn_sig(wanted), ctxt.fn_sig(method)) else {
        return;
    };
    let name = pkg.def(method).name;
    let span = pkg.def(method).span;
    let mut report = |message: String| {
        sink.emit(Diagnostic::error(codes::E0742, span, message));
    };
    let want_own = ctxt.generics_of(wanted).params.len();
    let have_generics = ctxt.generics_of(method);
    if want_own != have_generics.params.len() {
        report(format!(
            "`{name}` has {} generic parameter(s), but the trait declares {want_own}",
            have_generics.params.len()
        ));
        return;
    }
    if let Some(message) = other_param(ctxt, wanted, method) {
        report(message);
        return;
    }
    if want.has_self != have.has_self || want.inputs.len() != have.inputs.len() {
        report(format!(
            "`{name}` takes {}, but the trait declares {}",
            describe_params(ctxt, have.has_self, &have.inputs),
            describe_params(ctxt, want.has_self, &want.inputs)
        ));
        return;
    }
    // Callers of the trait's method need no `unsafe` block.
    if have.is_unsafe && !want.is_unsafe {
        report(format!(
            "`{name}` is an `unsafe fn`, but the trait declares a safe one"
        ));
        return;
    }
    // The trait's view: its own parameters, `Self`, then the method's own
    // parameters; an associated type, its own or a supertrait's, is a
    // parameter named after it.
    let trait_own = ctxt.generics_of(reference.trait_).params.len() as u32;
    let want_generics = ctxt.generics_of(wanted);
    // `I: DoubleEndedIterator` says what `<I as Iterator>::Item` is too.
    let impl_env = crate::check::param_env(ctxt, id);
    let mut folder = ToImpl {
        ctxt,
        reference,
        impl_id: id,
        trait_own,
        impl_env: &impl_env,
        impl_bindings: crate::check::body_bindings(ctxt, id),
        want_own: want_generics
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| (want_generics.offset + index as u32, param.name))
            .collect(),
        own: have_generics
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| {
                tcx.intern(TyKind::Param(
                    have_generics.offset + index as u32,
                    param.name,
                ))
            })
            .collect(),
    };
    let mut erase = Erase;
    let mut pairs: Vec<(String, Ty, Ty)> = Vec::new();
    for (index, (&w, &h)) in want.inputs.iter().zip(&have.inputs).enumerate() {
        let what = if want.has_self && index == 0 {
            "the receiver".to_string()
        } else {
            let position = index + usize::from(!want.has_self);
            format!("parameter {position}")
        };
        pairs.push((what, w, h));
    }
    // A `-> impl B` with a default body or type parameters: the
    // impl's return type meets `B`.
    let opaque = matches!(tcx.kind(want.output), TyKind::Opaque(def, ..) if def == wanted);
    if !opaque {
        pairs.push(("the return type".to_string(), want.output, have.output));
    }
    // `<Self as Tr>::X` in the impl's signature is the impl's `X`.
    let param_env = crate::check::param_env(ctxt, method);
    let param_bindings = crate::check::body_bindings(ctxt, method);
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&param_bindings);
    let mut regions = Regions::new(ctxt, wanted, method);
    let mut mark = Mark::default();
    let count = want.inputs.len();
    let mut broken = None;
    // The other results are borrowck's.
    let chosen = crate::method_regions::chosen_result(ctxt, wanted);
    let receiver = want.has_self
        && matches!(
            want.inputs.first().map(|&ty| tcx.kind(ty)),
            Some(TyKind::Ref(..))
        );
    for (index, (what, w, h)) in pairs.into_iter().enumerate() {
        let marked = folder.fold_ty(tcx, mark.fold_ty(tcx, w));
        if (index < count || chosen)
            && broken.is_none()
            && !marked.has_error(tcx)
            && !h.has_error(tcx)
        {
            let have = if tcx.flags(h).intersects(TyFlags::PROJECTION) {
                let mut named = Named {
                    ctxt,
                    solver: &solver,
                    env: &param_env,
                    seen: FxHashMap::default(),
                };
                solver.normalize(named.fold_ty(tcx, h), &param_env)
            } else {
                h
            };
            if index < count {
                regions.param(marked, have);
            } else {
                regions.result(method, w, (marked, have), receiver);
            }
            if !regions.hold() {
                broken = Some((what.clone(), h, index < count));
            }
        }
        let w = erase.fold_ty(tcx, folder.fold_ty(tcx, w));
        let h_erased = erase.fold_ty(tcx, h);
        let h_erased = if h_erased == w || !tcx.flags(h_erased).intersects(TyFlags::PROJECTION) {
            h_erased
        } else {
            solved();
            erase.fold_ty(tcx, solver.normalize(h_erased, &param_env))
        };
        if w == h_erased || w.has_error(tcx) || h_erased.has_error(tcx) {
            continue;
        }
        report(format!(
            "{what} of `{name}` is `{}`, but the trait `{}` declares `{}`",
            h.display(tcx),
            pkg.def(reference.trait_).name,
            w.display(tcx)
        ));
    }
    if let Some((what, h, param)) = broken {
        let wrong = if param {
            "whose lifetime the trait `{}` does not require"
        } else {
            "which may not live as long as the trait `{}` promises"
        };
        sink.emit(
            Diagnostic::error(
                codes::E0805,
                span,
                format!(
                    "`impl` method signature doesn't match `trait` method signature: {what} is `{}`, {}",
                    h.display(tcx),
                    wrong.replace("{}", pkg.def(reference.trait_).name.as_str())
                ),
            )
            .with_span(pkg.def(wanted).span, "the trait declares it here"),
        );
    }
    check_where(ctxt, id, wanted, method, &mut folder, sink);
    if opaque {
        let TyKind::Opaque(_, index, identity) = tcx.kind(want.output) else {
            return;
        };
        let bounds = ctxt.opaque_bounds(wanted, index, &identity);
        let mut substs = crate::check::trait_substs(ctxt, reference).0;
        substs.extend(folder.own.iter().map(|&ty| shiba_types::GenericArg::Ty(ty)));
        let what = format!("`-> impl …` of `{name}`");
        let wanted = (
            &bounds.traits[..],
            &bounds.bindings[..],
            shiba_types::Substs::new(substs),
        );
        check_bounds(
            ctxt,
            method,
            reference,
            wanted,
            have.output,
            Some(want.output),
            &what,
            span,
            sink,
        );
    }
}

/// `E0756` for an impl method's where-clause its trait's declaration (and
/// the impl's own clauses) does not imply (Rust's E0276).
fn check_where(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    wanted: DefId,
    method: DefId,
    folder: &mut ToImpl<'_, '_>,
    sink: &mut ErrorSink,
) {
    let have = ctxt.predicates_of(method);
    if have.is_empty() {
        return;
    }
    let tcx = ctxt.tcx();
    let mut erase = Erase;
    let mut put = |ty: Ty| erase.fold_ty(tcx, folder.fold_ty(tcx, ty));
    let mut env = ctxt.predicates_of(id).to_vec();
    for bound in ctxt.predicates_of(wanted) {
        env.push(TraitRef {
            trait_: bound.trait_,
            self_ty: put(bound.self_ty),
            substs: shiba_types::Substs::new(
                bound
                    .substs
                    .tys()
                    .map(|ty| shiba_types::GenericArg::Ty(put(ty)))
                    .collect(),
            ),
        });
    }
    let env = crate::check::elaborate(ctxt, env);
    solved();
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let bindings = crate::check::body_bindings(ctxt, id);
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&bindings);
    let pkg = ctxt.pkg();
    for bound in have {
        let mut erase = Erase;
        let obligation = TraitRef {
            trait_: bound.trait_,
            self_ty: erase.fold_ty(tcx, bound.self_ty),
            substs: shiba_types::Substs::new(
                bound
                    .substs
                    .tys()
                    .map(|ty| shiba_types::GenericArg::Ty(erase.fold_ty(tcx, ty)))
                    .collect(),
            ),
        };
        let tys = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
        if tys
            .into_iter()
            .any(|ty| ty.has_error(tcx) || tcx.flags(ty).intersects(TyFlags::PROJECTION))
        {
            continue;
        }
        if matches!(
            solver.select(&obligation, &env),
            Err(SelectionError::NotImplemented)
        ) {
            let message = format!(
                "`{}` has the bound `{}: {}`, which the trait's `{}` does not",
                pkg.def(method).name,
                obligation.self_ty.display(tcx),
                obligation.display(tcx),
                pkg.def(wanted).name,
            );
            let span = pkg.def(method).span;
            sink.emit(Diagnostic::error(codes::E0756, span, message));
            return;
        }
    }
}

/// A parameter list, for a diagnostic: `&self and 2 parameters`.
fn describe_params(ctxt: &GlobalCtxt<'_>, has_self: bool, inputs: &[Ty]) -> String {
    let rest = inputs.len() - usize::from(has_self);
    let plural = if rest == 1 { "" } else { "s" };
    if !has_self {
        return format!("no `self` and {rest} parameter{plural}");
    }
    let receiver = match ctxt.tcx().kind(inputs[0]) {
        TyKind::Ref(_, mutability, _) if mutability.is_mut() => "`&mut self`",
        TyKind::Ref(..) => "`&self`",
        _ => "`self`",
    };
    format!("{receiver} and {rest} parameter{plural}")
}

/// Puts the impl's arguments in place of the trait's parameters.
struct ToImpl<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    reference: &'a TraitRef,
    /// The impl.
    impl_id: DefId,
    /// The impl's own where-clauses, so a projection of one of its parameters
    /// can be normalized.
    impl_env: &'a [TraitRef],
    /// The associated types those where-clauses bind.
    impl_bindings: Vec<Binding>,
    trait_own: u32,
    /// The trait method's own parameters, by index and name.
    want_own: Vec<(u32, Symbol)>,
    /// The impl method's own parameters, in order.
    own: Vec<Ty>,
}

impl ToImpl<'_, '_> {
    /// The impl's value for the associated type `name` of the trait or of a
    /// supertrait, which another impl for the same type may define.
    fn assoc_value(&self, name: Symbol, own: &[GenericArg]) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        if let Some(value) = self.ctxt.impl_assoc_ty(self.impl_id, name) {
            let mut own = OwnLifetimes {
                above: self.ctxt.lifetimes_above(Some(self.impl_id)),
                regions: own.to_vec(),
            };
            return Some(own.fold_ty(self.ctxt.tcx(), value));
        }
        solved();
        let infcx = InferCtxt::new(self.ctxt.tcx());
        let closures = FxHashMap::default();
        let solver = Solver::new(self.ctxt, &infcx, &closures).with_bindings(&self.impl_bindings);
        let elaborated = crate::check::elaborate(self.ctxt, vec![self.reference.clone()]);
        // `elaborate` lists a bound's supertraits before the bound itself, so
        // the whole list is worth a look: `Self::Item` is declared on
        // `Iterator`, not on `DoubleEndedIterator`.
        elaborated.iter().find_map(|bound| {
            let declares = pkg.children(bound.trait_).iter().any(|&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocType && data.name == name
            });
            if !declares {
                return None;
            }
            solver.assoc_type_in(bound, name, own, self.impl_env)
        })
    }
}

impl Folder for ToImpl<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let TyKind::Param(index, name) = tcx.kind(ty) else {
            let ty = fold_ty(self, tcx, ty);
            // `<Self as Trait>::Item` is what this impl says it is, once the
            // self type has been put in place.
            let TyKind::Projection {
                trait_,
                substs,
                name,
            } = tcx.kind(ty)
            else {
                return ty;
            };
            if substs.ty(0) == Some(self.reference.self_ty) {
                let own = self.ctxt.split_projection(trait_, name, &substs).1;
                if let Some(value) = self.assoc_value(name, own) {
                    return value;
                }
            }
            // `<I as Iterator>::Item` with `I` one of the impl's parameters is
            // decided by the impl's own where-clauses.
            solved();
            let infcx = InferCtxt::new(self.ctxt.tcx());
            let closures = FxHashMap::default();
            let solver =
                Solver::new(self.ctxt, &infcx, &closures).with_bindings(&self.impl_bindings);
            return solver.normalize(ty, self.impl_env);
        };
        if index < self.trait_own {
            return self.reference.substs.ty(index as usize).unwrap_or(ty);
        }
        if index == self.trait_own {
            return self.reference.self_ty;
        }
        if let Some(position) = self.want_own.iter().position(|&own| own == (index, name)) {
            return self.own.get(position).copied().unwrap_or(ty);
        }
        // An associated type the opaque-parameter lowering named; anything
        // else is one of the impl's own parameters, which stays as it is.
        self.assoc_value(name, &[]).unwrap_or(ty)
    }
}

/// Puts in each associated type with the lifetimes of its impl's header, which
/// `normalize` erases.
struct Named<'s, 'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    solver: &'s Solver<'a, 'pkg>,
    env: &'s [TraitRef],
    /// A type may have the same part many times over.
    seen: FxHashMap<Ty, Ty>,
}

impl Folder for Named<'_, '_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        if let Some(&known) = self.seen.get(&ty) {
            return known;
        }
        let found = self.name(tcx, ty);
        self.seen.insert(ty, found);
        found
    }
}

impl Named<'_, '_, '_> {
    fn name(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let ty = fold_ty(self, tcx, ty);
        self.step(tcx, ty)
    }

    /// What `ty` itself names, if it is an associated type.
    fn step(&self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let TyKind::Projection {
            trait_,
            substs,
            name,
        } = tcx.kind(ty)
        else {
            return ty;
        };
        let (args, own) = self.ctxt.split_projection(trait_, name, &substs);
        let Some((GenericArg::Ty(self_ty), rest)) = args.split_first() else {
            return ty;
        };
        let reference = TraitRef {
            trait_,
            self_ty: *self_ty,
            substs: Substs(rest.to_vec()),
        };
        (self.solver.assoc_type_in(&reference, name, own, self.env)).unwrap_or(ty)
    }
}

/// `E0119`: an impl for the associated type of a parameter that nothing else names, which may be
/// any type.
fn check_decided(ctxt: &GlobalCtxt<'_>, id: DefId, reference: &TraitRef, sink: &mut ErrorSink) {
    /// The parameters outside of an associated type, or all.
    struct Params {
        all: bool,
        found: FxHashSet<u32>,
    }
    impl Folder for Params {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            match *tcx.kind_ref(ty) {
                TyKind::Param(index, _) => {
                    self.found.insert(index);
                    ty
                }
                TyKind::Projection { .. } if !self.all => ty,
                // Not the `Self` of its traits.
                TyKind::Dyn(ref refs, ref bindings, _) => {
                    let args = refs.iter().flat_map(|of| of.substs.tys());
                    for part in args.chain(bindings.iter().map(|&(_, value)| value)) {
                        self.fold_ty(tcx, part);
                    }
                    ty
                }
                _ => fold_ty(self, tcx, ty),
            }
        }
    }
    let tcx = ctxt.tcx();
    if !matches!(tcx.kind_ref(reference.self_ty), TyKind::Projection { .. }) {
        return;
    }
    let mut own = Params {
        all: true,
        found: FxHashSet::default(),
    };
    own.fold_ty(tcx, reference.self_ty);
    let mut named = Params {
        all: false,
        found: FxHashSet::default(),
    };
    for ty in reference.substs.tys() {
        named.fold_ty(tcx, ty);
    }
    // The value of `Item = A` may give `A`, and so may a closure's signature.
    for binding in ctxt.bindings_of(id) {
        named.fold_ty(tcx, binding.value);
    }
    for bound in ctxt.predicates_of(id) {
        if matches!(
            ctxt.lang_name(bound.trait_),
            Some("Fn" | "FnMut" | "FnOnce")
        ) {
            for ty in bound.substs.tys() {
                named.fold_ty(tcx, ty);
            }
        }
    }
    if own.found.is_empty() || own.found.is_subset(&named.found) {
        return;
    }
    let message = format!(
        "`{}` may be any type, so this impl could apply beside every other; name the type it is \
         for",
        reference.self_ty.display(tcx)
    );
    sink.emit(Diagnostic::error(
        codes::E0119,
        ctxt.pkg().def(id).span,
        message,
    ));
}

/// Whether a parameter is in `ty`, but for the `Self` that each trait of a `dyn` is of.
fn names_param(tcx: &TyCtxt, ty: Ty) -> bool {
    if !ty.has_params(tcx) {
        return false;
    }
    match tcx.kind_ref(ty) {
        TyKind::Param(..) => true,
        TyKind::Dyn(refs, bindings, _) => {
            let args = refs.iter().flat_map(|of| of.substs.tys());
            (args.chain(bindings.iter().map(|&(_, value)| value))).any(|ty| names_param(tcx, ty))
        }
        _ => ty.walk(tcx).any(|part| names_param(tcx, part)),
    }
}

/// Whether an associated type that no parameter decides is in `ty`.
pub(crate) fn has_closed(tcx: &TyCtxt, ty: Ty) -> bool {
    if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
        return false;
    }
    match tcx.kind_ref(ty) {
        TyKind::Projection { .. } => !names_param(tcx, ty) && !ty.has_error(tcx),
        _ => ty.walk(tcx).any(|part| has_closed(tcx, part)),
    }
}

/// `types` as `owner` sees them, with what each associated type names that no parameter decides,
/// lifetimes included. One that names nothing, a type that is not found or itself stays.
pub(crate) fn closed_named(ctxt: &GlobalCtxt<'_>, owner: DefId, types: &[Ty]) -> Vec<Ty> {
    struct Closed<'s, 'a, 'pkg> {
        names: Named<'s, 'a, 'pkg>,
        /// Each found by way of the one before it.
        within: Vec<Ty>,
        known: FxHashMap<Ty, Ty>,
        /// One needs itself, or too many others: it has no end.
        endless: bool,
    }
    impl Folder for Closed<'_, '_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if self.endless || !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
                return ty;
            }
            if let Some(&known) = self.known.get(&ty) {
                return known;
            }
            let is_projection = matches!(tcx.kind_ref(ty), TyKind::Projection { .. });
            if is_projection && !has_closed(tcx, ty) {
                return ty;
            }
            if self.within.contains(&ty) || self.within.len() > 128 {
                self.endless = true;
                return ty;
            }
            self.within.push(ty);
            // The arguments first: they may name others.
            let mut new = fold_ty(self, tcx, ty);
            if is_projection && !self.endless {
                let next = self.names.step(tcx, new);
                new = if next == new {
                    new
                } else {
                    self.fold_ty(tcx, next)
                };
            }
            self.within.pop();
            if is_projection && new.has_error(tcx) {
                new = ty;
            }
            if !self.endless {
                self.known.insert(ty, new);
            }
            new
        }
    }
    let tcx = ctxt.tcx();
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    let env = crate::check::param_env(ctxt, owner);
    let mut closed = Closed {
        names: Named {
            ctxt,
            solver: &solver,
            env: &env,
            seen: FxHashMap::default(),
        },
        within: Vec::new(),
        known: FxHashMap::default(),
        endless: false,
    };
    let one = |&ty: &Ty| {
        closed.endless = false;
        closed.within.clear();
        let new = closed.fold_ty(tcx, ty);
        if closed.endless {
            ty
        } else {
            new
        }
    };
    types.iter().map(one).collect()
}

/// What is wrong with `ty` in the header of an impl, if an associated type that no
/// parameter decides names no type there.
pub(crate) fn names_nothing(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<(shiba_diag::Code, String)> {
    let tcx = ctxt.tcx();
    if !has_closed(tcx, ty) {
        return None;
    }
    if !matches!(tcx.kind_ref(ty), TyKind::Projection { .. }) {
        return ty.walk(tcx).find_map(|part| names_nothing(ctxt, part));
    }
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    let names = Named {
        ctxt,
        solver: &solver,
        env: &[],
        seen: FxHashMap::default(),
    };
    let next = names.step(tcx, ty);
    // A type that is not found has its own error.
    if next.has_error(tcx) || solver.normalize(ty, &[]).has_error(tcx) {
        return None;
    }
    // One that names something and is still here has no end.
    if next != ty || solver.no_end(ty, &[]).is_some() {
        let message = format!(
            "`{}` names no type: what gives it one needs another such type, without an end",
            ty.display(tcx)
        );
        return Some((codes::E0723, message));
    }
    let message = format!(
        "`{}` names no type: this needs an impl that gives it one",
        ty.display(tcx)
    );
    Some((codes::E0744, message))
}

/// Whether two types are one, the lifetimes of an associated type aside:
/// borrowck compares those.
pub(crate) fn alike(tcx: &TyCtxt, a: Ty, b: Ty) -> bool {
    a == b
        || matches!(tcx.kind_ref(a), TyKind::Projection { .. })
            && matches!(tcx.kind_ref(b), TyKind::Projection { .. })
            && Erase.fold_ty(tcx, a) == Erase.fold_ty(tcx, b)
}

/// Erases every region, which the comparison ignores.
pub(crate) struct Erase;

impl Folder for Erase {
    fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
        Region::Erased
    }

    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        // Nothing to erase.
        let flags = TyFlags::REGION | TyFlags::PROJECTION;
        if !tcx.flags(ty).intersects(flags) {
            return ty;
        }
        // A type that has a part many times is long to look through.
        tcx.erased(ty, || Self::fold_new(tcx, ty))
    }
}

impl Erase {
    fn fold_new(tcx: &TyCtxt, ty: Ty) -> Ty {
        let ty = fold_ty(&mut Erase, tcx, ty);
        // An `impl Trait` is written with its lifetimes or without, a trait method's too.
        let types = |mut substs: Substs| {
            (substs.0).retain(|arg| matches!(arg, GenericArg::Ty(_)));
            substs
        };
        match tcx.kind(ty) {
            TyKind::Opaque(def, index, substs) if substs.region(0).is_some() => {
                tcx.intern(TyKind::Opaque(def, index, types(substs)))
            }
            TyKind::Projection {
                trait_,
                substs,
                name,
            } if substs.region(0).is_some() && shiba_hir::opaque_assoc_method(name).is_some() => {
                tcx.intern(TyKind::Projection {
                    trait_,
                    substs: types(substs),
                    name,
                })
            }
            _ => ty,
        }
    }
}
