use shiba_ast::{Mutability, Symbol, Vis};
use shiba_hir::{DefData, DefId, DefKind, Package, PkgId};
use shiba_span::Span;

use crate::{GenericArg, IntTy, Region, Substs, TraitRef, Ty, TyCtxt, TyKind, UintTy};

/// A package whose root has one definition per name, in order.
fn pkg_with(names: &[&str]) -> (Package, Vec<DefId>) {
    let mut package = Package::new(PkgId(0));
    let ids = names
        .iter()
        .map(|name| {
            package.alloc(DefData {
                kind: DefKind::Struct,
                name: Symbol::intern(name),
                parent: None,
                vis: Vis::Private,
                span: Span::DUMMY,
                attrs: Vec::new(),
            })
        })
        .collect();
    (package, ids)
}

fn show(ty: Ty, tcx: &TyCtxt) -> String {
    ty.display(tcx).to_string()
}

#[test]
fn equal_kinds_share_one_index() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let first = tcx.intern(TyKind::Bool);
    let second = tcx.intern(TyKind::Bool);
    assert_eq!(first, second);
    assert_eq!(first.index(), 0);

    let other = tcx.intern(TyKind::Char);
    assert_ne!(first, other);
    assert_eq!(other.index(), 1);
}

#[test]
fn subst_replaces_a_param_inside_a_nested_type() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
    let int = tcx.int(IntTy::I32);
    let nested = tcx.intern(TyKind::Slice(tcx.intern(TyKind::Tuple(vec![param, int]))));
    let substs = Substs::new(vec![GenericArg::Ty(tcx.bool())]);

    let replaced = substs.subst(&tcx, nested);
    let expected = tcx.intern(TyKind::Slice(
        tcx.intern(TyKind::Tuple(vec![tcx.bool(), int])),
    ));
    assert_eq!(replaced, expected);
}

#[test]
fn subst_leaves_an_unbound_param_alone() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let param = tcx.intern(TyKind::Param(1, Symbol::intern("U")));
    let substs = Substs::new(vec![GenericArg::Ty(tcx.bool())]);
    assert_eq!(substs.subst(&tcx, param), param);
}

#[test]
fn subst_replaces_a_region_param() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let ty = tcx.intern(TyKind::Ref(Region::Param(0), Mutability::Not, tcx.str()));
    let substs = Substs::new(vec![GenericArg::Region(Region::Static)]);
    let replaced = substs.subst(&tcx, ty);
    let expected = tcx.intern(TyKind::Ref(Region::Static, Mutability::Not, tcx.str()));
    assert_eq!(replaced, expected);
}

#[test]
fn display_writes_primitives() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    assert_eq!(show(tcx.int(IntTy::I32), &tcx), "i32");
    assert_eq!(show(tcx.int(IntTy::Isize), &tcx), "isize");
    assert_eq!(show(tcx.uint(UintTy::U8), &tcx), "u8");
    assert_eq!(show(tcx.uint(UintTy::Usize), &tcx), "usize");
    assert_eq!(show(tcx.float(crate::FloatTy::F64), &tcx), "f64");
    assert_eq!(show(tcx.bool(), &tcx), "bool");
    assert_eq!(show(tcx.unit(), &tcx), "()");
    assert_eq!(show(tcx.never(), &tcx), "!");
    assert_eq!(show(tcx.str(), &tcx), "str");
    assert_eq!(show(tcx.intern(TyKind::Char), &tcx), "char");
}

#[test]
fn display_writes_compound_types() {
    let (package, ids) = pkg_with(&["Vec"]);
    let tcx = TyCtxt::new(&package);

    let u8 = tcx.uint(UintTy::U8);
    let slice = tcx.intern(TyKind::Slice(u8));
    let reference = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Mut, slice));
    assert_eq!(show(reference, &tcx), "&mut [u8]");

    let static_str = tcx.intern(TyKind::Ref(Region::Static, Mutability::Not, tcx.str()));
    assert_eq!(show(static_str, &tcx), "&'static str");

    let vec = tcx.intern(TyKind::Adt(
        ids[0],
        Substs::new(vec![GenericArg::Ty(tcx.int(IntTy::I32))]),
    ));
    assert_eq!(show(vec, &tcx), "Vec<i32>");

    let unit_struct = tcx.intern(TyKind::Adt(ids[0], Substs::empty()));
    assert_eq!(show(unit_struct, &tcx), "Vec");

    let function = tcx.intern(TyKind::FnPtr(vec![tcx.int(IntTy::I32)], tcx.bool()));
    assert_eq!(show(function, &tcx), "fn(i32) -> bool");
    let returning_unit = tcx.intern(TyKind::FnPtr(vec![tcx.int(IntTy::I32)], tcx.unit()));
    assert_eq!(show(returning_unit, &tcx), "fn(i32)");

    let pair = tcx.intern(TyKind::Tuple(vec![tcx.int(IntTy::I32), tcx.bool()]));
    assert_eq!(show(pair, &tcx), "(i32, bool)");
    let single = tcx.intern(TyKind::Tuple(vec![tcx.int(IntTy::I32)]));
    assert_eq!(show(single, &tcx), "(i32,)");
    let empty = tcx.intern(TyKind::Tuple(Vec::new()));
    assert_eq!(show(empty, &tcx), "()");

    let array = tcx.array(u8, 4);
    assert_eq!(show(array, &tcx), "[u8; 4]");

    let pointer = tcx.intern(TyKind::Ptr(Mutability::Not, u8));
    assert_eq!(show(pointer, &tcx), "*const u8");
    let mutable = tcx.intern(TyKind::Ptr(Mutability::Mut, u8));
    assert_eq!(show(mutable, &tcx), "*mut u8");
}

