//! `W0008`: a longer spelling of what `?`, an `Option`/`Result` method, a
//! `for` over a range or a slice, `clone`, `if let`, `while let` or
//! `let … else` already says. Each carries a certain fix, built from
//! spans alone; `shibac fix` skips one whose replaced text holds a comment.

mod json;
mod locks;
mod loops;
mod numbers;
mod strings;

use shiba_ast::{AssignOp, BinOp, ByRef, Lit, Mutability, NodeId, UnOp};
use shiba_diag::{
    bare_mark, codes, comments_mark, lead_mark, receiver_mark, relative_source_marks, source_mark,
    Diagnostic, Fix,
};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, CondPart, DefId, DefKind, ExprKind, HirArm, HirBlock, HirExpr, HirPat, HirStmt, HirType,
    ItemKind, LocalId, Package, PatKind, PrimTy, Res, StmtKind, TypeKind,
};
use shiba_span::Span;
use shiba_types::{IntTy, TraitRef, Ty, TyKind, UintTy};

use super::Checker;

/// Where a lint may apply.
enum Site<'hir> {
    Match(&'hir HirExpr),
    /// A `let` at `at` in `block`, which a counted `while` may follow.
    Let(&'hir HirBlock, usize),
    Loop(&'hir HirExpr),
    /// A closure's body.
    Closure(&'hir HirBlock),
    /// A closure expression.
    Forward(&'hir HirExpr),
    /// A call, a `==`/`!=`, or a `for`.
    Call(&'hir HirExpr),
    /// A method call.
    Method(&'hir HirExpr),
    Compare(&'hir HirExpr),
    /// `+`, `-` or `*` (`json_arith`).
    Arith(&'hir HirExpr),
    /// `<`, `<=`, `>` or `>=`.
    Order(&'hir HirExpr),
    For(&'hir HirExpr),
    /// `place = place op value`.
    Assign(&'hir HirExpr),
    /// `x as T`, whether it is in a closure, and the conditions over it.
    Cast(&'hir HirExpr, bool, Vec<Fact<'hir>>),
    /// `S { … }`, and whether it is in a closure.
    Struct(&'hir HirExpr, bool),
    /// A block a `match` statement may leave, and the `match` it is an
    /// arm of.
    Block(&'hir HirBlock, Option<NodeId>),
    /// A call directly in a `loop`/`while`, and that loop.
    Sleep(&'hir HirExpr, &'hir HirExpr),
    /// A `loop` or `while` (for the byte-step and polling lints).
    Looped(&'hir HirExpr),
}

struct Sites<'hir> {
    pkg: &'hir Package,
    found: Vec<Site<'hir>>,
    closures: u32,
    /// The enclosing loops, `None` for a `for`; cleared in a closure.
    loops: Vec<Option<&'hir HirExpr>>,
    /// The `match` the next block is an arm of.
    arm: Option<NodeId>,
    /// The conditions known at this point.
    facts: Vec<Fact<'hir>>,
    /// `let x = e` bindings.
    lets: Vec<(LocalId, &'hir HirExpr)>,
    /// Locals assigned or `&mut` borrowed.
    assigned: Vec<LocalId>,
    /// The closures around the expression being walked, innermost last.
    enclosing: Vec<&'hir HirExpr>,
    /// Each `match` inside a closure, with the innermost one.
    in_closure: Vec<(NodeId, &'hir HirExpr)>,
}

/// `cond` is `holds` here; with `guard`, once that block is `!`.
#[derive(Clone, Copy)]
struct Fact<'hir> {
    cond: &'hir HirExpr,
    holds: bool,
    guard: Option<&'hir HirBlock>,
}

/// What bounds a cast's operand.
struct Known<'a, 'hir> {
    facts: &'a [Fact<'hir>],
    lets: &'a [(LocalId, &'hir HirExpr)],
    assigned: &'a [LocalId],
}

impl<'hir> Visitor<'hir> for Sites<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    // An item's or a type's initializer is another body, with its own locals.
    fn walk_item(&mut self, _: &'hir ItemKind) {}

    fn walk_type(&mut self, _: &'hir HirType) {}

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Match(..) => {
                self.found.push(Site::Match(expr));
                if let Some(closure) = self.enclosing.last() {
                    self.in_closure.push((expr.id, closure));
                }
            }
            ExprKind::Loop(..) => {
                self.found.push(Site::Loop(expr));
                self.found.push(Site::Looped(expr));
            }
            ExprKind::While(..) => self.found.push(Site::Looped(expr)),
            ExprKind::Closure(_, _, _, def) => {
                self.found.push(Site::Closure(self.pkg.closure_block(*def)));
                self.found.push(Site::Forward(expr));
            }
            ExprKind::Call(..) => {
                self.found.push(Site::Call(expr));
                if let Some(Some(looped)) = self.loops.last() {
                    self.found.push(Site::Sleep(expr, looped));
                }
            }
            ExprKind::MethodCall(..) => self.found.push(Site::Method(expr)),
            ExprKind::Binary(BinOp::Eq | BinOp::Ne, ..) => self.found.push(Site::Compare(expr)),
            ExprKind::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul, ..) => {
                self.found.push(Site::Arith(expr));
            }
            ExprKind::Binary(BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, ..) => {
                self.found.push(Site::Order(expr));
            }
            ExprKind::For(..) => self.found.push(Site::For(expr)),
            ExprKind::Assign(AssignOp::Assign, ..) => self.found.push(Site::Assign(expr)),
            ExprKind::Cast(..) => {
                let facts = self.facts.clone();
                self.found.push(Site::Cast(expr, self.closures > 0, facts));
            }
            ExprKind::StructLit(..) => self.found.push(Site::Struct(expr, self.closures > 0)),
            _ => {}
        }
        if let ExprKind::Assign(_, place, _) | ExprKind::Ref(Mutability::Mut, place) = &expr.kind {
            if let ExprKind::Res(Res::Local(local), _) = place.kind {
                self.assigned.push(local);
            }
        }
        if let ExprKind::If(cond, then, otherwise) = &expr.kind {
            self.walk_expr(cond);
            let len = self.facts.len();
            self.facts.push(Fact {
                cond,
                holds: true,
                guard: None,
            });
            self.walk_block(then);
            self.facts.truncate(len + 1);
            self.facts[len].holds = false;
            if let Some(otherwise) = otherwise {
                self.walk_expr(otherwise);
            }
            self.facts.truncate(len);
            return;
        }
        if let ExprKind::Match(scrutinee, arms) = &expr.kind {
            self.walk_expr(scrutinee);
            for arm in arms {
                self.walk_pat(&arm.pat);
                if let Some(guard) = &arm.guard {
                    self.walk_expr(guard);
                }
                self.arm = Some(expr.id);
                self.walk_block(&arm.body);
            }
            return;
        }
        let closure = matches!(expr.kind, ExprKind::Closure(..));
        self.closures += u32::from(closure);
        if closure {
            self.enclosing.push(expr);
        }
        let outer = closure.then(|| std::mem::take(&mut self.loops));
        let looped = match expr.kind {
            ExprKind::Loop(..) | ExprKind::While(..) | ExprKind::WhileChain(..) => Some(Some(expr)),
            ExprKind::For(..) => Some(None),
            _ => None,
        };
        self.loops.extend(looped);
        // `for i in a..b` bounds `i` as `let i = a..b` would.
        if let ExprKind::For(_, pat, iter, _) = &expr.kind {
            if let (
                PatKind::Bind(ByRef::No, _, local, None),
                ExprKind::Range(Some(_), Some(_), _),
            ) = (&pat.kind, &iter.kind)
            {
                self.lets.push((*local, iter));
            }
        }
        if let ExprKind::While(_, cond, block) = &expr.kind {
            self.walk_expr(cond);
            let len = self.facts.len();
            self.facts.push(Fact {
                cond,
                holds: true,
                guard: None,
            });
            self.walk_block(block);
            self.facts.truncate(len);
        } else {
            walk::expr(self, expr);
        }
        if looped.is_some() {
            self.loops.pop();
        }
        if let Some(outer) = outer {
            self.loops = outer;
        }
        self.closures -= u32::from(closure);
        if closure {
            self.enclosing.pop();
        }
    }

    fn walk_block(&mut self, block: &'hir HirBlock) {
        let arm = self.arm.take();
        self.found.push(Site::Block(block, arm));
        let len = self.facts.len();
        for (at, stmt) in block.stmts.iter().enumerate() {
            if let StmtKind::Let(pat, _, init) = &stmt.kind {
                self.found.push(Site::Let(block, at));
                if let (Some(init), PatKind::Bind(ByRef::No, _, local, None)) = (init, &pat.kind) {
                    self.lets.push((*local, init));
                }
            }
            self.walk_stmt(stmt);
            // After `if c { … }` whose block is `!`, `c` fails.
            if let StmtKind::Expr(HirExpr {
                kind: ExprKind::If(cond, then, None),
                ..
            }) = &stmt.kind
            {
                self.facts.push(Fact {
                    cond,
                    holds: false,
                    guard: Some(then),
                });
            }
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
        self.facts.truncate(len);
    }
}

/// Counts the uses of one local.
struct Uses<'hir> {
    pkg: &'hir Package,
    local: LocalId,
    count: usize,
}

impl<'hir> Visitor<'hir> for Uses<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if is_local(expr, self.local) {
            self.count += 1;
        }
        walk::expr(self, expr);
    }
}

/// The conditions a loop body leaves on: an `if`'s, or the scrutinee of an
/// `if let`/`let … else`, with a branch that `break`s or `return`s.
struct Exits<'hir> {
    pkg: &'hir Package,
    conds: Vec<&'hir HirExpr>,
    /// Loops entered inside the body.
    loops: u32,
}

impl<'hir> Visitor<'hir> for Exits<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        let nested = self.loops > 0;
        match &expr.kind {
            ExprKind::Closure(..) => return,
            ExprKind::If(cond, then, otherwise) => {
                let other = otherwise
                    .as_deref()
                    .is_some_and(|e| leaves_expr(self.pkg, e, nested));
                if leaves_block(self.pkg, then, nested) || other {
                    self.conds.push(cond);
                }
            }
            ExprKind::Match(scrutinee, arms)
                if arms.iter().any(|arm| arm.sugar)
                    && arms
                        .iter()
                        .any(|arm| leaves_block(self.pkg, &arm.body, nested)) =>
            {
                self.conds.push(scrutinee);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                let other = otherwise
                    .as_deref()
                    .is_some_and(|e| leaves_expr(self.pkg, e, nested));
                if leaves_block(self.pkg, then, nested) || other {
                    for part in parts {
                        let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                        self.conds.push(value);
                    }
                }
            }
            _ => {}
        }
        let looped = matches!(
            expr.kind,
            ExprKind::Loop(..) | ExprKind::While(..) | ExprKind::WhileChain(..) | ExprKind::For(..)
        );
        self.loops += u32::from(looped);
        walk::expr(self, expr);
        self.loops -= u32::from(looped);
    }
}

/// Finds a `return`, a labeled `break`, or (unless `nested`) a `break` of
/// the loop it starts in.
struct Exit<'hir> {
    pkg: &'hir Package,
    nested: bool,
    loops: u32,
    found: bool,
}

impl<'hir> Visitor<'hir> for Exit<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Closure(..) => return,
            ExprKind::Return(_) | ExprKind::Break(Some(_), _) => self.found = true,
            ExprKind::Break(None, _) if self.loops == 0 && !self.nested => self.found = true,
            _ => {}
        }
        let looped = matches!(
            expr.kind,
            ExprKind::Loop(..) | ExprKind::While(..) | ExprKind::WhileChain(..) | ExprKind::For(..)
        );
        self.loops += u32::from(looped);
        walk::expr(self, expr);
        self.loops -= u32::from(looped);
    }
}

fn leaves_block(pkg: &Package, block: &HirBlock, nested: bool) -> bool {
    let mut leaves = Exit {
        pkg,
        nested,
        loops: 0,
        found: false,
    };
    leaves.walk_block(block);
    leaves.found
}

fn leaves_expr(pkg: &Package, expr: &HirExpr, nested: bool) -> bool {
    let mut leaves = Exit {
        pkg,
        nested,
        loops: 0,
        found: false,
    };
    leaves.walk_expr(expr);
    leaves.found
}

/// The calls and method calls under an expression.
struct Calls<'hir> {
    pkg: &'hir Package,
    found: Vec<&'hir HirExpr>,
}

impl<'hir> Visitor<'hir> for Calls<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if matches!(expr.kind, ExprKind::Call(..) | ExprKind::MethodCall(..)) {
            self.found.push(expr);
        }
        walk::expr(self, expr);
    }
}

/// The index, assignment and method-call expressions under a loop body.
struct LoopParts<'hir> {
    pkg: &'hir Package,
    indexes: Vec<&'hir HirExpr>,
    steps: Vec<LocalId>,
    methods: Vec<&'hir HirExpr>,
}

impl<'hir> Visitor<'hir> for LoopParts<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Index(..) => self.indexes.push(expr),
            ExprKind::MethodCall(..) => self.methods.push(expr),
            ExprKind::Assign(AssignOp::AddAssign, place, value) => {
                if let (
                    ExprKind::Res(Res::Local(local), _),
                    ExprKind::Lit(Lit::Int { value: 1, .. }),
                ) = (&place.kind, &value.kind)
                {
                    self.steps.push(*local);
                }
            }
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// The values under an expression that may be temporaries.
struct Temps<'hir> {
    pkg: &'hir Package,
    ids: Vec<NodeId>,
    /// The unit structs, constants and ranges among them: no call makes them.
    plain: Vec<NodeId>,
}

impl<'hir> Visitor<'hir> for Temps<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if is_plain(self.pkg, expr) {
            self.plain.push(expr.id);
        } else if !is_place(expr) {
            self.ids.push(expr.id);
        }
        walk::expr(self, expr);
    }
}

/// Whether an expression may do something that shows: it calls a function or writes.
struct Acts<'hir> {
    pkg: &'hir Package,
    found: bool,
    /// The values it makes or names, which may drop in it.
    values: Vec<NodeId>,
}

impl<'hir> Visitor<'hir> for Acts<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        self.found |= match &expr.kind {
            ExprKind::Call(callee, args)
                if matches!(
                    callee.kind,
                    ExprKind::Res(Res::Def(id), _)
                        if matches!(self.pkg.def(id).kind, DefKind::Struct | DefKind::Variant)
                ) =>
            {
                self.values.push(expr.id);
                for arg in args {
                    self.walk_expr(arg);
                }
                return;
            }
            ExprKind::Res(..) => {
                self.values.push(expr.id);
                false
            }
            ExprKind::Return(_)
            | ExprKind::Break(..)
            | ExprKind::Continue(_)
            | ExprKind::Lit(_)
            | ExprKind::Ref(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Tuple(_)
            | ExprKind::Block(..) => false,
            _ => true,
        };
        walk::expr(self, expr);
    }
}

/// Whether `expr` is a unit struct, a constant or a range: a value of its own, whose
/// type says whether its drop shows.
fn is_plain(pkg: &Package, expr: &HirExpr) -> bool {
    match expr.kind {
        ExprKind::Res(Res::Def(id), _) => pkg.def(id).kind != DefKind::Static,
        ExprKind::Range(..) => true,
        _ => false,
    }
}

/// Whether `expr` is a place, or a value that `is_plain`, or one whose drop does nothing.
fn is_place(expr: &HirExpr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Res(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..)
            | ExprKind::Deref(_)
            | ExprKind::Ref(..)
            | ExprKind::Lit(_)
            | ExprKind::Range(..)
    )
}

/// The locals, and the one-name paths to items, an expression uses.
struct Names<'hir> {
    pkg: &'hir Package,
    locals: Vec<LocalId>,
    defs: Vec<(DefId, Span)>,
}

impl<'hir> Visitor<'hir> for Names<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match expr.kind {
            ExprKind::Res(Res::Local(local), _) => self.locals.push(local),
            ExprKind::Res(Res::Def(id), _) => self.defs.push((id, expr.span)),
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// The locals and items `exprs` name.
fn json_names<'hir>(pkg: &'hir Package, exprs: impl Iterator<Item = &'hir HirExpr>) -> Names<'hir> {
    let mut names = Names {
        pkg,
        locals: Vec::new(),
        defs: Vec::new(),
    };
    for expr in exprs {
        names.walk_expr(expr);
    }
    names
}

fn mentions(pkg: &Package, expr: &HirExpr, local: LocalId) -> bool {
    let mut uses = Uses {
        pkg,
        local,
        count: 0,
    };
    uses.walk_expr(expr);
    uses.count > 0
}

fn is_local(expr: &HirExpr, local: LocalId) -> bool {
    matches!(expr.kind, ExprKind::Res(Res::Local(found), _) if found == local)
}

/// A counter step: `i += 1` or `i = i + 1`.
fn steps_by_one(expr: &HirExpr, index: LocalId) -> bool {
    let one = |expr: &HirExpr| matches!(expr.kind, ExprKind::Lit(Lit::Int { value: 1, .. }));
    match &expr.kind {
        ExprKind::Assign(AssignOp::AddAssign, target, by) => is_local(target, index) && one(by),
        ExprKind::Assign(AssignOp::Assign, target, value) => {
            is_local(target, index)
                && matches!(
                    &value.kind,
                    ExprKind::Binary(BinOp::Add, left, right)
                        if is_local(left, index) && one(right)
                )
        }
        _ => false,
    }
}

/// The methods that read their receiver and leave its length alone.
const READS: [&str; 14] = [
    "len",
    "is_empty",
    "get",
    "iter",
    "as_str",
    "as_bytes",
    "as_slice",
    "contains",
    "starts_with",
    "ends_with",
    "clone",
    "first",
    "last",
    "contains_key",
];

/// Whether a `while` body leaves the counter and the bound alone, so that
/// the bound may be read once.
struct LoopScan<'hir> {
    pkg: &'hir Package,
    index: LocalId,
    /// The local or `self` the bound is read from, when it is not a constant.
    root: Option<Res>,
    loops: u32,
    ok: bool,
    /// The steps right before a `continue` of this loop.
    skips: Vec<Span>,
    /// Past the step, where a `continue` is the `for`'s.
    free: bool,
    /// The bases of the elements written under the bound's root; each must
    /// be a `Vec`, a slice or an array, whose length an element leaves alone.
    elements: Vec<&'hir HirExpr>,
}

