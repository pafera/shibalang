//! Lints on loops.

use super::{
    between, bindings, counted_start, element_name, gap, is_local, mentions, only, postfix_safe,
    receiver_mark, same_place, source_mark, spliced, step_of, steps_by_one, AssignOp, BinOp, Body,
    ByRef, Checker, Counted, DefKind, DefNames, ExprKind, Fix, Found, HirBlock, HirExpr, HirStmt,
    IndexLoop, IndexScan, Lit, LocalId, LoopScan, Mutability, PatKind, Res, Span, StmtKind, Ty,
    TyKind, UnOp, Uses, Visitor, Writes,
};

/// The types of std, `Vec` apart, whose `len` changes only through a `&mut`.
const LISTS: [&str; 7] = [
    "String",
    "VecDeque",
    "Map",
    "Set",
    "BTreeMap",
    "BTreeSet",
    "BinaryHeap",
];

/// Those of std that stand for the value they hold.
const HOLDERS: [&str; 8] = [
    "Box",
    "Rc",
    "Arc",
    "Ref",
    "RefMut",
    "MutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
];

impl Checker<'_, '_> {
    /// `let mut i = s` then `while i < n { …; i = i + 1 }`, with `i` unused
    /// afterwards and `n` unchanged by the body. The step may come earlier
    /// when the rest of the body leaves `i` alone, `i += 1` may also come
    /// right before a `continue`, and `i = s` may start another such loop
    /// after it (those are rewritten first). Gives the steps it deletes.
    pub(super) fn idiom_counted(&mut self, body: &Body, block: &HirBlock, at: usize) -> Vec<Span> {
        self.idiom_counted_steps(body, block, at)
            .unwrap_or_default()
    }

    pub(super) fn idiom_counted_steps(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
    ) -> Option<Vec<Span>> {
        let StmtKind::Let(pat, annotation, Some(init)) = &block.stmts[at].kind else {
            return None;
        };
        let PatKind::Bind(ByRef::No, Mutability::Mut, index, None) = pat.kind else {
            return None;
        };
        let name = body.local(index).name?;
        let pkg = self.ctxt.pkg();
        let end = block.stmts.len() + usize::from(block.tail.is_some());
        let expr_at = |k: usize| match block.stmts.get(k) {
            Some(stmt) => match &stmt.kind {
                StmtKind::Expr(expr) => Some(expr),
                _ => None,
            },
            None => block.tail.as_deref(),
        };
        let uses = |k: usize| {
            let mut found = Uses {
                pkg,
                local: index,
                count: 0,
            };
            match (block.stmts.get(k), &block.tail) {
                (Some(stmt), _) => found.walk_stmt(stmt),
                (None, Some(tail)) => found.walk_expr(tail),
                (None, None) => {}
            }
            found.count > 0
        };
        let (mut head, mut start) = (block.stmts[at].span, init);
        let mut k = at + 1;
        // Each loop's fixes, with its condition and start.
        let mut found = Vec::new();
        let mut literal = false;
        loop {
            let start_text = counted_start(start)?;
            let looped = expr_at(k).filter(|_| k < end)?;
            let counted = self.idiom_counted_loop(body, index, looped)?;
            literal |= counted.literal;
            let mut fixes = vec![Fix::replace(
                between(head, counted.bound),
                format!("for {name} in {start_text}.."),
            )];
            fixes.extend(counted.deleted.iter().map(|span| Fix::replace(*span, "")));
            found.push((counted.cond, start_text, fixes, counted.deleted));
            // Then nothing uses `i`, or `i = s` starts another loop.
            k += 1;
            while k < end && !uses(k) {
                k += 1;
            }
            if k == end {
                break;
            }
            let reset = expr_at(k)?;
            let ExprKind::Assign(AssignOp::Assign, target, value) = &reset.kind else {
                return None;
            };
            if !is_local(target, index) || mentions(pkg, value, index) {
                return None;
            }
            head = block.stmts.get(k)?.span;
            start = value;
            k += 1;
        }
        // A literal bound leaves `i`'s type to the uses the `let` sees.
        if literal && (annotation.is_some() || found.len() > 1) {
            return None;
        }
        // The loops after `i = s` go first, each alone; the `let`'s loop is
        // then the next pass's.
        if found.len() > 1 {
            found.remove(0);
        }
        let mut deleted = Vec::new();
        for (cond, start_text, fixes, steps) in found {
            let shown = if start_text.contains('\u{1}') {
                "…"
            } else {
                &start_text
            };
            let message = format!("this counted `while` is `for {name} in {shown}..…`");
            self.idiom(cond, "for_range", message, fixes);
            deleted.extend(steps);
        }
        Some(deleted)
    }

