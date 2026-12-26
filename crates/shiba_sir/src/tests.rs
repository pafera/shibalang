//! Printer, CFG and place-type tests over hand-built bodies.

use shiba_ast::{Mutability, NodeId, Symbol, Vis};
use shiba_hir::{
    DefData, DefId, DefKind, EnumDef, FieldDef, Generics, HirType, ItemKind, Package, PkgId,
    PrimTy, Res, StructDef, StructKind, TypeKind, VariantDef, VariantKind,
};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{FloatTy, IntTy, Region, Substs, Ty, TyKind};

use crate::{
    AggKind, BasicBlock, BinOp, BlockId, Body, CastKind, Const, ConstKind, DropGuard, Local,
    LocalDecl, Operand, Place, Rvalue, Stmt, Terminator, UnOp,
};

// ---- a package to take types and names from -------------------------------

fn fixture() -> (Package, DefId, DefId, DefId) {
    let mut pkg = Package::new(PkgId(0));

    let point = pkg.alloc(def(DefKind::Struct, "Point", None));
    let x = pkg.alloc(def(DefKind::Field, "x", Some(point)));
    let y = pkg.alloc(def(DefKind::Field, "y", Some(point)));
    pkg.set_item(
        point,
        ItemKind::Struct(StructDef {
            generics: Generics::empty(Span::DUMMY),
            kind: StructKind::Named,
            fields: vec![field(x, "x"), field(y, "y")],
            where_: Vec::new(),
        }),
    );

    let shape = pkg.alloc(def(DefKind::Enum, "Shape", None));
    let empty = pkg.alloc(def(DefKind::Variant, "Empty", Some(shape)));
    let circle = pkg.alloc(def(DefKind::Variant, "Circle", Some(shape)));
    let radius = pkg.alloc(def(DefKind::Field, "0", Some(circle)));
    pkg.set_item(
        shape,
        ItemKind::Enum(EnumDef {
            generics: Generics::empty(Span::DUMMY),
            variants: vec![
                VariantDef {
                    def_id: empty,
                    name: Symbol::intern("Empty"),
                    kind: VariantKind::Unit,
                    fields: Vec::new(),
                    discr: None,
                },
                VariantDef {
                    def_id: circle,
                    name: Symbol::intern("Circle"),
                    kind: VariantKind::Tuple,
                    fields: vec![field(radius, "0")],
                    discr: None,
                },
            ],
            where_: Vec::new(),
        }),
    );

    let foo = pkg.alloc(def(DefKind::Fn, "foo", None));
    (pkg, point, shape, foo)
}

fn def(kind: DefKind, name: &str, parent: Option<DefId>) -> DefData {
    DefData {
        kind,
        name: Symbol::intern(name),
        parent,
        vis: Vis::Public,
        span: Span::DUMMY,
        attrs: Vec::new(),
    }
}

fn field(def_id: DefId, name: &str) -> FieldDef {
    FieldDef {
        def_id,
        name: Symbol::intern(name),
        ty: i32_ty(),
        vis: Vis::Public,
    }
}

/// A type to give a local the CFG tests never read.
fn unit_ty(pkg: &Package) -> Ty {
    shiba_types::TyCtxt::new(pkg).unit()
}

fn i32_ty() -> HirType {
    HirType {
        id: NodeId(0),
        span: Span::DUMMY,
        kind: TypeKind::Res(Res::Prim(PrimTy::Int(shiba_hir::IntTy::I32)), Vec::new()),
    }
}

// ---- building bodies by hand ----------------------------------------------

fn decl(ty: Ty, mutable: bool) -> LocalDecl {
    LocalDecl {
        ty,
        mutable,
        name: None,
        span: Span::DUMMY,
    }
}

fn block(stmts: Vec<Stmt>, term: Terminator) -> BasicBlock {
    BasicBlock {
        stmts,
        spans: Vec::new(),
        term,
        term_span: Span::DUMMY,
        index_call: false,
    }
}

fn assign(place: Place, rvalue: Rvalue) -> Stmt {
    Stmt::Assign(place, rvalue)
}

fn moved(place: Place) -> Operand {
    Operand::Move(place)
}