/// A counted `while` a `for` can be.
struct Counted {
    cond: Span,
    bound: Span,
    /// The bound is literals only.
    literal: bool,
    /// The step and the steps before a `continue`.
    deleted: Vec<Span>,
}

/// The start of a counted loop as `..` takes it.
fn counted_start(init: &HirExpr) -> Option<String> {
    match &init.kind {
        ExprKind::Lit(Lit::Int { value, suffix }) => {
            let suffix = suffix.map_or(String::new(), |suffix| suffix.as_str().to_string());
            Some(format!("{value}{suffix}"))
        }
        ExprKind::Res(..)
        | ExprKind::Field(..)
        | ExprKind::TupleField(..)
        | ExprKind::Index(..)
        | ExprKind::Call(..)
        | ExprKind::MethodCall(..)
        | ExprKind::Binary(..)
        | ExprKind::Unary(..)
        | ExprKind::Cast(..) => Some(source_mark(init.span)),
        _ => None,
    }
}

impl<'hir> LoopScan<'hir> {
    fn is_root(&self, expr: &HirExpr) -> bool {
        self.root
            .is_some_and(|root| matches!(expr.kind, ExprKind::Res(res, _) if res == root))
    }

    /// A place written or borrowed `mut`: not the counter, and under the
    /// bound's root only an element.
    fn written(&mut self, mut expr: &'hir HirExpr, counter: bool) {
        let mut element = None;
        loop {
            match &expr.kind {
                ExprKind::Field(inner, _)
                | ExprKind::TupleField(inner, _)
                | ExprKind::Deref(inner) => expr = inner,
                ExprKind::Index(base, index) => {
                    self.walk_expr(index);
                    element = Some(&**base);
                    expr = base;
                }
                _ if self.is_root(expr) => {
                    match element {
                        Some(base) => self.elements.push(base),
                        None => self.ok = false,
                    }
                    return;
                }
                ExprKind::Res(Res::Local(local), _) if *local == self.index => {
                    self.ok &= !counter;
                    return;
                }
                ExprKind::Res(..) => return,
                // A value made here: what could change, the walk sees.
                _ => {
                    self.walk_expr(expr);
                    return;
                }
            }
        }
    }

    /// A place read: its indexes are walked, and the root it ends at is not
    /// a use that could change the bound.
    fn place(&mut self, mut expr: &'hir HirExpr) {
        loop {
            match &expr.kind {
                ExprKind::Field(inner, _)
                | ExprKind::TupleField(inner, _)
                | ExprKind::Deref(inner) => expr = inner,
                ExprKind::Index(base, index) => {
                    self.walk_expr(index);
                    expr = base;
                }
                _ if self.is_root(expr) => return,
                _ => {
                    self.walk_expr(expr);
                    return;
                }
            }
        }
    }
}

impl<'hir> Visitor<'hir> for LoopScan<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Assign(_, target, value) => {
                self.written(target, true);
                self.walk_expr(value);
            }
            ExprKind::Ref(Mutability::Mut, inner) => self.written(inner, true),
            ExprKind::Continue(_) if self.loops == 0 && !self.free => self.ok = false,
            ExprKind::Loop(..)
            | ExprKind::While(..)
            | ExprKind::WhileChain(..)
            | ExprKind::For(..) => {
                self.loops += 1;
                walk::expr(self, expr);
                self.loops -= 1;
            }
            ExprKind::Index(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Deref(_) => self.place(expr),
            ExprKind::Ref(Mutability::Not, inner) => self.place(inner),
            ExprKind::MethodCall(receiver, name, _, args) => {
                if READS.contains(&name.name.as_str()) {
                    self.place(receiver);
                } else {
                    self.written(receiver, false);
                }
                for arg in args {
                    self.walk_expr(arg);
                }
            }
            _ if self.is_root(expr) => self.ok = false,
            _ => walk::expr(self, expr),
        }
    }

    fn walk_block(&mut self, block: &'hir HirBlock) {
        self.stmts(&block.stmts, block.tail.as_deref());
    }
}

impl<'hir> LoopScan<'hir> {
    /// A step followed by `continue` is what the `for` does: it is skipped.
    fn stmts(&mut self, stmts: &'hir [HirStmt], tail: Option<&'hir HirExpr>) {
        let next_continues = |at: usize| {
            let next = match stmts.get(at + 1) {
                Some(HirStmt {
                    kind: StmtKind::Expr(expr),
                    ..
                }) => Some(expr),
                Some(_) => None,
                None => tail,
            };
            next.is_some_and(|next| matches!(next.kind, ExprKind::Continue(None)))
        };
        // The `continue` after a skipped step.
        let mut stepped = false;
        for (at, stmt) in stmts.iter().enumerate() {
            if std::mem::take(&mut stepped) {
                continue;
            }
            if let StmtKind::Expr(expr) = &stmt.kind {
                if self.loops == 0 && steps_by_one(expr, self.index) && next_continues(at) {
                    self.skips.push(expr.span);
                    stepped = true;
                    continue;
                }
            }
            self.walk_stmt(stmt);
        }
        if let Some(tail) = tail.filter(|_| !stepped) {
            self.walk_expr(tail);
        }
    }
}

/// The one expression a block is: its tail, or its only statement.
fn sole(block: &HirBlock) -> Option<&HirExpr> {
    match (block.stmts.as_slice(), &block.tail) {
        ([], Some(tail)) => match &tail.kind {
            ExprKind::Block(inner) => sole(inner),
            _ => Some(tail),
        },
        ([stmt], None) => match &stmt.kind {
            StmtKind::Expr(expr) => Some(expr),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a postfix operator binds to all of `expr` without parentheses.
fn postfix_safe(expr: &HirExpr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Res(..)
            | ExprKind::Call(..)
            | ExprKind::MethodCall(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..)
            | ExprKind::Try(_)
    )
}

/// A block that does nothing: `{}` or `()`.
fn empty(block: &HirBlock) -> bool {
    block.stmts.is_empty()
        && block.tail.as_ref().is_none_or(|tail| match &tail.kind {
            ExprKind::Tuple(items) => items.is_empty(),
            ExprKind::Block(inner) => empty(inner),
            _ => false,
        })
}

/// An arm body written `P => e`, with no braces of its own.
fn unbraced(block: &HirBlock) -> bool {
    block.stmts.is_empty()
        && block
            .tail
            .as_ref()
            .is_some_and(|tail| tail.span == block.span)
}

/// Whether `expr` may follow `let P =` and be followed by `&&`, a block or
/// `else`.
fn let_scrutinee(expr: &HirExpr) -> bool {
    !matches!(
        expr.kind,
        ExprKind::Binary(BinOp::And | BinOp::Or, ..)
            | ExprKind::Assign(..)
            | ExprKind::Range(..)
            | ExprKind::Block(_)
            | ExprKind::Unsafe(_)
            | ExprKind::If(..)
            | ExprKind::IfChain(..)
            | ExprKind::Match(..)
            | ExprKind::Loop(..)
            | ExprKind::While(..)
            | ExprKind::WhileChain(..)
            | ExprKind::For(..)
            | ExprKind::Closure(..)
            | ExprKind::Return(_)
            | ExprKind::Break(..)
    )
}

/// The bindings of a pattern; `None` when one cannot be renamed in place
/// (it has a sub-pattern, sits in an or-pattern, or is a field's shorthand).
fn bindings<'hir>(pat: &'hir HirPat, out: &mut Vec<&'hir HirPat>) -> Option<()> {
    match &pat.kind {
        PatKind::Bind(_, _, _, None) => out.push(pat),
        PatKind::Bind(_, _, _, Some(_)) => return None,
        PatKind::TupleStruct(_, items) | PatKind::Tuple(items) | PatKind::Slice(items) => {
            for item in items {
                bindings(item, out)?;
            }
        }
        PatKind::Struct(_, fields, _) => {
            for (name, field) in fields {
                let before = out.len();
                bindings(field, out)?;
                if out.len() > before && name.span == field.span {
                    return None;
                }
            }
        }
        PatKind::Ref(_, inner) => bindings(inner, out)?,
        PatKind::Or(items) => {
            let before = out.len();
            for item in items {
                bindings(item, out)?;
            }
            if out.len() > before {
                return None;
            }
        }
        PatKind::Wild | PatKind::Lit(_) | PatKind::Range(..) | PatKind::Res(_) | PatKind::Rest => {}
    }
    Some(())
}

/// Whether a pattern binds nothing.
fn unbound(pat: &HirPat) -> bool {
    let mut found = Vec::new();
    bindings(pat, &mut found).is_some() && found.is_empty()
}

/// The expressions the value of `block` ends in: its tail, through a tail
/// block, `if … else` or `match` arm.
fn block_ends(block: &HirBlock, out: &mut Vec<NodeId>) {
    if let Some(tail) = &block.tail {
        expr_ends(tail, out);
    }
}

fn expr_ends(expr: &HirExpr, out: &mut Vec<NodeId>) {
    out.push(expr.id);
    match &expr.kind {
        ExprKind::Block(inner) | ExprKind::Unsafe(inner) => block_ends(inner, out),
        ExprKind::If(_, then, Some(otherwise)) => {
            block_ends(then, out);
            expr_ends(otherwise, out);
        }
        ExprKind::Match(_, arms) => {
            for arm in arms.iter().filter(|arm| !arm.diverges) {
                block_ends(&arm.body, out);
            }
        }
        _ => {}
    }
}

/// Whether an arm of the `match` is `return e`.
fn returns_value(expr: &HirExpr) -> bool {
    let ExprKind::Match(_, arms) = &expr.kind else {
        return false;
    };
    arms.iter().any(|arm| {
        sole(&arm.body).is_some_and(|value| matches!(value.kind, ExprKind::Return(Some(_))))
    })
}

/// A local, or a field of one, with nothing to evaluate.
fn plain_place(expr: &HirExpr) -> bool {
    match &expr.kind {
        ExprKind::Res(Res::Local(_), _) => true,
        ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) => plain_place(inner),
        _ => false,
    }
}

/// The locals of `bindings`' patterns.
fn bound_locals(bound: &[&HirPat]) -> Vec<LocalId> {
    bound
        .iter()
        .filter_map(|pat| match pat.kind {
            PatKind::Bind(_, _, local, _) => Some(local),
            _ => None,
        })
        .collect()
}

/// The edits around `kept`, the working arm's text that stays, in a leaving
/// `match` at `whole`: the range from the scrutinee to `kept` with ` else {
/// … }` (the other arm, and the comments of every range deleted), and the
/// range after `kept`, deleted.
fn leave_edits(
    scrutinee: &HirExpr,
    other: &HirArm,
    kept: Span,
    whole: Span,
) -> ((Span, String), Span) {
    let leave = other.body.span;
    let file = whole.file;
    let cut = |lo, hi| Span::new(file, lo, hi);
    let dropped = if kept.lo < leave.lo {
        [
            cut(scrutinee.span.hi, kept.lo),
            cut(kept.hi, leave.lo),
            cut(leave.hi, whole.hi),
        ]
    } else {
        [
            cut(scrutinee.span.hi, leave.lo),
            cut(leave.hi, kept.lo),
            cut(kept.hi, whole.hi),
        ]
    };
    let comments: String = dropped.iter().map(|span| comments_mark(*span)).collect();
    let text = if unbraced(&other.body) {
        format!(" else {{ {comments}{} }}", source_mark(leave))
    } else {
        format!(
            " else {{{comments}{}",
            source_mark(cut(leave.lo + 1, leave.hi))
        )
    };
    (
        (cut(scrutinee.span.hi, kept.lo), text),
        cut(kept.hi, whole.hi),
    )
}

fn between(from: Span, to: Span) -> Span {
    Span::new(from.file, from.lo, to.lo)
}

fn after(from: Span, to: Span) -> Span {
    Span::new(from.file, from.hi, to.hi)
}

fn gap(from: Span, to: Span) -> Span {
    Span::new(from.file, from.hi, to.lo)
}

/// The arm that yields the payload and the arm that does not.
/// `Err(_)` or `_`.
fn wild_err(pat: &HirPat) -> bool {
    match &pat.kind {
        PatKind::Wild => true,
        PatKind::TupleStruct(_, inner) => {
            matches!(
                inner.as_slice(),
                [HirPat {
                    kind: PatKind::Wild,
                    ..
                }]
            )
        }
        _ => false,
    }
}

struct Arms<'hir> {
    /// `Result` rather than `Option`.
    result: bool,
    /// The payload arm yields its binding; otherwise it binds nothing and
    /// does nothing.
    yields: bool,
    other: &'hir HirArm,
    /// The other arm is written second.
    other_last: bool,
}

/// What `shibac fix` may let a rewrite change: the AST node kinds
/// its rewritten text must parse to, and the [`crate::body_digest`] fact
/// kinds it may change in its body.
#[derive(Debug, Clone, Copy)]
pub struct IdiomContract {
    /// The rewritten text parses to a node of one of these kinds (`binary`,
    /// `method_call`, `let`, ...) that holds it or that it holds; none
    /// means any.
    pub nodes: &'static [&'static str],
    /// The node spans the rewritten text exactly, outer parentheses aside.
    pub exact: bool,
    /// The fact kinds that may differ; every other must stay as it was.
    pub delta: &'static [&'static str],
}

/// The contract of the `W0008` idiom or `W0006` spelling `name`; `None` is
/// a rewrite that must leave its body's digest as it was.
#[must_use]
pub fn idiom_contract(name: &str) -> Option<IdiomContract> {
    const MATCH_TO_METHOD: &[&str] =
        &["bind", "drop", "call", "method", "coerce", "capture", "try"];
    let contract = |nodes, exact, delta| {
        Some(IdiomContract {
            nodes,
            exact,
            delta,
        })
    };
    match name {
        "bit_operator" => contract(&["binary", "unary"], true, &["method", "op"]),
        "assign_op" => contract(&["assign"], false, &["op", "assign", "index"]),
        "string_literal" => contract(&["lit"], false, &["call", "coerce"]),
        "byte_literal" => contract(&["lit"], true, &[]),
        "forward_fn" => contract(
            &["closure", "path"],
            false,
            &["bind", "drop", "call", "capture", "coerce", "callable"],
        ),
        "closure_annotation" => contract(&["closure"], false, &[]),
        "clone" => contract(&[], false, &["call", "method", "coerce"]),
        "match_as_str" => contract(&["match"], false, &["method", "coerce"]),
        // The rewrite drops the call: `&a` is a `ref` and `r` a `path`.
        "as_str_arg" => contract(&["ref", "path"], false, &["method", "coerce"]),
        "owned_copy" => contract(
            &["call", "method_call"],
            false,
            &["call", "method", "coerce"],
        ),
        "for_iter" => contract(
            &["for"],
            false,
            &["bind", "method", "op", "assign", "index", "call", "coerce"],
        ),
        "for_range" => contract(
            &["for"],
            false,
            &["bind", "method", "op", "assign", "call", "coerce"],
        ),
        "json_value" => contract(
            &["method_call"],
            false,
            &["call", "method", "cast", "coerce"],
        ),
        "json_literal" => contract(
            &["call"],
            false,
            &["bind", "drop", "call", "method", "coerce"],
        ),
        "if_let" => contract(&["match", "if"], false, &["bind"]),
        "bool_match" => contract(&["match", "if"], false, &["op"]),
        "retain" | "position" => contract(
            &["method_call", "if"],
            false,
            &[
                "bind", "drop", "method", "op", "assign", "index", "call", "coerce", "capture",
            ],
        ),
        "guard_deref" => contract(
            &["field", "method_call", "deref", "index", "ref"],
            false,
            &["method", "index", "coerce"],
        ),
        "while_let" => contract(&["match", "while", "loop"], false, &["bind"]),
        "let_else" => contract(&["let", "match"], false, &["bind", "drop"]),
        "question_mark" => contract(
            &["try"],
            false,
            &["bind", "drop", "call", "method", "coerce", "try", "op"],
        ),
        "try_from_impl" => contract(&["impl"], false, &[]),
        "as_truncating" => contract(&["try", "call"], true, &["cast", "call", "try", "coerce"]),
        "sleep_poll" | "lazy_flag" | "byte_step_slice" | "poll_select" | "json_arith" => {
            contract(&[], false, &[])
        }
        "operator_deref" => contract(&[], false, &["op"]),
        "value_deref" => contract(&[], false, &["method", "coerce"]),
        // Across bodies: the static's type and each `*X.lock()`.
        "mutex_atomic" => contract(&[], false, &["call", "method", "op", "assign"]),
        "map_err" | "ok_or_else" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default" => {
            contract(&["method_call"], false, MATCH_TO_METHOD)
        }
        _ => None,
    }
}

