use super::*;
use crate::visit::{MutVisitor, Visitor};
use shiba_span::{FileId, Span};

fn span(lo: u32, hi: u32) -> Span {
    Span::new(FileId(0), lo, hi)
}

fn int(id: NodeId, value: u128) -> Expr {
    Expr {
        id,
        span: span(20, 21),
        kind: ExprKind::Lit(Lit::Int {
            value,
            suffix: None,
        }),
    }
}

/// `fn main(x: i32) -> i32 { let y = 1  x }`
fn sample_file() -> File {
    let mut gen = NodeIdGen::new();
    let i32_ty = Type {
        id: gen.next_id(),
        span: span(10, 13),
        kind: TypeKind::Path(
            Path::new(vec![Ident::new("i32", span(10, 13))], span(10, 13)),
            Vec::new(),
        ),
    };
    let ret = Type {
        id: gen.next_id(),
        span: span(18, 21),
        kind: TypeKind::Path(
            Path::new(vec![Ident::new("i32", span(18, 21))], span(18, 21)),
            Vec::new(),
        ),
    };
    let block = Block {
        id: gen.next_id(),
        span: span(23, 40),
        stmts: vec![Stmt {
            id: gen.next_id(),
            span: span(25, 34),
            attrs: Vec::new(),
            kind: StmtKind::Let(
                Pattern {
                    id: gen.next_id(),
                    span: span(29, 30),
                    kind: PatKind::Bind(
                        ByRef::No,
                        Mutability::Not,
                        Ident::new("y", span(29, 30)),
                        None,
                    ),
                },
                None,
                Some(int(gen.next_id(), 1)),
            ),
        }],
        tail: Some(Box::new(Expr {
            id: gen.next_id(),
            span: span(36, 37),
            kind: ExprKind::Path(
                Path::new(vec![Ident::new("x", span(36, 37))], span(36, 37)),
                None,
            ),
        })),
        lead: TailLead::Free,
    };
    let decl = FnDecl {
        name: Ident::new("main", span(3, 7)),
        generics: Generics::empty(span(7, 7)),
        params: vec![Param::Named(NamedParam {
            name: Ident::new("x", span(8, 9)),
            ty: i32_ty,
            mutable: false,
            span: span(8, 13),
        })],
        ret: Some(ret),
        where_: Vec::new(),
        body: Some(block),
        is_unsafe: false,
        is_const: false,
        abi: None,
        span: span(0, 40),
    };
    File {
        attrs: Vec::new(),
        items: vec![Item {
            id: gen.next_id(),
            span: span(0, 40),
            doc: Some("entry point".to_string()),
            attrs: vec![Attr {
                name: Ident::new("inline", span(0, 0)),
                args: vec![AttrArg {
                    name: Ident::new("always", span(0, 0)),
                    value: Some(Lit::Bool(true)),
                    nested: Vec::new(),
                    span: span(0, 0),
                }],
                span: span(0, 0),
            }],
            vis: Vis::Public,
            kind: ItemKind::Fn(decl),
        }],
        comments: vec![Comment {
            span: span(41, 50),
            text: " trailing".to_string(),
            doc: false,
        }],
        json: Vec::new(),
        cfg_bang: Vec::new(),
        failed_items: Vec::new(),
        test_items: Vec::new(),
    }
}

#[derive(Default)]
struct Counter {
    idents: usize,
    lits: usize,
    lifetimes: usize,
}

impl<'ast> Visitor<'ast> for Counter {
    fn walk_ident(&mut self, _ident: &'ast Ident) {
        self.idents += 1;
    }

    fn walk_lit(&mut self, _lit: &'ast Lit) {
        self.lits += 1;
    }

    fn walk_lifetime(&mut self, _lifetime: &'ast Lifetime) {
        self.lifetimes += 1;
    }
}

#[test]
fn walking_visits_every_node() {
    let file = sample_file();
    let mut counter = Counter::default();
    counter.walk_file(&file);
    // main, x, i32, y, x, i32, plus the attribute name and argument.
    assert_eq!(counter.idents, 8);
    // the `let` value, the attribute argument, and the tail is a path (no lit).
    assert_eq!(counter.lits, 2);
    assert_eq!(counter.lifetimes, 0);
}

struct ZeroLits;

impl<'ast> MutVisitor<'ast> for ZeroLits {
    fn walk_lit(&mut self, lit: &'ast mut Lit) {
        if let Lit::Int { value, .. } = lit {
            *value = 0;
        }
    }
}

#[test]
fn mutable_walking_reaches_every_node() {
    let mut file = sample_file();
    ZeroLits.walk_file(&mut file);
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a function");
    };
    let body = decl.body.as_ref().expect("body");
    let StmtKind::Let(_, _, Some(value)) = &body.stmts[0].kind else {
        panic!("expected a let");
    };
    assert!(matches!(
        value.kind,
        ExprKind::Lit(Lit::Int { value: 0, .. })
    ));
}

#[test]
fn ast_serializes() {
    let file = sample_file();
    let json = serde_json::to_string(&file).expect("serialize");
    assert!(json.contains("\"main\""));
    assert!(json.contains("0:3..7"));
    assert!(json.contains("\"doc\":\"entry point\""));
}

#[test]
fn node_ids_are_unique() {
    let mut gen = NodeIdGen::new();
    let first = gen.next_id();
    let second = gen.next_id();
    assert_ne!(first, second);
    assert_eq!(first, NodeId(0));
}

#[test]
fn path_and_generics_helpers() {
    let path = Path::new(vec![Ident::new("a", span(0, 1))], span(0, 1));
    assert_eq!(path.last().map(|i| i.name.as_str()), Some("a"));
    let generics = Generics {
        params: vec![
            GenericParam::Lifetime(Lifetime {
                name: Symbol::intern("a"),
                span: span(0, 0),
            }),
            GenericParam::Type(Ident::new("T", span(0, 0))),
        ],
        defaults: Vec::new(),
        outlives: Vec::new(),
        span: span(0, 0),
    };
    assert!(!generics.is_empty());
    assert_eq!(generics.types().count(), 1);
    assert!(Generics::empty(span(0, 0)).is_empty());
}
