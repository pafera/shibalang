//! A constant or static may not borrow a value with a cell in it (rustc's E0492): the
//! borrowed value is read-only data, and a write through the cell would end the program.

use shiba_ast::Mutability;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, DefKind, ExprKind, HirExpr, HirId, Res};
use shiba_types::{Ty, TyKind};

use crate::consts::{eval_const, eval_declared, is_open, ConstValue};
use crate::global::{AdtKind, GlobalCtxt};
use crate::infer::TypeckResults;
use crate::sized::frozen;

/// Report the constant `def` if its value has a cell behind a reference.
pub(crate) fn check(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    results: &TypeckResults,
    sink: &mut ErrorSink,
) {
    let (Some(ty), Some(body)) = (ctxt.type_of(def), ctxt.pkg().bodies.get(&def)) else {
        return;
    };
    if !lends_cell(ctxt, ty, &mut Vec::new()) {
        return;
    }
    let value = match eval_declared(ctxt, def) {
        Ok(value) if !value_has_cell(ctxt, ty, &value, true) => return,
        Ok(_) => true,
        Err(error) if error.waits => false,
        Err(_) => return,
    };
    let mut find = Find {
        ctxt,
        results,
        def,
        value,
        calls: false,
        found: None,
    };
    find.walk_expr(&body.value);
    // One that only reads another constant leaves the report to that.
    let span = match find.found {
        Some(span) => span,
        None if value && find.calls => body.value.span,
        None => return,
    };
    let diag = Diagnostic::error(
        codes::E0729,
        span,
        "a constant or static cannot borrow a value with a cell, a lock or an atomic in it: \
         the borrowed value is read-only data",
    )
    .with_extra(
        "note",
        "put the value itself in a static, as in `static NAME: [AtomicI32; 1] = \
         [AtomicI32::new(0)]`, and borrow that where it is used",
    );
    sink.emit(diag);
}

/// The first `&` in an initializer whose value has, or without a `value` may have, a cell.
struct Find<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    results: &'a TypeckResults,
    def: DefId,
    value: bool,
    /// Whether it calls something.
    calls: bool,
    found: Option<shiba_span::Span>,
}

impl<'hir> Visitor<'hir> for Find<'_, '_> {
    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if self.found.is_some() {
            return;
        }
        self.calls |= matches!(expr.kind, ExprKind::Call(..) | ExprKind::MethodCall(..));
        walk::expr(self, expr);
        let ExprKind::Ref(Mutability::Not, inner) = &expr.kind else {
            return;
        };
        let has = if self.value {
            (self.ty(inner)).is_none_or(|ty| !frozen(self.ctxt, ty))
        } else {
            self.may_have_cell(inner)
        };
        if has && self.found.is_none() {
            self.found = Some(expr.span);
        }
    }
}

impl Find<'_, '_> {
    fn ty(&self, expr: &HirExpr) -> Option<Ty> {
        self.results.expr(HirId::new(self.def, expr.id))
    }

    /// Whether the value of `expr`, which a type parameter decides, may have a cell in its
    /// own bytes: `None` of an `Option<Cell<T>>` has none.
    fn may_have_cell(&self, expr: &HirExpr) -> bool {
        let Some(ty) = self.ty(expr) else {
            return true;
        };
        if frozen(self.ctxt, ty) {
            return false;
        }
        if is_cell(self.ctxt, ty) {
            return true;
        }
        let any = |items: &[HirExpr]| items.iter().any(|item| self.may_have_cell(item));
        let built = |def: DefId| {
            matches!(
                self.ctxt.pkg().def(def).kind,
                DefKind::Variant | DefKind::Struct
            )
        };
        match &expr.kind {
            ExprKind::Array(items) | ExprKind::Tuple(items) => any(items),
            ExprKind::ArrayRepeat(item, _) => self.may_have_cell(item),
            ExprKind::StructLit(_, _, fields, None) => {
                fields.iter().any(|(_, field)| self.may_have_cell(field))
            }
            ExprKind::Call(callee, args) => {
                !matches!(&callee.kind, ExprKind::Res(Res::Def(def), _) if built(*def)) || any(args)
            }
            ExprKind::Res(Res::Def(def), _) if built(*def) => false,
            ExprKind::Res(Res::Def(def), _) => eval_const(self.ctxt, *def)
                .map_or(true, |value| value_has_cell(self.ctxt, ty, &value, false)),
            _ => true,
        }
    }
}