impl Checker<'_, '_> {
    /// Report every `W0008` of the body just checked, and the bare `return`
    /// that ends it (`W0006`).
    pub(super) fn check_idioms(&mut self) {
        if self.sink.has_errors() {
            return;
        }
        let body: &Body = self.ctxt.pkg().body(self.owner);
        // A derived body has one span for every node: nothing to rewrite.
        if let ExprKind::Block(block) = &body.value.kind {
            let inner = block.stmts.first().map(|stmt| stmt.span);
            let inner = inner.or(block.tail.as_ref().map(|tail| tail.span));
            if inner == Some(block.span) {
                return;
            }
        }
        let mut sites = Sites {
            pkg: self.ctxt.pkg(),
            found: Vec::new(),
            closures: 0,
            loops: Vec::new(),
            arm: None,
            facts: Vec::new(),
            lets: Vec::new(),
            assigned: Vec::new(),
            enclosing: Vec::new(),
            in_closure: Vec::new(),
        };
        sites.walk_expr(&body.value);
        if self.ctxt.fn_sig(self.owner).is_some() {
            if let ExprKind::Block(block) = &body.value.kind {
                self.idiom_bare_return(block, false);
            }
        }
        for site in &sites.found {
            if let Site::Closure(block) = site {
                self.idiom_bare_return(block, true);
            }
        }
        if self.idiom_in_std() {
            return;
        }
        if self.ctxt.pkg().def(self.owner).kind == DefKind::Static {
            self.idiom_static();
        }
        // What a body's value ends in, where `return e` is `W0006`'s `e`.
        let mut ends = Vec::new();
        if let ExprKind::Block(block) = &body.value.kind {
            block_ends(block, &mut ends);
        }
        for site in &sites.found {
            if let Site::Closure(block) = site {
                block_ends(block, &mut ends);
            }
        }
        // A `match` there whose `return e` is `e` (`W0006`) does not leave.
        let mut done: Vec<NodeId> = sites
            .found
            .iter()
            .filter_map(|site| match site {
                Site::Match(expr) if ends.contains(&expr.id) && returns_value(expr) => {
                    Some(expr.id)
                }
                _ => None,
            })
            .collect();
        let mut literals: Vec<Span> = self.string_froms.iter().map(|(call, _)| *call).collect();
        // The steps a counted `while` rewrite deletes.
        let mut steps: Vec<Span> = Vec::new();
        // The `Object::from` builds seen inside a `Value::Object(…)`.
        let mut pairs: Vec<Span> = Vec::new();
        // The `Value`s inside a `json_literal` already reported.
        let mut json: Vec<Span> = Vec::new();
        // The `bool_match`es rewritten around their arms.
        let mut bools: Vec<NodeId> = Vec::new();
        for site in &sites.found {
            match site {
                Site::Match(expr) => {
                    let closure = sites
                        .in_closure
                        .iter()
                        .find(|(id, _)| *id == expr.id)
                        .map(|(_, closure)| *closure);
                    if self.idiom_match(expr, closure) {
                        done.push(expr.id);
                    } else if let Some(whole) = self.idiom_bool_match(expr) {
                        // Arms kept in place may still be rewritten inside.
                        if whole {
                            done.push(expr.id);
                        } else {
                            bools.push(expr.id);
                        }
                    }
                    self.idiom_byte_arms(expr);
                    self.idiom_match_as_str(expr);
                }
                Site::Let(block, at) => {
                    self.idiom_as_str_arg_let(block, *at);
                    steps.extend(self.idiom_counted(body, block, *at));
                    self.idiom_json_build(block, *at, &mut json);
                    if let Some(found) = self.idiom_index_loop(block, *at) {
                        steps.extend(self.idiom_retain(body, block, *at, &found));
                        steps.extend(self.idiom_position(body, block, *at, &found));
                    }
                }
                Site::Assign(expr) if !steps.contains(&expr.span) => self.idiom_assign_op(expr),
                Site::Cast(expr, closure, facts) => {
                    let known = Known {
                        facts,
                        lets: &sites.lets,
                        assigned: &sites.assigned,
                    };
                    self.idiom_as_truncating(expr, *closure, &known);
                }
                Site::Struct(expr, closure) => self.idiom_json_derive(expr, *closure),
                Site::Call(expr) => {
                    // The `String::from` it is built of goes with it.
                    literals.extend(self.idiom_json_value(expr));
                    self.idiom_json_pairs(expr, &mut pairs);
                    self.idiom_json_literal(expr, &mut json);
                    self.idiom_string_call(expr, &literals);
                    self.idiom_as_str_arg(expr);
                }
                Site::Method(expr) => {
                    self.idiom_owned_copy(expr);
                    self.idiom_as_str_arg(expr);
                }
                Site::Compare(expr) => {
                    self.idiom_byte_compare(expr);
                }
                Site::Order(expr) => self.idiom_byte_compare(expr),
                Site::Arith(expr) => self.idiom_json_arith(expr),
                Site::Forward(expr) => {
                    self.idiom_forward_fn(expr);
                    self.idiom_closure_annotation(expr);
                }
                Site::Sleep(call, looped) => self.idiom_sleep_poll(call, looped),
                Site::Looped(looped) => self.idiom_loop_lints(looped),
                Site::For(_)
                | Site::Loop(_)
                | Site::Closure(_)
                | Site::Assign(_)
                | Site::Block(..) => {}
            }
        }
        for site in &sites.found {
            let taken: Vec<NodeId> = match site {
                Site::Let(block, at) => self
                    .idiom_let_else(body, block, *at, &done)
                    .into_iter()
                    .collect(),
                Site::Loop(expr) => self
                    .idiom_while_let(expr, &[done.as_slice(), &bools].concat())
                    .into_iter()
                    .collect(),
                Site::Block(block, arm) => {
                    // A value arm stays an expression while its `match` is
                    // rewritten around it.
                    let open = arm.is_none_or(|arm| !done.contains(&arm) && !unbraced(block));
                    if open {
                        self.idiom_let_stmts(body, block, &done)
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            };
            done.extend(taken);
        }
        for site in &sites.found {
            if let Site::Match(expr) = site {
                if !done.contains(&expr.id) {
                    self.idiom_if_let(expr);
                }
            }
        }
        for (call, literal) in std::mem::take(&mut self.string_froms) {
            self.idiom(
                call,
                "string_literal",
                "a string literal is a `String` where one is expected".to_string(),
                vec![
                    Fix::replace(between(call, literal), ""),
                    Fix::replace(after(literal, call), ""),
                ],
            );
        }
        self.idiom_guard_deref(body);
        self.idiom_lock_guard(body);
        // Loops last, innermost first: each waits for the rewrites inside it.
        for site in sites.found.iter().rev() {
            if let Site::For(expr) = site {
                self.idiom_for_index(body, expr);
            }
        }
    }

    /// `W0006`: a bare `return` ending a body, when what is before it may
    /// end the body instead.
    fn idiom_bare_return(&mut self, block: &HirBlock, closure: bool) {
        let Some(tail) = &block.tail else {
            return;
        };
        if !matches!(tail.kind, ExprKind::Return(None)) {
            return;
        }
        if let Some(HirStmt {
            kind: StmtKind::Expr(last),
            ..
        }) = block.stmts.last()
        {
            if !self.idiom_ends_unit(last, false) {
                return;
            }
            // A closure that ended in `!` would have no return type.
            let never = self.idiom_ty(last.id).is_some_and(|ty| self.is_never(ty));
            if closure && never {
                return;
            }
        }
        let diag = Diagnostic::warning(
            codes::W0006,
            tail.span,
            "a body that returns nothing ends without `return`",
        )
        .with_extra("spelling", "trailing_return")
        .with_fix(Fix::delete(tail.span));
        self.sink.emit(diag);
    }

    /// The variant a pattern names at its top.
    fn idiom_top_variant(&self, pat: &HirPat) -> Option<DefId> {
        let (PatKind::TupleStruct(Res::Def(id), _)
        | PatKind::Res(Res::Def(id))
        | PatKind::Struct(Res::Def(id), ..)) = pat.kind
        else {
            return None;
        };
        (self.ctxt.pkg().def(id).kind == DefKind::Variant).then_some(id)
    }

    /// Split a two-armed `match` into the arm that stays and the arm `other`
    /// accepts, which binds nothing and is reached exactly when the first
    /// pattern fails: what `if let`, `while let` and `let … else` mean.
    fn idiom_split<'hir>(
        &self,
        scrutinee: &HirExpr,
        arms: &'hir [HirArm],
        other: &dyn Fn(&Self, &HirArm) -> bool,
    ) -> Option<(&'hir HirArm, &'hir HirArm)> {
        let [first, second] = arms else {
            return None;
        };
        if arms.iter().any(|arm| arm.diverges || arm.sugar) || !let_scrutinee(scrutinee) {
            return None;
        }
        let plain = |arm: &HirArm| arm.guard.is_none() && unbound(&arm.pat);
        if plain(second) && other(self, second) {
            return Some((first, second));
        }
        // Written the other way round: only two variants cannot overlap.
        let (a, b) = (
            self.idiom_top_variant(&first.pat)?,
            self.idiom_top_variant(&second.pat)?,
        );
        (a != b && plain(first) && second.guard.is_none() && other(self, first))
            .then_some((second, first))
    }

    /// The edits that make `match S { P if g => B … }` at `whole` read
    /// `<head>let P = S && g B`.
    fn idiom_let_fixes(
        &self,
        whole: Span,
        head: &str,
        scrutinee: &HirExpr,
        work: &HirArm,
    ) -> Vec<Fix> {
        let cond = match &work.guard {
            Some(guard) if matches!(guard.kind, ExprKind::Binary(BinOp::Or, ..)) => {
                format!(" && ({}) ", source_mark(guard.span))
            }
            Some(guard) => format!(" && {} ", source_mark(guard.span)),
            None => String::from(" "),
        };
        let (open, close) = if unbraced(&work.body) {
            ("{ ", " }")
        } else {
            ("", "")
        };
        vec![
            Fix::replace(
                between(whole, scrutinee.span),
                format!("{head}let {} = ", source_mark(work.pat.span)),
            ),
            Fix::replace(gap(scrutinee.span, work.body.span), format!("{cond}{open}")),
            Fix::replace(after(work.body.span, whole), close),
        ]
    }

    /// `match e { P => { … } _ => {} }` is `if let P = e { … }`.
    fn idiom_if_let(&mut self, expr: &HirExpr) {
        let ExprKind::Match(scrutinee, arms) = &expr.kind else {
            return;
        };
        let Some((work, _)) = self.idiom_split(scrutinee, arms, &|_, arm| empty(&arm.body)) else {
            return;
        };
        // A literal or a name is a comparison or nothing at all, not a shape.
        let shaped = !matches!(
            work.pat.kind,
            PatKind::Lit(_) | PatKind::Range(..) | PatKind::Wild | PatKind::Bind(..)
        );
        if !shaped || empty(&work.body) {
            return;
        }
        let fixes = self.idiom_let_fixes(expr.span, "if ", scrutinee, work);
        self.idiom(
            scrutinee.span,
            "if_let",
            "this `match` with one empty arm is `if let`".to_string(),
            fixes,
        );
    }

    /// `match c { true => A  false => B }`, or one literal arm and `_`, is
    /// `if c { A } else { B }`; `false` first is `if !c` when `c` is a place
    /// or call, else the arms swap.
    /// `Some(true)` when the whole `match` is replaced.
    fn idiom_bool_match(&mut self, expr: &HirExpr) -> Option<bool> {
        let ExprKind::Match(scrutinee, arms) = &expr.kind else {
            return None;
        };
        let [first, second] = arms.as_slice() else {
            return None;
        };
        if arms
            .iter()
            .any(|arm| arm.guard.is_some() || arm.diverges || arm.sugar)
        {
            return None;
        }
        let PatKind::Lit(Lit::Bool(value)) = first.pat.kind else {
            return None;
        };
        let other = match &second.pat.kind {
            PatKind::Wild => true,
            PatKind::Lit(Lit::Bool(other)) => *other != value,
            _ => false,
        };
        if !other {
            return None;
        }
        // `if` drops the temporaries of its condition before the body, and `match` after it.
        let first_drops = !(self.idiom_acts(first) || self.idiom_acts(second))
            || self.idiom_temps(scrutinee).iter().all(|&id| {
                (self.idiom_ty(id)).is_some_and(|ty| self.idiom_inert(ty, &mut Vec::new()))
            });
        if !first_drops {
            return None;
        }
        let negated = plain_place(scrutinee)
            || matches!(
                scrutinee.kind,
                ExprKind::Call(..) | ExprKind::MethodCall(..)
            );
        let whole = !value && !negated;
        let fixes = if whole {
            // Only one arm runs, so swapping them is certain.
            let block = |arm: &HirArm| {
                if unbraced(&arm.body) {
                    format!("{{ {} }}", source_mark(arm.body.span))
                } else {
                    source_mark(arm.body.span)
                }
            };
            let otherwise = if empty(&first.body) {
                String::new()
            } else {
                format!(" else {}", block(first))
            };
            let text = format!(
                "if {} {}{otherwise}",
                source_mark(scrutinee.span),
                block(second)
            );
            vec![Fix::replace(expr.span, text)]
        } else {
            let wrap = |arm: &HirArm| {
                if unbraced(&arm.body) {
                    ("{ ", " }")
                } else {
                    ("", "")
                }
            };
            let (open, close) = wrap(first);
            let head = if value { "if " } else { "if !" };
            let mut fixes = vec![
                Fix::replace(between(expr.span, scrutinee.span), head),
                Fix::replace(gap(scrutinee.span, first.body.span), format!(" {open}")),
            ];
            if empty(&second.body) {
                fixes.push(Fix::replace(after(first.body.span, expr.span), close));
            } else {
                let (open2, close2) = wrap(second);
                fixes.push(Fix::replace(
                    gap(first.body.span, second.body.span),
                    format!("{close} else {open2}"),
                ));
                fixes.push(Fix::replace(after(second.body.span, expr.span), close2));
            }
            fixes
        };
        self.idiom(
            scrutinee.span,
            "bool_match",
            "this `match` on a `bool` is `if`/`else`".to_string(),
            fixes,
        );
        Some(whole)
    }

    /// `loop { match e { P => { … } _ => break } }` is `while let P = e { … }`.
    fn idiom_while_let(&mut self, expr: &HirExpr, done: &[NodeId]) -> Option<NodeId> {
        let ExprKind::Loop(label, block) = &expr.kind else {
            return None;
        };
        let inner = match (block.stmts.as_slice(), &block.tail) {
            ([], Some(tail)) => &**tail,
            ([stmt], None) => match &stmt.kind {
                StmtKind::Expr(inner) => inner,
                _ => return None,
            },
            _ => return None,
        };
        let ExprKind::Match(scrutinee, arms) = &inner.kind else {
            return None;
        };
        if done.contains(&inner.id) {
            return None;
        }
        let stops = |_: &Self, arm: &HirArm| {
            sole(&arm.body).is_some_and(|value| match &value.kind {
                ExprKind::Break(None, None) => true,
                ExprKind::Break(Some(to), None) => {
                    label.as_ref().is_some_and(|label| label.name == to.name)
                }
                _ => false,
            })
        };
        let (work, _) = self.idiom_split(scrutinee, arms, &stops)?;
        let head = match label {
            Some(label) => format!("'{}: while ", label.name.as_str()),
            None => String::from("while "),
        };
        let fixes = self.idiom_let_fixes(expr.span, &head, scrutinee, work);
        self.idiom(
            scrutinee.span,
            "while_let",
            "this `loop` around a `match` that breaks is `while let`".to_string(),
            fixes,
        );
        Some(inner.id)
    }

    /// `let x = match e { P(x) => x  _ => return }` is `let P(x) = e else {
    /// return }`; `P(y) => f(y)` is that and `let x = f(y)`.
    fn idiom_let_else(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
        done: &[NodeId],
    ) -> Option<NodeId> {
        let stmt = &block.stmts[at];
        let StmtKind::Let(outer, None, Some(init)) = &stmt.kind else {
            return None;
        };
        let ExprKind::Match(scrutinee, arms) = &init.kind else {
            return None;
        };
        if done.contains(&init.id) {
            return None;
        }
        let leaves = |this: &Self, arm: &HirArm| this.idiom_leaves(arm);
        let (work, other) = self.idiom_split(scrutinee, arms, &leaves)?;
        if !Self::idiom_shaped(&work.pat)
            || self.idiom_todo(work)
            || !self.idiom_drops_first(scrutinee, &work.pat, other)
        {
            return None;
        }
        if work.guard.is_some() {
            return None;
        }
        if !self.idiom_ends_alike(scrutinee) {
            return None;
        }
        let mut bound = Vec::new();
        bindings(&work.pat, &mut bound)?;
        let Some(value) = sole(&work.body) else {
            let arm = &work.body;
            let tail = arm.tail.as_deref()?;
            // The arm's statements, then `let x = ` its value.
            if unbraced(arm) || self.idiom_coerced(tail.id) {
                return None;
            }
            let locals = self.idiom_arm_locals(arm, &bound)?;
            if !self.idiom_settled(scrutinee, &work.pat)
                || self.idiom_shadows(body, block, at + 1, &locals, stmt.span.lo, None)
            {
                return None;
            }
            let kept = Span::new(arm.span.file, arm.span.lo + 1, arm.span.hi - 1);
            let (head, rest) = leave_edits(scrutinee, other, kept, init.span);
            let at = Span::new(tail.span.file, tail.span.lo, tail.span.lo);
            let fixes = vec![
                Fix::replace(
                    between(outer.span, scrutinee.span),
                    format!("{} = ", source_mark(work.pat.span)),
                ),
                Fix::replace(head.0, format!("{}\n", head.1)),
                Fix::insert(at, format!("let {} = ", source_mark(outer.span))),
                Fix::replace(rest, ""),
            ];
            self.idiom(
                scrutinee.span,
                "let_else",
                "this `match` that leaves unless its pattern matches is `let … else`".to_string(),
                fixes,
            );
            return Some(init.id);
        };
        if self.idiom_coerced(value.id) {
            return None;
        }
        let name = |local: LocalId| body.local(local).name;
        let local_of = |pat: &HirPat| match pat.kind {
            PatKind::Bind(ByRef::No, mutability, local, None) => Some((mutability, local)),
            _ => None,
        };
        let renamed = || match (&outer.kind, &value.kind) {
            (PatKind::Bind(ByRef::No, mutability, target, None), _) => {
                // One binding, which may take the outer name.
                let [inner] = bound.as_slice() else {
                    return None;
                };
                let (_, local) = local_of(inner)?;
                if !is_local(value, local) {
                    return None;
                }
                let prefix = if mutability.is_mut() { "mut " } else { "" };
                Some(format!(
                    "{}{prefix}{}{}",
                    source_mark(between(work.pat.span, inner.span)),
                    name(*target)?.as_str(),
                    source_mark(after(inner.span, work.pat.span)),
                ))
            }
            (PatKind::Tuple(targets), ExprKind::Tuple(items)) => {
                // Several: the same names, in any order, each once.
                if targets.len() != items.len() || bound.len() != items.len() {
                    return None;
                }
                let mut seen = Vec::new();
                for (target, item) in targets.iter().zip(items) {
                    let (wanted, outer_local) = local_of(target)?;
                    let (found, local) = bound
                        .iter()
                        .filter_map(|pat| local_of(pat))
                        .find(|(_, local)| is_local(item, *local))?;
                    if seen.contains(&local)
                        || wanted != found
                        || name(outer_local)? != name(local)?
                        || self.idiom_coerced(item.id)
                    {
                        return None;
                    }
                    seen.push(local);
                }
                Some(source_mark(work.pat.span))
            }
            (_, ExprKind::Res(..)) => {
                // One binding, which the outer pattern takes the place of.
                let [inner] = bound.as_slice() else {
                    return None;
                };
                let (_, local) = local_of(inner)?;
                is_local(value, local).then(|| {
                    format!(
                        "{}{}{}",
                        source_mark(between(work.pat.span, inner.span)),
                        source_mark(outer.span),
                        source_mark(after(inner.span, work.pat.span)),
                    )
                })
            }
            _ => None,
        };
        let Some(pattern) = renamed() else {
            // The binding stays, and the arm's value is a `let` of its own.
            let mut locals = bound_locals(&bound);
            let lead = format!("let {} = ", source_mark(outer.span));
            let chain = self.idiom_chain(value, &lead, done);
            if let Some((_, more)) = &chain {
                locals.extend(more);
            }
            if !self.idiom_settled(scrutinee, &work.pat)
                || !locals.iter().all(|local| self.idiom_inert_local(*local))
                || self.idiom_shadows(body, block, at + 1, &locals, stmt.span.lo, None)
            {
                return None;
            }
            let (head, rest) = leave_edits(scrutinee, other, value.span, init.span);
            let (inner, lead) =
                chain.map_or((Vec::new(), lead), |(inner, _)| (inner, String::new()));
            let mut fixes = vec![
                Fix::replace(
                    between(outer.span, scrutinee.span),
                    format!("{} = ", source_mark(work.pat.span)),
                ),
                Fix::replace(head.0, format!("{}\n{lead}", head.1)),
                Fix::replace(rest, ""),
            ];
            fixes.extend(inner);
            self.idiom(
                scrutinee.span,
                "let_else",
                "this `match` that leaves unless its pattern matches is `let … else`".to_string(),
                fixes,
            );
            return Some(init.id);
        };
        // The comments between the arms go into the `else` block.
        let head = gap(scrutinee.span, other.body.span);
        let tail = after(other.body.span, init.span);
        let mut fixes = vec![Fix::replace(
            between(outer.span, scrutinee.span),
            format!("{pattern} = "),
        )];
        if unbraced(&other.body) {
            fixes.push(Fix::replace(
                head,
                format!(" else {{ {}", comments_mark(head)),
            ));
            fixes.push(Fix::replace(tail, format!("{} }}", comments_mark(tail))));
        } else {
            let open = other.body.span.lo + 1;
            fixes.push(Fix::replace(head, " else "));
            fixes.push(Fix::insert(
                Span::new(head.file, open, open),
                format!("{}{}", comments_mark(head), comments_mark(tail)),
            ));
            fixes.push(Fix::replace(tail, ""));
        }
        self.idiom(
            scrutinee.span,
            "let_else",
            "this `match` that yields its binding or leaves is `let … else`".to_string(),
            fixes,
        );
        Some(init.id)
    }

    /// Each `match` statement of `block`, or its tail, whose one arm leaves:
    /// `let P = e else { … }` and the other arm's statements after it.
    fn idiom_let_stmts(&mut self, body: &Body, block: &HirBlock, done: &[NodeId]) -> Vec<NodeId> {
        let mut taken = Vec::new();
        let count = block.stmts.len();
        for at in 0..=count {
            let expr = match block.stmts.get(at) {
                Some(HirStmt {
                    kind: StmtKind::Expr(expr),
                    ..
                }) => expr,
                Some(_) => continue,
                None => match &block.tail {
                    Some(tail) => &**tail,
                    None => continue,
                },
            };
            if let Some(id) = self.idiom_let_stmt(body, block, at, expr, done) {
                taken.push(id);
            }
        }
        taken
    }

    /// [`Self::idiom_let_stmts`] for the `match` at `at` (`stmts.len()`: the tail).
    fn idiom_let_stmt(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
        expr: &HirExpr,
        done: &[NodeId],
    ) -> Option<NodeId> {
        if let ExprKind::Assign(_, target, value) = &expr.kind {
            return self.idiom_let_assign(body, block, at, expr, target, value, done);
        }
        let ExprKind::Match(scrutinee, arms) = &expr.kind else {
            return None;
        };
        if done.contains(&expr.id) {
            return None;
        }
        let leaves = |this: &Self, arm: &HirArm| this.idiom_leaves(arm);
        let (work, other) = self.idiom_split(scrutinee, arms, &leaves)?;
        if !Self::idiom_shaped(&work.pat)
            || self.idiom_todo(work)
            || !self.idiom_drops_first(scrutinee, &work.pat, other)
        {
            return None;
        }
        let arm = &work.body;
        if work.guard.is_some()
            || (arm.stmts.is_empty() && arm.tail.is_none())
            || arm
                .stmts
                .iter()
                .any(|stmt| matches!(stmt.kind, StmtKind::Item(_)))
            || !self.idiom_settled(scrutinee, &work.pat)
        {
            return None;
        }
        let tail = at == block.stmts.len();
        // A statement's arm yields `()`, which its block may then end with.
        if let (false, Some(value)) = (tail, &arm.tail) {
            if !self.idiom_ty(value.id).is_some_and(|ty| self.is_unit(ty)) {
                return None;
            }
        }
        let mut bound = Vec::new();
        bindings(&work.pat, &mut bound)?;
        let chain = sole(arm).and_then(|value| Some((value, self.idiom_chain(value, "", done)?)));
        let follows = !tail && (at + 1 < block.stmts.len() || block.tail.is_some());
        if follows {
            let mut locals = self.idiom_arm_locals(arm, &bound)?;
            if let Some((_, (_, more))) = &chain {
                locals.extend(more);
            }
            if self.idiom_shadows(body, block, at + 1, &locals, expr.span.lo, None) {
                return None;
            }
        }
        let kept = match &chain {
            Some((value, _)) => value.span,
            None if unbraced(arm) => arm.span,
            None => Span::new(arm.span.file, arm.span.lo + 1, arm.span.hi - 1),
        };
        let (head, rest) = leave_edits(scrutinee, other, kept, expr.span);
        let mut fixes = vec![
            Fix::replace(
                between(expr.span, scrutinee.span),
                format!("let {} = ", source_mark(work.pat.span)),
            ),
            Fix::replace(head.0, format!("{}\n", head.1)),
            Fix::replace(rest, ""),
        ];
        fixes.extend(chain.into_iter().flat_map(|(_, (inner, _))| inner));
        self.idiom(
            scrutinee.span,
            "let_else",
            "this `match` that leaves unless its pattern matches is `let … else`".to_string(),
            fixes,
        );
        Some(expr.id)
    }

    /// `x = match e { P(y) => f(y)  _ => return }` is `let P(y) = e else {
    /// return }` and `x = f(y)`.
    #[allow(clippy::too_many_arguments)]
    fn idiom_let_assign(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
        expr: &HirExpr,
        target: &HirExpr,
        init: &HirExpr,
        done: &[NodeId],
    ) -> Option<NodeId> {
        let ExprKind::Match(scrutinee, arms) = &init.kind else {
            return None;
        };
        // The target is read after the arm's value either way.
        if done.contains(&init.id) || !plain_place(target) {
            return None;
        }
        let leaves = |this: &Self, arm: &HirArm| this.idiom_leaves(arm);
        let (work, other) = self.idiom_split(scrutinee, arms, &leaves)?;
        if !Self::idiom_shaped(&work.pat)
            || self.idiom_todo(work)
            || !self.idiom_drops_first(scrutinee, &work.pat, other)
        {
            return None;
        }
        let value = sole(&work.body)?;
        if work.guard.is_some() || self.idiom_coerced(value.id) {
            return None;
        }
        let mut bound = Vec::new();
        bindings(&work.pat, &mut bound)?;
        let mut locals = bound_locals(&bound);
        let lead = source_mark(between(expr.span, init.span));
        let chain = self.idiom_chain(value, &lead, done);
        if let Some((_, more)) = &chain {
            locals.extend(more);
        }
        if !self.idiom_settled(scrutinee, &work.pat)
            || !locals.iter().all(|local| self.idiom_inert_local(*local))
            || self.idiom_shadows(body, block, at + 1, &locals, expr.span.lo, Some(target))
        {
            return None;
        }
        let (head, rest) = leave_edits(scrutinee, other, value.span, init.span);
        let (inner, lead) = chain.map_or((Vec::new(), lead), |(inner, _)| (inner, String::new()));
        let mut fixes = vec![
            Fix::replace(
                between(expr.span, scrutinee.span),
                format!("let {} = ", source_mark(work.pat.span)),
            ),
            Fix::replace(head.0, format!("{}\n{lead}", head.1)),
            Fix::replace(rest, ""),
        ];
        fixes.extend(inner);
        self.idiom(
            scrutinee.span,
            "let_else",
            "this `match` that leaves unless its pattern matches is `let … else`".to_string(),
            fixes,
        );
        Some(init.id)
    }

    /// Whether an arm leaves: its type is `!`, and it is not `todo()`, the
    /// placeholder `E0330`'s fix writes (nor may a working arm be).
    fn idiom_leaves(&self, arm: &HirArm) -> bool {
        !self.idiom_todo(arm)
            && self
                .idiom_ty(arm.body.id)
                .is_some_and(|ty| self.is_never(ty))
    }

    /// Whether an arm is only `todo()`.
    fn idiom_todo(&self, arm: &HirArm) -> bool {
        sole(&arm.body).is_some_and(|value| match &value.kind {
            ExprKind::Call(callee, _) => matches!(
                callee.kind,
                ExprKind::Res(Res::Def(id), _)
                    if self.ctxt.pkg().def(id).name.as_str() == "todo" && self.idiom_std_def(id)
            ),
            _ => false,
        })
    }

    /// Whether a working arm's pattern is a shape `let … else` tests: not a
    /// name or `_`, which always match, nor a literal or range, a comparison.
    fn idiom_shaped(pat: &HirPat) -> bool {
        !matches!(
            pat.kind,
            PatKind::Lit(_) | PatKind::Range(..) | PatKind::Wild | PatKind::Bind(..)
        )
    }

    /// When `value` is itself a leaving `match` whose arm does more than yield
    /// its binding: its `let … else` edits, nested ones too, with `lead`
    /// before the innermost value, and the locals they bind.
    fn idiom_chain(
        &self,
        value: &HirExpr,
        lead: &str,
        done: &[NodeId],
    ) -> Option<(Vec<Fix>, Vec<LocalId>)> {
        let ExprKind::Match(scrutinee, arms) = &value.kind else {
            return None;
        };
        if done.contains(&value.id) {
            return None;
        }
        let leaves = |this: &Self, arm: &HirArm| this.idiom_leaves(arm);
        let (work, other) = self.idiom_split(scrutinee, arms, &leaves)?;
        if !Self::idiom_shaped(&work.pat)
            || self.idiom_todo(work)
            || !self.idiom_drops_first(scrutinee, &work.pat, other)
        {
            return None;
        }
        let inner = sole(&work.body)?;
        let mut bound = Vec::new();
        bindings(&work.pat, &mut bound)?;
        let mut locals = bound_locals(&bound);
        // Yielding the binding is the next pass's shorter `let P(x) = e else`.
        let yields = locals.iter().any(|&local| is_local(inner, local));
        if yields
            || work.guard.is_some()
            || self.idiom_coerced(inner.id)
            || !self.idiom_settled(scrutinee, &work.pat)
            || !locals.iter().all(|local| self.idiom_inert_local(*local))
        {
            return None;
        }
        let (head, rest) = leave_edits(scrutinee, other, inner.span, value.span);
        let mut fixes = vec![Fix::replace(
            between(value.span, scrutinee.span),
            format!("let {} = ", source_mark(work.pat.span)),
        )];
        let deeper = self.idiom_chain(inner, lead, done);
        let lead = if deeper.is_some() { "" } else { lead };
        fixes.push(Fix::replace(head.0, format!("{}\n{lead}", head.1)));
        fixes.push(Fix::replace(rest, ""));
        if let Some((deeper, more)) = deeper {
            fixes.extend(deeper);
            locals.extend(more);
        }
        Some((fixes, locals))
    }

    /// What an arm binds, in its pattern (`bound`) and its statements, when
    /// every one may live to the end of the enclosing block instead.
    fn idiom_arm_locals(&self, arm: &HirBlock, bound: &[&HirPat]) -> Option<Vec<LocalId>> {
        let mut locals = bound_locals(bound);
        for stmt in &arm.stmts {
            match &stmt.kind {
                StmtKind::Let(pat, ..) => {
                    let mut more = Vec::new();
                    bindings(pat, &mut more)?;
                    locals.extend(bound_locals(&more));
                }
                StmtKind::Item(_) => return None,
                StmtKind::Expr(_) => {}
            }
        }
        locals
            .iter()
            .all(|local| self.idiom_inert_local(*local))
            .then_some(locals)
    }

    /// Whether a local may be dropped later than it was.
    fn idiom_inert_local(&self, local: LocalId) -> bool {
        let ty = self.infcx.resolve(self.results.local_ty[local.index()]);
        self.idiom_inert(ty, &mut Vec::new())
    }

    /// Whether dropping a `ty` later cannot show: it frees memory at most
    /// (std's containers of such values), or there is nothing to drop.
    fn idiom_inert(&self, ty: Ty, seen: &mut Vec<Ty>) -> bool {
        const MEMORY: [&str; 4] = ["Vec", "Box", "Map", "VecDeque"];
        if crate::solve::is_copy(self.ctxt, ty) || seen.contains(&ty) {
            return true;
        }
        seen.push(ty);
        let tcx = self.tcx();
        let inert = match tcx.kind(ty) {
            TyKind::Ref(..) => true,
            TyKind::Adt(def, substs) => {
                if self.ctxt.drop_impl(def).is_some() {
                    let name = self.ctxt.pkg().def(def).name;
                    self.idiom_std_def(def)
                        && MEMORY.contains(&name.as_str())
                        && substs.tys().all(|item| self.idiom_inert(item, seen))
                } else {
                    self.ctxt.adt_def(def).is_some_and(|adt| {
                        adt.variants.iter().all(|variant| {
                            variant.fields.iter().all(|field| {
                                self.idiom_inert(self.ctxt.field_ty(field, &substs), seen)
                            })
                        })
                    })
                }
            }
            TyKind::Tuple(items) => items.iter().all(|&item| self.idiom_inert(item, seen)),
            TyKind::Array(item, _) => self.idiom_inert(item, seen),
            _ => false,
        };
        seen.pop();
        inert
    }

    /// Whether `let P = e else { .. }` keeps no temporary to the end of the block
    /// whose drop could show, such as a `MutexGuard`: in `match e`, they drop at the
    /// end of the statement.
    fn idiom_ends_alike(&self, e: &HirExpr) -> bool {
        let pkg = self.ctxt.pkg();
        let mut alike = true;
        shiba_hir::extending(pkg, e, &mut |borrow| {
            let ExprKind::Ref(_, inner) = &borrow.kind else {
                return;
            };
            let made = (shiba_hir::parts(inner).last())
                .filter(|made| is_plain(pkg, made) || !is_place(made));
            alike &= made.is_none_or(|made| {
                (self.idiom_ty(made.id)).is_some_and(|ty| self.idiom_inert(ty, &mut Vec::new()))
            });
        });
        alike
    }

    /// Whether running an arm may show: it calls or writes something, or drops a value of its
    /// own.
    fn idiom_acts(&self, arm: &HirArm) -> bool {
        let mut acts = Acts {
            pkg: self.ctxt.pkg(),
            found: false,
            values: Vec::new(),
        };
        acts.walk_block(&arm.body);
        acts.found
            || acts.values.iter().any(|&id| {
                (self.idiom_ty(id)).is_none_or(|ty| !self.idiom_inert(ty, &mut Vec::new()))
            })
    }

    /// The values that `expr` makes on the way, itself included.
    fn idiom_temps(&self, expr: &HirExpr) -> Vec<NodeId> {
        let mut temps = Temps {
            pkg: self.ctxt.pkg(),
            ids: Vec::new(),
            plain: Vec::new(),
        };
        temps.walk_expr(expr);
        temps.ids.append(&mut temps.plain);
        temps.ids
    }

    /// Whether the scrutinee's temporaries may drop before the arm that leaves runs, as
    /// `let … else` drops them, and not after it, as `match` does.
    fn idiom_drops_first(&self, scrutinee: &HirExpr, pat: &HirPat, other: &HirArm) -> bool {
        if !self.idiom_acts(other) {
            return true;
        }
        self.idiom_temps(scrutinee).into_iter().all(|id| {
            let Some(ty) = self.idiom_ty(id) else {
                return false;
            };
            if self.idiom_inert(ty, &mut Vec::new()) {
                return true;
            }
            // The arm that leaves sees another variant than `pat`.
            let (TyKind::Adt(def, substs), Some(taken)) =
                (self.tcx().kind(ty), self.idiom_top_variant(pat))
            else {
                return false;
            };
            id == scrutinee.id
                && self.ctxt.drop_impl(def).is_none()
                && self.ctxt.adt_def(def).is_some_and(|adt| {
                    (adt.variants
                        .iter()
                        .filter(|variant| variant.def_id != taken))
                    .all(|variant| {
                        variant.fields.iter().all(|field| {
                            let ty = self.ctxt.field_ty(field, &substs);
                            self.idiom_inert(ty, &mut Vec::new())
                        })
                    })
                })
        })
    }

    /// Whether the scrutinee makes no temporary whose drop could show, so that
    /// `let … else` may end its temporaries elsewhere; the scrutinee itself
    /// may be one whose payload `pat` moves out whole.
    fn idiom_settled(&self, scrutinee: &HirExpr, pat: &HirPat) -> bool {
        let mut temps = Temps {
            pkg: self.ctxt.pkg(),
            ids: Vec::new(),
            plain: Vec::new(),
        };
        temps.walk_expr(scrutinee);
        let shows = |&id: &NodeId| {
            (self.idiom_ty(id)).is_some_and(|ty| !self.idiom_inert(ty, &mut Vec::new()))
        };
        if temps.plain.iter().any(shows) {
            return false;
        }
        let moved = matches!(
            &pat.kind,
            PatKind::TupleStruct(_, items) if matches!(
                items.as_slice(),
                [HirPat { kind: PatKind::Bind(ByRef::No, _, _, None), .. }]
            )
        );
        // A binding that may borrow dies with a temporary at the end of the
        // `let` (E0716) once the pattern is its own `let`.
        let mut bound = Vec::new();
        let borrows = bindings(pat, &mut bound).is_none()
            || bound_locals(&bound).iter().any(|local| {
                let ty = self.infcx.resolve(self.results.local_ty[local.index()]);
                !self.idiom_owned(ty, &mut Vec::new())
            });
        // By-value bindings take their values out of the scrutinee itself.
        let byval = bound
            .iter()
            .all(|pat| matches!(pat.kind, PatKind::Bind(ByRef::No, ..)));
        temps.ids.iter().all(|&id| {
            (moved && id == scrutinee.id)
                || self.idiom_ty(id).is_some_and(|ty| {
                    self.idiom_inert(ty, &mut Vec::new())
                        && (!borrows
                            || (byval && id == scrutinee.id)
                            || matches!(self.tcx().kind_ref(ty), TyKind::Ref(..)))
                })
        })
    }

    /// Whether `ty` holds no reference, so nothing it holds is borrowed.
    fn idiom_owned(&self, ty: Ty, seen: &mut Vec<Ty>) -> bool {
        if seen.contains(&ty) {
            return true;
        }
        seen.push(ty);
        let owned = match self.tcx().kind(ty) {
            TyKind::Bool
            | TyKind::Char
            | TyKind::Int(..)
            | TyKind::Uint(..)
            | TyKind::Float(..) => true,
            TyKind::Adt(def, substs) => {
                substs.tys().all(|item| self.idiom_owned(item, seen))
                    && if self.ctxt.drop_impl(def).is_some() {
                        self.idiom_std_def(def)
                    } else {
                        self.ctxt.adt_def(def).is_some_and(|adt| {
                            adt.variants.iter().all(|variant| {
                                variant.fields.iter().all(|field| {
                                    self.idiom_owned(self.ctxt.field_ty(field, &substs), seen)
                                })
                            })
                        })
                    }
            }
            TyKind::Tuple(items) => items.iter().all(|&item| self.idiom_owned(item, seen)),
            TyKind::Array(item, _) => self.idiom_owned(item, seen),
            _ => false,
        };
        seen.pop();
        owned
    }

    /// Whether `block` from statement `from` on uses a name of `locals` that
    /// means something bound before `lo`: a binding moved there would take it.
    fn idiom_shadows(
        &self,
        body: &Body,
        block: &HirBlock,
        from: usize,
        locals: &[LocalId],
        lo: u32,
        also: Option<&HirExpr>,
    ) -> bool {
        let names: Vec<_> = locals
            .iter()
            .filter_map(|&local| body.local(local).name)
            .collect();
        let mut uses = Names {
            pkg: self.ctxt.pkg(),
            locals: Vec::new(),
            defs: Vec::new(),
        };
        for stmt in block.stmts.iter().skip(from) {
            uses.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            uses.walk_expr(tail);
        }
        if let Some(also) = also {
            uses.walk_expr(also);
        }
        let pkg = self.ctxt.pkg();
        uses.locals.iter().any(|&local| {
            let data = body.local(local);
            data.span.lo < lo && data.name.is_some_and(|name| names.contains(&name))
        }) || uses.defs.iter().any(|&(id, span)| {
            let name = pkg.def(id).name;
            names.contains(&name) && (span.hi - span.lo) as usize == name.as_str().len()
        })
    }

    /// Whether the body is `std`'s own: the advice is for the package
    /// being built.
    fn idiom_in_std(&self) -> bool {
        self.idiom_std_def(self.owner)
    }

    /// Whether `std` defines `id`.
    pub(super) fn idiom_std_def(&self, id: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        // The ancestor that sits directly under the root.
        let top = |mut id| {
            while let Some(parent) = pkg.def(id).parent {
                if pkg.def(parent).parent.is_none() {
                    break;
                }
                id = parent;
            }
            id
        };
        self.ctxt
            .lang_item("Option")
            .is_some_and(|option| top(option) == top(id))
    }

    /// Note `String::from("…")` checked against a `String`: the literal
    /// alone would be that `String` (SPEC §5.8).
    pub(super) fn idiom_string_from(&mut self, expr: &HirExpr, natural: Ty) {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return;
        };
        let ([arg], ExprKind::Res(Res::Def(id), None)) = (args.as_slice(), &callee.kind) else {
            return;
        };
        if !matches!(arg.kind, ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_))) {
            return;
        }
        let data = self.ctxt.pkg().def(*id);
        if data.name.as_str() == "from"
            && data.kind == DefKind::AssocFn
            && self.is_string(Some(natural))
            && self.idiom_std_def(*id)
        {
            self.string_froms.push((expr.span, arg.span));
        }
    }

    fn idiom_ty(&self, id: NodeId) -> Option<Ty> {
        let ty = self.results.expr_ty.get(&self.hir(id))?;
        Some(self.infcx.resolve(*ty))
    }

    /// Whether the expression's type was changed where it is used.
    fn idiom_coerced(&self, id: NodeId) -> bool {
        let key = self.hir(id);
        self.results.unsized_from.contains_key(&key)
            || self.results.ref_coerced_from.contains_key(&key)
            || self.results.reified_from.contains_key(&key)
            || self.results.string_literals.contains(&key)
    }

    /// `std`'s `Option` or `Result`, with its first argument.
    fn idiom_adt(&self, ty: Ty) -> Option<(&'static str, Option<Ty>)> {
        let TyKind::Adt(id, substs) = self.tcx().kind(ty) else {
            return None;
        };
        let name = self.ctxt.lang_name(id)?;
        let first = substs.tys().next();
        matches!(name, "Option" | "Result").then_some((name, first))
    }

    fn idiom_variant(&self, res: Res, owner: &str, name: &str) -> bool {
        let Res::Def(id) = res else {
            return false;
        };
        let data = self.ctxt.pkg().def(id);
        data.kind == DefKind::Variant
            && data.name.as_str() == name
            && data
                .parent
                .is_some_and(|parent| self.ctxt.lang_name(parent) == Some(owner))
    }

    fn idiom_pat<'hir>(
        &self,
        pat: &'hir HirPat,
        owner: &str,
        name: &str,
    ) -> Option<&'hir [HirPat]> {
        match &pat.kind {
            PatKind::TupleStruct(res, inner) if self.idiom_variant(*res, owner, name) => {
                Some(inner)
            }
            PatKind::Res(res) if self.idiom_variant(*res, owner, name) => Some(&[]),
            _ => None,
        }
    }

    fn idiom_call<'hir>(
        &self,
        expr: &'hir HirExpr,
        owner: &str,
        name: &str,
    ) -> Option<&'hir HirExpr> {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return None;
        };
        let ExprKind::Res(res, None) = callee.kind else {
            return None;
        };
        match args.as_slice() {
            [arg] if self.idiom_variant(res, owner, name) => Some(arg),
            _ => None,
        }
    }

    /// Sort a two-armed `match` on an `Option` or a `Result` into its arms.
    fn idiom_arms<'hir>(&self, scrutinee: &HirExpr, arms: &'hir [HirArm]) -> Option<Arms<'hir>> {
        let [first, second] = arms else {
            return None;
        };
        if arms.iter().any(|arm| arm.guard.is_some() || arm.diverges) {
            return None;
        }
        let (name, payload) = self.idiom_adt(self.idiom_ty(scrutinee.id)?)?;
        // `?` and the methods take the value; a `match` on a place takes
        // only what its arms move out. The two agree for a temporary, and
        // for a local whose payload the `match` moves.
        let consumed = match &scrutinee.kind {
            ExprKind::Res(Res::Local(_), _) => {
                payload.is_some_and(|ty| !crate::solve::is_copy(self.ctxt, ty))
            }
            ExprKind::Res(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..)
            | ExprKind::Deref(_) => false,
            _ => true,
        };
        if !consumed {
            return None;
        }
        let result = name == "Result";
        let (good, bad) = if result {
            ("Ok", "Err")
        } else {
            ("Some", "None")
        };
        let (payload_arm, other, other_last) = if self.idiom_pat(&first.pat, name, good).is_some() {
            (first, second, true)
        } else {
            (second, first, false)
        };
        let [inner] = self.idiom_pat(&payload_arm.pat, name, good)? else {
            return None;
        };
        self.idiom_pat(&other.pat, name, bad)?;
        let yields = match &inner.kind {
            PatKind::Bind(ByRef::No, Mutability::Not, local, None) => {
                let value = sole(&payload_arm.body)?;
                if !is_local(value, *local) || self.idiom_coerced(value.id) {
                    return None;
                }
                true
            }
            PatKind::Wild | PatKind::Tuple(_) => {
                let empty = payload_arm.body.stmts.is_empty() && payload_arm.body.tail.is_none();
                let unit = payload.is_some_and(|ty| self.is_unit(ty));
                if !empty || !unit {
                    return None;
                }
                false
            }
            _ => return None,
        };
        Some(Arms {
            result,
            yields,
            other,
            other_last,
        })
    }

    fn idiom_match(&mut self, expr: &HirExpr, closure: Option<&HirExpr>) -> bool {
        let ExprKind::Match(scrutinee, arms) = &expr.kind else {
            return false;
        };
        let Some(found) = self.idiom_arms(scrutinee, arms) else {
            return false;
        };
        let (open, close) = if postfix_safe(scrutinee) {
            ("", "")
        } else {
            ("(", ")")
        };
        let head = Fix::replace(between(expr.span, scrutinee.span), open);
        let Some(value) = sole(&found.other.body) else {
            return false;
        };
        // What the other arm binds, for a `Result`.
        let bound = match &found.other.pat.kind {
            PatKind::TupleStruct(_, inner) => match inner.as_slice() {
                [pat] => Some(&pat.kind),
                _ => return false,
            },
            _ => None,
        };
        if let ExprKind::Return(Some(returned)) = &value.kind {
            // `Err(e) => return Err(e)` and `None => return None`.
            let same = match bound {
                Some(PatKind::Bind(ByRef::No, Mutability::Not, local, None)) => self
                    .idiom_call(returned, "Result", "Err")
                    .is_some_and(|arg| is_local(arg, *local) && !self.idiom_coerced(arg.id)),
                Some(_) => false,
                None => matches!(
                    returned.kind,
                    ExprKind::Res(res, None) if self.idiom_variant(res, "Option", "None")
                ),
            };
            if same && self.idiom_returns(closure, found.result) {
                let tail = Fix::replace(after(scrutinee.span, expr.span), format!("{close}?"));
                self.idiom(
                    scrutinee.span,
                    "question_mark",
                    format!(
                        "this `match` is `?`: it yields the value or returns the `{}`",
                        if found.result { "Err" } else { "None" }
                    ),
                    vec![head, tail],
                );
                return true;
            }
            if found.result {
                if !self.idiom_returns(closure, true) {
                    return false;
                }
                return self.idiom_map_err(expr, scrutinee, &found, returned, head, close);
            }
            // `None => return Err(e)`.
            if !found.yields || !found.other_last {
                return false;
            }
            let Some(error) = self.idiom_call(returned, "Result", "Err") else {
                return false;
            };
            if !self.idiom_returns(closure, true) {
                return false;
            }
            // Inside a closure nothing says what a part of the error is.
            if self.idiom_coerced_within(error) || !self.idiom_capturable(error, None) {
                return false;
            }
            let plain = matches!(
                error.kind,
                ExprKind::Lit(_) | ExprKind::Res(Res::Def(_), None)
            );
            let (method, before, end) = if plain {
                ("ok_or", ".ok_or(", ")?")
            } else {
                ("ok_or_else", ".ok_or_else(fn() { ", " })?")
            };
            self.idiom(
                scrutinee.span,
                method,
                format!("this `match` is `.{method}(…)?`"),
                vec![
                    head,
                    Fix::replace(gap(scrutinee.span, error.span), format!("{close}{before}")),
                    Fix::replace(after(error.span, expr.span), end),
                ],
            );
            return true;
        }
        // `None => fallback` and `Err(_) => fallback`.
        if !found.yields || !found.other_last || !matches!(bound, None | Some(PatKind::Wild)) {
            return false;
        }
        // A literal is coerced to the same type by `unwrap_or`'s parameter.
        let literal = match &value.kind {
            ExprKind::Lit(_) | ExprKind::Res(Res::Def(_), None) => true,
            ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Lit(_)),
            _ => false,
        };
        if !literal && self.idiom_coerced(value.id) {
            return false;
        }
        if literal {
            self.idiom(
                scrutinee.span,
                "unwrap_or",
                "this `match` is `.unwrap_or(…)`".to_string(),
                vec![
                    head,
                    Fix::replace(
                        gap(scrutinee.span, value.span),
                        format!("{close}.unwrap_or("),
                    ),
                    Fix::replace(after(value.span, expr.span), ")"),
                ],
            );
            true
        } else if self.idiom_empty_new(value) {
            self.idiom(
                scrutinee.span,
                "unwrap_or_default",
                "this `match` is `.unwrap_or_default()`".to_string(),
                vec![
                    head,
                    Fix::replace(
                        after(scrutinee.span, expr.span),
                        format!("{close}.unwrap_or_default()"),
                    ),
                ],
            );
            true
        } else if (!found.result || wild_err(&found.other.pat))
            && !self.idiom_coerced_within(value)
            && self.idiom_capturable(value, None)
        {
            // The closure runs only on the miss, as the arm did. A `Result`'s
            // takes the error, as `_`.
            let param = if found.result { "_" } else { "" };
            self.idiom(
                scrutinee.span,
                "unwrap_or_else",
                "this `match` is `.unwrap_or_else(…)`".to_string(),
                vec![
                    head,
                    Fix::replace(
                        gap(scrutinee.span, value.span),
                        format!("{close}.unwrap_or_else(fn({param}) {{ "),
                    ),
                    Fix::replace(after(value.span, expr.span), " })"),
                ],
            );
            true
        } else {
            false
        }
    }

    /// Whether `?` there would see a `Result` (or `Option`) return type: the
    /// fn's, or the innermost closure's, which must be written: inference
    /// settles an unwritten one only after the `?` (E0717 for `Option`, and
    /// a `Result` one may owe its error type to the `return` removed).
    fn idiom_returns(&self, closure: Option<&HirExpr>, result: bool) -> bool {
        let ty = match closure {
            None => self
                .ctxt
                .fn_sig(self.owner)
                .map(|sig| self.infcx.resolve(sig.output)),
            Some(expr) => {
                let ExprKind::Closure(_, _, written, def) = &expr.kind else {
                    return false;
                };
                if written.is_none() {
                    return false;
                }
                self.results
                    .closure_sigs
                    .get(def)
                    .map(|(_, ret)| self.infcx.resolve(*ret))
            }
        };
        let name = if result { "Result" } else { "Option" };
        ty.and_then(|ty| self.idiom_adt(ty))
            .is_some_and(|(found, _)| found == name)
    }

    /// `String::new()` or `Vec::new()`.
    fn idiom_empty_new(&self, expr: &HirExpr) -> bool {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return false;
        };
        let ExprKind::Res(Res::Def(id), _) = callee.kind else {
            return false;
        };
        if !args.is_empty() || self.ctxt.pkg().def(id).name.as_str() != "new" {
            return false;
        }
        let Some(ty) = self.idiom_ty(expr.id) else {
            return false;
        };
        matches!(
            self.tcx().kind(ty),
            TyKind::Adt(adt, _) if matches!(self.ctxt.lang_name(adt), Some("String" | "Vec"))
        )
    }

    /// Whether `expr` means the same inside a closure that runs at most
    /// once: no control flow, and no local used by value unless it is `Copy`
    /// or `own`, the closure's parameter.
    fn idiom_capturable(&self, expr: &HirExpr, own: Option<LocalId>) -> bool {
        let all = |items: &[HirExpr]| items.iter().all(|item| self.idiom_capturable(item, own));
        match &expr.kind {
            ExprKind::Lit(_) | ExprKind::Res(Res::Def(_), _) => true,
            ExprKind::Res(Res::Local(local), _) if Some(*local) == own => true,
            ExprKind::Res(Res::Local(local), _) => {
                let ty = self.infcx.resolve(self.results.local_ty[local.index()]);
                matches!(
                    self.tcx().kind_ref(ty),
                    TyKind::Int(_)
                        | TyKind::Uint(_)
                        | TyKind::Float(_)
                        | TyKind::Bool
                        | TyKind::Char
                        | TyKind::Ref(_, Mutability::Not, _)
                )
            }
            ExprKind::Call(callee, args) => self.idiom_capturable(callee, own) && all(args),
            ExprKind::MethodCall(receiver, _, _, args) => {
                self.idiom_capturable(receiver, own) && all(args)
            }
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Ref(Mutability::Not, inner)
            | ExprKind::Deref(inner)
            | ExprKind::Unary(_, inner)
            | ExprKind::Cast(inner, _) => self.idiom_capturable(inner, own),
            ExprKind::Binary(_, left, right) | ExprKind::Index(left, right) => {
                self.idiom_capturable(left, own) && self.idiom_capturable(right, own)
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => all(items),
            ExprKind::StructLit(_, _, fields, None) => fields
                .iter()
                .all(|(_, value)| self.idiom_capturable(value, own)),
            _ => false,
        }
    }

    /// The body of `From<TryFromIntError>` for local `error`, `why` the
    /// error: by `From<String>`, `From<&str>` (as `.into()`), or an inherent `new` of a
    /// message, or of a message and a code (an integer is `500`; a
    /// `&'static str` is the module's one `&str` const).
    fn idiom_error_ctor(&self, error: DefId) -> Option<String> {
        let tcx = self.tcx();
        let pkg = self.ctxt.pkg();
        let name = pkg.def(error).name.as_str();
        // `Some(true)` for `String`, `Some(false)` for `&str`.
        let text = |ty: Ty| match tcx.kind(ty) {
            TyKind::Adt(id, _) => (self.ctxt.lang_name(id) == Some("String")).then_some(true),
            TyKind::Ref(_, Mutability::Not, inner) => {
                matches!(tcx.kind_ref(inner), TyKind::Str).then_some(false)
            }
            _ => None,
        };
        let is_error = |ty: Ty| matches!(tcx.kind(ty), TyKind::Adt(id, _) if id == error);
        let from = crate::probe::named(self.ctxt, "From", DefKind::Trait);
        let mut found: [Option<String>; 4] = Default::default();
        for &id in crate::probe::impls(self.ctxt) {
            if let Some(reference) = self.ctxt.impl_trait_ref(id) {
                if Some(reference.trait_) == from && is_error(reference.self_ty) {
                    if let Some(string) = reference.substs.tys().next().and_then(text) {
                        let rule = usize::from(!string);
                        // `E::from` would find this very impl's `from`.
                        let text = if string { "" } else { ".as_str()" };
                        found[rule] = Some(format!("why.to_string(){text}.into()"));
                    }
                }
                continue;
            }
            if !self.ctxt.type_of(id).is_some_and(is_error) {
                continue;
            }
            for &child in pkg.children(id) {
                let data = pkg.def(child);
                if data.kind != DefKind::AssocFn || data.name.as_str() != "new" {
                    continue;
                }
                let Some(sig) = self.ctxt.fn_sig(child) else {
                    continue;
                };
                if sig.has_self || !is_error(sig.output) {
                    continue;
                }
                match sig.inputs[..] {
                    [only] => {
                        if let Some(string) = text(only) {
                            let message = if string { "" } else { "&" };
                            found[2] = Some(format!("{name}::new({message}why.to_string())"));
                        }
                    }
                    [a, b] => {
                        // The message: the `String`, else the non-`'static` `&str`.
                        let at = match [text(a), text(b)] {
                            [Some(true), Some(true)] | [None, None] => continue,
                            [Some(true), _] | [Some(false), None] => 0,
                            [_, Some(true)] | [None, Some(false)] => 1,
                            [Some(false), Some(false)] => {
                                match (self.idiom_static_str(a), self.idiom_static_str(b)) {
                                    (false, true) => 0,
                                    (true, false) => 1,
                                    _ => continue,
                                }
                            }
                        };
                        let Some(code) = self.idiom_error_arg([a, b][1 - at], error) else {
                            continue;
                        };
                        let string = text([a, b][at]).expect("a message");
                        let mut both = [code.clone(), code];
                        both[at] = format!("{}why.to_string()", if string { "" } else { "&" });
                        found[3] = Some(format!("{name}::new({}, {})", both[0], both[1]));
                    }
                    _ => {}
                }
            }
        }
        found.into_iter().flatten().next()
    }

    /// Whether `ty` is `&'static str`.
    fn idiom_static_str(&self, ty: Ty) -> bool {
        matches!(self.tcx().kind(ty), TyKind::Ref(shiba_types::Region::Static, Mutability::Not, inner)
            if matches!(self.tcx().kind(inner), TyKind::Str))
    }

    /// The code argument a `new` of `error` takes in parameter `ty`: `500`
    /// for an integer that holds it, else for `&'static str` the one `&str`
    /// const of `error`'s module.
    fn idiom_error_arg(&self, ty: Ty, error: DefId) -> Option<String> {
        if let Some(((lo, hi), _)) = int_range(self.tcx().kind(ty)) {
            return (lo <= 500 && 500 <= hi).then(|| "500".to_string());
        }
        if !self.idiom_static_str(ty) {
            return None;
        }
        let pkg = self.ctxt.pkg();
        let module = pkg.def(error).parent?;
        let consts: Vec<DefId> = pkg
            .children(module)
            .iter()
            .copied()
            .filter(|&id| pkg.def(id).kind == DefKind::Const)
            .filter(|&id| {
                self.ctxt.type_of(id).is_some_and(|ty| {
                    matches!(self.tcx().kind(ty), TyKind::Ref(_, Mutability::Not, inner)
                        if matches!(self.tcx().kind(inner), TyKind::Str))
                })
            })
            .collect();
        match consts[..] {
            [only] => Some(pkg.def(only).name.as_str().to_string()),
            _ => None,
        }
    }

    /// `W0008` `byte_literal`: a `u8` compared with a number that is a
    /// printable ASCII byte; control bytes like `0` stay numbers.
    fn idiom_byte_compare(&mut self, expr: &HirExpr) {
        let ExprKind::Binary(_, left, right) = &expr.kind else {
            return;
        };
        for (lit, other) in [(left, right), (right, left)] {
            // `b - 48 < 10` is arithmetic, not a byte.
            if matches!(other.kind, ExprKind::Binary(..) | ExprKind::Unary(..)) {
                continue;
            }
            let is_u8 = self
                .idiom_ty(lit.id)
                .is_some_and(|ty| matches!(self.tcx().kind_ref(ty), TyKind::Uint(UintTy::U8)));
            if is_u8 {
                self.idiom_byte_lit(lit.span, &lit.kind);
            }
        }
    }

    /// The `u8` literals of a `match`'s arm patterns, ranges included.
    fn idiom_byte_arms(&mut self, expr: &HirExpr) {
        let ExprKind::Match(_, arms) = &expr.kind else {
            return;
        };
        let mut lits: Vec<&HirPat> = Vec::new();
        for arm in arms {
            pat_lits(&arm.pat, &mut lits);
        }
        for pat in lits {
            let key = self.hir(pat.id);
            let is_u8 = self.results.pat_ty.get(&key).is_some_and(|ty| {
                let ty = self.infcx.resolve(*ty);
                matches!(self.tcx().kind_ref(ty), TyKind::Uint(UintTy::U8))
            });
            if let (true, PatKind::Lit(lit)) = (is_u8, &pat.kind) {
                self.idiom_byte_int(pat.span, lit);
            }
        }
    }

    fn idiom_byte_lit(&mut self, span: Span, kind: &ExprKind) {
        if let ExprKind::Lit(lit) = kind {
            self.idiom_byte_int(span, lit);
        }
    }

    /// Report an unsuffixed decimal `u8` literal that has a byte spelling.
    fn idiom_byte_int(&mut self, span: Span, lit: &Lit) {
        let Some(text) = byte_text(span, lit) else {
            return;
        };
        if self.idiom_touched(span) {
            return;
        }
        self.idiom(
            span,
            "byte_literal",
            format!("`{text}` says which byte this is"),
            vec![Fix::replace(span, text)],
        );
    }

    /// `W0008` `forward_fn`: a closure that only calls a plain `fn` with its
    /// own parameters, in order, is that `fn`.
    fn idiom_forward_fn(&mut self, expr: &HirExpr) {
        let ExprKind::Closure(_, params, _, def) = &expr.kind else {
            return;
        };
        let block = self.ctxt.pkg().closure_block(*def);
        let Some(tail) = block.tail.as_ref().filter(|_| block.stmts.is_empty()) else {
            return;
        };
        let ExprKind::Call(callee, args) = &tail.kind else {
            return;
        };
        let ExprKind::Res(Res::Def(f), None) = &callee.kind else {
            return;
        };
        if self.ctxt.pkg().def(*f).kind != DefKind::Fn
            || !self.ctxt.generics_of(*f).params.is_empty()
        {
            return;
        }
        let Some(sig) = self.ctxt.fn_sig(*f) else {
            return;
        };
        let Some((tys, ret)) = self.results.closure_sigs.get(def) else {
            return;
        };
        let same = params.len() == args.len()
            && params.len() == sig.inputs.len()
            && !sig.is_unsafe
            && sig.abi.is_none()
            && self.infcx.resolve(*ret) == sig.output
            && !self.idiom_coerced(tail.id)
            && self.results.closure_captures.get(def).is_none_or(Vec::is_empty)
            && params.iter().zip(args).zip(tys.iter().zip(&sig.inputs)).all(
                |((param, arg), (ty, input))| {
                    matches!(
                        (&param.pat.kind, &arg.kind),
                        (PatKind::Bind(ByRef::No, _, local, None), ExprKind::Res(Res::Local(used), None))
                            if local == used
                    ) && self.infcx.resolve(*ty) == *input
                },
            );
        if !same || self.idiom_touched(expr.span) {
            return;
        }
        self.idiom(
            expr.span,
            "forward_fn",
            "the function itself does what this closure forwards to".to_string(),
            vec![
                Fix::replace(between(expr.span, callee.span), ""),
                Fix::replace(after(callee.span, expr.span), ""),
            ],
        );
    }

    /// `fn(x: T) -> R { … }` where the expected signature already says `T`
    /// and `R`.
    fn idiom_closure_annotation(&mut self, expr: &HirExpr) {
        let ExprKind::Closure(is_move, params, ret, def) = &expr.kind else {
            return;
        };
        let Some((redundant, ret_redundant)) = self.closure_redundant.get(def).cloned() else {
            return;
        };
        // `|x: T|` is shorter than `fn(x: T)`: its `W0006` rewrite goes first.
        let (anchor, head) = match (params.first(), ret) {
            (Some(param), _) => (param.span.lo, "fn(".len()),
            (None, Some(ret)) => (ret.span.lo, "fn() -> ".len()),
            (None, None) => return,
        };
        let head = head + if *is_move { "move ".len() } else { 0 };
        if ((anchor - expr.span.lo) as usize) < head || self.idiom_touched(expr.span) {
            return;
        }
        let fixes = match ret.as_ref().filter(|_| ret_redundant) {
            // No span holds the `)` (or `|`) before `->`: write the head anew.
            Some(ret) => {
                let mut head = String::from(if *is_move { "move fn(" } else { "fn(" });
                for (index, param) in params.iter().enumerate() {
                    if index > 0 {
                        head.push_str(", ");
                    }
                    let name = Span::new(param.span.file, param.span.lo, param.pat.span.hi);
                    head.push_str(&source_mark(name));
                    if let Some(ty) = param.ty.as_ref().filter(|_| !redundant.contains(&index)) {
                        head.push_str(": ");
                        head.push_str(&source_mark(ty.span));
                    }
                }
                head.push(')');
                vec![Fix::replace(
                    Span::new(expr.span.file, expr.span.lo, ret.span.hi),
                    head,
                )]
            }
            None => redundant
                .iter()
                .filter_map(|&index| {
                    let param = &params[index];
                    Some(Fix::replace(
                        after(param.pat.span, param.ty.as_ref()?.span),
                        "",
                    ))
                })
                .collect(),
        };
        let what = match (redundant.is_empty(), ret_redundant) {
            (false, true) => "these parameter and return types",
            (false, false) if redundant.len() > 1 => "these parameter types",
            (false, false) => "this parameter type",
            _ => "this return type",
        };
        self.idiom(
            expr.span,
            "closure_annotation",
            format!("the expected signature already gives {what}"),
            fixes,
        );
    }

    /// Whether a body's rewrites already touch `span`.
    fn idiom_touched(&self, span: Span) -> bool {
        self.idiom_spans
            .iter()
            .any(|done| done.file == span.file && done.lo < span.hi && span.lo < done.hi)
    }

    /// The receiver kind of a method call: `Some(Not)` for `&self`,
    /// `Some(Mut)` for `&mut self`, `None` by value or unknown.
    fn idiom_receiver(&self, call: &HirExpr) -> Option<Mutability> {
        let resolution = self.results.method_resolutions.get(&self.hir(call.id))?;
        let sig = self.ctxt.fn_sig(resolution.def)?;
        if !sig.has_self {
            return None;
        }
        match self.tcx().kind(*sig.inputs.first()?) {
            TyKind::Ref(_, mutability, _) => Some(mutability),
            _ => None,
        }
    }

    /// Whether any part of `expr` was coerced, a `&e` to what `e` derefs to
    /// included: in a closure nothing would coerce it.
    fn idiom_coerced_within(&self, expr: &HirExpr) -> bool {
        let mut parts = Refs {
            pkg: self.ctxt.pkg(),
            ids: Vec::new(),
            refs: Vec::new(),
            args: Vec::new(),
        };
        parts.walk_expr(expr);
        let own = |id: &NodeId| !parts.args.contains(id);
        parts.ids.iter().any(|id| own(id) && self.idiom_coerced(*id))
            || parts.refs.iter().filter(|(whole, _)| own(whole)).any(|(whole, inner)| {
                let (Some(whole), Some(inner)) = (self.idiom_ty(*whole), self.idiom_ty(*inner)) else {
                    return true;
                };
                !matches!(self.tcx().kind(whole), TyKind::Ref(_, _, pointee) if self.infcx.resolve(pointee) == inner)
            })
    }

    fn idiom_copy(&self, id: NodeId) -> bool {
        self.idiom_ty(id)
            .is_some_and(|ty| crate::solve::is_copy(self.ctxt, ty))
    }

    /// Whether the place whose chain ends at `top`, used by `parent`, may
    /// change it: assigned, borrowed `mut`, the receiver of a `&mut self`
    /// method, or moved.
    fn idiom_changes(&self, top: &HirExpr, parent: Option<&HirExpr>) -> bool {
        let Some(parent) = parent else {
            return !self.idiom_copy(top.id);
        };
        match &parent.kind {
            ExprKind::Assign(_, target, _) if target.id == top.id => true,
            ExprKind::Ref(Mutability::Mut, _) => true,
            ExprKind::Ref(Mutability::Not, _) => false,
            ExprKind::MethodCall(receiver, ..) if receiver.id == top.id => {
                match self.idiom_receiver(parent) {
                    Some(Mutability::Not) => false,
                    Some(Mutability::Mut) => true,
                    None => !self.idiom_copy(top.id),
                }
            }
            ExprKind::Match(scrutinee, _) if scrutinee.id == top.id => false,
            ExprKind::Binary(
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge,
                ..,
            ) => false,
            _ => !self.idiom_copy(top.id),
        }
    }

    /// `thread::sleep` directly in a `loop`/`while` that leaves on a call:
    /// polling what a std primitive waits on. No fix.
    fn idiom_sleep_poll(&mut self, call: &HirExpr, looped: &HirExpr) {
        let pkg = self.ctxt.pkg();
        let ExprKind::Call(callee, _) = &call.kind else {
            return;
        };
        let ExprKind::Res(Res::Def(id), _) = callee.kind else {
            return;
        };
        let parent = pkg
            .def(id)
            .parent
            .map(|parent| pkg.def(parent).name.as_str());
        if pkg.def(id).name.as_str() != "sleep"
            || parent != Some("thread")
            || !self.idiom_std_def(id)
            || self.idiom_in_test()
        {
            return;
        }
        let mut exits = Exits {
            pkg,
            conds: Vec::new(),
            loops: 0,
        };
        let body = match &looped.kind {
            ExprKind::Loop(_, body) => body,
            ExprKind::While(_, cond, body) => {
                exits.conds.push(cond);
                body
            }
            _ => return,
        };
        // A statement of the body itself, not under an `if` or `match`.
        let direct = body.stmts.iter().any(|stmt| match &stmt.kind {
            StmtKind::Expr(expr) => expr.id == call.id,
            _ => false,
        }) || body.tail.as_ref().is_some_and(|tail| tail.id == call.id);
        if !direct {
            return;
        }
        exits.walk_block(body);
        let mut calls = Calls {
            pkg,
            found: Vec::new(),
        };
        for cond in &exits.conds {
            calls.walk_expr(cond);
        }
        // Each primitive's replacement, in the hint's order.
        let mut wanted = [false; 4];
        let mut shared = false;
        let mut bounded = false;
        for found in &calls.found {
            let (def, method) = match &found.kind {
                ExprKind::MethodCall(..) => {
                    let Some(resolution) = self.results.method_resolutions.get(&self.hir(found.id))
                    else {
                        shared = true;
                        continue;
                    };
                    (resolution.def, true)
                }
                ExprKind::Call(callee, _) => {
                    let ExprKind::Res(Res::Def(def), _) = callee.kind else {
                        shared = true;
                        continue;
                    };
                    (def, false)
                }
                _ => continue,
            };
            let data = pkg.def(def);
            let name = data.name.as_str();
            let std = self.idiom_std_def(def);
            let owner = data
                .parent
                .and_then(|impl_id| self.ctxt.type_of(impl_id))
                .and_then(|ty| match self.tcx().kind(ty) {
                    TyKind::Adt(adt, _) => Some(pkg.def(adt).name.as_str()),
                    _ => None,
                });
            // Clocks and `Duration`s are not shared state, and a condition
            // that reads a clock bounds the wait.
            let time = name == "elapsed" || name.starts_with("now") || owner == Some("Duration");
            if std
                && (name == "elapsed" || name == "now")
                && matches!(owner, Some("Instant" | "SystemTime"))
            {
                bounded = true;
            }
            if matches!(data.kind, DefKind::Variant | DefKind::Struct) || (std && time) {
                continue;
            }
            shared = true;
            if !method || !std {
                continue;
            }
            match (owner, name) {
                (Some("Child"), "try_wait") => wanted[0] = true,
                (Some("Signals"), "try_next") => wanted[1] = true,
                (Some(atomic), "load" | "swap") if atomic.starts_with("Atomic") => {
                    wanted[2] = true;
                }
                (Some("Mutex"), "lock") => wanted[3] = true,
                _ => {}
            }
        }
        if !shared || bounded {
            return;
        }
        if !wanted.contains(&true) {
            wanted = [true; 4];
        }
        let names = [
            "`Child::wait_timeout`",
            "`Signals::wait_timeout`",
            "`sync::Notify` (`notify_one` where it is set, `notified_timeout` here)",
            "`Condvar::wait_timeout` on that mutex",
        ];
        let names: Vec<&str> = names
            .iter()
            .zip(wanted)
            .filter_map(|(name, on)| on.then_some(*name))
            .collect();
        let message = "`thread::sleep` in a loop that polls shared state";
        let note = format!("wait on {} instead", names.join(" or "));
        let diag = Diagnostic::warning(codes::W0008, call.span, message)
            .with_extra("idiom", "sleep_poll")
            .with_extra("note", note);
        self.sink.emit(diag);
    }

    /// `s[i..]` over a `str` with `i += 1` in the same loop slices at
    /// bytes and panics inside a multi-byte character; `recv_timeout` beside
    /// `is_cancelled` in one loop is a poll `Select` waits for. No fix.
    fn idiom_loop_lints(&mut self, looped: &HirExpr) {
        let pkg = self.ctxt.pkg();
        let body = match &looped.kind {
            ExprKind::Loop(_, body) | ExprKind::While(_, _, body) => body,
            _ => return,
        };
        if self.idiom_in_test() {
            return;
        }
        let mut parts = LoopParts {
            pkg,
            indexes: Vec::new(),
            steps: Vec::new(),
            methods: Vec::new(),
        };
        parts.walk_block(body);
        if let ExprKind::While(_, cond, _) = &looped.kind {
            parts.walk_expr(cond);
        }
        let is_text = |this: &Self, id: NodeId| {
            let Some(mut ty) = this.idiom_ty(id) else {
                return false;
            };
            while let TyKind::Ref(_, _, inner) = this.tcx().kind(ty) {
                ty = inner;
            }
            match this.tcx().kind(ty) {
                TyKind::Str => true,
                TyKind::Adt(adt, _) => this.ctxt.pkg().def(adt).name.as_str() == "String",
                _ => false,
            }
        };
        for index in &parts.indexes {
            let ExprKind::Index(base, at) = &index.kind else {
                continue;
            };
            let ExprKind::Range(Some(lo), _, _) = &at.kind else {
                continue;
            };
            let ExprKind::Res(Res::Local(local), _) = lo.kind else {
                continue;
            };
            if parts.steps.contains(&local) && is_text(self, base.id) {
                let diag = Diagnostic::warning(
                    codes::W0008,
                    index.span,
                    "slicing a `str` at an index stepped by 1 may panic on non-ASCII text",
                )
                .with_extra("idiom", "byte_step_slice")
                .with_extra("note", "use `as_bytes()` or `char_indices()`");
                self.sink.emit(diag);
            }
        }
        let method = |this: &Self, name: &str| {
            parts.methods.iter().any(|call| {
                let ExprKind::MethodCall(_, ident, _, _) = &call.kind else {
                    return false;
                };
                ident.name.as_str() == name
                    && this
                        .results
                        .method_resolutions
                        .get(&this.hir(call.id))
                        .is_some_and(|resolution| this.idiom_std_def(resolution.def))
            })
        };
        let cancelled = parts.methods.iter().any(|call| {
            matches!(&call.kind, ExprKind::MethodCall(_, ident, _, _) if ident.name.as_str() == "is_cancelled")
        });
        if method(self, "recv_timeout") && cancelled {
            let diag = Diagnostic::warning(
                codes::W0008,
                looped.span,
                "this loop polls `recv_timeout` and `is_cancelled`",
            )
            .with_extra("idiom", "poll_select")
            .with_extra(
                "note",
                "wait on both with `Select` (a `CancelToken` receiver is one of its sources)",
            );
            self.sink.emit(diag);
        }
    }

    /// Whether the body is a `#[test]` fn or in a `cfg(test)` module.
    fn idiom_in_test(&self) -> bool {
        let pkg = self.ctxt.pkg();
        let mut at = Some(self.owner);
        while let Some(id) = at {
            let data = pkg.def(id);
            let test = data.attrs.iter().any(|attr| match attr.name.name.as_str() {
                "test" => true,
                "cfg" => attr.args.iter().any(|arg| arg.name.name.as_str() == "test"),
                _ => false,
            });
            if test {
                return true;
            }
            at = data.parent;
        }
        false
    }

    fn idiom(&mut self, span: Span, name: &'static str, message: String, fixes: Vec<Fix>) {
        let lo = fixes.iter().map(|fix| fix.span.lo).min();
        let hi = fixes.iter().map(|fix| fix.span.hi).max();
        if let (Some(lo), Some(hi)) = (lo, hi) {
            self.idiom_spans.push(Span::new(span.file, lo, hi));
        }
        self.idiom_emit(span, name, message, fixes);
    }

    /// [`Self::idiom`] for a rewrite a loop's may surround.
    /// `v.as_u64().unwrap_or(0) - 1` on a `json`/`toml` `Value` getter
    /// traps (P0002) on overflow with the document's number; widen or check
    /// first. No fix.
    fn idiom_json_arith(&mut self, expr: &HirExpr) {
        let ExprKind::Binary(_, left, right) = &expr.kind else {
            return;
        };
        if self.idiom_in_test() {
            return;
        }
        let getter = |this: &Self, side: &HirExpr| {
            let ExprKind::MethodCall(recv, outer, _, _) = &side.kind else {
                return false;
            };
            if !matches!(
                outer.name.as_str(),
                "unwrap" | "expect" | "unwrap_or" | "unwrap_or_default"
            ) {
                return false;
            }
            let ExprKind::MethodCall(value, inner, _, _) = &recv.kind else {
                return false;
            };
            matches!(
                inner.name.as_str(),
                "as_u64" | "as_i64" | "as_integer" | "as_usize" | "as_u32" | "as_i32"
            ) && this.idiom_ty(value.id).is_some_and(|mut ty| {
                while let TyKind::Ref(_, _, inner) = this.tcx().kind(ty) {
                    ty = inner;
                }
                matches!(this.tcx().kind(ty), TyKind::Adt(def, _)
                    if this.ctxt.pkg().def(def).name.as_str() == "Value")
            })
        };
        if getter(self, left) || getter(self, right) {
            let diag = Diagnostic::warning(
                codes::W0008,
                expr.span,
                "arithmetic on a number read from a `Value` traps on overflow (`P0002`)",
            )
            .with_extra("idiom", "json_arith")
            .with_extra(
                "note",
                "use `checked_*`/`saturating_*`, or `u128`/`i128` first",
            );
            self.sink.emit(diag);
        }
    }

    fn idiom_emit(&mut self, span: Span, name: &'static str, message: String, fixes: Vec<Fix>) {
        let mut diag = Diagnostic::warning(codes::W0008, span, message).with_extra("idiom", name);
        for mut fix in fixes {
            if fix.text.contains('\u{1}') {
                fix.text = relative_source_marks(&fix.text, fix.span.lo);
            }
            diag = diag.with_fix(fix);
        }
        self.sink.emit(diag);
    }
}

