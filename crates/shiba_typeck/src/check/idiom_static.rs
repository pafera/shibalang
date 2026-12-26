//! `W0008` read at a `static`: `mutex_atomic` and `lazy_flag`. Each
//! reads every body of the package by HIR alone (the others may be skipped
//! this build), so the static's verdict key mixes them in
//! (`shiba_driver::incremental::body_keys`).

use shiba_ast::{AssignOp, ByRef, Lit, NodeId, UnOp, Vis};
use shiba_diag::{codes, Diagnostic, Fix};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, DefId, DefKind, ExprKind, HirExpr, HirStmt, ItemKind, LocalId, Package, PatKind, Res,
    StmtKind,
};
use shiba_span::Span;
use shiba_types::{IntTy, Ty, TyKind, UintTy};

use super::Checker;

/// One use of the static `X: Mutex<P>`.
enum Use {
    /// `*X.lock()` read, `*X.lock() = e`: certain, with their edits.
    Certain(Vec<Fix>),
    /// `*X.lock() += e`: `fetch_add`, which wraps.
    Fetch,
    /// `let g = X.lock()` used only as `*g`: `swap`, off the lock.
    Guard,
    Other,
}

struct Uses<'hir> {
    target: DefId,
    stack: Vec<&'hir HirExpr>,
    /// The `let g = X.lock()` inits and their locals.
    lets: Vec<(NodeId, LocalId)>,
    found: Vec<Use>,
    guards: Vec<LocalId>,
}

fn is_target(expr: &HirExpr, target: DefId) -> bool {
    matches!(expr.kind, ExprKind::Res(Res::Def(id), _) if id == target)
}

/// Whether `expr` names `target`.
fn names(expr: &HirExpr, target: DefId) -> bool {
    struct Names(DefId, bool);
    impl<'hir> Visitor<'hir> for Names {
        fn walk_expr(&mut self, expr: &'hir HirExpr) {
            self.1 |= is_target(expr, self.0);
            walk::expr(self, expr);
        }
    }
    let mut found = Names(target, false);
    found.walk_expr(expr);
    found.1
}

/// `X.lock()`, and its receiver.
fn locked(expr: &HirExpr, target: DefId) -> Option<&HirExpr> {
    match &expr.kind {
        ExprKind::MethodCall(recv, name, None, args)
            if name.name.as_str() == "lock" && args.is_empty() && is_target(recv, target) =>
        {
            Some(recv)
        }
        _ => None,
    }
}

fn span(from: Span, lo: u32, hi: u32) -> Span {
    Span::new(from.file, lo, hi)
}

impl Uses<'_> {
    fn classify(&self, call: &HirExpr, recv: &HirExpr) -> Use {
        if self.lets.iter().any(|(id, _)| *id == call.id) {
            return Use::Guard;
        }
        let n = self.stack.len();
        // stack: …, grand, deref, call
        let (Some(deref), grand) = (
            n.checked_sub(2).map(|at| self.stack[at]),
            n.checked_sub(3).map(|at| self.stack[at]),
        ) else {
            return Use::Other;
        };
        if !matches!(&deref.kind, ExprKind::Deref(inner) if inner.id == call.id) {
            return Use::Other;
        }
        let (r, d) = (recv.span, deref.span);
        let load = || {
            Use::Certain(vec![
                Fix::delete(span(d, d.lo, r.lo)),
                Fix::replace(span(d, r.hi, d.hi), ".load()"),
            ])
        };
        let Some(grand) = grand else {
            return load();
        };
        match &grand.kind {
            ExprKind::Assign(op, lhs, rhs) if lhs.id == deref.id => match op {
                // The guard is taken first: `*X.lock() = *X.lock()` deadlocks.
                AssignOp::Assign if names(rhs, self.target) => Use::Other,
                AssignOp::Assign => {
                    let a = grand.span;
                    let e = rhs.span;
                    let close = if e.hi == a.hi {
                        Fix::insert(span(a, e.hi, e.hi), ")")
                    } else {
                        Fix::replace(span(a, e.hi, a.hi), ")")
                    };
                    Use::Certain(vec![
                        Fix::delete(span(a, a.lo, r.lo)),
                        Fix::replace(span(a, r.hi, e.lo), ".store("),
                        close,
                    ])
                }
                AssignOp::AddAssign | AssignOp::SubAssign => Use::Fetch,
                _ => Use::Other,
            },
            ExprKind::Ref(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..) => Use::Other,
            ExprKind::MethodCall(receiver, ..) if receiver.id == deref.id => Use::Other,
            _ => load(),
        }
    }
}

