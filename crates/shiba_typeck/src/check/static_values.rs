//! Values that borrow only from statics. Types here name no lifetime that is
//! not written, so `GATE.acquire()` has the type of any `Permit<'_>`; what
//! `Static` asks of a captured one is answered by where it comes from.

use rustc_hash::FxHashMap;
use shiba_ast::{ByRef, Mutability};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    CondPart, DefId, DefKind, ExprKind, HirArm, HirBlock, HirExpr, HirPat, LocalId, Package,
    PatKind, Res, StmtKind,
};
use shiba_types::{fold_ty, Folder, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use super::Checker;

/// What each local that is never written again is made of.
struct Sources<'hir> {
    package: &'hir Package,
    found: FxHashMap<LocalId, &'hir HirExpr>,
}

impl<'hir> Sources<'hir> {
    fn pattern(&mut self, pat: &HirPat, value: &'hir HirExpr) {
        match &pat.kind {
            PatKind::Bind(ByRef::No, Mutability::Not, local, sub) => {
                self.found.insert(*local, value);
                if let Some(sub) = sub {
                    self.pattern(sub, value);
                }
            }
            PatKind::Ref(_, sub) => self.pattern(sub, value),
            PatKind::TupleStruct(_, pats)
            | PatKind::Tuple(pats)
            | PatKind::Slice(pats)
            | PatKind::Or(pats) => {
                for pat in pats {
                    self.pattern(pat, value);
                }
            }
            PatKind::Struct(_, fields, _) => {
                for (_, pat) in fields {
                    self.pattern(pat, value);
                }
            }
            _ => {}
        }
    }
}

impl<'hir> Visitor<'hir> for Sources<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.package)
    }

    fn walk_block(&mut self, block: &'hir HirBlock) {
        for stmt in &block.stmts {
            if let StmtKind::Let(pat, _, Some(value)) = &stmt.kind {
                self.pattern(pat, value);
            }
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
    }

    fn walk_cond_part(&mut self, part: &'hir CondPart) {
        match part {
            CondPart::Expr(expr) => self.walk_expr(expr),
            CondPart::Let(pat, value) => {
                self.pattern(pat, value);
                self.walk_expr(value);
            }
        }
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Match(value, arms) = &expr.kind {
            for arm in arms {
                self.pattern(&arm.pat, value);
            }
        }
        walk::expr(self, expr);
    }
}

/// Every lifetime that is not written, as `'static`.
struct Unwritten;

impl Folder for Unwritten {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        fold_ty(self, tcx, ty)
    }

    fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
        if region == Region::Erased {
            Region::Static
        } else {
            region
        }
    }
}

impl Checker<'_, '_> {
    /// Whether closure `def` owns its captures, and each that is not `Static`
    /// by its type borrows only from statics.
    pub(super) fn captures_statics(&self, def: DefId, static_: DefId) -> bool {
        let (Some(captures), Some(tys)) = (
            self.results.closure_captures.get(&def),
            self.capture_tys.get(&def),
        ) else {
            return false;
        };
        let package = self.ctxt.pkg();
        let mut sources = Sources {
            package,
            found: FxHashMap::default(),
        };
        sources.walk_expr(&package.body(self.owner).value);
        captures.iter().zip(tys).all(|((place, mode), tys)| {
            let Some(&ty) = tys.last() else {
                return false;
            };
            mode.is_none()
                && (self.is_static(ty, static_)
                    || self.is_static(self.unwritten(ty), static_)
                        && self.local_from_static(place.local, static_, &sources, 0))
        })
    }

    /// Whether what `local` is made of borrows only from statics. What a pattern
    /// takes out of a `&'static mut` is lent for less.
    fn local_from_static(
        &self,
        local: LocalId,
        static_: DefId,
        sources: &Sources<'_>,
        depth: u32,
    ) -> bool {
        let Some(value) = sources.found.get(&local) else {
            return false;
        };
        let lends = |ty: Ty| {
            let mut parts = vec![self.infcx.resolve(ty)];
            while let Some(ty) = parts.pop() {
                if matches!(self.tcx().kind_ref(ty), TyKind::Ref(_, Mutability::Mut, _)) {
                    return true;
                }
                parts.extend(ty.walk(self.tcx()));
            }
            false
        };
        (self.results.expr(self.hir(value.id))).is_some_and(|ty| !lends(ty))
            && self.is_from_static(value, static_, sources, depth)
    }