/// The byte literal an unsuffixed decimal integer at `span` is: printable
/// ASCII or `\n` `\r` `\t` `\0`.
fn byte_text(span: Span, lit: &Lit) -> Option<String> {
    let Lit::Int {
        value,
        suffix: None,
    } = lit
    else {
        return None;
    };
    // Only plain decimal: `0x2e` is deliberate, `b'.'` is suffixed.
    if span.hi - span.lo != value.to_string().len() as u32 {
        return None;
    }
    Some(match *value {
        0x27 => "b'\\''".to_string(),
        0x5c => "b'\\\\'".to_string(),
        0x20..=0x7e => format!("b'{}'", *value as u8 as char),
        _ => return None,
    })
}

/// The literal patterns of `pat`; a range's bounds only when both are bytes.
fn pat_lits<'hir>(pat: &'hir HirPat, out: &mut Vec<&'hir HirPat>) {
    let byte =
        |pat: &HirPat| matches!(&pat.kind, PatKind::Lit(lit) if byte_text(pat.span, lit).is_some());
    match &pat.kind {
        PatKind::Lit(_) => out.push(pat),
        PatKind::Range(lo, hi, _) => {
            if byte(lo) && byte(hi) {
                out.push(lo);
                out.push(hi);
            }
        }
        PatKind::Bind(_, _, _, Some(sub)) | PatKind::Ref(_, sub) => pat_lits(sub, out),
        PatKind::TupleStruct(_, items)
        | PatKind::Tuple(items)
        | PatKind::Slice(items)
        | PatKind::Or(items) => {
            for item in items {
                pat_lits(item, out);
            }
        }
        PatKind::Struct(_, fields, _) => {
            for (_, item) in fields {
                pat_lits(item, out);
            }
        }
        _ => {}
    }
}

