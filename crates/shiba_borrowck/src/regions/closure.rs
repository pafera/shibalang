//! What a closure's body needs of the regions its type and signature name:
//! its summary, and the environment it captures.

use shiba_hir::DefId;
use shiba_sir::{AggKind, Body, ConstKind, Local, Operand, Rvalue, Stmt, Terminator};
use shiba_typeck::GlobalCtxt;
use shiba_types::{Ty, TyCtxt, TyKind};

use super::ty::{erase, vars_of, Summaries, Summary};
use super::{function_of, infer, Build, STATIC};

/// Whether closure `def` writes its result's type, then each parameter's.
fn written(ctxt: &GlobalCtxt<'_>, def: DefId) -> Vec<bool> {
    use shiba_hir::visit::{walk, Visitor};
    use shiba_hir::{ExprKind, HirExpr, Package};
    struct Find<'hir> {
        pkg: &'hir Package,
        def: DefId,
        found: Vec<bool>,
    }
    impl<'hir> Visitor<'hir> for Find<'hir> {
        fn package(&self) -> Option<&'hir Package> {
            Some(self.pkg)
        }
        fn walk_expr(&mut self, expr: &'hir HirExpr) {
            if let ExprKind::Closure(_, params, ret, def) = &expr.kind {
                if *def == self.def {
                    self.found.push(ret.is_some());
                    self.found.extend(params.iter().map(|p| p.ty.is_some()));
                    return;
                }
            }
            walk::expr(self, expr);
        }
    }
    let pkg = ctxt.pkg();
    let Some(body) = std::iter::successors(pkg.def(def).parent, |&id| pkg.def(id).parent)
        .find_map(|id| pkg.bodies.get(&id))
    else {
        return Vec::new();
    };
    let mut find = Find {
        pkg,
        def,
        found: Vec::new(),
    };
    find.walk_body(body);
    find.found
}

/// The types of a closure body's locals; what it needs is the rest.
pub(super) fn closure_build<'a, 'pkg>(
    ctxt: &'a GlobalCtxt<'pkg>,
    def: DefId,
    body: &'a Body,
    summaries: &'a Summaries,
) -> (Build<'a, 'pkg>, Summary) {
    let mut build = Build::new(ctxt, body, summaries, function_of(ctxt, def));
    let tcx = ctxt.tcx();
    let mut env = body.local(Local(1)).ty;
    let mut by_ref = None;
    if let TyKind::Ref(_, m, inner) = tcx.kind(env) {
        by_ref = Some(m);
        env = inner;
    }
    let env = build.renumber(env);
    let written = written(ctxt, def);
    let typed = |build: &mut Build<'a, 'pkg>, at: usize, local: u32| {
        let ty = body.local(Local(local)).ty;
        if let Some(&(_, bound)) =
            (body.written.iter().flat_map(|written| &written.binds)).find(|(at, _)| at.0 == local)
        {
            if erase(tcx, bound) == erase(tcx, ty) {
                return build.own_bound(bound);
            }
        }
        if written.get(at).copied().unwrap_or(false) {
            build.own(ty)
        } else {
            build.renumber(ty)
        }
    };
    let inputs: Vec<Ty> = (2..=body.arg_count)
        .map(|index| typed(&mut build, index - 1, index as u32))
        .collect();
    let output = typed(&mut build, 0, 0);
    let count = build.next;
    build.universals = count;
    let first = match by_ref {
        Some(m) => {
            let region = build.fresh();
            build.universals = build.next;
            for v in vars_of(tcx, env) {
                build.known.insert((v, region));
            }
            tcx.intern(TyKind::Ref(infer(region), m, env))
        }
        None => env,
    };
    // A closure's parameters are well formed.
    for &ty in &inputs {
        build.implied(ty);
    }
    // The enclosing fn's declared `'a: 'b` and `'b: 'static` bounds hold
    // inside its closures too, as they do in its own body (`fn_locals`).
    if let Some(owner) = function_of(ctxt, def) {
        let self_outlives = ctxt.declared_self_outlives(owner);
        for (long, short) in ctxt
            .declared_outlives(owner)
            .into_iter()
            .chain(self_outlives)
        {
            build.known.insert((1 + long, 1 + short));
        }
        for long in ctxt.declared_static(owner) {
            build.known.insert((1 + long, STATIC));
        }
    }
    build.locals.push(output);
    build.locals.push(first);
    build.locals.extend(&inputs);
    for index in body.arg_count + 1..body.locals.len() {
        let ty = local_ty(&mut build, Local(index as u32));
        build.locals.push(ty);
    }
    let named = build.named;
    let params = (build.param_vars.iter())
        .map(|(&index, &var)| (var, index))
        .collect();
    let projs = (build.proj_vars.iter())
        .map(|(&ty, &var)| (var, ty))
        .collect();
    (
        build,
        Summary {
            env,
            inputs,
            output,
            named,
            count,
            needs: Vec::new(),
            params,
            projs,
        },
    )
}