fn copied(place: Place) -> Operand {
    Operand::Copy(place)
}

fn int(ty: Ty, value: u128) -> Operand {
    Operand::Const(Const::int(ty, value))
}

fn boolean(ty: Ty, value: bool) -> Operand {
    Operand::Const(Const::bool(ty, value))
}

/// A body exercising every rvalue and terminator the printer renders.
fn sample(ctxt: &GlobalCtxt<'_>, point: DefId, shape: DefId, foo: DefId) -> Body {
    let tcx = ctxt.tcx();
    let int_ty = tcx.int(IntTy::I32);
    let bool_ty = tcx.bool();
    let uint_ty = tcx.uint(shiba_types::UintTy::U64);
    let usize_ty = tcx.uint(shiba_types::UintTy::Usize);
    let point_ty = tcx.intern(TyKind::Adt(point, Substs::empty()));
    let shape_ty = tcx.intern(TyKind::Adt(shape, Substs::empty()));
    let ref_ty = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, int_ty));
    let ptr_ty = tcx.intern(TyKind::Ptr(Mutability::Not, int_ty));
    let array_ty = tcx.array(int_ty, 3);
    let pair_ty = tcx.intern(TyKind::Tuple(vec![int_ty, bool_ty]));
    let float_ty = tcx.float(FloatTy::F64);
    let char_ty = tcx.intern(TyKind::Char);
    let str_ty = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, tcx.str()));

    let locals = vec![
        decl(int_ty, true),
        decl(bool_ty, true),
        decl(int_ty, true),
        decl(pair_ty, true),
        decl(point_ty, false),
        decl(ref_ty, false),
        decl(array_ty, false),
        decl(shape_ty, false),
        decl(uint_ty, true),
        decl(usize_ty, true),
        decl(ptr_ty, false),
        decl(float_ty, false),
        decl(char_ty, false),
        decl(str_ty, false),
        decl(tcx.unit(), false),
    ];

    let foo_ty = tcx.intern(TyKind::FnDef(foo, Substs::empty()));
    let foo = Operand::Const(Const {
        ty: foo_ty,
        kind: ConstKind::FnItem(foo, Substs::empty()),
        written: None,
    });

    let blocks = vec![
        block(
            vec![
                Stmt::StorageLive(Local(1)),
                assign(Place::new(Local(1)), Rvalue::Use(boolean(bool_ty, true))),
                Stmt::StorageLive(Local(4)),
                assign(
                    Place::new(Local(4)),
                    Rvalue::Aggregate(
                        AggKind::Adt(point, 0, Substs::empty()),
                        vec![int(int_ty, 1), int(int_ty, 2)],
                    ),
                ),
                assign(
                    Place::new(Local(2)),
                    Rvalue::Use(moved(Place::new(Local(4)).field(0))),
                ),
                Stmt::StorageLive(Local(3)),
                assign(
                    Place::new(Local(3)),
                    Rvalue::CheckedBinOp(BinOp::Add, moved(Place::new(Local(2))), int(int_ty, 3)),
                ),
            ],
            Terminator::Assert {
                cond: moved(Place::new(Local(3)).field(1)),
                expected: false,
                code: "P0002",
                index: None,
                next: BlockId(1),
            },
        ),
        block(
            vec![
                assign(
                    Place::new(Local(5)),
                    Rvalue::Ref(Mutability::Not, Place::new(Local(2))),
                ),
                assign(
                    Place::new(Local(6)),
                    Rvalue::Aggregate(
                        AggKind::Array,
                        vec![int(int_ty, 4), int(int_ty, 5), int(int_ty, 6)],
                    ),
                ),
                Stmt::StorageLive(Local(7)),
                assign(
                    Place::new(Local(7)),
                    Rvalue::Aggregate(
                        AggKind::Adt(shape, 1, Substs::empty()),
                        vec![int(int_ty, 7)],
                    ),
                ),
                assign(
                    Place::new(Local(8)),
                    Rvalue::Cast(CastKind::IntToInt, moved(Place::new(Local(2))), uint_ty),
                ),
                assign(Place::new(Local(9)), Rvalue::Len(Place::new(Local(6)))),
                assign(
                    Place::new(Local(11)),
                    Rvalue::Use(Operand::Const(Const {
                        ty: float_ty,
                        kind: ConstKind::Float(1.5f64.to_bits()),
                        written: None,
                    })),
                ),
                assign(
                    Place::new(Local(12)),
                    Rvalue::Use(Operand::Const(Const {
                        ty: char_ty,
                        kind: ConstKind::Char('x'),
                        written: None,
                    })),
                ),
                assign(
                    Place::new(Local(13)),
                    Rvalue::Use(Operand::Const(Const {
                        ty: str_ty,
                        kind: ConstKind::Str(Symbol::intern("hi")),
                        written: None,
                    })),
                ),
                assign(
                    Place::new(Local(14)),
                    Rvalue::Use(Operand::Const(Const::unit(tcx.unit()))),
                ),
            ],
            Terminator::SwitchInt(
                moved(Place::new(Local(1))),
                vec![(0, BlockId(2))],
                BlockId(3),
            ),
        ),
        block(
            Vec::new(),
            Terminator::Call {
                func: foo,
                args: vec![moved(Place::new(Local(5)))],
                dest: Place::new(Local(0)),
                next: BlockId(4),
            },
        ),
        block(
            vec![
                assign(
                    Place::new(Local(1)),
                    Rvalue::UnOp(UnOp::Not, moved(Place::new(Local(1)))),
                ),
                assign(
                    Place::new(Local(10)),
                    Rvalue::AddrOf(Mutability::Not, Place::new(Local(2))),
                ),
                assign(
                    Place::new(Local(9)),
                    Rvalue::Discriminant(Place::new(Local(7))),
                ),
                assign(
                    Place::new(Local(2)),
                    Rvalue::BinOp(BinOp::Mul, int(int_ty, 2), int(int_ty, 3)),
                ),
                Stmt::StorageDead(Local(4)),
            ],
            Terminator::Drop {
                place: Place::new(Local(7)),
                guard: DropGuard::Always,
                next: BlockId(4),
            },
        ),
        block(
            vec![
                Stmt::StorageDead(Local(3)),
                assign(
                    Place::new(Local(0)),
                    Rvalue::Use(copied(Place::new(Local(3)).field(0))),
                ),
                Stmt::Nop,
            ],
            Terminator::Return,
        ),
        block(Vec::new(), Terminator::Unreachable),
    ];

    Body {
        locals,
        blocks,
        arg_count: 0,
        span: Span::DUMMY,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        user_fns: Box::default(),
        deaths: Box::default(),
    }
}