/// The local or `self` a chain of field reads and dereferences starts at.
fn place_root_res(mut expr: &HirExpr) -> Option<Res> {
    loop {
        match &expr.kind {
            ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) | ExprKind::Deref(inner) => {
                expr = inner;
            }
            ExprKind::Res(res @ (Res::Local(_) | Res::SelfValue), _) => return Some(*res),
            _ => return None,
        }
    }
}

/// The `json` reads by literal key under an expression: `v.get_str("k")`
/// and the rest, a local fn's `f(v, "k")` (with the fn), and those of a
/// `let` local it names, with their receivers.
struct JsonReads<'hir, 'a> {
    pkg: &'hir Package,
    lets: &'a [(LocalId, &'hir HirExpr)],
    /// The `let` locals read through, and how deep under one this is.
    seen: Vec<LocalId>,
    via: usize,
    /// Each read, its helper fn, and whether it is under a `let`.
    reads: Vec<(&'hir HirExpr, String, Option<DefId>, bool)>,
}

impl<'hir> Visitor<'hir> for JsonReads<'hir, '_> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        // A nested struct is read on its own; a field of a struct value
        // (`peer.ip` of `let peer = lookup(&key_read)`) is not a read.
        if matches!(expr.kind, ExprKind::StructLit(..) | ExprKind::Field(..)) {
            return;
        }
        if let ExprKind::MethodCall(receiver, name, _, args) = &expr.kind {
            const GETS: [&str; 7] = [
                "get",
                "get_str",
                "get_i64",
                "get_u64",
                "get_bool",
                "get_array",
                "get_object",
            ];
            if let [arg] = args.as_slice() {
                if let ExprKind::Lit(Lit::Str(key)) = &arg.kind {
                    if GETS.contains(&name.name.as_str()) {
                        let via = self.via > 0;
                        self.reads
                            .push((receiver, key.as_str().to_string(), None, via));
                        self.receiver(receiver);
                    }
                }
            }
        }
        match &expr.kind {
            ExprKind::Call(callee, args) => {
                if let (ExprKind::Res(Res::Def(id), None), [value, key]) =
                    (&callee.kind, args.as_slice())
                {
                    if let ExprKind::Lit(Lit::Str(key)) = &key.kind {
                        if self.pkg.def(*id).kind == DefKind::Fn {
                            let via = self.via > 0;
                            self.reads
                                .push((value, key.as_str().to_string(), Some(*id), via));
                            self.receiver(value);
                        }
                    }
                }
            }
            ExprKind::Res(Res::Local(local), _) if !self.seen.contains(local) => {
                if let Some((_, init)) = self.lets.iter().find(|(found, _)| found == local) {
                    self.seen.push(*local);
                    self.via += 1;
                    self.walk_expr(init);
                    self.via -= 1;
                }
            }
            _ => {}
        }
        walk::expr(self, expr);
    }
}

