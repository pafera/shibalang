use crate::visit::{walk, Visitor};
use crate::*;
use shiba_ast::{ByRef, Lit, Mutability, NodeId, Symbol, Vis};
use shiba_span::Span;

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

fn lit_expr(value: u128) -> HirExpr {
    HirExpr {
        id: NodeId(0),
        span: Span::DUMMY,
        kind: ExprKind::Lit(Lit::Int {
            value,
            suffix: None,
        }),
    }
}

fn unit_ty() -> HirType {
    HirType {
        id: NodeId(0),
        span: Span::DUMMY,
        kind: TypeKind::Tuple(Vec::new()),
    }
}

fn empty_body(value: HirExpr) -> Body {
    Body {
        params: Vec::new(),
        value,
        locals: Vec::new(),
        scoped: Vec::new(),
    }
}

#[test]
fn two_defs() {
    let mut package = Package::new(PkgId(0));
    let module = package.alloc(def(DefKind::Mod, "root", None));
    let main = package.alloc(def(DefKind::Fn, "main", Some(module)));

    assert_eq!(package.def(module).kind, DefKind::Mod);
    assert_eq!(package.def(main).name.as_str(), "main");
    assert_eq!(package.def(main).parent, Some(module));
    assert_eq!(package.children(module), &[main]);
    assert_eq!(package.iter_defs().count(), 2);
    assert!(!package.def(module).is_anonymous());
}

#[test]
fn holes_are_skipped() {
    let mut package = Package::new(PkgId(0));
    let root = package.alloc(def(DefKind::Mod, "root", None));
    let holes = package.reserve(2);
    let after = package.alloc(def(DefKind::Fn, "after", Some(root)));

    assert_eq!(holes, 1..3);
    assert_eq!(package.len(), 4);
    assert_eq!(after.index, 3);
    let hole = DefId::new(PkgId(0), 1);
    assert!(package.is_hole(hole) && !package.contains(hole));
    assert!(package.contains(after) && !package.is_hole(after));
    let ids: Vec<DefId> = package.iter_defs().map(|(id, _)| id).collect();
    assert_eq!(ids, [root, after]);
    assert_eq!(package.defs().count(), 2);
    let hashes = def_path_hashes(&package);
    assert_eq!(hashes[1], DefPathHash::default());
    assert_ne!(hashes[3], DefPathHash::default());
}

#[test]
fn iter_defs_in_skips_holes() {
    let mut package = Package::new(PkgId(0));
    let root = package.alloc(def(DefKind::Mod, "root", None));
    let holes = package.reserve(200);
    package.seek(holes);
    let mut filled = vec![root.index];
    for at in 1..=200 {
        let data = def(DefKind::Fn, "f", Some(root));
        if at % 7 == 0 || (60..70).contains(&at) {
            filled.push(package.alloc(data).index);
        } else {
            package.seek(at + 1..201);
        }
    }
    package.unseek();
    let ids = |range: std::ops::Range<u32>| -> Vec<u32> {
        package
            .iter_defs_in(range)
            .map(|(id, _)| id.index)
            .collect()
    };
    assert_eq!(ids(0..201), filled);
    for (start, end) in [(0, 0), (63, 65), (64, 128), (5, 140), (128, 500), (70, 63)] {
        let want: Vec<u32> = (filled.iter().copied())
            .filter(|&at| start <= at && at < end)
            .collect();
        assert_eq!(ids(start..end), want, "{start}..{end}");
    }
}

#[test]
fn seeking_fills_holes_in_order_and_links_children() {
    let mut package = Package::new(PkgId(0));
    let root = package.alloc(def(DefKind::Mod, "root", None));
    let holes = package.reserve(3);
    let last = package.alloc(def(DefKind::Fn, "last", Some(root)));
    package.seek(holes.start + 1..holes.end);
    let a = package.alloc(def(DefKind::Fn, "a", Some(root)));
    let b = package.alloc(def(DefKind::Fn, "b", Some(root)));
    package.unseek();

    assert_eq!((a.index, b.index), (2, 3));
    assert!(!package.overflowed());
    assert!(package.is_hole(DefId::new(PkgId(0), 1)));
    assert_eq!(package.children(root), &[last, a, b]);
    let names: Vec<&str> = package.defs().map(|data| data.name.as_str()).collect();
    assert_eq!(names, ["root", "a", "b", "last"]);
}

#[test]
fn seeking_past_the_holes_appends_and_flags_overflow() {
    let mut package = Package::new(PkgId(0));
    let root = package.alloc(def(DefKind::Mod, "root", None));
    let holes = package.reserve(1);
    package.seek(holes);
    let a = package.alloc(def(DefKind::Fn, "a", Some(root)));
    assert!(!package.overflowed());
    let b = package.alloc(def(DefKind::Fn, "b", Some(root)));
    package.unseek();

    assert_eq!((a.index, b.index), (1, 2));
    assert!(package.overflowed());
    assert_eq!(package.children(root), &[a, b]);
}