// ---- tests ----------------------------------------------------------------

#[test]
fn printer() {
    let (pkg, point, shape, foo) = fixture();
    let (ctxt, sink) = GlobalCtxt::build(&pkg);
    assert!(sink.is_empty(), "{} diagnostics", sink.len());
    let body = sample(&ctxt, point, shape, foo);
    insta::assert_snapshot!(body.display(&ctxt).to_string());
}

#[test]
fn display_without_a_context_prints_placeholder_types() {
    let (pkg, ..) = fixture();
    let body = Body {
        locals: vec![decl(unit_ty(&pkg), false)],
        blocks: vec![block(Vec::new(), Terminator::Return)],
        arg_count: 0,
        span: Span::DUMMY,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        user_fns: Box::default(),
        deaths: Box::default(),
    };
    let text = body.to_string();
    assert!(text.contains("let _0: {ty};"), "{text}");
    assert!(text.contains("return;"), "{text}");
}

#[test]
fn successors_lists_targets_then_the_default() {
    let (pkg, ..) = fixture();
    let body = diamond_body(unit_ty(&pkg));
    assert_eq!(
        body.successors(BlockId(0)).collect::<Vec<_>>(),
        vec![BlockId(1), BlockId(2)]
    );
    assert_eq!(
        body.successors(BlockId(1)).collect::<Vec<_>>(),
        vec![BlockId(3)]
    );
    assert!(body.successors(BlockId(3)).next().is_none());
}