impl JsonReads<'_, '_> {
    /// A local read from is the value itself, not followed to its `let`.
    fn receiver(&mut self, receiver: &HirExpr) {
        if let ExprKind::Res(Res::Local(local), _) = &receiver.kind {
            self.seen.push(*local);
        }
    }
}

/// Each immutable `let x = e` of a body: `x` and `e`.
struct Lets<'hir> {
    pkg: &'hir Package,
    found: Vec<(LocalId, &'hir HirExpr)>,
}

impl<'hir> Visitor<'hir> for Lets<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_stmt(&mut self, stmt: &'hir HirStmt) {
        if let StmtKind::Let(pat, _, init) = &stmt.kind {
            if let (Some(init), PatKind::Bind(ByRef::No, Mutability::Not, local, None)) =
                (init, &pat.kind)
            {
                self.found.push((*local, init));
            }
            if let Some(init) = init {
                self.walk_expr(init);
            }
        } else if let StmtKind::Expr(expr) = &stmt.kind {
            self.walk_expr(expr);
        }
    }
}

/// One `insert` of a JSON build: its literal key, the field `s.f` it
/// writes, and whether it is under `if let Some(x) = &s.f`.
struct Member<'hir> {
    key: Option<String>,
    field: Option<&'hir HirExpr>,
    optional: bool,
    /// Under a plain `if`.
    conditional: bool,
    value: &'hir HirExpr,
}