#[test]
fn display_writes_parameters_inference_and_traits() {
    let (package, ids) = pkg_with(&["Iterator"]);
    let tcx = TyCtxt::new(&package);

    let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
    assert_eq!(show(param, &tcx), "T");

    let infer = tcx.intern(TyKind::Infer(crate::InferVar(2)));
    assert_eq!(show(infer, &tcx), "_");

    assert_eq!(show(tcx.error(), &tcx), "_");

    let reference = TraitRef {
        trait_: ids[0],
        self_ty: param,
        substs: Substs::new(vec![GenericArg::Ty(tcx.int(IntTy::I32))]),
    };
    let dynamic = tcx.intern(TyKind::Dyn(vec![reference], Vec::new(), Region::Static));
    assert_eq!(show(dynamic, &tcx), "dyn Iterator<i32>");
}

#[test]
fn walk_yields_the_direct_children() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let int = tcx.int(IntTy::I32);
    let boolean = tcx.bool();
    let pair = tcx.intern(TyKind::Tuple(vec![int, boolean]));
    let children: Vec<crate::Ty> = pair.walk(&tcx).collect();
    assert_eq!(children, [int, boolean]);

    let reference = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, pair));
    assert_eq!(reference.walk(&tcx).collect::<Vec<_>>(), [pair]);
}

#[test]
fn has_infer_and_has_params_see_nested_types() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let int = tcx.int(IntTy::I32);
    assert!(!int.has_infer(&tcx));
    assert!(!int.has_params(&tcx));

    let infer = tcx.intern(TyKind::Infer(crate::InferVar(0)));
    let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
    let nested = tcx.intern(TyKind::Slice(tcx.intern(TyKind::Tuple(vec![int, infer]))));
    assert!(nested.has_infer(&tcx));
    assert!(!nested.has_params(&tcx));

    let with_param = tcx.intern(TyKind::Slice(tcx.intern(TyKind::Tuple(vec![int, param]))));
    assert!(with_param.has_params(&tcx));
    assert!(!with_param.has_infer(&tcx));
}

#[test]
fn helpers_classify_primitives() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);

    let int = tcx.int(IntTy::I32);
    assert!(int.is_integral(&tcx));
    assert!(!int.is_float(&tcx));
    assert!(int.is_scalar(&tcx));
    assert!(int.is_copy_primitive(&tcx));

    let float = tcx.float(crate::FloatTy::F32);
    assert!(!float.is_integral(&tcx));
    assert!(float.is_float(&tcx));
    assert!(float.is_scalar(&tcx));

    let boolean = tcx.bool();
    assert!(!boolean.is_integral(&tcx));
    assert!(boolean.is_scalar(&tcx));
    assert!(boolean.is_copy_primitive(&tcx));

    let slice = tcx.intern(TyKind::Slice(tcx.uint(UintTy::U8)));
    assert!(!slice.is_scalar(&tcx));
    assert!(!slice.is_copy_primitive(&tcx));

    let pointer = tcx.intern(TyKind::Ptr(Mutability::Mut, tcx.uint(UintTy::U8)));
    assert!(pointer.is_scalar(&tcx));
    assert!(!pointer.is_copy_primitive(&tcx));
}

#[test]
fn substs_replace_a_param_inside_a_type() {
    let (package, ids) = pkg_with(&["Iterator", "Vec"]);
    let tcx = TyCtxt::new(&package);

    let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
    let vec_of_t = tcx.intern(TyKind::Adt(
        ids[1],
        Substs::new(vec![GenericArg::Ty(param)]),
    ));
    let int = tcx.int(IntTy::I32);
    let substs = Substs::new(vec![GenericArg::Ty(int)]);
    let replaced = substs.subst(&tcx, vec_of_t);
    let expected = tcx.intern(TyKind::Adt(ids[1], Substs::new(vec![GenericArg::Ty(int)])));
    assert_eq!(replaced, expected);
}

#[test]
fn threads_interning_together_agree_on_every_type() {
    let (package, ids) = pkg_with(&["Vec"]);
    let tcx = TyCtxt::new(&package);
    // Enough types to fill several chunks.
    let kinds: Vec<TyKind> = (0..5000u64)
        .map(|len| TyKind::Array(tcx.int(IntTy::I32), tcx.const_usize(len)))
        .collect();
    let seen: Vec<Vec<Ty>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| kinds.iter().map(|kind| tcx.intern(kind.clone())).collect()))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or_default())
            .collect()
    });
    assert!(seen.iter().all(|tys| tys == &seen[0]));
    for (ty, kind) in seen[0].iter().zip(&kinds) {
        assert_eq!(tcx.kind_ref(*ty), kind);
    }
    let adt = tcx.intern(TyKind::Adt(ids[0], Substs::empty()));
    assert_eq!(*tcx.kind_ref(adt), TyKind::Adt(ids[0], Substs::empty()));
}