#[test]
fn predecessors_are_ascending_and_unique() {
    let (pkg, ..) = fixture();
    let body = diamond_body(unit_ty(&pkg));
    let predecessors = body.predecessors();
    assert!(predecessors[0].is_empty());
    assert_eq!(predecessors[1], vec![BlockId(0)]);
    assert_eq!(predecessors[2], vec![BlockId(0)]);
    assert_eq!(predecessors[3], vec![BlockId(1), BlockId(2)]);
}

#[test]
fn reverse_postorder_starts_at_the_entry_and_skips_dead_blocks() {
    let (pkg, ..) = fixture();
    let body = diamond_body(unit_ty(&pkg));
    assert_eq!(
        body.reverse_postorder(),
        vec![BlockId(0), BlockId(1), BlockId(2), BlockId(3)]
    );
}

#[test]
fn reverse_postorder_of_a_loop_visits_each_block_once() {
    let (pkg, ..) = fixture();
    let ty = unit_ty(&pkg);
    let body = Body {
        locals: vec![decl(ty, false)],
        blocks: vec![
            block(Vec::new(), Terminator::Goto(BlockId(1))),
            block(
                Vec::new(),
                Terminator::SwitchInt(
                    Operand::Const(Const::bool(ty, true)),
                    vec![(1, BlockId(1))],
                    BlockId(2),
                ),
            ),
            block(Vec::new(), Terminator::Return),
        ],
        arg_count: 0,
        span: Span::DUMMY,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        user_fns: Box::default(),
        deaths: Box::default(),
    };
    assert_eq!(
        body.reverse_postorder(),
        vec![BlockId(0), BlockId(1), BlockId(2)]
    );
}

#[test]
fn place_ty_reads_fields_derefs_and_elements() {
    let (pkg, point, shape, _) = fixture();
    let (ctxt, _) = GlobalCtxt::build(&pkg);
    let tcx = ctxt.tcx();
    let int_ty = tcx.int(IntTy::I32);
    let point_ty = tcx.intern(TyKind::Adt(point, Substs::empty()));
    let shape_ty = tcx.intern(TyKind::Adt(shape, Substs::empty()));
    let body = Body {
        locals: vec![
            decl(int_ty, false),
            decl(point_ty, false),
            decl(shape_ty, false),
            decl(
                tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, int_ty)),
                false,
            ),
            decl(tcx.array(int_ty, 2), false),
        ],
        blocks: Vec::new(),
        arg_count: 0,
        span: Span::DUMMY,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        user_fns: Box::default(),
        deaths: Box::default(),
    };

    assert_eq!(Place::new(Local(1)).ty(&body, &ctxt), point_ty);
    assert_eq!(Place::new(Local(1)).field(1).ty(&body, &ctxt), int_ty);
    assert_eq!(
        Place::new(Local(2)).downcast(1).field(0).ty(&body, &ctxt),
        int_ty
    );
    assert_eq!(Place::new(Local(3)).deref().ty(&body, &ctxt), int_ty);
    assert_eq!(
        Place::new(Local(4)).index(Local(0)).ty(&body, &ctxt),
        int_ty
    );
    assert_eq!(Place::new(Local(4)).const_index(1).ty(&body, &ctxt), int_ty);

    // A projection the type does not have is an error type, not a panic.
    assert_eq!(
        Place::new(Local(2)).downcast(0).field(0).ty(&body, &ctxt),
        tcx.error()
    );
    assert_eq!(Place::new(Local(0)).field(0).ty(&body, &ctxt), tcx.error());
    assert_eq!(Place::new(Local(0)).deref().ty(&body, &ctxt), tcx.error());
}

fn diamond_body(ty: Ty) -> Body {
    Body {
        locals: vec![decl(ty, false)],
        blocks: vec![
            block(
                Vec::new(),
                Terminator::SwitchInt(
                    Operand::Const(Const::bool(ty, true)),
                    vec![(0, BlockId(1))],
                    BlockId(2),
                ),
            ),
            block(Vec::new(), Terminator::Goto(BlockId(3))),
            block(Vec::new(), Terminator::Goto(BlockId(3))),
            block(Vec::new(), Terminator::Return),
        ],
        arg_count: 0,
        span: Span::DUMMY,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        user_fns: Box::default(),
        deaths: Box::default(),
    }
}
