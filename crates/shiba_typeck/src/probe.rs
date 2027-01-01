//! Field and method lookup (SPEC §5.8) and the operator traits.
//!
//! The structural queries — deref, field, tuple field, ADT head — live here;
//! [`crate::solve::Solver`] answers which impl or bound a method comes from.

use shiba_ast::Symbol;
use shiba_hir::{DefId, DefKind};
use shiba_types::{FloatTy, Folder, GenericArg, IntTy, Region, Substs, Ty, TyCtxt, TyKind, UintTy};

use crate::global::GlobalCtxt;
use crate::infer::VarKind;

/// One method a receiver type accepts.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub def: DefId,
    pub substs: Substs,
    pub trait_: Option<DefId>,
    /// Whether Rust would find it: an inherent method, one of a bound or a `dyn`, or one of
    /// a trait in scope.
    pub near: bool,
}

/// Every impl block of the package, in declaration order.
pub(crate) fn impls<'a>(ctxt: &'a GlobalCtxt<'_>) -> &'a [DefId] {
    ctxt.impls()
}

/// The definition called `name` of the given kind: `std`'s if it has one.
pub(crate) fn named(ctxt: &GlobalCtxt<'_>, name: &str, kind: DefKind) -> Option<DefId> {
    if let Some(id) = ctxt.lang_item(name) {
        if ctxt.pkg().def(id).kind == kind {
            return Some(id);
        }
    }
    ctxt.first_named(name, kind)
}

/// How many steps one autoderef takes (SPEC §3.6), as SIR peels.
pub(crate) const AUTODEREF_STEPS: usize = 8;

/// The module `id` is, or is declared in. A block's items are as visible as their function's.
pub(crate) fn module_of(pkg: &shiba_hir::Package, mut id: DefId) -> Option<DefId> {
    loop {
        let data = pkg.def(id);
        if data.kind == DefKind::Mod && !data.is_block() {
            return Some(id);
        }
        id = data.parent?;
    }
}

/// Whether the body of `owner` may name `item`: a private one where the body sits in the
/// item's module or one nested in it, a `pub(package)` one in its package.
pub(crate) fn visible_in(pkg: &shiba_hir::Package, owner: DefId, item: DefId) -> bool {
    let data = pkg.def(item);
    match data.vis {
        shiba_ast::Vis::Public => return true,
        shiba_ast::Vis::Package => return pkg.package_of(item) == pkg.package_of(owner),
        shiba_ast::Vis::Private => {}
    }
    let Some(home) = data.parent.and_then(|parent| module_of(pkg, parent)) else {
        return true;
    };
    let mut current = module_of(pkg, owner);
    while let Some(module) = current {
        if module == home {
            return true;
        }
        current = (pkg.def(module).parent).and_then(|parent| module_of(pkg, parent));
    }
    false
}

/// `ty` with one reference, pointer or `Box` peeled off.
pub(crate) fn deref_once(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<Ty> {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => Some(inner),
        TyKind::Adt(id, substs) if is_box(ctxt, id) => substs.ty(0),
        _ => None,
    }
}

/// Whether `id` is `std`'s `Box` (or, with no `std`, any `Box`).
pub(crate) fn is_box(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    match ctxt.lang_item("Box") {
        Some(boxed) => boxed == id,
        None => ctxt.tcx().def_name(id).as_str() == "Box",
    }
}

/// Whether `id` is a pointer that coerces to a `dyn` of its pointee
/// as `Box` does: `Box`, `Arc` or `Rc`.
pub(crate) fn is_unsize_ptr(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    is_box(ctxt, id) || ctxt.is_lang(id, "Arc") || ctxt.is_lang(id, "Rc")
}

