//! Whether a `json!` leaf may move its local (`into_json`) instead of
//! copying it (`to_json`).

use std::collections::HashSet;

use shiba_ast::{Mutability, NodeId};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, ExprKind, HirExpr, HirPat, HirStmt, LocalId, Package, PatKind, Res, StmtKind,
};

/// Whether `local` may move at the `json!` leaf `leaf`: bound in `body` in the
/// same loop iteration and closure as `leaf`, unused after it, and before it
/// only assigned or the receiver of a method call whose value is dropped
/// and whose arguments neither read it, pass a `&mut`, nor `may_keep` a
/// borrow of it, outside any closure that would capture it.
pub(crate) fn local_moves(
    pkg: &Package,
    body: &Body,
    leaf: NodeId,
    local: LocalId,
    may_keep: &dyn Fn(&HirExpr) -> bool,
) -> bool {
    let mut moves = Moves {
        pkg,
        may_keep,
        local,
        leaf,
        loops: Vec::new(),
        closures: 0,
        bound: None,
        bound_closures: 0,
        dropped: HashSet::new(),
        state: State::Before,
    };
    for (_, pat) in &body.params {
        moves.walk_pat(pat);
    }
    moves.walk_expr(&body.value);
    moves.state == State::After
}

#[derive(PartialEq)]
enum State {
    Before,
    After,
    No,
}

struct Moves<'hir> {
    pkg: &'hir Package,
    /// Whether an argument's type could store a borrow of the receiver.
    may_keep: &'hir dyn Fn(&HirExpr) -> bool,
    local: LocalId,
    leaf: NodeId,
    /// The loops and closures around the walk.
    loops: Vec<NodeId>,
    /// The closures among `loops`.
    closures: usize,
    /// `loops` where `local` was bound.
    bound: Option<Vec<NodeId>>,
    /// `closures` where `local` was bound.
    bound_closures: usize,
    /// Expressions whose value is dropped.
    dropped: HashSet<NodeId>,
    state: State,
}

impl Moves<'_> {
    fn is_local(&self, expr: &HirExpr) -> bool {
        matches!(expr.kind, ExprKind::Res(Res::Local(id), _) if id == self.local)
    }

    /// Whether a use before the leaf runs there, not in a closure called later.
    fn here(&self) -> bool {
        self.state == State::Before && self.closures == self.bound_closures
    }

    fn drop_tail(&mut self, tail: Option<&HirExpr>) {
        if let Some(tail) = tail {
            self.dropped.insert(tail.id);
        }
    }
}

impl<'hir> Visitor<'hir> for Moves<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_stmt(&mut self, stmt: &'hir HirStmt) {
        if let StmtKind::Expr(expr) = &stmt.kind {
            self.dropped.insert(expr.id);
        }
        walk_stmt_default(self, stmt);
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        if matches!(pat.kind, PatKind::Bind(_, _, id, _) if id == self.local) {
            self.bound = Some(self.loops.clone());
            self.bound_closures = self.closures;
        }
        walk::pat(self, pat);
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if self.state == State::No {
            return;
        }
        if expr.id == self.leaf {
            self.state = if self.bound.as_ref() == Some(&self.loops) {
                State::After
            } else {
                State::No
            };
            return;
        }
        let dropped = self.dropped.contains(&expr.id);
        let before = self.here();
        match &expr.kind {
            ExprKind::Res(Res::Local(id), _) if *id == self.local => self.state = State::No,
            ExprKind::Loop(..)
            | ExprKind::While(..)
            | ExprKind::WhileChain(..)
            | ExprKind::For(..)
            | ExprKind::Closure(..) => {
                let closure = matches!(expr.kind, ExprKind::Closure(..));
                self.closures += usize::from(closure);
                self.loops.push(expr.id);
                walk::expr(self, expr);
                self.loops.pop();
                self.closures -= usize::from(closure);
            }
            ExprKind::Assign(_, target, value) if before && self.is_local(target) => {
                self.walk_expr(value);
            }
            ExprKind::MethodCall(receiver, _, _, args)
                if before && dropped && self.is_local(receiver) =>
            {
                if args.iter().any(|arg| {
                    matches!(arg.kind, ExprKind::Ref(Mutability::Mut, _)) || (self.may_keep)(arg)
                }) {
                    self.state = State::No;
                }
                for arg in args {
                    self.walk_expr(arg);
                }
            }
            _ => {
                if dropped {
                    match &expr.kind {
                        ExprKind::Block(block) | ExprKind::Unsafe(block) => {
                            self.drop_tail(block.tail.as_deref());
                        }
                        ExprKind::If(_, then, other) => {
                            self.drop_tail(then.tail.as_deref());
                            self.drop_tail(other.as_deref());
                        }
                        ExprKind::Match(_, arms) => {
                            for arm in arms {
                                self.drop_tail(arm.body.tail.as_deref());
                            }
                        }
                        _ => {}
                    }
                }
                walk::expr(self, expr);
            }
        }
    }
}

fn walk_stmt_default<'hir>(visitor: &mut Moves<'hir>, stmt: &'hir HirStmt) {
    match &stmt.kind {
        StmtKind::Let(pat, _, value) => {
            visitor.walk_pat(pat);
            if let Some(value) = value {
                visitor.walk_expr(value);
            }
        }
        StmtKind::Expr(expr) => visitor.walk_expr(expr),
        StmtKind::Item(_) => {}
    }
}