    /// One counted loop over `i`: its bound is read once, and its steps
    /// can go.
    pub(super) fn idiom_counted_loop(
        &self,
        body: &Body,
        index: LocalId,
        looped: &HirExpr,
    ) -> Option<Counted> {
        let ExprKind::While(None, cond, steps) = &looped.kind else {
            return None;
        };
        let ExprKind::Binary(BinOp::Lt, counter, bound) = &cond.kind else {
            return None;
        };
        if !is_local(counter, index) {
            return None;
        }
        let element = |base: &HirExpr, text: bool| {
            let Some(mut ty) = self.idiom_ty(base.id) else {
                return false;
            };
            loop {
                match self.tcx().kind(ty) {
                    TyKind::Ref(_, _, pointee) => ty = self.infcx.resolve(pointee),
                    TyKind::Slice(_) | TyKind::Array(..) => return true,
                    TyKind::Str => return text,
                    TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("Vec") => return true,
                    TyKind::Adt(id, substs) if text && self.idiom_std_def(id) => {
                        let name = self.ctxt.pkg().def(id).name;
                        if LISTS.contains(&name.as_str()) {
                            return true;
                        }
                        // What it leads to has the `len`.
                        match substs.tys().next() {
                            Some(inner) if HOLDERS.contains(&name.as_str()) => {
                                ty = self.infcx.resolve(inner);
                            }
                            _ => return false,
                        }
                    }
                    _ => return false,
                }
            }
        };
        // The bound: constants, a local the body leaves alone, or a field or the length
        // of a list or text (another type's `len` may change behind a `&`), read from a
        // local, `self` or a constant.
        let mut literal = false;
        let root = match &bound.kind {
            ExprKind::Res(Res::Local(local), None) if !body.local(*local).mutable => None,
            ExprKind::Res(res @ Res::Local(_), None) => Some(*res),
            ExprKind::MethodCall(receiver, name, None, args)
                if name.name.as_str() == "len" && args.is_empty() && element(receiver, true) =>
            {
                self.idiom_bound_root(receiver)?
            }
            ExprKind::Field(..) | ExprKind::TupleField(..) => self.idiom_bound_root(bound)?,
            _ => {
                literal = !self.idiom_const_bound(bound)?;
                None
            }
        };
        if root == Some(Res::Local(index)) {
            return None;
        }
        let integer = |ty: Option<Ty>| {
            ty.is_some_and(|ty| matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_)))
        };
        if !integer(self.idiom_ty(bound.id)) {
            return None;
        }
        // The first step at the top adds one to the counter; what follows it
        // does not use the counter.
        let stmts = steps.stmts.as_slice();
        let found = stmts.iter().position(
            |stmt| matches!(&stmt.kind, StmtKind::Expr(expr) if steps_by_one(expr, index)),
        );
        let (step, before, after, tail) = match found {
            Some(at) => match &stmts[at].kind {
                StmtKind::Expr(expr) => {
                    (expr, &stmts[..at], &stmts[at + 1..], steps.tail.as_deref())
                }
                _ => return None,
            },
            None => (&**steps.tail.as_ref()?, stmts, &stmts[..0], None),
        };
        if !steps_by_one(step, index) {
            return None;
        }
        let mut uses = Uses {
            pkg: self.ctxt.pkg(),
            local: index,
            count: 0,
        };
        for stmt in after {
            uses.walk_stmt(stmt);
        }
        if let Some(tail) = tail {
            uses.walk_expr(tail);
        }
        if uses.count > 0 {
            return None;
        }
        // Without a last step, the statement before it ends the body.
        if after.is_empty() && tail.is_none() {
            if let Some(HirStmt {
                kind: StmtKind::Expr(expr),
                ..
            }) = before.last()
            {
                if !self.idiom_ends_unit(expr, true) {
                    return None;
                }
            }
        }
        let mut scan = LoopScan {
            pkg: self.ctxt.pkg(),
            index,
            root,
            loops: 0,
            ok: true,
            skips: Vec::new(),
            free: false,
            elements: Vec::new(),
        };
        scan.stmts(before, None);
        // After the step, a `continue` is the `for`'s.
        scan.free = true;
        scan.stmts(after, tail);
        if !scan.ok || !scan.elements.iter().all(|base| element(base, false)) {
            return None;
        }
        let mut deleted = scan.skips;
        deleted.push(step.span);
        Some(Counted {
            cond: cond.span,
            bound: bound.span,
            literal,
            deleted,
        })
    }

    /// `for i in 0..v.len() { … v[i] … }` is `for x in &v { … x … }`, and
    /// `for (i, x) in v.iter().enumerate()` when `i` is used otherwise.
    pub(super) fn idiom_for_index(&mut self, body: &Body, expr: &HirExpr) {
        let ExprKind::For(_, pat, iter, steps) = &expr.kind else {
            return;
        };
        let PatKind::Bind(ByRef::No, Mutability::Not, index, None) = pat.kind else {
            return;
        };
        let ExprKind::Range(Some(start), Some(end), false) = &iter.kind else {
            return;
        };
        if !matches!(start.kind, ExprKind::Lit(Lit::Int { value: 0, .. })) {
            return;
        }
        let ExprKind::MethodCall(vec, len, None, args) = &end.kind else {
            return;
        };
        if len.name.as_str() != "len" || !args.is_empty() || self.idiom_touched(expr.span) {
            return;
        }
        // `v`: a place under a local, or a constant.
        let mut root = &**vec;
        while let ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Deref(inner) = &root.kind
        {
            root = inner;
        }
        let rooted = match root.kind {
            ExprKind::Res(Res::Local(_) | Res::SelfValue, _) => true,
            ExprKind::Res(Res::Def(id), None) => self.ctxt.pkg().def(id).kind == DefKind::Const,
            _ => false,
        };
        if !rooted {
            return;
        }
        let Some(vec_ty) = self.idiom_ty(vec.id) else {
            return;
        };
        // The elements of a `Vec`, a slice or an array, behind any `&`.
        let mut inner = vec_ty;
        let mut refs = Vec::new();
        while let TyKind::Ref(_, mutability, pointee) = self.tcx().kind(inner) {
            refs.push(mutability);
            inner = self.infcx.resolve(pointee);
        }
        let elem = match self.tcx().kind(inner) {
            TyKind::Slice(elem) | TyKind::Array(elem, _) => elem,
            TyKind::Adt(id, substs) if self.ctxt.lang_name(id) == Some("Vec") => {
                let Some(elem) = substs.tys().next() else {
                    return;
                };
                elem
            }
            _ => return,
        };
        let copy = crate::solve::is_copy(self.ctxt, self.infcx.resolve(elem));
        // `C[i]` of a constant is a fresh value that may move; `*x` may not.
        if !copy && matches!(root.kind, ExprKind::Res(Res::Def(_), _)) {
            return;
        }
        let mut scan = IndexScan {
            pkg: self.ctxt.pkg(),
            vec,
            index,
            root,
            stack: Vec::new(),
            found: Vec::new(),
            other: 0,
            roots: Vec::new(),
        };
        scan.walk_block(steps);
        if scan.found.is_empty() {
            return;
        }
        // Nothing in the body may change `v`, or borrow it `mut`.
        if scan
            .roots
            .iter()
            .any(|(top, parent)| self.idiom_changes(top, *parent))
        {
            return;
        }
        let mutated = |found: &Found| match found.top_parent.map(|parent| &parent.kind) {
            Some(ExprKind::Assign(_, target, _)) => target.id == found.top.id,
            Some(ExprKind::Ref(Mutability::Mut, _)) => true,
            Some(ExprKind::MethodCall(receiver, ..)) if receiver.id == found.top.id => found
                .top_parent
                .is_some_and(|call| self.idiom_receiver(call) == Some(Mutability::Mut)),
            _ => false,
        };
        if scan.found.iter().any(mutated) {
            return;
        }
        // By value when the elements are `Copy` and nothing borrows one.
        let borrows = |found: &Found| match found.top_parent.map(|parent| &parent.kind) {
            Some(ExprKind::Ref(..)) => true,
            Some(ExprKind::MethodCall(receiver, ..)) if receiver.id == found.top.id => found
                .top_parent
                .is_some_and(|call| self.idiom_receiver(call).is_some()),
            _ => false,
        };
        let by_value = copy && !scan.found.iter().any(borrows);
        let Some(index_name) = body.local(index).name else {
            return;
        };
        // `let x = &v[i]` (or `let x = v[i]` by value) first names the element.
        let mut merged: Option<(&HirStmt, String, Option<String>)> = None;
        if let Some(first) = steps.stmts.first() {
            if let StmtKind::Let(bound, None, Some(init)) = &first.kind {
                let element = match &init.kind {
                    ExprKind::Ref(Mutability::Not, inner) if !by_value => Some(&**inner),
                    _ if by_value => Some(init),
                    _ => None,
                };
                let mut names = Vec::new();
                let plain = bindings(bound, &mut names).is_some()
                    && names.iter().all(|pat| match pat.kind {
                        PatKind::Bind(ByRef::No, Mutability::Not, local, None) => {
                            body.local(local).name != Some(index_name)
                        }
                        _ => false,
                    });
                let single = match bound.kind {
                    PatKind::Bind(_, _, local, None) => body.local(local).name,
                    _ => None,
                };
                let ours = element.is_some_and(|element| {
                    scan.found.iter().any(|found| found.expr.id == element.id)
                });
                // A pattern that names no single element leaves nothing for
                // another `v[i]` to become.
                if plain && ours && (single.is_some() || scan.found.len() == 1) {
                    let text = source_mark(bound.span);
                    let text = if by_value { format!("&{text}") } else { text };
                    merged = Some((first, text, single.map(|name| name.as_str().to_string())));
                }
            }
        }
        let (element, named) = if let Some((_, text, single)) = &merged {
            (text.clone(), single.clone().unwrap_or_default())
        } else {
            let Some(name) = self.idiom_element_name(body, vec, steps) else {
                return;
            };
            let element = if by_value {
                format!("&{name}")
            } else {
                name.clone()
            };
            (element, name)
        };
        let vec_text = source_mark(vec.span);
        let postfix = if postfix_safe(vec) {
            vec_text.clone()
        } else {
            format!("({vec_text})")
        };
        let (pattern, source) = if scan.other > 0 {
            (
                format!("({}, {element})", index_name.as_str()),
                format!("{postfix}.iter().enumerate()"),
            )
        } else {
            match refs.as_slice() {
                [] => (element, format!("&{vec_text}")),
                [Mutability::Not] => (element, vec_text),
                _ => (element, format!("{postfix}.iter()")),
            }
        };
        let mut fixes = vec![Fix::replace(
            Span::new(pat.span.file, pat.span.lo, iter.span.hi),
            format!("{pattern} in {source}"),
        )];
        if let Some((first, ..)) = &merged {
            fixes.push(Fix::delete(first.span));
        }
        for found in &scan.found {
            if merged.as_ref().is_some_and(|(first, ..)| {
                first.span.lo <= found.expr.span.lo && found.expr.span.hi <= first.span.hi
            }) {
                continue;
            }
            let at = found.expr.id;
            let (span, text) = match found.parent.map(|parent| &parent.kind) {
                _ if by_value => (found.expr.span, named.clone()),
                Some(ExprKind::Ref(Mutability::Not, _)) => (
                    found.parent.map_or(found.expr.span, |parent| parent.span),
                    named.clone(),
                ),
                Some(ExprKind::Field(..) | ExprKind::TupleField(..)) => {
                    (found.expr.span, named.clone())
                }
                Some(ExprKind::Index(base, _)) if base.id == at => (found.expr.span, named.clone()),
                Some(ExprKind::MethodCall(receiver, ..)) if receiver.id == at => {
                    let shared_self = found
                        .parent
                        .is_some_and(|call| self.idiom_receiver(call) == Some(Mutability::Not));
                    if shared_self {
                        (found.expr.span, named.clone())
                    } else {
                        (found.expr.span, format!("(*{named})"))
                    }
                }
                Some(ExprKind::Try(_)) => (found.expr.span, format!("(*{named})")),
                Some(ExprKind::Call(callee, _)) if callee.id == at => {
                    (found.expr.span, format!("(*{named})"))
                }
                _ => (found.expr.span, format!("*{named}")),
            };
            fixes.push(Fix::replace(span, text));
        }
        self.idiom(
            iter.span,
            "for_iter",
            "this loop over `0..v.len()` that reads `v[i]` iterates `v`".to_string(),
            fixes,
        );
    }

    /// `let mut i = 0` right before `while i < v.len()`, `v` a `Vec` or a
    /// slice under a local or `self`.
    pub(super) fn idiom_index_loop<'hir>(
        &self,
        block: &'hir HirBlock,
        at: usize,
    ) -> Option<IndexLoop<'hir>> {
        let StmtKind::Let(pat, _, Some(init)) = &block.stmts[at].kind else {
            return None;
        };
        let PatKind::Bind(ByRef::No, Mutability::Mut, index, None) = pat.kind else {
            return None;
        };
        if !matches!(init.kind, ExprKind::Lit(Lit::Int { value: 0, .. })) {
            return None;
        }
        let looped = match block.stmts.get(at + 1) {
            Some(HirStmt {
                kind: StmtKind::Expr(expr),
                ..
            }) => expr,
            Some(_) => return None,
            None => block.tail.as_deref()?,
        };
        let ExprKind::While(None, cond, steps) = &looped.kind else {
            return None;
        };
        let ExprKind::Binary(BinOp::Lt, counter, bound) = &cond.kind else {
            return None;
        };
        let ExprKind::MethodCall(vec, len, None, args) = &bound.kind else {
            return None;
        };
        if !is_local(counter, index) || len.name.as_str() != "len" || !args.is_empty() {
            return None;
        }
        let mut root = &**vec;
        while let ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Deref(inner) = &root.kind
        {
            root = inner;
        }
        if !matches!(root.kind, ExprKind::Res(Res::Local(_) | Res::SelfValue, _))
            || is_local(root, index)
        {
            return None;
        }
        let mut ty = self.idiom_ty(vec.id)?;
        while let TyKind::Ref(_, _, pointee) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(pointee);
        }
        let (owned, elem) = match self.tcx().kind(ty) {
            TyKind::Slice(elem) => (false, elem),
            TyKind::Adt(id, substs) if self.ctxt.lang_name(id) == Some("Vec") => {
                (true, substs.tys().next()?)
            }
            _ => return None,
        };
        Some(IndexLoop {
            index,
            looped,
            vec,
            root,
            steps,
            owned,
            elem: self.infcx.resolve(elem),
        })
    }

    /// Whether evaluating `expr` only reads: no write, `&mut`, `&mut self`
    /// call, closure, block or jump.
    pub(super) fn idiom_pure(&self, expr: &HirExpr) -> bool {
        let all = |items: &[HirExpr]| items.iter().all(|item| self.idiom_pure(item));
        match &expr.kind {
            ExprKind::Lit(_) | ExprKind::Res(..) => true,
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Deref(inner)
            | ExprKind::Ref(Mutability::Not, inner)
            | ExprKind::Unary(_, inner)
            | ExprKind::Cast(inner, _) => self.idiom_pure(inner),
            ExprKind::Binary(_, left, right) | ExprKind::Index(left, right) => {
                self.idiom_pure(left) && self.idiom_pure(right)
            }
            ExprKind::Call(callee, args) => {
                matches!(callee.kind, ExprKind::Res(Res::Def(_), _)) && all(args)
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                let reads = match self.idiom_receiver(expr) {
                    Some(Mutability::Not) => true,
                    Some(Mutability::Mut) => false,
                    None => self.idiom_copy(receiver.id),
                };
                reads && self.idiom_pure(receiver) && all(args)
            }
            _ => false,
        }
    }

    /// The edits that make `pred` a closure body over `name`, each `v[i]`
    /// the element; `None` when `pred` uses `i` or `v` otherwise or does
    /// more than read.
    pub(super) fn idiom_index_pred(
        &self,
        found: &IndexLoop,
        pred: &HirExpr,
        name: &str,
    ) -> Option<Vec<(Span, String)>> {
        if !self.idiom_pure(pred) {
            return None;
        }
        let mut scan = IndexScan {
            pkg: self.ctxt.pkg(),
            vec: found.vec,
            index: found.index,
            root: found.root,
            stack: Vec::new(),
            found: Vec::new(),
            other: 0,
            roots: Vec::new(),
        };
        scan.walk_expr(pred);
        if scan.found.is_empty() || scan.other > 0 || !scan.roots.is_empty() {
            return None;
        }
        let mut edits = Vec::new();
        for found in &scan.found {
            let at = found.expr.id;
            let span = found.expr.span;
            edits.push(match found.parent.map(|parent| (parent, &parent.kind)) {
                Some((parent, ExprKind::Ref(Mutability::Not, _))) => {
                    (parent.span, name.to_string())
                }
                Some((_, ExprKind::Field(..) | ExprKind::TupleField(..))) => {
                    (span, name.to_string())
                }
                Some((_, ExprKind::Index(base, _))) if base.id == at => (span, name.to_string()),
                Some((parent, ExprKind::MethodCall(receiver, ..)))
                    if receiver.id == at
                        && self.idiom_receiver(parent) == Some(Mutability::Not) =>
                {
                    (span, name.to_string())
                }
                Some((_, ExprKind::MethodCall(receiver, ..))) if receiver.id == at => {
                    (span, format!("(*{name})"))
                }
                Some((_, ExprKind::Call(callee, _))) if callee.id == at => {
                    (span, format!("(*{name})"))
                }
                _ => (span, format!("*{name}")),
            });
        }
        Some(edits)
    }

    /// `W0008` `retain`: `while i < v.len() { if P(v[i]) { v.remove(i) }
    /// else { i += 1 } }` after `let mut i = 0`, `i` unused afterwards, is
    /// `v.retain(fn(x) { !P(x) })`.
    pub(super) fn idiom_retain(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
        found: &IndexLoop,
    ) -> Option<Span> {
        if !found.owned {
            return None;
        }
        let Some(ExprKind::If(cond, then, Some(other))) = only(found.steps).map(|e| &e.kind) else {
            return None;
        };
        let ExprKind::Block(other) = &other.kind else {
            return None;
        };
        if !only(other).is_some_and(|step| steps_by_one(step, found.index)) {
            return None;
        }
        // `v.remove(i)`, or its value bound to `_`/`_name`.
        let removed = match (then.stmts.as_slice(), &then.tail) {
            ([], Some(tail)) => &**tail,
            (
                [HirStmt {
                    kind: StmtKind::Expr(expr),
                    ..
                }],
                None,
            ) => expr,
            (
                [HirStmt {
                    kind: StmtKind::Let(pat, None, Some(init)),
                    ..
                }],
                None,
            ) => {
                let discarded = match pat.kind {
                    PatKind::Wild => true,
                    PatKind::Bind(ByRef::No, Mutability::Not, local, None) => body
                        .local(local)
                        .name
                        .is_some_and(|name| name.as_str().starts_with('_')),
                    _ => false,
                };
                if !discarded {
                    return None;
                }
                init
            }
            _ => return None,
        };
        let ExprKind::MethodCall(receiver, method, None, args) = &removed.kind else {
            return None;
        };
        let std_remove = self
            .results
            .method_resolutions
            .get(&self.hir(removed.id))
            .is_some_and(|resolution| self.idiom_std_def(resolution.def));
        if method.name.as_str() != "remove"
            || !std_remove
            || !matches!(args.as_slice(), [arg] if is_local(arg, found.index))
            || !same_place(receiver, found.vec)
            || self.idiom_index_used_after(block, at + 2, found.index)
        {
            return None;
        }
        let name = self.idiom_element_name(body, found.vec, found.steps)?;
        let mut edits = self.idiom_index_pred(found, cond, &name)?;
        // `!P`, with `==`/`!=` of numbers, `bool`s, `char`s and strings turned.
        let kept = match &cond.kind {
            ExprKind::Unary(UnOp::Not, inner) => spliced(inner.span, &edits),
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne), left, right)
                if self.idiom_plain_eq(left) && self.idiom_plain_eq(right) =>
            {
                let turned = if *op == BinOp::Eq { " != " } else { " == " };
                edits.push((gap(left.span, right.span), turned.to_string()));
                edits.sort_by_key(|(span, _)| span.lo);
                spliced(cond.span, &edits)
            }
            _ if postfix_safe(cond) => format!("!{}", spliced(cond.span, &edits)),
            _ => format!("!({})", spliced(cond.span, &edits)),
        };
        let whole = Span::new(
            cond.span.file,
            block.stmts[at].span.lo,
            found.looped.span.hi,
        );
        if self.idiom_touched(whole) {
            return None;
        }
        let ExprKind::While(_, test, _) = &found.looped.kind else {
            return None;
        };
        self.idiom(
            test.span,
            "retain",
            "a `while` that removes `v[i]` where a test holds is `v.retain(…)`".to_string(),
            vec![Fix::replace(
                whole,
                format!(
                    "{}.retain(fn({name}) {{ {kept} }})",
                    receiver_mark(found.vec.span)
                ),
            )],
        );
        Some(step_of(other))
    }

    /// `W0008` `position`: `while i < v.len() { if P(v[i]) { break }  i += 1 }`
    /// after `let mut i = 0`, then `if i < v.len() { … }` and no other use
    /// of `i`, is `if let Some(i) = v.iter().position(fn(x) { P(x) }) { … }`;
    /// `v.position(&e)` when `P` is `v[i] == e` of the element type, and
    /// `any`/`contains` when the `if` does not read `i`.
    pub(super) fn idiom_position(
        &mut self,
        body: &Body,
        block: &HirBlock,
        at: usize,
        found: &IndexLoop,
    ) -> Option<Span> {
        let steps = found.steps;
        let (test, step) = match (steps.stmts.as_slice(), &steps.tail) {
            (
                [HirStmt {
                    kind: StmtKind::Expr(test),
                    ..
                }],
                Some(step),
            ) => (test, &**step),
            (
                [HirStmt {
                    kind: StmtKind::Expr(test),
                    ..
                }, HirStmt {
                    kind: StmtKind::Expr(step),
                    ..
                }],
                None,
            ) => (test, step),
            _ => return None,
        };
        if !steps_by_one(step, found.index) {
            return None;
        }
        let ExprKind::If(cond, then, None) = &test.kind else {
            return None;
        };
        if !only(then).is_some_and(|stop| matches!(stop.kind, ExprKind::Break(None, None))) {
            return None;
        }
        // The `if i < v.len()` right after.
        let next = match block.stmts.get(at + 2) {
            Some(HirStmt {
                kind: StmtKind::Expr(expr),
                ..
            }) => expr,
            Some(_) => return None,
            None if at + 2 == block.stmts.len() => block.tail.as_deref()?,
            None => return None,
        };
        let ExprKind::If(again, used, other) = &next.kind else {
            return None;
        };
        let ExprKind::Binary(BinOp::Lt, counter, bound) = &again.kind else {
            return None;
        };
        let same_len = matches!(&bound.kind, ExprKind::MethodCall(vec, len, None, args)
            if len.name.as_str() == "len" && args.is_empty() && same_place(vec, found.vec));
        if !is_local(counter, found.index) || !same_len {
            return None;
        }
        let pkg = self.ctxt.pkg();
        if other
            .as_ref()
            .is_some_and(|other| mentions(pkg, other, found.index))
            || self.idiom_index_used_after(block, at + 3, found.index)
        {
            return None;
        }
        let mut writes = Writes {
            pkg,
            local: found.index,
            found: false,
        };
        writes.walk_block(used);
        if writes.found {
            return None;
        }
        let mut uses = Uses {
            pkg,
            local: found.index,
            count: 0,
        };
        uses.walk_block(used);
        let index_name = body.local(found.index).name?;
        let name = self.idiom_element_name(body, found.vec, steps)?;
        let edits = self.idiom_index_pred(found, cond, &name)?;
        let vec = receiver_mark(found.vec.span);
        let (bind, by_pred, by_value) = if uses.count > 0 {
            (format!("let Some({index_name}) = "), "position", "position")
        } else {
            (String::new(), "any", "contains")
        };
        // `v[i] == e`, `e` of the element type: by value.
        let value = match &cond.kind {
            ExprKind::Binary(BinOp::Eq, left, right)
                if edits.len() == 1
                    && matches!(left.kind, ExprKind::Index(..))
                    && edits[0].0 == left.span
                    && self.idiom_ty(right.id) == Some(found.elem) =>
            {
                Some(match &right.kind {
                    ExprKind::Deref(inner) => source_mark(inner.span),
                    _ => format!("&{}", source_mark(right.span)),
                })
            }
            _ => None,
        };
        let (method, call) = match value {
            Some(value) => (by_value, format!("{vec}.{by_value}({value})")),
            None => (
                by_pred,
                format!(
                    "{vec}.iter().{by_pred}(fn({name}) {{ {} }})",
                    spliced(cond.span, &edits)
                ),
            ),
        };
        let whole = Span::new(again.span.file, block.stmts[at].span.lo, again.span.hi);
        if self.idiom_touched(whole) {
            return None;
        }
        let ExprKind::While(_, test, _) = &found.looped.kind else {
            return None;
        };
        self.idiom(
            test.span,
            "position",
            format!("a `while` that finds the first `v[i]` a test holds for is `{method}`"),
            vec![Fix::replace(whole, format!("if {bind}{call}"))],
        );
        Some(step.span)
    }

    /// Whether the statements of `block` from `from` on, and its tail, use
    /// `index`.
    pub(super) fn idiom_index_used_after(
        &self,
        block: &HirBlock,
        from: usize,
        index: LocalId,
    ) -> bool {
        let mut uses = Uses {
            pkg: self.ctxt.pkg(),
            local: index,
            count: 0,
        };
        for stmt in block.stmts.iter().skip(from) {
            uses.walk_stmt(stmt);
        }
        // The loop itself may be the tail.
        if from <= block.stmts.len() {
            if let Some(tail) = &block.tail {
                uses.walk_expr(tail);
            }
        }
        uses.count > 0
    }

    /// Whether `==` on `expr` is std's: a number, `bool`, `char` or string,
    /// behind any `&`.
    pub(super) fn idiom_plain_eq(&self, expr: &HirExpr) -> bool {
        let Some(mut ty) = self.idiom_ty(expr.id) else {
            return false;
        };
        while let TyKind::Ref(_, _, pointee) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(pointee);
        }
        matches!(
            self.tcx().kind_ref(ty),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Bool | TyKind::Char | TyKind::Str
        ) || self.is_string(Some(ty))
    }

    /// A loop variable for the elements of `vec`, named by its last segment
    /// (`args` gives `arg`), which nothing in the loop already means.
    pub(super) fn idiom_element_name(
        &self,
        body: &Body,
        vec: &HirExpr,
        steps: &HirBlock,
    ) -> Option<String> {
        let last = match &vec.kind {
            ExprKind::Res(Res::Local(local), _) => body
                .local(*local)
                .name
                .map(|name| name.as_str().to_string()),
            ExprKind::Field(_, field) => Some(field.name.as_str().to_string()),
            ExprKind::Res(Res::Def(id), _) => {
                Some(self.ctxt.pkg().def(*id).name.as_str().to_string())
            }
            _ => None,
        };
        let mut defs = DefNames {
            pkg: self.ctxt.pkg(),
            ids: Vec::new(),
        };
        defs.walk_block(steps);
        let taken = |name: &str| {
            body.locals
                .iter()
                .any(|local| local.name.is_some_and(|known| known.as_str() == name))
                || defs
                    .ids
                    .iter()
                    .any(|id| self.ctxt.pkg().def(*id).name.as_str() == name)
        };
        [
            last.map(|last| element_name(&last)),
            Some("item".to_string()),
        ]
        .into_iter()
        .flatten()
        .find(|name| !taken(name))
    }
}
