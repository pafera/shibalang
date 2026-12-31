//! The type of an impl's `const` against the trait's: `T::C` is read at the trait's.

use rustc_hash::FxHashMap;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, HirType, ItemKind, Res, TypeKind};
use shiba_types::{Folder, Region, RegionVar, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::put::{Named, ToImpl};
use super::regions::{calls, Mark, Regions};
use super::Erase;
use crate::global::GlobalCtxt;
use crate::infer::InferCtxt;
use crate::solve::Solver;

/// The marks of the lifetimes that the impl's header leaves out, apart from those of `Mark`
/// and `Regions`.
const HEADER_MARKS: u32 = 1 << 27;

/// `E0742` unless `item`, a const of the impl `id` for `reference`, has the type that the
/// trait's `wanted` has there, and `E0805` when it may not live as long.
pub(in crate::impls) fn check(
    ctxt: &GlobalCtxt<'_>,
    (id, wanted, item): (DefId, DefId, DefId),
    reference: &TraitRef,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let (Some(want), Some(have)) = (ctxt.type_of(wanted), ctxt.type_of(item)) else {
        return;
    };
    // The trait's and the impl's parameters have the same numbers.
    let open = TyFlags::PARAM | TyFlags::RE_PARAM | TyFlags::PROJECTION | TyFlags::ERASED;
    if want == have && !tcx.flags(want).intersects(open) {
        return;
    }

    let mut unnamed = Unnamed { ctxt, next: 0 };
    let header = unnamed.fold_trait_ref(tcx, reference.clone());
    let of_header = unnamed.next;
    let mut own = HeaderSelf {
        written: reference.self_ty,
        marked: header.self_ty,
    };
    let env = crate::check::param_env(ctxt, id);
    let bindings = crate::check::body_bindings(ctxt, id);
    let mut to_impl = ToImpl {
        ctxt,
        reference: &header,
        impl_id: id,
        impl_env: &env,
        impl_bindings: bindings.clone(),
        trait_own: ctxt.generics_of(reference.trait_).params.len() as u32,
        want_own: Vec::new(),
        own: Vec::new(),
    };
    let marked = Mark::default().fold_ty(tcx, want);
    let put = to_impl.fold_ty(tcx, marked);
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&bindings);
    // `impl<I> Tr<I::Item> for S<I> where I: Iterator<Item = u8>`.
    let put = Named::put(ctxt, &solver, &env, put);
    let declared = want;
    let want = own.fold_ty(tcx, put);
    let named = Named::put(ctxt, &solver, &env, own.fold_ty(tcx, have));
    let known = own.fold_ty(tcx, named);
    if want == known || want.has_error(tcx) || known.has_error(tcx) {
        return;
    }

    let name = ctxt.pkg().def(item).name;
    let of_trait = ctxt.pkg().def(reference.trait_).name;
    let span = match ctxt.pkg().item(item) {
        Some(ItemKind::Const(constant)) => constant.ty.span,
        _ => ctxt.pkg().def(item).span,
    };
    if Erase.fold_ty(tcx, want) != Erase.fold_ty(tcx, known) {
        let message = format!(
            "`{name}` is `{}`, but the trait `{of_trait}` declares `{}`",
            have.display(tcx),
            want.display(tcx)
        );
        sink.emit(Diagnostic::error(codes::E0742, span, message));
        return;
    }

    // What `Self` is in a constant under `impl T for S<'_>` is not known well enough here, nor
    // is a type that comes from another impl with such a header: the types are the same.
    let of_self = header != *reference
        && (names_self(ctxt, item) || of_impl(ctxt, reference.trait_, declared));
    let (known, want_named) = (unnamed.fold_ty(tcx, known), unnamed.fold_ty(tcx, want));
    if of_self || unnamed.next != of_header {
        return;
    }
    let mut regions = Regions::new(ctxt, &header, (wanted, item));
    for long in ctxt.declared_static(item) {
        regions.know(Region::Param(long), Region::Static);
    }
    regions.gives(known, want_named);
    if !regions.hold() {
        let help = if header == *reference {
            ""
        } else {
            "; name the lifetimes in the impl's header"
        };
        let message = format!(
            "`{name}` is `{}`, which may not live as long as the trait `{of_trait}` promises{help}",
            have.display(tcx),
        );
        sink.emit(
            Diagnostic::error(codes::E0805, span, message)
                .with_span(ctxt.pkg().def(wanted).span, "the trait declares it here"),
        );
    }
}

/// Whether the type of the impl's constant `item` is written with `Self`.
fn names_self(ctxt: &GlobalCtxt<'_>, item: DefId) -> bool {
    struct Find(bool);
    impl<'hir> Visitor<'hir> for Find {
        fn walk_type(&mut self, ty: &'hir HirType) {
            self.0 |= matches!(ty.kind, TypeKind::Res(Res::SelfTy, _));
            walk::ty(self, ty);
        }
    }
    let mut find = Find(false);
    if let Some(ItemKind::Const(constant)) = ctxt.pkg().item(item) {
        find.walk_type(&constant.ty);
    }
    find.0
}

/// Whether a type of `trait_` has `Self` or an associated type, which the impl gives.
fn of_impl(ctxt: &GlobalCtxt<'_>, trait_: DefId, ty: Ty) -> bool {
    let params = ctxt.generics_of(trait_).params.len() as u32;
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match *ctxt.tcx().kind_ref(ty) {
            TyKind::Projection { .. } => return true,
            TyKind::Param(index, _) if index >= params => return true,
            _ => stack.extend(ty.walk(ctxt.tcx())),
        }
    }
    false
}

/// Marks each lifetime left out, but for those that a `fn` type or an `Fn` bound binds.
struct Unnamed<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    next: u32,
}

impl Folder for Unnamed<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !tcx.flags(ty).intersects(TyFlags::ERASED) {
            return ty;
        }
        match tcx.kind(ty) {
            TyKind::FnPtr(..) => ty,
            TyKind::Dyn(refs, bindings, region)
                if refs.iter().any(|bound| calls(self.ctxt, bound)) =>
            {
                let region = self.fold_region(tcx, region);
                tcx.intern(TyKind::Dyn(refs, bindings, region))
            }
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if region != Region::Erased {
            return region;
        }
        self.next += 1;
        Region::Infer(RegionVar(HEADER_MARKS + self.next))
    }
}

/// Puts the marked type of the impl's header in place of `Self`.
struct HeaderSelf {
    written: Ty,
    marked: Ty,
}

impl Folder for HeaderSelf {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if ty == self.written {
            return self.marked;
        }
        if self.written == self.marked || !tcx.flags(ty).intersects(TyFlags::ERASED) {
            return ty;
        }
        shiba_types::fold_ty(self, tcx, ty)
    }
}
