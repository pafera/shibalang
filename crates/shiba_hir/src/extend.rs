//! Which temporaries of a `let` initializer live to the end of its block.

use crate::{DefKind, ExprKind, HirBlock, HirExpr, Package, Res};

/// Give `out` the `&` expressions whose operand a `let` initializer extends to
/// the end of the enclosing block: `&` itself, and the operands of tuples,
/// arrays, struct literals, constructor arguments, casts and the tails of
/// blocks, `if` branches and `match` arms.
pub fn extending<'a>(pkg: &Package, expr: &'a HirExpr, out: &mut dyn FnMut(&'a HirExpr)) {
    match &expr.kind {
        ExprKind::Ref(_, inner) => {
            out(expr);
            // `&(&make())[1..]` keeps `make()` too.
            match parts(inner).last() {
                Some(root) if matches!(root.kind, ExprKind::Ref(..)) => extending(pkg, root, out),
                _ => extending(pkg, inner, out),
            }
        }
        // A real call's arguments are NOT extending positions. Rust
        // extends a temporary only through `&expr` itself, a tuple/array
        // element, a struct field, a constructor's arguments, a cast or a
        // block tail — so `let x: &String = id(&String::from("a"))` keeps the
        // temporary in the statement, and borrowing past it is E0716.
        // Recursing into every `Call` here lifted the argument's temporary to
        // the `let`, which accepted that program.
        //
        // A tuple struct or tuple variant constructor is the exception: its
        // arguments ARE extending, so `let x = Some(&make())` keeps `make()`'s
        // temporary alive. shiba lowers constructors as `Call`, so the
        // constructor's def has to be told apart from a function's.
        ExprKind::Call(callee, args) => {
            let constructor = match &callee.kind {
                ExprKind::Res(Res::Def(def), _) => {
                    matches!(pkg.def(*def).kind, DefKind::Struct | DefKind::Variant)
                }
                _ => false,
            };
            if constructor {
                for arg in args {
                    extending(pkg, arg, out);
                }
            }
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            for item in items {
                extending(pkg, item, out);
            }
        }
        ExprKind::StructLit(_, _, fields, _) => {
            for (_, field) in fields {
                extending(pkg, field, out);
            }
        }
        ExprKind::Cast(inner, _) => extending(pkg, inner, out),
        ExprKind::Block(block) | ExprKind::Unsafe(block) => extending_tail(pkg, block, out),
        ExprKind::If(_, then, otherwise) | ExprKind::IfChain(_, then, otherwise) => {
            extending_tail(pkg, then, out);
            if let Some(otherwise) = otherwise {
                extending(pkg, otherwise, out);
            }
        }
        ExprKind::Match(_, arms) => {
            for arm in arms {
                extending_tail(pkg, &arm.body, out);
            }
        }
        _ => {}
    }
}

fn extending_tail<'a>(pkg: &Package, block: &'a HirBlock, out: &mut dyn FnMut(&'a HirExpr)) {
    if let Some(tail) = &block.tail {
        extending(pkg, tail, out);
    }
}

/// The `e` of a `let P = e else { D }`, which is a `match` whose last arm
/// diverges.
#[must_use]
pub fn let_else_operand(expr: &HirExpr) -> Option<&HirExpr> {
    match &expr.kind {
        ExprKind::Match(operand, arms) if arms.last().is_some_and(|arm| arm.diverges) => {
            Some(operand)
        }
        _ => None,
    }
}

/// `expr` and what it is a part of: `a.b[i]`, `a.b`, `a`. The last is the value
/// a `&` of `expr` borrows from.
pub fn parts(expr: &HirExpr) -> impl Iterator<Item = &HirExpr> {
    std::iter::successors(Some(expr), |expr| match &expr.kind {
        ExprKind::Field(base, _)
        | ExprKind::TupleField(base, _)
        | ExprKind::Index(base, _)
        | ExprKind::Deref(base) => Some(&**base),
        _ => None,
    })
}