impl<'hir> Visitor<'hir> for Uses<'hir> {
    fn walk_stmt(&mut self, stmt: &'hir HirStmt) {
        match &stmt.kind {
            StmtKind::Let(pat, _, init) => {
                if let Some(init) = init {
                    if let PatKind::Bind(ByRef::No, _, local, None) = pat.kind {
                        if locked(init, self.target).is_some() {
                            self.lets.push((init.id, local));
                        }
                    }
                    self.walk_expr(init);
                }
            }
            StmtKind::Expr(expr) => self.walk_expr(expr),
            StmtKind::Item(_) => {}
        }
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if is_target(expr, self.target) {
            let call = self.stack.last().copied();
            let found = match call.and_then(|call| Some((call, locked(call, self.target)?))) {
                Some((call, recv)) if recv.id == expr.id => {
                    let found = self.classify(call, recv);
                    if let Use::Guard = found {
                        let local = self.lets.iter().find(|(id, _)| *id == call.id);
                        self.guards.extend(local.map(|(_, local)| *local));
                    }
                    found
                }
                _ => Use::Other,
            };
            self.found.push(found);
            return;
        }
        self.stack.push(expr);
        walk::expr(self, expr);
        self.stack.pop();
    }
}

/// Whether every use of `local` in `body` is `*local` read or `*local = e`.
struct GuardUses<'hir> {
    pkg: &'hir Package,
    local: LocalId,
    stack: Vec<&'hir HirExpr>,
    plain: bool,
}

impl<'hir> Visitor<'hir> for GuardUses<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if matches!(expr.kind, ExprKind::Res(Res::Local(found), _) if found == self.local) {
            let n = self.stack.len();
            let deref = n.checked_sub(1).map(|at| self.stack[at]);
            let grand = n.checked_sub(2).map(|at| self.stack[at]);
            let ok = match deref.map(|deref| (deref, &deref.kind)) {
                Some((deref, ExprKind::Deref(_))) => match grand.map(|grand| &grand.kind) {
                    Some(ExprKind::Assign(op, lhs, _)) if lhs.id == deref.id => {
                        *op == AssignOp::Assign
                    }
                    Some(ExprKind::Ref(..) | ExprKind::MethodCall(..)) => false,
                    _ => true,
                },
                _ => false,
            };
            self.plain &= ok;
            return;
        }
        self.stack.push(expr);
        walk::expr(self, expr);
        self.stack.pop();
    }
}

/// Every write and read of a field named `field`, for `lazy_flag`.
struct Flags<'hir> {
    target: DefId,
    field: shiba_ast::Symbol,
    stack: Vec<&'hir HirExpr>,
    /// The body's value, whose block's statements a flag check heads.
    root: Option<&'hir HirExpr>,
    /// A read other than a head `if x.f { return }`, or a write of other
    /// than `true`.
    bad: bool,
    /// Head checks in bodies that name the static and set the flag.
    heads: u32,
    head_here: bool,
    names: bool,
    sets: bool,
}

/// `{ return }`.
fn returns(block: &shiba_hir::HirBlock) -> bool {
    let bare = |expr: &HirExpr| matches!(expr.kind, ExprKind::Return(None));
    match (&block.stmts[..], &block.tail) {
        ([], Some(tail)) => bare(tail),
        ([stmt], None) => matches!(&stmt.kind, StmtKind::Expr(expr) if bare(expr)),
        _ => false,
    }
}

impl Flags<'_> {
    fn head(&self, field: &HirExpr, cond_if: &HirExpr) -> bool {
        let ExprKind::If(cond, then, None) = &cond_if.kind else {
            return false;
        };
        if cond.id != field.id || !returns(then) {
            return false;
        }
        let Some(ExprKind::Block(block)) = self.root.map(|root| &root.kind) else {
            return false;
        };
        let Some(at) = block
            .stmts
            .iter()
            .position(|stmt| matches!(&stmt.kind, StmtKind::Expr(expr) if expr.id == cond_if.id))
        else {
            return false;
        };
        block.stmts[..at]
            .iter()
            .all(|stmt| matches!(stmt.kind, StmtKind::Let(..)))
    }
}