/// Whether `ty` is a type of std that is written through a `&`.
fn is_cell(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let TyKind::Adt(def, _) = ctxt.tcx().kind(ty) else {
        return false;
    };
    let pkg = ctxt.pkg();
    let module = (pkg.def(def).parent).map(|parent| pkg.def(parent).name.as_str());
    let name = pkg.def(def).name.as_str();
    matches!(module, Some("cell" | "sync" | "atomic"))
        && crate::export::in_std(ctxt, def)
        // `Ordering` and the errors, and the pointers to a shared value.
        && ctxt.adt_def(def).is_none_or(|adt| matches!(adt.kind, AdtKind::Struct(_)))
        && !matches!(name, "Arc" | "Weak")
}

/// Whether a value of `ty` can have a cell behind a reference in it.
fn lends_cell(ctxt: &GlobalCtxt<'_>, ty: Ty, seen: &mut Vec<Ty>) -> bool {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Ref(_, _, inner) => !frozen(ctxt, inner) || lends_cell(ctxt, inner, seen),
        TyKind::Array(inner, _) | TyKind::Slice(inner) => lends_cell(ctxt, inner, seen),
        TyKind::Tuple(items) => items.iter().any(|&item| lends_cell(ctxt, item, seen)),
        TyKind::Adt(def, substs) => {
            if seen.contains(&ty) {
                return false;
            }
            // A type that holds itself at ever larger arguments.
            if seen.len() > 256 {
                return true;
            }
            seen.push(ty);
            let fields = (ctxt.adt_def(def).into_iter()).flat_map(|adt| &adt.variants);
            (fields.flat_map(|variant| &variant.fields))
                .any(|field| lends_cell(ctxt, ctxt.field_ty(field, &substs), seen))
        }
        _ => is_open(tcx, ty),
    }
}

/// Whether `value`, of type `ty`, has a cell: `behind` a reference, or in its own bytes.
fn value_has_cell(ctxt: &GlobalCtxt<'_>, ty: Ty, value: &ConstValue, behind: bool) -> bool {
    let tcx = ctxt.tcx();
    if !behind && frozen(ctxt, ty) {
        return false;
    }
    let either = |ty: Ty, value: &ConstValue| {
        value_has_cell(ctxt, ty, value, false) || value_has_cell(ctxt, ty, value, true)
    };
    if !behind && is_cell(ctxt, ty) {
        return true;
    }
    match (value, tcx.kind(ty)) {
        (ConstValue::Slice(items), TyKind::Ref(_, _, inner)) => {
            let TyKind::Slice(item) = tcx.kind(inner) else {
                return behind;
            };
            behind && items.iter().any(|value| either(item, value))
        }
        (ConstValue::Dyn(inner, source, _), _) => behind && either(*source, inner),
        (ConstValue::Array(items), TyKind::Array(item, _)) => {
            (items.iter()).any(|value| value_has_cell(ctxt, item, value, behind))
        }
        (ConstValue::Repeat(value, _), TyKind::Array(item, _)) => {
            value_has_cell(ctxt, item, value, behind)
        }
        (ConstValue::Adt(_, items), TyKind::Tuple(tys)) => {
            (tys.iter().zip(items)).any(|(&ty, value)| value_has_cell(ctxt, ty, value, behind))
        }
        (ConstValue::Adt(variant, items), TyKind::Adt(def, substs)) => (ctxt.adt_def(def))
            .and_then(|adt| adt.variants.get(*variant as usize))
            .is_none_or(|variant| {
                (variant.fields.iter().zip(items)).any(|(field, value)| {
                    value_has_cell(ctxt, ctxt.field_ty(field, &substs), value, behind)
                })
            }),
        _ => false,
    }
}