    fn unwritten(&self, ty: Ty) -> Ty {
        Unwritten.fold_ty(self.tcx(), self.infcx.resolve(ty))
    }

    fn is_static(&self, ty: Ty, static_: DefId) -> bool {
        let asked = TraitRef {
            trait_: static_,
            self_ty: self.normalize(self.infcx.resolve(ty)),
            substs: Substs::empty(),
        };
        self.solver().select(&asked, &self.param_env).is_ok()
    }

    /// Whether the value of `expr` borrows only from statics. A call gives
    /// only what it is given, so its arguments decide.
    fn is_from_static(
        &self,
        expr: &HirExpr,
        static_: DefId,
        sources: &Sources<'_>,
        depth: u32,
    ) -> bool {
        if depth > 32 {
            return false;
        }
        let from = |expr: &HirExpr| self.is_from_static(expr, static_, sources, depth + 1);
        let place = |expr: &HirExpr| self.static_place(expr, static_, sources, depth + 1);
        let Some(ty) = self.results.expr(self.hir(expr.id)) else {
            return false;
        };
        if self.is_static(ty, static_) || self.is_never(ty) {
            return true;
        }
        let block = |block: &HirBlock| match &block.tail {
            Some(tail) => from(tail),
            None => false,
        };
        let arm = |arm: &HirArm| arm.diverges || block(&arm.body);
        match &expr.kind {
            ExprKind::Res(Res::Local(local), _) => {
                self.local_from_static(*local, static_, sources, depth + 1)
            }
            ExprKind::Ref(Mutability::Not, inner) => place(inner),
            ExprKind::Try(inner) => from(inner),
            ExprKind::Tuple(all) | ExprKind::Array(all) => all.iter().all(from),
            ExprKind::Block(inner) => block(inner),
            ExprKind::Match(_, arms) => arms.iter().all(arm),
            ExprKind::Call(callee, args) => {
                matches!(callee.kind, ExprKind::Res(Res::Def(_), _)) && args.iter().all(from)
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                let Some(called) = self.results.method_resolutions.get(&self.hir(expr.id)) else {
                    return false;
                };
                let Some(&taken) =
                    (self.ctxt.fn_sig(called.def)).and_then(|sig| sig.inputs.first())
                else {
                    return false;
                };
                let given = match self.tcx().kind(called.substs.subst(self.tcx(), taken)) {
                    TyKind::Ref(_, Mutability::Mut, _) => false,
                    // `&self` of a `&T` itself would borrow the local that holds it.
                    TyKind::Ref(_, _, on) => {
                        place(receiver)
                            || !matches!(
                                self.tcx().kind_ref(self.infcx.resolve(on)),
                                TyKind::Ref(..) | TyKind::Param(..)
                            ) && self.is_shared(receiver)
                                && from(receiver)
                    }
                    _ => from(receiver),
                };
                given && args.iter().all(from)
            }
            _ => false,
        }
    }

    /// Whether `expr` is a `&T`.
    fn is_shared(&self, expr: &HirExpr) -> bool {
        (self.results.expr(self.hir(expr.id))).is_some_and(|ty| {
            matches!(
                self.tcx().kind_ref(self.infcx.resolve(ty)),
                TyKind::Ref(_, Mutability::Not, _)
            )
        })
    }

    /// Whether `expr` names a place in a static, or behind a borrow of one.
    fn static_place(
        &self,
        expr: &HirExpr,
        static_: DefId,
        sources: &Sources<'_>,
        depth: u32,
    ) -> bool {
        match &expr.kind {
            ExprKind::Res(Res::Def(def), _) => self.ctxt.pkg().def(*def).kind == DefKind::Static,
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Index(inner, _)
            | ExprKind::Deref(inner) => {
                self.static_place(inner, static_, sources, depth)
                    || self.is_shared(inner) && self.is_from_static(inner, static_, sources, depth)
            }
            _ => false,
        }
    }
}