/// The type of `ty`'s own field called `name` (nothing peeled), with the
/// field's definition. `Box<T>` is a struct, so its `pointer` comes first.
pub(crate) fn own_field(ctxt: &GlobalCtxt<'_>, ty: Ty, name: Symbol) -> Option<(Ty, DefId)> {
    let tcx = ctxt.tcx();
    let TyKind::Adt(id, substs) = tcx.kind(ty) else {
        return None;
    };
    let adt = ctxt.adt_def(id)?;
    let field = adt
        .as_struct()?
        .fields
        .iter()
        .find(|field| field.name == name)?;
    Some((ctxt.field_ty(field, &substs), field.def_id))
}

/// The type of `ty`'s own tuple field at `index` (nothing peeled), with the
/// field's definition for a tuple struct.
pub(crate) fn own_tuple_field(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    index: u32,
) -> Option<(Ty, Option<DefId>)> {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Tuple(items) => Some((items.get(index as usize).copied()?, None)),
        TyKind::Adt(id, substs) => {
            let variant = ctxt.adt_def(id)?.as_struct()?;
            if variant.kind != shiba_hir::VariantKind::Tuple {
                return None;
            }
            let field = variant.fields.get(index as usize)?;
            Some((ctxt.field_ty(field, &substs), Some(field.def_id)))
        }
        _ => None,
    }
}

/// The struct or enum behind `ty`, if it is one.
pub(crate) fn adt_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<(DefId, Substs)> {
    let ty = match deref_once(ctxt, ty) {
        Some(inner) => inner,
        None => ty,
    };
    match ctxt.tcx().kind(ty) {
        TyKind::Adt(id, substs) => Some((id, substs)),
        _ => None,
    }
}

/// The types an open literal of `kind` may have.
pub(crate) fn literal_types(tcx: &TyCtxt<'_>, kind: VarKind) -> Option<Vec<Ty>> {
    Some(match kind {
        VarKind::Int => [IntTy::I8, IntTy::I16, IntTy::I32, IntTy::I64, IntTy::Isize]
            .into_iter()
            .map(|int| tcx.int(int))
            .chain(
                [
                    UintTy::U8,
                    UintTy::U16,
                    UintTy::U32,
                    UintTy::U64,
                    UintTy::Usize,
                ]
                .into_iter()
                .map(|uint| tcx.uint(uint)),
            )
            .collect(),
        VarKind::Float => vec![tcx.float(FloatTy::F32), tcx.float(FloatTy::F64)],
        _ => return None,
    })
}

/// Whether [`match_ty`] fails at the outermost type already.
pub(crate) fn heads_differ(tcx: &TyCtxt<'_>, pattern: Ty, actual: Ty) -> bool {
    match (tcx.kind_ref(pattern), tcx.kind_ref(actual)) {
        (TyKind::Param(..) | TyKind::Error | TyKind::Infer(_), _)
        | (_, TyKind::Error | TyKind::Infer(_)) => false,
        (TyKind::Adt(a, _), TyKind::Adt(b, _)) => a != b,
        (TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_), _) => pattern != actual,
        (a, b) => std::mem::discriminant(a) != std::mem::discriminant(b),
    }
}