pub(super) fn local_ty(build: &mut Build<'_, '_>, local: Local) -> Ty {
    let ty = build.body.local(local).ty;
    if build.body.annotated.contains(&local) {
        build.own_in_body(ty)
    } else {
        build.renumber(ty)
    }
}

/// What each closure's body needs, innermost first.
pub(crate) fn summaries(ctxt: &GlobalCtxt<'_>, closures: &[(DefId, Body)]) -> Summaries {
    let mut out = Summaries::default();
    // An inner closure's def has the outer's as an ancestor.
    let depth =
        |def: DefId| std::iter::successors(Some(def), |&id| ctxt.pkg().def(id).parent).count();
    let mut order: Vec<&(DefId, Body)> = closures.iter().collect();
    order.sort_by_key(|(def, body)| (std::cmp::Reverse(depth(*def)), nested(body)));
    // A closure whose body names another comes after it.
    let mut pending = order;
    while !pending.is_empty() {
        let names: Vec<DefId> = pending.iter().map(|(def, _)| *def).collect();
        let (ready, rest): (Vec<_>, Vec<_>) = pending.iter().copied().partition(|(def, body)| {
            !names
                .iter()
                .any(|other| other != def && mentions(ctxt.tcx(), body, *other))
        });
        let (ready, rest) = if ready.is_empty() {
            (rest, ready)
        } else {
            (ready, rest)
        };
        for (def, body) in ready {
            let summary = {
                let (mut build, mut summary) = closure_build(ctxt, *def, body, &out);
                build.walk();
                build.close();
                build.dump();
                let mut graph = build.solve();
                let escaped = build.escapes(&mut graph, vars_of(ctxt.tcx(), summary.output));
                for from in 1..summary.count {
                    // Reported in the closure's own body.
                    if escaped.iter().any(|&(own, ..)| own == from) {
                        continue;
                    }
                    let mut shown = None;
                    for (to, _) in graph.reach(from, &|_| false) {
                        if to < summary.count && to != from && !build.known.contains(&(from, to)) {
                            summary.needs.push((from, to));
                        }
                        // Only `'static` outlives whatever a call picks.
                        if build.placeholders.contains(&to)
                            && !build.known.contains(&(from, to))
                            && !(shown.get_or_insert_with(|| build.shown(&mut graph, from)))
                                .contains(&to)
                        {
                            summary.needs.push((from, STATIC));
                        }
                    }
                }
                summary
            };
            out.insert(*def, std::sync::Arc::new(summary));
        }
        pending = rest;
    }
    out
}

fn nested(body: &Body) -> usize {
    body.locals.len()
}

fn mentions(tcx: &TyCtxt<'_>, body: &Body, def: DefId) -> bool {
    // Called through a capture: its type names the closure.
    fn names(tcx: &TyCtxt<'_>, ty: Ty, def: DefId) -> bool {
        matches!(tcx.kind_ref(ty), TyKind::Closure(id, _) if *id == def)
            || ty.walk(tcx).any(|part| names(tcx, part, def))
    }
    if body.locals.iter().any(|decl| names(tcx, decl.ty, def)) {
        return true;
    }
    let is = |operand: &Operand| matches!(operand, Operand::Const(c) if matches!(&c.kind, ConstKind::FnItem(id, _) if *id == def));
    body.blocks.iter().any(|block| {
        let stmts = block.stmts.iter().any(|stmt| match stmt {
            Stmt::Assign(_, Rvalue::Aggregate(kind, operands)) => {
                matches!(kind, AggKind::Closure(id, _) if *id == def) || operands.iter().any(is)
            }
            Stmt::Assign(
                _,
                Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) | Rvalue::Repeat(operand, _),
            ) => is(operand),
            _ => false,
        });
        stmts
            || matches!(&block.term, Terminator::Call { func, args, .. }
                if is(func) || args.iter().any(is))
    })
}