impl<'hir> Visitor<'hir> for Flags<'hir> {
    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if is_target(expr, self.target) {
            self.names = true;
        }
        if let ExprKind::Field(_, name) = &expr.kind {
            if name.name == self.field {
                let parent = self.stack.last().copied();
                match parent.map(|parent| (parent, &parent.kind)) {
                    Some((_, ExprKind::Assign(op, lhs, rhs))) if lhs.id == expr.id => {
                        if *op == AssignOp::Assign
                            && matches!(rhs.kind, ExprKind::Lit(Lit::Bool(true)))
                        {
                            self.sets = true;
                        } else {
                            self.bad = true;
                        }
                    }
                    Some((parent, ExprKind::If(..))) if self.head(expr, parent) => {
                        self.head_here = true;
                    }
                    _ => self.bad = true,
                }
            }
        }
        self.stack.push(expr);
        walk::expr(self, expr);
        self.stack.pop();
    }
}

impl Checker<'_, '_> {
    /// The `W0008` idioms of a `static`'s check.
    pub(super) fn idiom_static(&mut self) {
        let pkg = self.ctxt.pkg();
        let Some(ItemKind::Static(decl)) = pkg.item(self.owner) else {
            return;
        };
        if decl.is_mut {
            return;
        }
        let Some(ty) = self.ctxt.type_of(self.owner) else {
            return;
        };
        let TyKind::Adt(mutex, substs) = self.tcx().kind(ty) else {
            return;
        };
        let Some(inner) = substs.tys().next() else {
            return;
        };
        if self.ctxt.lang_name(mutex) != Some("Mutex") || !self.idiom_std_def(mutex) {
            return;
        }
        let bodies: Vec<(DefId, &Body)> = {
            let mut bodies: Vec<(DefId, &Body)> = pkg
                .bodies
                .iter()
                .filter(|(id, _)| **id != self.owner && !self.idiom_std_def(**id))
                .map(|(id, body)| (*id, body))
                .collect();
            bodies.sort_by_key(|(id, _)| id.index);
            bodies
        };
        if let Some(atomic) = atomic_of(self.tcx().kind(inner)) {
            self.idiom_mutex_atomic(decl, atomic, &bodies);
        } else {
            self.idiom_lazy_flag(inner, &bodies);
        }
    }