#[test]
fn children_follow_declaration_order() {
    let mut package = Package::new(PkgId(0));
    let module = package.alloc(def(DefKind::Mod, "root", None));
    let point = package.alloc(def(DefKind::Struct, "Point", Some(module)));
    let x = package.alloc(def(DefKind::Field, "x", Some(point)));
    let y = package.alloc(def(DefKind::Field, "y", Some(point)));

    assert_eq!(package.children(point), &[x, y]);
    assert_eq!(package.def(x).parent, Some(point));
    assert!(package.children(x).is_empty());
}

#[test]
fn namespaces_are_separate() {
    assert!(DefKind::Struct.in_type_ns());
    assert!(!DefKind::Struct.in_value_ns());
    assert!(DefKind::Fn.in_value_ns());
    assert!(!DefKind::Fn.in_type_ns());
    assert!(DefKind::Variant.in_type_ns() && DefKind::Variant.in_value_ns());
    assert!(!DefKind::Impl.in_type_ns() && !DefKind::Impl.in_value_ns());
    assert_eq!(DefKind::AssocFn.describe(), "method");

    let mut package = Package::new(PkgId(0));
    let module = package.alloc(def(DefKind::Mod, "root", None));
    let size = package.alloc(def(DefKind::TypeAlias, "size", Some(module)));
    assert_eq!(
        package.child_named(module, Symbol::intern("size"), true),
        Some(size)
    );
    assert_eq!(
        package.child_named(module, Symbol::intern("size"), false),
        None
    );
}

#[test]
fn body_locals_are_addressable() {
    let mut package = Package::new(PkgId(0));
    let main = package.alloc(def(DefKind::Fn, "main", None));
    package.set_body(
        main,
        Body {
            params: vec![(
                LocalId(0),
                HirPat {
                    id: NodeId(1),
                    span: Span::DUMMY,
                    kind: PatKind::Bind(ByRef::No, Mutability::Not, LocalId(0), None),
                },
            )],
            value: lit_expr(1),
            locals: vec![
                LocalData {
                    name: Some(Symbol::intern("x")),
                    mutable: false,
                    span: Span::DUMMY,
                },
                LocalData {
                    name: None,
                    mutable: false,
                    span: Span::DUMMY,
                },
            ],
            scoped: Vec::new(),
        },
    );

    let body = package.body(main);
    assert_eq!(body.local(LocalId(1)).name, None);
    assert_eq!(body.local_named(Symbol::intern("x")), Some(LocalId(0)));
    assert_eq!(body.local_named(Symbol::intern("y")), None);
}

#[test]
fn primitives_round_trip() {
    for name in [
        "isize", "i8", "i16", "i32", "i64", "i128", "usize", "u8", "u16", "u32", "u64", "u128",
        "f32", "f64", "bool", "char", "str",
    ] {
        let prim = PrimTy::from_name(name).expect("a primitive");
        assert_eq!(prim.name(), name);
    }
    assert_eq!(PrimTy::from_name("String"), None);
    assert_eq!(PrimTy::from_name("i256"), None);
}

#[test]
fn visitor_reaches_nested_expressions() {
    struct Counter {
        binaries: usize,
    }

    impl Visitor<'_> for Counter {
        fn walk_expr(&mut self, expr: &HirExpr) {
            if matches!(expr.kind, ExprKind::Binary(..)) {
                self.binaries += 1;
            }
            // The free function descends without dispatching back to this
            // override.
            walk::expr(self, expr);
        }
    }

    let sum = HirExpr {
        id: NodeId(2),
        span: Span::DUMMY,
        kind: ExprKind::Binary(
            shiba_ast::BinOp::Add,
            Box::new(lit_expr(1)),
            Box::new(lit_expr(2)),
        ),
    };
    let block = HirBlock {
        id: NodeId(3),
        span: Span::DUMMY,
        stmts: vec![HirStmt {
            id: NodeId(4),
            span: Span::DUMMY,
            assign_desugar: false,
            kind: StmtKind::Let(
                HirPat {
                    id: NodeId(5),
                    span: Span::DUMMY,
                    kind: PatKind::Wild,
                },
                None,
                Some(lit_expr(0)),
            ),
        }],
        tail: Some(Box::new(sum)),
        continues: false,
    };
    let value = HirExpr {
        id: NodeId(6),
        span: Span::DUMMY,
        kind: ExprKind::Block(block),
    };

    let mut package = Package::new(PkgId(0));
    let main = package.alloc(def(DefKind::Fn, "main", None));
    package.set_body(main, empty_body(value));
    package.set_item(
        main,
        ItemKind::Fn(FnSig {
            generics: Generics::empty(Span::DUMMY),
            inputs: Vec::new(),
            output: unit_ty(),
            where_: Vec::new(),
            abi: None,
            is_unsafe: false,
            is_const: false,
            has_self: false,
            span: Span::DUMMY,
        }),
    );

    let mut counter = Counter { binaries: 0 };
    counter.walk_package(&package);
    assert_eq!(counter.binaries, 1);
    assert!(package.fn_sig(main).is_some());
    assert!(package.fn_sig(main).unwrap().generics.is_empty());
}

#[test]
fn hir_ids_pair_a_node_with_its_owner() {
    let owner = DefId::new(PkgId(3), 7);
    let node = HirId::new(owner, NodeId(9));
    let binding = HirId::local(owner, LocalId(9));
    assert_eq!(node, binding);
    assert_eq!(node.owner, owner);
    assert_eq!(node.local, 9);
}