/// The arguments that make `pattern` equal `actual`, if it can.
///
/// A `Param` of the pattern binds the matching slot of `bindings`; an
/// inference variable or an error on either side matches anything.
pub fn match_ty(
    ctxt: &GlobalCtxt<'_>,
    pattern: Ty,
    actual: Ty,
    bindings: &mut [Option<Ty>],
) -> bool {
    let tcx = ctxt.tcx();
    match (tcx.kind_ref(pattern), tcx.kind_ref(actual)) {
        (&TyKind::Param(index, _), _) => match bindings.get_mut(index as usize) {
            Some(slot) => match *slot {
                None => {
                    *slot = Some(actual);
                    true
                }
                Some(bound) => same_ignoring_regions(ctxt, bound, actual),
            },
            None => false,
        },
        (TyKind::Adt(a, sa), TyKind::Adt(b, sb)) => a == b && match_substs(ctxt, sa, sb, bindings),
        (TyKind::Opaque(a, i, sa), TyKind::Opaque(b, j, sb)) => {
            (a, i) == (b, j) && match_substs(ctxt, sa, sb, bindings)
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => match_tys(ctxt, xs, ys, bindings),
        (&TyKind::Array(x, n), &TyKind::Array(y, m)) => {
            match_ty(ctxt, n, m, bindings) && match_ty(ctxt, x, y, bindings)
        }
        (&TyKind::Slice(x), &TyKind::Slice(y)) => match_ty(ctxt, x, y, bindings),
        (&TyKind::Ref(_, ma, x), &TyKind::Ref(_, mb, y)) => {
            ma == mb && match_ty(ctxt, x, y, bindings)
        }
        (&TyKind::Ptr(ma, x), &TyKind::Ptr(mb, y)) => ma == mb && match_ty(ctxt, x, y, bindings),
        (TyKind::FnPtr(ins_a, out_a), TyKind::FnPtr(ins_b, out_b)) => {
            // A higher-ranked `fn(&str) -> &str` (`for<'x>`) is not the
            // instance `fn(&'a str) -> &'a str`, nor `fn(&'static str)`. The
            // region pattern says which: an elided one is bound, a named or
            // `'static` one is not. Without this, `impl<'a> Tr for fn(&'a str)
            // -> &'a str` and `impl Tr for fn(&'static ..)` both matched a
            // `for<'x>` pointer, which rustc rejects (E0599 / lifetime error).
            if binders_differ(ctxt, pattern, actual) {
                return false;
            }
            // A `for<'x>` pointer binds its own regions, and no
            // type may capture one. `impl<T> Tr for fn(T) -> T` matched
            // `fn(&str) -> &str` by taking `T = &'x str` for the bound `'x`;
            // rustc refuses ("implementation of `Tr` is not general enough").
            if captures_late_bound(ctxt, pattern, actual) {
                return false;
            }
            match_tys(ctxt, ins_a, ins_b, bindings) && match_ty(ctxt, *out_a, *out_b, bindings)
        }
        (TyKind::Error | TyKind::Infer(_), _) | (_, TyKind::Error | TyKind::Infer(_)) => true,
        // A `dyn`'s region is borrowck's, as a reference's is.
        (TyKind::Dyn(xs, bx, _), TyKind::Dyn(ys, by, _)) => {
            xs.len() == ys.len()
                && bx.len() == by.len()
                && xs.iter().zip(ys.iter()).all(|(x, y)| {
                    x.trait_ == y.trait_ && match_substs(ctxt, &x.substs, &y.substs, bindings)
                })
                && bx
                    .iter()
                    .zip(by.iter())
                    .all(|(&(a, x), &(b, y))| a == b && match_ty(ctxt, x, y, bindings))
        }
        (a, b) => a == b,
    }
}

/// Whether matching `pattern` against a `for<'x>` pointer `actual`
/// would bind one of `pattern`'s type parameters to a type naming the pointer's
/// own bound region. `impl<T> Tr for fn(T) -> T` against `fn(&str) -> &str`
/// would take `T = &'x str`, which rustc refuses.
fn captures_late_bound(ctxt: &GlobalCtxt<'_>, pattern: Ty, actual: Ty) -> bool {
    struct Erased(bool);
    impl Folder for Erased {
        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            self.0 |= region == Region::Erased;
            region
        }
    }
    let tcx = ctxt.tcx();
    let bound = |ty: Ty| {
        let mut seen = Erased(false);
        seen.fold_ty(tcx, ty);
        seen.0
    };
    // Only the pointer's own inputs and output are in the binder's scope.
    let (TyKind::FnPtr(ins_p, out_p), TyKind::FnPtr(ins_a, out_a)) =
        (tcx.kind(pattern), tcx.kind(actual))
    else {
        return false;
    };
    let pairs = ins_p
        .iter()
        .copied()
        .zip(ins_a.iter().copied())
        .chain(std::iter::once((out_p, out_a)));
    pairs.into_iter().any(|(pattern, actual)| {
        matches!(tcx.kind_ref(pattern), TyKind::Param(..)) && bound(actual)
    })
}