    /// `mutex_atomic`: `static X: Mutex<P>` only loaded and stored is
    /// `AtomicP`; a fix when every use is certain.
    fn idiom_mutex_atomic(
        &mut self,
        decl: &shiba_hir::Static,
        atomic: &str,
        bodies: &[(DefId, &Body)],
    ) {
        let pkg = self.ctxt.pkg();
        // A literal or constant initializer.
        let Some(ExprKind::Call(callee, args)) = decl.value.as_ref().map(|value| &value.kind)
        else {
            return;
        };
        let ExprKind::Res(Res::Def(new), _) = callee.kind else {
            return;
        };
        let constant = |arg: &HirExpr| match &arg.kind {
            ExprKind::Lit(_) => true,
            ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Lit(_)),
            ExprKind::Res(Res::Def(id), _) => pkg.def(*id).kind == DefKind::Const,
            _ => false,
        };
        if pkg.def(new).name.as_str() != "new" || !self.idiom_std_def(new) {
            return;
        }
        let [arg] = &args[..] else {
            return;
        };
        if !constant(arg) {
            return;
        }
        let mut fixes = Vec::new();
        let (mut fetch, mut guard, mut any) = (false, false, false);
        for (_, body) in bodies {
            let mut uses = Uses {
                target: self.owner,
                stack: Vec::new(),
                lets: Vec::new(),
                found: Vec::new(),
                guards: Vec::new(),
            };
            uses.walk_expr(&body.value);
            for &local in &uses.guards {
                let mut plain = GuardUses {
                    pkg,
                    local,
                    stack: Vec::new(),
                    plain: true,
                };
                plain.walk_expr(&body.value);
                if !plain.plain {
                    return;
                }
            }
            for found in uses.found {
                any = true;
                match found {
                    Use::Certain(edits) => fixes.extend(edits),
                    Use::Fetch => fetch = true,
                    Use::Guard => guard = true,
                    Use::Other => return,
                }
            }
        }
        if !any {
            return;
        }
        let data = pkg.def(self.owner);
        let name = data.name.as_str();
        let inner = atomic.trim_start_matches("Atomic").to_ascii_lowercase();
        let path = format!("std::sync::atomic::{atomic}");
        let message = format!(
            "`{name}` is a `Mutex<{inner}>` only loaded and stored: `{atomic}` needs no lock"
        );
        let mut diag = Diagnostic::warning(codes::W0008, data.span, message)
            .with_extra("idiom", "mutex_atomic");
        if fetch || guard {
            let mut notes = Vec::new();
            if fetch {
                notes.push(format!(
                    "`*{name}.lock() += e` is `{name}.fetch_add(e)`, which wraps where `+=` panics"
                ));
            }
            if guard {
                notes.push(format!(
                    "a guard read then written is `{name}.swap(v)`, or `fetch_add` for a count, no longer under one lock"
                ));
            }
            diag = diag.with_extra("note", notes.join("; "));
        } else {
            // A `pub` static may have users outside the package.
            let public = data.vis == Vis::Public;
            let all = [
                Fix::replace(decl.ty.span, path.clone()),
                Fix::replace(callee.span, format!("{path}::new")),
            ];
            for fix in all.into_iter().chain(fixes) {
                diag = diag.with_fix(if public { fix.likely() } else { fix });
            }
        }
        self.sink.emit(diag);
    }

    /// `lazy_flag`: a `bool` field of the struct in `static S: Mutex<T>`
    /// only set `true` and read as `if x.f { return }` heading a fn.
    fn idiom_lazy_flag(&mut self, inner: Ty, bodies: &[(DefId, &Body)]) {
        let TyKind::Adt(adt, _) = self.tcx().kind(inner) else {
            return;
        };
        if self.idiom_std_def(adt) {
            return;
        }
        let Some(def) = self.ctxt.adt_def(adt) else {
            return;
        };
        let [variant] = &def.variants[..] else {
            return;
        };
        let flags: Vec<shiba_ast::Symbol> = variant
            .fields
            .iter()
            .filter(|field| matches!(self.tcx().kind_ref(field.ty), TyKind::Bool))
            .map(|field| field.name)
            .collect();
        let pkg = self.ctxt.pkg();
        for field in flags {
            let mut flags = Flags {
                target: self.owner,
                field,
                stack: Vec::new(),
                root: None,
                bad: false,
                heads: 0,
                head_here: false,
                names: false,
                sets: false,
            };
            for (_, body) in bodies {
                flags.root = Some(&body.value);
                flags.head_here = false;
                flags.names = false;
                flags.sets = false;
                flags.walk_expr(&body.value);
                if flags.head_here {
                    if !flags.names || !flags.sets {
                        flags.bad = true;
                    }
                    flags.heads += 1;
                }
            }
            if flags.bad || flags.heads == 0 {
                continue;
            }
            let data = pkg.def(self.owner);
            let name = data.name.as_str();
            let shown = self.show(inner);
            let message = format!("`{field}` is a load-once flag of `{name}`");
            let note = format!(
                "a load-once flag is `static {name}: LazyLock<Mutex<{shown}>> = LazyLock::new(load)`"
            );
            let diag = Diagnostic::warning(codes::W0008, data.span, message)
                .with_extra("idiom", "lazy_flag")
                .with_extra("note", note);
            self.sink.emit(diag);
            return;
        }
    }
}

/// The std atomic holding a `P`.
fn atomic_of(kind: TyKind) -> Option<&'static str> {
    Some(match kind {
        TyKind::Bool => "AtomicBool",
        TyKind::Int(IntTy::I32) => "AtomicI32",
        TyKind::Int(IntTy::I64) => "AtomicI64",
        TyKind::Uint(UintTy::U32) => "AtomicU32",
        TyKind::Uint(UintTy::U64) => "AtomicU64",
        TyKind::Uint(UintTy::Usize) => "AtomicUsize",
        _ => return None,
    })
}