#[test]
fn flags_see_through_every_level() {
    let (package, ids) = pkg_with(&["Vec"]);
    let tcx = TyCtxt::new(&package);
    let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
    let var = tcx.intern(TyKind::Infer(crate::InferVar(0)));
    let nested = |inner: Ty| {
        let adt = tcx.intern(TyKind::Adt(
            ids[0],
            Substs::new(vec![GenericArg::Ty(inner)]),
        ));
        tcx.intern(TyKind::Tuple(vec![tcx.bool(), adt]))
    };
    assert!(nested(param).has_params(&tcx) && !nested(param).has_infer(&tcx));
    assert!(nested(var).has_infer(&tcx) && !nested(var).has_params(&tcx));
    assert!(nested(tcx.error()).has_error(&tcx));
    let plain = nested(tcx.int(IntTy::I8));
    assert!(!plain.has_params(&tcx) && !plain.has_infer(&tcx) && !plain.has_error(&tcx));
    let region = tcx.intern(TyKind::Ref(Region::Param(0), Mutability::Not, tcx.bool()));
    assert!(tcx.flags(region).intersects(crate::TyFlags::RE_PARAM));
}

#[test]
fn a_memo_is_computed_once() {
    let (package, _) = pkg_with(&[]);
    let tcx = TyCtxt::new(&package);
    let ty = tcx.intern(TyKind::Tuple(vec![tcx.bool()]));
    let mut calls = 0;
    for _ in 0..3 {
        assert!(tcx.memo(ty, crate::Memo::IsCopy, || {
            calls += 1;
            true
        }));
    }
    assert_eq!(calls, 1);
}

/// A detached store with a few types past the primitives, and those types.
fn base_store(package: &Package, id: DefId) -> (crate::TyStore, Vec<(TyKind, Ty)>) {
    let tcx = TyCtxt::new(package);
    let kinds = [
        TyKind::Adt(id, Substs::empty()),
        TyKind::Tuple(vec![tcx.bool(), tcx.int(IntTy::I32)]),
        TyKind::Slice(tcx.str()),
    ];
    let known = kinds
        .into_iter()
        .map(|kind| (kind.clone(), tcx.intern(kind)))
        .collect();
    (tcx.detach(), known)
}

#[test]
fn a_fork_keeps_base_types_and_numbers_new_ones_after_them() {
    let (package, ids) = pkg_with(&["Vec"]);
    let (base, known) = base_store(&package, ids[0]);
    let tcx = base.fork().attach(&package);
    assert_eq!(tcx.count(), base.count());
    for (kind, ty) in &known {
        assert_eq!(tcx.intern(kind.clone()), *ty);
        assert_eq!(tcx.kind_ref(*ty), kind);
    }
    let new = tcx.intern(TyKind::Slice(tcx.intern(TyKind::Char)));
    assert!(new.index() >= base.count());
    assert_eq!(base.count(), TyCtxt::new(&package).count() + known.len());
}

#[test]
fn forks_of_one_base_do_not_share_memos_or_types() {
    let (package, ids) = pkg_with(&["Vec"]);
    let (base, known) = base_store(&package, ids[0]);
    let ty = known[0].1;
    let first = base.fork().attach(&package);
    assert!(first.memo(ty, crate::Memo::IsCopy, || true));
    let only_first = first.intern(TyKind::Slice(first.intern(TyKind::Char)));
    let second = base.fork().attach(&package);
    assert!(!second.memo(ty, crate::Memo::IsCopy, || false));
    assert!(first.memo(ty, crate::Memo::IsCopy, || false));
    assert_eq!(second.count(), base.count());
    // Each session numbers its own new types from the base's count.
    let only_second = second.intern(TyKind::Slice(second.unit()));
    assert_eq!(only_first.index(), only_second.index());
    assert_eq!(*second.kind_ref(only_second), TyKind::Slice(second.unit()));
}

#[test]
fn sessions_on_one_shared_base_run_together() {
    let (package, ids) = pkg_with(&["Vec"]);
    let (base, known) = base_store(&package, ids[0]);
    let base = std::sync::Arc::new(base);
    std::thread::scope(|scope| {
        for worker in 0..4u64 {
            let (base, known, package) = (base.clone(), &known, &package);
            scope.spawn(move || {
                let tcx = base.fork().attach(package);
                for (kind, ty) in known {
                    assert_eq!(tcx.intern(kind.clone()), *ty);
                    let odd = worker % 2 == 1;
                    assert_eq!(tcx.memo(*ty, crate::Memo::IsCopy, || odd), odd);
                }
                for len in 0..200 {
                    let ty = tcx.array(tcx.bool(), worker * 1000 + len);
                    assert!(ty.index() >= base.count());
                }
            });
        }
    });
    let count = base.count();
    assert_eq!(base.fork().attach(&package).count(), count);
}