/// Whether two types bind their regions differently — the same number
/// of regions, but not the same elided-versus-named pattern. An elided region
/// in a `fn` pointer is `for<'x>`-bound; a named or `'static` one is not, so
/// the two are not the same type.
fn binders_differ(ctxt: &GlobalCtxt<'_>, a: Ty, b: Ty) -> bool {
    struct Regions(Vec<bool>);
    impl Folder for Regions {
        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            self.0.push(region == Region::Erased);
            region
        }
    }
    let tcx = ctxt.tcx();
    let (mut x, mut y) = (Regions(Vec::new()), Regions(Vec::new()));
    x.fold_ty(tcx, a);
    y.fold_ty(tcx, b);
    x.0.len() == y.0.len() && x.0 != y.0
}

/// The impl's own lifetimes that `pattern` names and `actual` fixes.
///
/// `match_ty` compares two types up to lifetimes, which is right for selection
/// but loses where an impl's lifetime goes: `impl<'a> Tr for fn(&'a str) ->
/// &'a str` matched against a receiver of type `fn(&'r str) -> &'r str` must
/// instantiate `'a` as `'r`, not as an erased one, or borrowck reads the
/// impl's method as promising more than the receiver's type does (E0805).
pub fn match_regions(
    ctxt: &GlobalCtxt<'_>,
    pattern: Ty,
    actual: Ty,
    bindings: &mut [Option<Region>],
) -> bool {
    let tcx = ctxt.tcx();
    match (tcx.kind(pattern), tcx.kind(actual)) {
        (TyKind::Ref(Region::Param(index), ma, x), TyKind::Ref(region, mb, y)) if ma == mb => {
            bind_region(bindings, index, region) && match_regions(ctxt, x, y, bindings)
        }
        (TyKind::Ptr(ma, x), TyKind::Ptr(mb, y)) if ma == mb => match_regions(ctxt, x, y, bindings),
        (TyKind::FnPtr(ins_a, out_a), TyKind::FnPtr(ins_b, out_b)) => {
            let inputs = ins_a
                .iter()
                .zip(&ins_b)
                .all(|(&x, &y)| match_regions(ctxt, x, y, bindings));
            inputs && match_regions(ctxt, out_a, out_b, bindings)
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => xs
            .iter()
            .zip(&ys)
            .all(|(&x, &y)| match_regions(ctxt, x, y, bindings)),
        (TyKind::Array(x, _), TyKind::Array(y, _)) | (TyKind::Slice(x), TyKind::Slice(y)) => {
            match_regions(ctxt, x, y, bindings)
        }
        (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
            xs.0.iter().zip(&ys.0).all(|(x, y)| match (x, y) {
                (GenericArg::Ty(x), GenericArg::Ty(y)) => match_regions(ctxt, *x, *y, bindings),
                (GenericArg::Region(Region::Param(index)), GenericArg::Region(region)) => {
                    bind_region(bindings, *index, *region)
                }
                _ => true,
            })
        }
        // What an object is of decides which impl it is for, and not how long it lasts.
        (TyKind::Dyn(xs, bx, rx), TyKind::Dyn(ys, by, ry)) => {
            let args = xs.iter().zip(&ys);
            for (x, y) in args.flat_map(|(x, y)| x.substs.0.iter().zip(&y.substs.0)) {
                match (x, y) {
                    (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                        match_regions(ctxt, *x, *y, bindings);
                    }
                    (GenericArg::Region(Region::Param(index)), GenericArg::Region(region)) => {
                        bind_region(bindings, *index, *region);
                    }
                    _ => {}
                }
            }
            for (x, y) in bx.iter().zip(&by) {
                match_regions(ctxt, x.1, y.1, bindings);
            }
            if let Region::Param(index) = rx {
                bind_region(bindings, index, ry);
            }
            true
        }
        _ => true,
    }
}

/// Whether `region` agrees with what `index` was already bound to. An impl
/// lifetime that the receiver's type fixes twice at two different regions has
/// no instantiation, as in rustc (E0521).
fn bind_region(bindings: &mut [Option<Region>], index: u32, region: Region) -> bool {
    let Some(slot) = bindings.get_mut(index as usize) else {
        return true;
    };
    match *slot {
        None => {
            *slot = Some(region);
            true
        }
        Some(seen) => {
            let open = |region: Region| matches!(region, Region::Infer(_) | Region::Erased);
            seen == region || open(seen) || open(region)
        }
    }
}

/// Whether two types are equal when lifetimes are ignored: selection looks at
/// types, and an elided lifetime is not `'static`.
fn same_ignoring_regions(ctxt: &GlobalCtxt<'_>, a: Ty, b: Ty) -> bool {
    use crate::impls::Erase;
    let tcx = ctxt.tcx();
    // A variable still to be inferred (`&1`'s integer) matches anything.
    let open = |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Infer(_) | TyKind::Error);
    if a == b || open(a) || open(b) || Erase.fold_ty(tcx, a) == Erase.fold_ty(tcx, b) {
        return true;
    }
    // Or a part of it: `Option<u8>` and `Option<{integer}>`.
    let open_inside = |ty: Ty| ty.has_infer(tcx) || ty.has_error(tcx);
    if !open_inside(a) && !open_inside(b) {
        return false;
    }
    let same = |x: Ty, y: Ty| same_ignoring_regions(ctxt, x, y);
    let all =
        |xs: &[Ty], ys: &[Ty]| xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| same(x, y));
    match (tcx.kind_ref(a), tcx.kind_ref(b)) {
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => {
            x == y && all(&xs.tys().collect::<Vec<_>>(), &ys.tys().collect::<Vec<_>>())
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => all(xs, ys),
        (&TyKind::Array(x, n), &TyKind::Array(y, m)) => same(n, m) && same(x, y),
        (&TyKind::Slice(x), &TyKind::Slice(y)) => same(x, y),
        (&TyKind::Ref(_, ma, x), &TyKind::Ref(_, mb, y)) => ma == mb && same(x, y),
        (&TyKind::Ptr(ma, x), &TyKind::Ptr(mb, y)) => ma == mb && same(x, y),
        _ => false,
    }
}