/// How a member's value is a field of the struct written: through a local
/// enum's `as_str`-shaped fn, or a helper fn.
#[derive(Clone, Copy)]
enum Through {
    Enum(DefId),
    Helper(DefId),
}

/// Each unit variant of an enum and its text.
type Texts = Vec<(shiba_ast::Symbol, String)>;

/// The value a fn body ends in, through blocks.
fn tail_of(expr: &HirExpr) -> &HirExpr {
    match &expr.kind {
        ExprKind::Block(block) => sole(block).map_or(expr, tail_of),
        _ => expr,
    }
}

/// `e` of `&e`, `*e`, `e.as_str()`.
fn peel_refs(mut expr: &HirExpr) -> &HirExpr {
    loop {
        expr = match &expr.kind {
            ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => inner,
            ExprKind::MethodCall(inner, name, None, args)
                if args.is_empty() && name.name.as_str() == "as_str" =>
            {
                inner
            }
            _ => return expr,
        };
    }
}

/// `name` under a `rename_all` rule, as the derive spells it.
fn json_case(rule: &str, name: &str) -> String {
    let mut snake = String::new();
    for c in name.chars() {
        if c.is_uppercase() {
            if !snake.is_empty() && !snake.ends_with('_') {
                snake.push('_');
            }
            snake.extend(c.to_lowercase());
        } else {
            snake.push(c);
        }
    }
    match rule {
        "lowercase" => name.to_lowercase(),
        "kebab-case" => snake.replace('_', "-"),
        "SCREAMING_SNAKE_CASE" => snake.to_uppercase(),
        "camelCase" => {
            let mut out = String::new();
            let mut upper = false;
            for c in snake.chars() {
                if c == '_' {
                    upper = true;
                } else if upper {
                    out.extend(c.to_uppercase());
                    upper = false;
                } else {
                    out.push(c);
                }
            }
            out
        }
        _ => snake,
    }
}

/// `s` and `f` of `s.f`.
fn field_base(field: &HirExpr) -> Option<(&HirExpr, shiba_ast::Symbol)> {
    match &field.kind {
        ExprKind::Field(base, name) => Some((base, name.name)),
        _ => None,
    }
}

/// `"k"`, `"k".to_string()` (`into`, `to_owned`) or `String::from("k")`.
fn literal_key(expr: &HirExpr) -> Option<String> {
    match &expr.kind {
        ExprKind::Lit(Lit::Str(key)) => Some(key.as_str().to_string()),
        ExprKind::MethodCall(inner, name, None, args)
            if args.is_empty()
                && matches!(name.name.as_str(), "to_string" | "into" | "to_owned") =>
        {
            matches!(inner.kind, ExprKind::Lit(Lit::Str(_)))
                .then(|| literal_key(inner))
                .flatten()
        }
        ExprKind::Call(_, args) => match args.as_slice() {
            [inner @ HirExpr {
                kind: ExprKind::Lit(Lit::Str(_)),
                ..
            }] => literal_key(inner),
            _ => None,
        },
        _ => None,
    }
}

/// Whether no two members share a key.
fn distinct_keys(members: &[(String, String, String)]) -> bool {
    members
        .iter()
        .enumerate()
        .all(|(at, (key, ..))| members[..at].iter().all(|(other, ..)| other != key))
}

/// `{"k": v, …}` of `json!` members.
fn json_members(members: &[(String, String, String)]) -> String {
    let texts: Vec<String> = members
        .iter()
        .map(|(_, key, value)| format!("{key}: {value}"))
        .collect();
    format!("{{{}}}", texts.join(", "))
}

/// The one-argument calls of a local: `Value::Object(o)` candidates.
struct Wraps<'hir> {
    pkg: &'hir Package,
    local: LocalId,
    found: Vec<&'hir HirExpr>,
}

impl<'hir> Visitor<'hir> for Wraps<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Call(_, args) = &expr.kind {
            if let [arg] = args.as_slice() {
                if is_local(arg, self.local) {
                    self.found.push(expr);
                }
            }
        }
        walk::expr(self, expr);
    }
}

/// Whether a statement may run something observable before `wrap`, or run
/// `wrap` conditionally, lazily or repeatedly: `json!` would reorder its
/// values.
struct Ahead<'hir> {
    pkg: &'hir Package,
    wrap: &'hir HirExpr,
    /// Whether a field access or method receiver runs no user `Deref`.
    plain: &'hir dyn Fn(&HirExpr) -> bool,
    found: bool,
}

impl<'hir> Visitor<'hir> for Ahead<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        let (lo, hi) = (self.wrap.span.lo, self.wrap.span.hi);
        let holds = |part: &HirExpr| part.span.lo <= lo && hi <= part.span.hi;
        if self.found || expr.id == self.wrap.id || expr.span.lo >= hi {
            return;
        }
        if expr.span.hi <= lo {
            match &expr.kind {
                ExprKind::Closure(..) => return,
                ExprKind::Field(..) | ExprKind::TupleField(..) => {
                    self.found = !(self.plain)(expr);
                }
                ExprKind::Lit(_)
                | ExprKind::Res(..)
                | ExprKind::Ref(..)
                | ExprKind::Tuple(_)
                | ExprKind::Array(_)
                | ExprKind::StructLit(..)
                | ExprKind::Block(_) => {}
                _ => self.found = true,
            }
        } else if !holds(expr) {
            self.found = true;
        } else {
            self.found = match &expr.kind {
                ExprKind::Loop(..)
                | ExprKind::While(..)
                | ExprKind::WhileChain(..)
                | ExprKind::IfChain(..)
                | ExprKind::For(..)
                | ExprKind::Closure(..) => true,
                ExprKind::If(cond, ..) => !holds(cond),
                ExprKind::Match(scrutinee, _) => !holds(scrutinee),
                ExprKind::Binary(BinOp::And | BinOp::Or, lhs, _) => !holds(lhs),
                // Receiver autoderef runs before the arguments.
                ExprKind::MethodCall(receiver, ..) => !holds(receiver) && !(self.plain)(expr),
                _ => false,
            };
        }
        walk::expr(self, expr);
    }
}

/// Whether an expression supplies a value of its own when one is missing.
struct Fallback<'hir> {
    pkg: &'hir Package,
    found: bool,
}

impl<'hir> Visitor<'hir> for Fallback<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::MethodCall(_, name, ..)
                if matches!(
                    name.name.as_str(),
                    "unwrap_or" | "unwrap_or_default" | "unwrap_or_else"
                ) =>
            {
                self.found = true;
            }
            ExprKind::Match(..) | ExprKind::If(..) | ExprKind::IfChain(..) => self.found = true,
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// An integer type's `(min, max)` pair of bounds: each the narrowest and
/// widest a target gives (`usize` is 32 or 64 bits). `u128`'s top is
/// `i128::MAX` here: its cast to anything else is checked apart.
type IntRange = ((i128, i128), (i128, i128));

/// Whether `?` turns a `TryFromIntError` into the fn's error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TryConverts {
    Yes,
    /// Not yet: the error is this local, non-generic type.
    Local(DefId),
    No,
}

/// The values an integer type holds on every target, and on some.
fn int_range(kind: TyKind) -> Option<IntRange> {
    let signed = |bits: u32| {
        if bits == 128 {
            (i128::MIN, i128::MAX)
        } else {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        }
    };
    let unsigned = |bits: u32| {
        (
            0,
            if bits == 128 {
                i128::MAX
            } else {
                (1i128 << bits) - 1
            },
        )
    };
    Some(match kind {
        TyKind::Int(IntTy::I8) => (signed(8), signed(8)),
        TyKind::Int(IntTy::I16) => (signed(16), signed(16)),
        TyKind::Int(IntTy::I32) => (signed(32), signed(32)),
        TyKind::Int(IntTy::I64) => (signed(64), signed(64)),
        TyKind::Int(IntTy::I128) => (signed(128), signed(128)),
        TyKind::Int(IntTy::Isize) => (signed(32), signed(64)),
        TyKind::Uint(UintTy::U8) => (unsigned(8), unsigned(8)),
        TyKind::Uint(UintTy::U16) => (unsigned(16), unsigned(16)),
        TyKind::Uint(UintTy::U32) => (unsigned(32), unsigned(32)),
        TyKind::Uint(UintTy::U64) => (unsigned(64), unsigned(64)),
        TyKind::Uint(UintTy::U128) => (unsigned(128), unsigned(128)),
        TyKind::Uint(UintTy::Usize) => (unsigned(32), unsigned(64)),
        _ => return None,
    })
}

/// The bits of an integer type with `bounds`; `u128` reads as 127.
fn int_bits((lo, hi): (i128, i128)) -> u32 {
    let bits = 128 - hi.leading_zeros();
    if lo < 0 {
        bits + 1
    } else {
        bits
    }
}

/// Whether two expressions name the same place: the same local or constant,
/// through the same fields and indexes.
fn same_place(a: &HirExpr, b: &HirExpr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Res(Res::Local(x), _), ExprKind::Res(Res::Local(y), _)) => x == y,
        (ExprKind::Res(Res::Def(x), None), ExprKind::Res(Res::Def(y), None)) => x == y,
        (ExprKind::Res(Res::SelfValue, _), ExprKind::Res(Res::SelfValue, _)) => true,
        (ExprKind::Field(x, f), ExprKind::Field(y, g)) => f.name == g.name && same_place(x, y),
        (ExprKind::TupleField(x, f), ExprKind::TupleField(y, g)) => f == g && same_place(x, y),
        (ExprKind::Deref(x), ExprKind::Deref(y)) => same_place(x, y),
        (ExprKind::Index(x, i), ExprKind::Index(y, j)) => {
            let same_index = match (&i.kind, &j.kind) {
                (
                    ExprKind::Lit(Lit::Int { value: a, .. }),
                    ExprKind::Lit(Lit::Int { value: b, .. }),
                ) => a == b,
                _ => same_place(i, j),
            };
            same_index && same_place(x, y)
        }
        _ => false,
    }
}

/// One `v[i]` in a loop body.
struct Found<'hir> {
    expr: &'hir HirExpr,
    parent: Option<&'hir HirExpr>,
    /// The field, index and dereference chain `v[i]` starts, and its user.
    top: &'hir HirExpr,
    top_parent: Option<&'hir HirExpr>,
}

/// The `v[i]`s of a `for i in 0..v.len()` body, the other uses of `i`, and
/// every place under `v`'s root.
struct IndexScan<'hir> {
    pkg: &'hir Package,
    vec: &'hir HirExpr,
    index: LocalId,
    /// The local, `self` or constant `v` is under.
    root: &'hir HirExpr,
    stack: Vec<&'hir HirExpr>,
    found: Vec<Found<'hir>>,
    other: usize,
    roots: Vec<(&'hir HirExpr, Option<&'hir HirExpr>)>,
}

impl<'hir> IndexScan<'hir> {
    /// The top of the place chain `expr` starts, and what uses it.
    fn climb(&self, expr: &'hir HirExpr) -> (&'hir HirExpr, Option<&'hir HirExpr>) {
        climb(&self.stack, expr)
    }
}

/// The top of the place chain `expr` starts under `stack`, and what uses it.
fn climb<'hir>(
    stack: &[&'hir HirExpr],
    expr: &'hir HirExpr,
) -> (&'hir HirExpr, Option<&'hir HirExpr>) {
    let mut top = expr;
    let mut at = stack.len();
    while at > 0 {
        let parent = stack[at - 1];
        let base = match &parent.kind {
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Deref(inner)
            | ExprKind::Index(inner, _) => inner,
            _ => break,
        };
        if base.id != top.id {
            break;
        }
        top = parent;
        at -= 1;
    }
    (top, at.checked_sub(1).map(|at| stack[at]))
}

/// Each use of the given locals or `self`, as the place chain it starts and
/// that chain's user.
struct RootUses<'a, 'hir> {
    pkg: &'hir Package,
    roots: &'a [&'hir HirExpr],
    stack: Vec<&'hir HirExpr>,
    found: Vec<(&'hir HirExpr, Option<&'hir HirExpr>)>,
}

impl<'hir> Visitor<'hir> for RootUses<'_, 'hir> {
    // A closure body in `y` can change the place.
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if self.roots.iter().any(|root| same_place(expr, root)) {
            let found = climb(&self.stack, expr);
            self.found.push(found);
        }
        self.stack.push(expr);
        walk::expr(self, expr);
        self.stack.pop();
    }
}

/// The compound assignment of a binary operator.
fn assign_op(op: BinOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinOp::Add => ("AddAssign", "+="),
        BinOp::Sub => ("SubAssign", "-="),
        BinOp::Mul => ("MulAssign", "*="),
        BinOp::Div => ("DivAssign", "/="),
        BinOp::Rem => ("RemAssign", "%="),
        BinOp::BitAnd => ("BitAndAssign", "&="),
        BinOp::BitOr => ("BitOrAssign", "|="),
        BinOp::BitXor => ("BitXorAssign", "^="),
        BinOp::Shl => ("ShlAssign", "<<="),
        BinOp::Shr => ("ShrAssign", ">>="),
        _ => return None,
    })
}

/// Whether evaluating `expr` does nothing observable: a literal or a local.
fn inert(expr: &HirExpr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Lit(_) | ExprKind::Res(Res::Local(_), None)
    )
}

impl<'hir> Visitor<'hir> for IndexScan<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Index(base, index) = &expr.kind {
            if is_local(index, self.index) && same_place(base, self.vec) {
                let (top, top_parent) = self.climb(expr);
                self.found.push(Found {
                    expr,
                    parent: self.stack.last().copied(),
                    top,
                    top_parent,
                });
                return;
            }
        }
        if is_local(expr, self.index) {
            self.other += 1;
        }
        if same_place(expr, self.root) {
            let found = self.climb(expr);
            self.roots.push(found);
        }
        self.stack.push(expr);
        walk::expr(self, expr);
        self.stack.pop();
    }
}

/// Every expression under one, and each `&e` with its `e`.
struct Refs<'hir> {
    pkg: &'hir Package,
    ids: Vec<NodeId>,
    refs: Vec<(NodeId, NodeId)>,
    /// Arguments of calls, which a signature coerces wherever they stand.
    args: Vec<NodeId>,
}

impl<'hir> Visitor<'hir> for Refs<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        self.ids.push(expr.id);
        match &expr.kind {
            ExprKind::Ref(_, inner) => self.refs.push((expr.id, inner.id)),
            ExprKind::Call(callee, args)
                if matches!(callee.kind, ExprKind::Res(Res::Def(_), _)) =>
            {
                self.args.extend(args.iter().map(|arg| arg.id));
            }
            ExprKind::MethodCall(_, _, _, args) => self.args.extend(args.iter().map(|arg| arg.id)),
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// The definitions a block names.
struct DefNames<'hir> {
    pkg: &'hir Package,
    ids: Vec<DefId>,
}

impl<'hir> Visitor<'hir> for DefNames<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Res(Res::Def(id), _) = expr.kind {
            self.ids.push(id);
        }
        walk::expr(self, expr);
    }
}

/// A `while i < v.len()` after `let mut i = 0`.
struct IndexLoop<'hir> {
    index: LocalId,
    looped: &'hir HirExpr,
    vec: &'hir HirExpr,
    /// The local or `self` `v` is under.
    root: &'hir HirExpr,
    steps: &'hir HirBlock,
    /// `v` is a `Vec`, not a slice.
    owned: bool,
    elem: Ty,
}

/// The one expression a block is.
fn only(block: &HirBlock) -> Option<&HirExpr> {
    match (block.stmts.as_slice(), &block.tail) {
        ([], Some(tail)) => Some(tail),
        (
            [HirStmt {
                kind: StmtKind::Expr(expr),
                ..
            }],
            None,
        ) => Some(expr),
        _ => None,
    }
}

/// The span of the one expression of a block.
fn step_of(block: &HirBlock) -> Span {
    only(block).map_or(block.span, |step| step.span)
}

/// The source at `span` with `edits` (sorted, inside it) made, as marks.
fn spliced(span: Span, edits: &[(Span, String)]) -> String {
    let mut out = String::new();
    let mut at = span.lo;
    for (part, text) in edits {
        if part.lo > at {
            out.push_str(&source_mark(Span::new(span.file, at, part.lo)));
        }
        out.push_str(text);
        at = part.hi;
    }
    if at < span.hi {
        out.push_str(&source_mark(Span::new(span.file, at, span.hi)));
    }
    out
}

/// Whether a local is assigned or borrowed `mut`.
struct Writes<'hir> {
    pkg: &'hir Package,
    local: LocalId,
    found: bool,
}

impl<'hir> Visitor<'hir> for Writes<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Assign(_, target, _) | ExprKind::Ref(Mutability::Mut, target)
                if is_local(target, self.local) =>
            {
                self.found = true;
            }
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// Every `.value()`/`.value_mut()` call without arguments, with the
/// expression it is the base of, if any.
struct GuardCalls<'hir> {
    pkg: &'hir Package,
    found: Vec<(&'hir HirExpr, Option<&'hir HirExpr>)>,
}

fn guard_call(expr: &HirExpr) -> bool {
    matches!(&expr.kind, ExprKind::MethodCall(_, name, None, args)
        if args.is_empty() && matches!(name.name.as_str(), "value" | "value_mut"))
}

/// A call that may wait, before its receiver's type is known.
struct WaitSite<'hir> {
    span: Span,
    /// The method or function name.
    name: &'hir str,
    /// The receiver, for a method call.
    receiver: Option<&'hir HirExpr>,
}

/// Every call that might wait, for `lock_report` to classify by type.
struct WaitCalls<'hir> {
    pkg: &'hir Package,
    found: Vec<WaitSite<'hir>>,
}

impl<'hir> Visitor<'hir> for WaitCalls<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::MethodCall(receiver, name, _, _) => {
                self.found.push(WaitSite {
                    span: expr.span,
                    name: name.name.as_str(),
                    receiver: Some(receiver),
                });
            }
            ExprKind::Call(callee, _) => {
                if let ExprKind::Res(Res::Def(id), _) = callee.kind {
                    self.found.push(WaitSite {
                        span: expr.span,
                        name: self.pkg.def(id).name.as_str(),
                        receiver: None,
                    });
                }
            }
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// The place a method's receiver names, for asking whether two `lock()` calls
/// are on the same lock.
///
/// A local, or the item a path resolves to (a `static` mutex is the common
/// case). `Other` is anything else: an unknown place never matches another,
/// which is the conservative direction for a deadlock warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Local(LocalId),
    Item(DefId),
    Other,
}

fn place_of(expr: &HirExpr) -> Place {
    match &expr.kind {
        ExprKind::Res(Res::Local(local), _) => Place::Local(*local),
        ExprKind::Res(Res::Def(id), _) => Place::Item(*id),
        ExprKind::Field(base, _) | ExprKind::TupleField(base, _) | ExprKind::Deref(base) => {
            place_of(base)
        }
        _ => Place::Other,
    }
}

/// Every `drop(g)` of a local.
struct DropCalls<'hir> {
    pkg: &'hir Package,
    found: Vec<LocalId>,
}

impl<'hir> Visitor<'hir> for DropCalls<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Call(callee, args) = &expr.kind {
            if let ExprKind::Res(Res::Def(id), _) = callee.kind {
                if self.pkg.def(id).name.as_str() == "drop" {
                    for arg in args {
                        if let ExprKind::Res(Res::Local(local), _) = arg.kind {
                            self.found.push(local);
                        }
                    }
                }
            }
        }
        walk::expr(self, expr);
    }
}

impl<'hir> Visitor<'hir> for GuardCalls<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Field(base, _)
            | ExprKind::TupleField(base, _)
            | ExprKind::MethodCall(base, ..)
            | ExprKind::Deref(base)
            | ExprKind::Index(base, _)
                if guard_call(base) =>
            {
                self.found.push((base, Some(expr)));
            }
            _ => {}
        }
        let based = self
            .found
            .iter()
            .any(|(call, parent)| call.id == expr.id && parent.is_some());
        if guard_call(expr) && !based {
            self.found.push((expr, None));
        }
        walk::expr(self, expr);
    }
}

/// Rust's keywords: no loop variable is named one.
const KEYWORDS: [&str; 38] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
    "where", "while", "yield",
];

/// The singular of a collection's name (`args` gives `arg`, `entries`
/// gives `entry`), or `item`.
fn element_name(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    let single = if let Some(stem) = name.strip_suffix("ies") {
        format!("{stem}y")
    } else if ["sses", "ches", "shes", "xes"]
        .iter()
        .any(|end| name.ends_with(end))
    {
        name[..name.len() - 2].to_string()
    } else if name.ends_with('s') && !name.ends_with("ss") {
        name[..name.len() - 1].to_string()
    } else {
        String::new()
    };
    let word = single.len() > 1
        && single.starts_with(|c: char| c.is_ascii_lowercase())
        && single
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&single.as_str());
    if word {
        single
    } else {
        "item".to_string()
    }
}