fn match_tys(ctxt: &GlobalCtxt<'_>, xs: &[Ty], ys: &[Ty], bindings: &mut [Option<Ty>]) -> bool {
    xs.len() == ys.len()
        && xs
            .iter()
            .zip(ys)
            .all(|(&x, &y)| match_ty(ctxt, x, y, bindings))
}

fn match_substs(
    ctxt: &GlobalCtxt<'_>,
    pattern: &Substs,
    actual: &Substs,
    bindings: &mut [Option<Ty>],
) -> bool {
    pattern.tys().count() == actual.tys().count()
        && (pattern.tys().zip(actual.tys())).all(|(x, y)| match_ty(ctxt, x, y, bindings))
}

/// The name of the trait a binary operator is defined by.
pub(crate) fn binop_trait(op: shiba_ast::BinOp) -> Option<&'static str> {
    use shiba_ast::BinOp::{Add, And, Div, Eq, Ge, Gt, Le, Lt, Mul, Ne, Or, Rem, Sub};
    match op {
        Add => Some("Add"),
        Sub => Some("Sub"),
        Mul => Some("Mul"),
        Div => Some("Div"),
        Rem => Some("Rem"),
        Eq | Ne => Some("PartialEq"),
        Lt | Le | Gt | Ge => Some("PartialOrd"),
        And | Or => None,
        shiba_ast::BinOp::BitAnd
        | shiba_ast::BinOp::BitOr
        | shiba_ast::BinOp::BitXor
        | shiba_ast::BinOp::Shl
        | shiba_ast::BinOp::Shr => None,
    }
}

/// The name of the trait a unary operator is defined by.
pub(crate) fn unop_trait(op: shiba_ast::UnOp) -> &'static str {
    match op {
        shiba_ast::UnOp::Neg => "Neg",
        shiba_ast::UnOp::Not => "Not",
    }
}
