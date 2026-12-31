//! Blocks, statements and the main walk over expressions.

use super::{
    codes, param_env, probe, range_name, BinOp, BindingMode, Checker, DefId, DefKind, Diagnostic,
    DynBindings, ExprKind, GenericArg, HirBlock, HirExpr, HirStmt, Lit, Mutability, Pick, Region,
    Res, Span, StmtKind, Substs, TraitRef, Ty, TyKind, UnOp, VarKind,
};

impl Checker<'_, '_> {
    // ---- bodies -----------------------------------------------------------

    pub(super) fn check_fn_value(&mut self, value: &HirExpr) {
        if self.ctxt.fn_sig(self.owner).is_none() {
            // A `const` or `static` initializer has its declared type.
            let declared = self.ctxt.type_of(self.owner);
            self.check_expr(value, declared);
            return;
        }
        let ret_ty = self.ret_ty;
        if let ExprKind::Block(block) = &value.kind {
            let ty = self.check_block(block, Some(ret_ty), true, false);
            match &block.tail {
                Some(tail) => self.note_tail_closures(tail),
                None if self.is_never(ty) || self.never_ends(block) => {}
                None => self.check_no_value(ret_ty, block.span),
            }
        } else {
            self.check_expr(value, Some(ret_ty));
            self.note_tail_closures(value);
        }
    }

    /// Whether nothing gets to the end of `block`.
    pub(super) fn never_ends(&mut self, block: &HirBlock) -> bool {
        block.stmts.iter().any(|stmt| match &stmt.kind {
            StmtKind::Expr(value) | StmtKind::Let(_, _, Some(value)) => self.never_gives(value),
            StmtKind::Let(..) | StmtKind::Item(_) => false,
        }) || (block.tail.as_ref()).is_some_and(|tail| self.never_gives(tail))
    }

    /// Whether `expr` never gives a value: its type says so, or all its branches leave. No other
    /// part of it is asked, as not every part runs: the message of an `assert` may not.
    fn never_gives(&mut self, expr: &HirExpr) -> bool {
        if self.natural(expr.id).is_some_and(|ty| self.is_never(ty)) {
            return true;
        }
        match &expr.kind {
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.never_ends(block),
            ExprKind::If(_, then, otherwise) | ExprKind::IfChain(_, then, otherwise) => {
                otherwise
                    .as_ref()
                    .is_some_and(|expr| self.never_gives(expr))
                    && self.never_ends(then)
            }
            ExprKind::Match(value, arms) => {
                self.never_gives(value)
                    || !arms.is_empty() && arms.iter().all(|arm| self.never_ends(&arm.body))
            }
            _ => false,
        }
    }

    /// The type of a part of what is built. One that never gives a value has the type that is
    /// `wanted`, or that the use of the whole decides, as the whole is laid out with it
    /// (`(1, panic())` as `(i32, String)`).
    pub(super) fn part_ty(&mut self, part: Ty, wanted: Option<Ty>, span: Span) -> Ty {
        if !self.is_never(part) {
            return part;
        }
        let ty = wanted.unwrap_or_else(|| self.infcx.var_at(VarKind::General, span));
        self.open_units.push(ty);
        ty
    }

    /// A function's body that ends without a value gives `()`.
    fn check_no_value(&mut self, ret_ty: Ty, body: Span) {
        let want = self.normalize(ret_ty);
        if !self.infcx.accepts(want, self.unit()) {
            let message = format!(
                "the function returns `{}`, but its body ends without a value",
                self.show(want)
            );
            self.emit(codes::E0710, body, message);
        }
    }

    /// A closure argument of the body's tail call, when the callee
    /// returns a bare type parameter: its result is the call's, returned as
    /// is, so a `dyn` it writes without a region is the return type's.
    pub(super) fn note_tail_closures(&mut self, tail: &HirExpr) {
        let (callee, args) = match &tail.kind {
            ExprKind::Call(callee, args) => match &callee.kind {
                ExprKind::Res(Res::Def(id), _) => (*id, args),
                _ => return,
            },
            ExprKind::MethodCall(_, _, _, args) => {
                match self.results.method_resolutions.get(&self.hir(tail.id)) {
                    Some(found) => (found.def, args),
                    None => return,
                }
            }
            _ => return,
        };
        let Some(sig) = self.ctxt.fn_sig(callee) else {
            return;
        };
        if !matches!(self.tcx().kind_ref(sig.output), TyKind::Param(..)) {
            return;
        }
        // Only a parameter whose `Fn*` bound returns that very `R` (not a
        // type that merely resolves equal): `fn two<A, B, F: FnOnce() -> A,
        // G: FnOnce() -> B>` drops `G`'s result.
        let skip = usize::from(sig.has_self && matches!(tail.kind, ExprKind::MethodCall(..)));
        let env = param_env(self.ctxt, callee);
        for (at, arg) in args.iter().enumerate() {
            let ExprKind::Closure(_, _, Some(_), def) = &arg.kind else {
                continue;
            };
            let Some(&param) = sig.inputs.get(at + skip) else {
                continue;
            };
            let returns_output = env.iter().any(|bound| {
                bound.self_ty == param
                    && matches!(
                        self.ctxt.lang_name(bound.trait_),
                        Some("Fn" | "FnMut" | "FnOnce")
                    )
                    && bound.substs.tys().nth(1) == Some(sig.output)
            });
            if returns_output {
                self.tail_closures.push((*def, self.hir(tail.id)));
            }
        }
    }

    /// A std method's `Option` or `bool` (`map.insert(k, v)`,
    /// `set.insert(x)`, `v.pop()`), which Rust code drops without a word.
    pub(super) fn routinely_ignored(&self, tail: &HirExpr, ty: Ty) -> bool {
        let ExprKind::MethodCall(..) = tail.kind else {
            return false;
        };
        let Some(resolution) = self.results.method_resolutions.get(&self.hir(tail.id)) else {
            return false;
        };
        let value = match self.tcx().kind(ty) {
            TyKind::Bool => true,
            TyKind::Adt(id, _) => self.ctxt.pkg().def(id).name.as_str() == "Option",
            _ => false,
        };
        value && crate::export::in_std(self.ctxt, resolution.def)
    }

    pub(super) fn check_block(
        &mut self,
        block: &HirBlock,
        expected: Option<Ty>,
        fn_body: bool,
        discard: bool,
    ) -> Ty {
        let unused = std::mem::take(&mut self.unused_block);
        let continues = block.continues && !discard && !unused;
        let mut last = None;
        for (at, stmt) in block.stmts.iter().enumerate() {
            if let StmtKind::Expr(expr) = &stmt.kind {
                self.check_lone_prefix(expr, at > 0);
            }
            last = match &stmt.kind {
                // `(if ..)` there is a value, not a statement.
                StmtKind::Expr(expr) if continues && at + 1 == block.stmts.len() => {
                    Some(self.check_expr(expr, None))
                }
                _ => self.check_stmt(stmt),
            };
        }
        if let (true, Some(ty), Some(tail)) = (continues, last, &block.tail) {
            self.continued_tails.push((ty, tail.span));
        }
        // A block whose value nobody uses (its expectation is `()`, or
        // it is a loop body) may end in a call of any type; the value is
        // dropped at the block's end.
        let discards = discard || expected.is_some_and(|ty| self.is_unit(ty));
        // A function body's tail is `E0320`/`E0710` instead.
        if let (true, Some(tail)) = (discard, &block.tail) {
            self.check_lone_prefix(tail, !block.stmts.is_empty());
        }
        let ty = match &block.tail {
            // Nothing reaches a `()` after what never ends.
            Some(tail)
                if matches!(&tail.kind, ExprKind::Tuple(items) if items.is_empty())
                    && last.is_some_and(|ty| self.is_never(self.infcx.resolve(ty))) =>
            {
                self.check_expr(tail, None);
                last.unwrap_or_else(|| self.unit())
            }
            Some(tail)
                if discards
                    && matches!(tail.kind, ExprKind::Call(..) | ExprKind::MethodCall(..)) =>
            {
                let natural = self.check_expr(tail, None);
                let resolved = self.infcx.resolve(natural);
                if self.is_unit(resolved) || self.is_never(resolved) {
                    natural
                } else {
                    self.results.discarded_tails.insert(self.hir(tail.id));
                    // `W0007` only in a function body: a loop body ending in
                    // `map.insert(..)` is the idiom, and a warning there is
                    // noise that trains the reader to ignore it. `W0004`
                    // (`#[must_use]`, e.g. `Result`) applies everywhere.
                    let mut warned = self.check_discarded(tail, natural);
                    if matches!(self.tcx().kind_ref(resolved), TyKind::Infer(_)) {
                        // Only the use can tell: `()`, if nothing else does.
                        self.open_units.push(natural);
                        warned = true;
                    }
                    // Another error hides the type: it may well be `()`.
                    warned |= matches!(self.tcx().kind_ref(resolved), TyKind::Error);
                    if fn_body && !warned && !self.routinely_ignored(tail, resolved) {
                        self.warn(
                            codes::W0007,
                            tail.span,
                            "this call's value is discarded: the function returns `()`",
                        );
                    }
                    self.unit()
                }
            }
            // A discarding block's tail `if`/`match` is a statement:
            // its branches are discarded, not joined.
            Some(tail)
                if discard
                    && expected.is_none()
                    && matches!(
                        tail.kind,
                        ExprKind::If(..)
                            | ExprKind::IfChain(..)
                            | ExprKind::Match(..)
                            | ExprKind::Block(..)
                    ) =>
            {
                let ty = match &tail.kind {
                    ExprKind::Block(inner) => self.check_unused_block(inner),
                    _ => self.check_stmt_expr(tail),
                };
                self.record(tail.id, ty);
                ty
            }
            // Any other value ending an unused block is dropped there,
            // as Rust's `x;`.
            Some(tail) if unused => {
                let ty = self.check_expr(tail, None);
                let resolved = self.infcx.resolve(ty);
                if self.is_unit(resolved) || self.is_never(resolved) {
                    ty
                } else {
                    self.results.discarded_tails.insert(self.hir(tail.id));
                    self.check_discarded(tail, ty);
                    self.unit()
                }
            }
            Some(tail) => {
                let ty = self.check_expr(tail, expected);
                // A mismatched tail's own type says whether it is a value.
                let natural = match self.mismatched {
                    Some((id, natural)) if id == tail.id => natural,
                    _ => ty,
                };
                // A value ending a body that returns `()`: `E0320`, beside
                // the mismatch.
                let wrong = matches!(self.mismatched, Some((id, _)) if id == tail.id);
                let unit = expected.is_some_and(|ty| self.is_unit(ty));
                if fn_body && wrong && unit && !self.is_never(natural) {
                    self.sink.emit(Diagnostic::error(
                        codes::E0320,
                        tail.span,
                        "a function that returns `()` ends with a value: declare its return type or drop the value",
                    ));
                }
                ty
            }
            None => match last {
                Some(ty)
                    if matches!(self.tcx().kind_ref(self.infcx.resolve(ty)), TyKind::Never) =>
                {
                    ty
                }
                _ => self.unit(),
            },
        };
        self.record(block.id, ty);
        ty
    }

    /// A block whose value nobody reads: a loop body, a statement's branch.
    pub(super) fn check_unused_block(&mut self, block: &HirBlock) -> Ty {
        self.unused_block = true;
        self.check_block(block, None, false, true)
    }

    /// Type-check `expr` in statement position. An `if` or `match` there has
    /// no value to give, so its branches are not unified: the Rust habit
    /// of a branch ending in a call of any type is the shiba idiom.
    pub(super) fn check_stmt_expr(&mut self, expr: &HirExpr) -> Ty {
        match &expr.kind {
            ExprKind::If(cond, then, otherwise) => self.if_expr(cond, then, otherwise, None, true),
            ExprKind::IfChain(parts, then, otherwise) => {
                self.cond_parts(parts);
                self.if_branches(then, otherwise, None, true)
            }
            ExprKind::Match(scrutinee, arms) => {
                self.match_expr(scrutinee, arms, None, expr.span, true)
            }
            _ => self.check_expr(expr, None),
        }
    }

    pub(super) fn check_stmt(&mut self, stmt: &HirStmt) -> Option<Ty> {
        match &stmt.kind {
            StmtKind::Let(pat, annotation, init) => {
                // `check_expr` already unifies the initializer with the
                // annotation; unifying again reports the same mismatch twice.
                let annotated = annotation.as_ref().map(|ty| self.lower(ty));
                // `let x: T` with no value is typed by its annotation;
                // `let x` without either is a variable a later assignment must
                // determine.
                let ty = match init {
                    Some(init) => self.check_expr(init, annotated),
                    None => {
                        annotated.unwrap_or_else(|| self.infcx.var_at(VarKind::General, stmt.span))
                    }
                };
                // On a mismatch the annotation, not the initializer, types `pat`.
                let expected = annotated.unwrap_or(ty);
                if let Some(init) = init.as_ref().filter(|_| pat.has_ref_mut()) {
                    self.check_deref_mut(init, "borrow as mutable");
                }
                if stmt.assign_desugar {
                    let mode = BindingMode {
                        exact: true,
                        ..BindingMode::default()
                    };
                    self.check_pat_irrefutable_mode(
                        pat,
                        expected,
                        mode,
                        "destructuring assignment",
                    );
                } else {
                    self.check_pat_irrefutable(pat, expected, "`let`");
                }
                None
            }
            StmtKind::Expr(expr) => {
                let ty = self.check_stmt_expr(expr);
                self.check_discarded(expr, ty);
                Some(ty)
            }
            StmtKind::Item(_) => None,
        }
    }

    /// `W0009`: a statement that is a prefix operation, its value unused;
    /// usually a binary operator that started a line meant to continue the
    /// previous one (`let x = a` newline `- 2`).
    pub(super) fn check_lone_prefix(&mut self, expr: &HirExpr, after_stmt: bool) {
        // `- b * c` starts with one too; `*p && f()` runs `f`.
        let mut first = expr;
        while let ExprKind::Binary(_, left, _) | ExprKind::Cast(left, _) = &first.kind {
            if let ExprKind::Binary(BinOp::And | BinOp::Or, ..) = first.kind {
                return;
            }
            first = left;
        }
        let op = match &first.kind {
            ExprKind::Unary(UnOp::Neg, _) => "-",
            ExprKind::Unary(UnOp::Not, _) => "!",
            ExprKind::Deref(_) => "*",
            ExprKind::Ref(Mutability::Not, _) => "&",
            ExprKind::Ref(Mutability::Mut, _) => "&mut",
            _ => return,
        };
        let note = if after_stmt {
            format!(
                "a line starting with `{op}` does not continue the previous one; to continue it, \
                 end the previous line with the operator or parenthesize the whole expression"
            )
        } else {
            "bind the value or drop the operator".to_string()
        };
        self.sink.emit(
            Diagnostic::warning(
                codes::W0009,
                expr.span,
                format!("the value of this `{op}` is unused: the line is a statement of its own"),
            )
            .with_extra("note", note),
        );
    }

    /// `#[must_use]`: a call whose value is the whole of a statement, or a
    /// discarded value whose own type is marked. True when it warned.
    pub(super) fn check_discarded(&mut self, expr: &HirExpr, ty: Ty) -> bool {
        let callee = match &expr.kind {
            ExprKind::Call(callee, _) => match &callee.kind {
                ExprKind::Res(Res::Def(id), _) => Some(*id),
                _ => None,
            },
            ExprKind::MethodCall(..) => self
                .results
                .method_resolutions
                .get(&self.hir(expr.id))
                .map(|found| found.def),
            _ => None,
        };
        if let Some(id) = callee {
            if self.has_attr(id, "must_use") {
                let name = self.ctxt.pkg().def(id).name;
                self.warn(
                    codes::W0004,
                    expr.span,
                    format!("the value of `{name}` is unused; `{name}` is `#[must_use]`"),
                );
                return true;
            }
        }
        let resolved = self.infcx.resolve(ty);
        let id = match self.tcx().kind(resolved) {
            TyKind::Adt(id, _) => id,
            _ => return false,
        };
        if self.has_attr(id, "must_use") {
            let name = self.ctxt.pkg().def(id).name;
            self.warn(
                codes::W0004,
                expr.span,
                format!("a `{name}` value is unused; `{name}` is `#[must_use]`"),
            );
            return true;
        }
        false
    }

    /// `#[deprecated]` at a use site: a warning, so the name still works.
    pub(super) fn check_deprecated(&mut self, id: DefId, span: Span) {
        let data = self.ctxt.pkg().def(id);
        let Some(attr) = data
            .attrs
            .iter()
            .find(|attr| attr.name.name.as_str() == "deprecated")
        else {
            return;
        };
        let mut message = format!("`{}` is deprecated", data.name);
        for arg in &attr.args {
            if let ("note", Some(Lit::Str(note))) = (arg.name.name.as_str(), &arg.value) {
                message.push_str(": ");
                message.push_str(note);
            }
        }
        self.warn(codes::W0003, span, message);
    }

    // ---- expressions ------------------------------------------------------

    pub(super) fn check_expr(&mut self, expr: &HirExpr, expected: Option<Ty>) -> Ty {
        // Before unifying, so a generic `T` that becomes `&mut` still moves.
        let mut_expected = expected.is_some_and(|ty| self.is_mut_ref(ty));
        if let Some(string) = self.string_literal_coercion(expr, expected) {
            let key = self.hir(expr.id);
            self.results.string_literals.insert(key);
            self.record(expr.id, string);
            return string;
        }
        // Asked before the call is checked: checking it may fix `expected`.
        let wants_string = self.is_string(expected);
        let mut natural = self.expr_kind(expr, expected);
        // `one::<S>()` of `fn one<T: Has>() -> T::Out` is what `S` sets `Out`
        // to: a field or a pattern asks for its shape.
        if matches!(expr.kind, ExprKind::Call(..) | ExprKind::MethodCall(..)) {
            natural = self.normalize(natural);
        }
        if let Some(by_value) = self.view_callable(expected, natural, expr.span) {
            natural = by_value;
        }
        if wants_string {
            self.idiom_string_from(expr, natural);
        }
        if let Some(view) = expected.filter(|&view| self.view_coercion(view, natural)) {
            let key = self.hir(expr.id);
            self.results.view_from.insert(key, natural);
            self.record(expr.id, view);
            return view;
        }
        let ty = match expected {
            Some(expected) => {
                let errors = self.sink.error_count();
                let ty = self.unify_expect(expected, natural, expr.span);
                // After a mismatch the expected type stands in, so what
                // contains `expr` reports nothing more.
                if self.sink.error_count() > errors {
                    self.mismatched = Some((expr.id, natural));
                    expected
                } else {
                    ty
                }
            }
            None => natural,
        };
        if self.boxed_unsizing(ty, natural) {
            let key = self.hir(expr.id);
            self.results.unsized_from.insert(key, natural);
        }
        if !matches!(expr.kind, ExprKind::Ref(..))
            && (self.ref_coerced(natural, ty) || self.reborrows(expr, natural, mut_expected))
        {
            let key = self.hir(expr.id);
            self.results.ref_coerced_from.insert(key, natural);
        }
        if matches!(
            self.tcx().kind_ref(self.infcx.resolve(natural)),
            TyKind::FnDef(..) | TyKind::Closure(..)
        ) && matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::FnPtr(..)
        ) {
            let key = self.hir(expr.id);
            self.results.reified_from.insert(key, natural);
        }
        self.record(expr.id, ty);
        ty
    }

    /// Whether `natural` is a reference to a `Path` or `PathBuf` (`OsStr`,
    /// `OsString`) where the view `expected` is wanted: Rust's `&Path` from
    /// `&PathBuf`, which here calls `as_path`.
    pub(super) fn view_coercion(&mut self, expected: Ty, natural: Ty) -> bool {
        let TyKind::Adt(view, _) = self.tcx().kind(self.infcx.resolve(expected)) else {
            return false;
        };
        let owner = if self.ctxt.is_lang(view, "Path") {
            "PathBuf"
        } else if self.ctxt.is_lang(view, "OsStr") {
            "OsString"
        } else {
            return false;
        };
        let mut ty = self.infcx.resolve(natural);
        let mut peeled = 0;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
            peeled += 1;
        }
        if peeled == 0 {
            return false;
        }
        match self.tcx().kind(ty) {
            TyKind::Adt(id, _) if id == view => {
                self.infcx.unify(expected, ty);
                true
            }
            TyKind::Adt(id, _) => self.ctxt.is_lang(id, owner),
            _ => false,
        }
    }

    /// `Path::parent` where a callable of a `Path` is wanted: `Path` is
    /// Rust's `&Path`, so the item is `std`'s `PathCallable` function of
    /// that name, which takes it by value.
    pub(super) fn view_callable(
        &mut self,
        expected: Option<Ty>,
        natural: Ty,
        span: Span,
    ) -> Option<Ty> {
        let tcx = self.tcx();
        let TyKind::FnDef(id, _) = *tcx.kind_ref(natural) else {
            return None;
        };
        let expected = self.infcx.resolve(expected?);
        let sig = self.ctxt.fn_sig(id)?;
        let (true, [taken]) = (sig.has_self, sig.inputs.as_slice()) else {
            return None;
        };
        let TyKind::Ref(_, Mutability::Not, view) = *tcx.kind_ref(*taken) else {
            return None;
        };
        let is_path = |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Adt(id, _) if self.ctxt.is_lang(*id, "Path"));
        if !is_path(view) {
            return None;
        }
        let args = match tcx.kind(expected) {
            TyKind::FnPtr(inputs, _) => inputs,
            TyKind::Infer(_) => {
                let (bound, ..) = self.obligations.iter().rev().find(|(bound, ..)| {
                    self.infcx.resolve(bound.self_ty) == expected && self.is_fn_family(bound.trait_)
                })?;
                match tcx.kind(self.infcx.resolve(bound.substs.ty(0)?)) {
                    TyKind::Tuple(args) => args,
                    _ => return None,
                }
            }
            _ => return None,
        };
        let [arg] = args.as_slice() else {
            return None;
        };
        if !is_path(self.normalize(*arg)) {
            return None;
        }
        let pkg = self.ctxt.pkg();
        let by_value = self.ctxt.lang_item("PathCallable")?;
        let name = pkg.def(id).name;
        let method = (self.ctxt.inherent_impls_of(by_value).iter())
            .flat_map(|&imp| pkg.children(imp))
            .copied()
            .find(|&child| pkg.def(child).name == name)?;
        Some(self.def_ty(method, &None, span))
    }

    /// The `String` a string literal becomes where one is expected. Only a
    /// literal coerces: the allocation is visible in the source as the quotes.
    pub(super) fn string_literal_coercion(
        &self,
        expr: &HirExpr,
        expected: Option<Ty>,
    ) -> Option<Ty> {
        if !matches!(expr.kind, ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_))) {
            return None;
        }
        self.is_string(expected)
            .then(|| self.infcx.resolve(expected.expect("checked")))
    }

    /// Whether the `json!` leaf `receiver.to_json()` (its name spans the
    /// receiver) moves its value with `into_json` instead: a
    /// temporary, or a local `json_move` finds unused afterwards, of a type
    /// built only of `Value`, `Object`, `String`, `Vec` and `Option`, whose
    /// drop nothing observes.
    pub(super) fn json_leaf_moves(
        &self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        args: &[HirExpr],
        ty: Ty,
    ) -> bool {
        if name.name.as_str() != "to_json" || !args.is_empty() || name.span.lo != receiver.span.lo {
            return false;
        }
        if !self.json_owned(ty) {
            return false;
        }
        match receiver.kind {
            ExprKind::Call(..)
            | ExprKind::MethodCall(..)
            | ExprKind::StructLit(..)
            | ExprKind::Try(_) => true,
            ExprKind::Res(Res::Local(local), _) => {
                let pkg = self.ctxt.pkg();
                let may_keep = |arg: &HirExpr| {
                    self.results
                        .expr_ty
                        .get(&self.hir(arg.id))
                        .is_none_or(|&ty| self.may_keep(ty))
                };
                crate::json_move::local_moves(pkg, pkg.body(self.owner), expr.id, local, &may_keep)
            }
            _ => false,
        }
    }

    /// Whether an argument of type `ty` could store a borrow of the receiver:
    /// past one outer reference, it holds a reference, a lifetime or a type
    /// not known here.
    pub(super) fn may_keep(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        let ty = self.infcx.resolve(ty);
        let mut stack = vec![match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => inner,
            _ => ty,
        }];
        while let Some(ty) = stack.pop() {
            let ty = self.infcx.resolve(ty);
            match tcx.kind_ref(ty) {
                TyKind::Adt(_, substs)
                    if substs
                        .0
                        .iter()
                        .any(|arg| matches!(arg, GenericArg::Region(_))) =>
                {
                    return true;
                }
                TyKind::Ref(..)
                | TyKind::Ptr(..)
                | TyKind::Closure(..)
                | TyKind::Opaque(..)
                | TyKind::Dyn(..)
                | TyKind::Projection { .. }
                | TyKind::Param(..)
                | TyKind::Infer(_)
                | TyKind::Error => return true,
                _ => stack.extend(ty.walk(tcx)),
            }
        }
        false
    }

    pub(super) fn json_owned(&self, ty: Ty) -> bool {
        let TyKind::Adt(id, substs) = self.tcx().kind(self.infcx.resolve(ty)) else {
            return false;
        };
        match self.ctxt.lang_name(id) {
            Some("Value" | "Object" | "String") => true,
            Some("Vec" | "Option") => substs.tys().next().is_some_and(|arg| self.json_owned(arg)),
            _ => false,
        }
    }

    /// Whether a known type is `std`'s `String`.
    pub(crate) fn is_string(&self, ty: Option<Ty>) -> bool {
        ty.is_some_and(|ty| {
            matches!(
                self.tcx().kind(self.infcx.resolve(ty)),
                TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("String")
            )
        })
    }

    /// Whether `coerced` is a reference `natural` was coerced to: another
    /// referent or a `&mut` turned shared. A `&` expression lowers its own.
    pub(super) fn ref_coerced(&self, natural: Ty, coerced: Ty) -> bool {
        let tcx = self.tcx();
        match (
            tcx.kind(self.infcx.resolve(natural)),
            tcx.kind(self.infcx.resolve(coerced)),
        ) {
            (TyKind::Ref(_, from, a), TyKind::Ref(_, to, b)) => {
                from != to || self.infcx.resolve(a) != self.infcx.resolve(b)
            }
            _ => false,
        }
    }

    /// Whether a `&mut` place meets a known `&mut` expectation: it is
    /// reborrowed (`&mut *x`), not moved. A generic `T` expectation moves.
    pub(super) fn reborrows(&self, expr: &HirExpr, natural: Ty, mut_expected: bool) -> bool {
        mut_expected
            && matches!(
                expr.kind,
                ExprKind::Res(Res::Local(_) | Res::SelfValue, _)
                    | ExprKind::Field(..)
                    | ExprKind::TupleField(..)
                    | ExprKind::Index(..)
                    | ExprKind::Deref(_)
            )
            && self.is_mut_ref(natural)
    }

    pub(super) fn is_mut_ref(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind(self.infcx.resolve(ty)),
            TyKind::Ref(_, mutability, _) if mutability.is_mut()
        )
    }

    /// The `dyn` a `Box<dyn Trait>` holds, `Static` added as [`Self::with_static`].
    pub(super) fn boxed_dyn(&self, ty: Ty) -> Option<(Vec<TraitRef>, DynBindings)> {
        let TyKind::Adt(id, substs) = self.tcx().kind(self.infcx.resolve(ty)) else {
            return None;
        };
        if !probe::is_unsize_ptr(self.ctxt, id) {
            return None;
        }
        match self.tcx().kind(self.infcx.resolve(substs.ty(0)?)) {
            TyKind::Dyn(bounds, bindings, region) => {
                Some((self.with_static(bounds, region), bindings))
            }
            _ => None,
        }
    }

    /// A closure's `'static` `dyn` asks `Static` of what becomes it (E0748);
    /// another `dyn`'s region is borrowck's (E0810).
    pub(super) fn with_static(&self, mut bounds: Vec<TraitRef>, region: Region) -> Vec<TraitRef> {
        let closure = bounds.iter().any(|bound| {
            matches!(
                self.ctxt.lang_name(bound.trait_),
                Some("Fn" | "FnMut" | "FnOnce")
            )
        });
        if let (true, Region::Static, Some(static_)) = (
            closure,
            region,
            probe::named(self.ctxt, "Static", DefKind::Trait),
        ) {
            bounds.push(TraitRef {
                trait_: static_,
                self_ty: crate::lower::trait_self(self.ctxt, static_),
                substs: Substs::empty(),
            });
        }
        bounds
    }

    pub(super) fn expr_kind(&mut self, expr: &HirExpr, expected: Option<Ty>) -> Ty {
        if let ExprKind::Res(Res::Def(id), Some(args)) = &expr.kind {
            match self.pick_const(*id, args, expr.span) {
                Pick::Keep => {}
                Pick::Ambiguous => return self.error_ty(),
                Pick::Through(item, through) => return self.picked_const_ty(expr, item, through),
                Pick::Item(item) => return self.picked_item_ty(expr, item, args),
            }
        }
        match &expr.kind {
            ExprKind::Lit(lit) => self.lit_ty(lit, expr.span, expected),
            ExprKind::Res(Res::Def(id), args) if self.is_trait_const(*id) => {
                self.trait_const_ty(expr, *id, args)
            }
            // `Hh::<'b>::S` reads the trait's const through the impl, as `T::S` does.
            ExprKind::Res(Res::Def(id), args @ Some(list))
                if !Self::only_candidates(list) && self.trait_const_of_impl(*id).is_some() =>
            {
                let trait_const = self.trait_const_of_impl(*id).expect("checked above");
                self.trait_const_ty(expr, trait_const, args)
            }
            ExprKind::Res(Res::Def(id), args) if self.inherent_const_impl(*id).is_some() => {
                self.inherent_const_ty(expr, *id, args, true)
            }
            ExprKind::Res(Res::Def(id), args) if self.generic_const_impl(*id).is_some() => {
                self.generic_const_ty(expr, *id, args)
            }
            ExprKind::Res(res, args) => {
                self.qualified.clear();
                let ty = self.res_ty(*res, args, expr.span);
                let written = std::mem::take(&mut self.qualified);
                if !written.is_empty() && matches!(self.tcx().kind_ref(ty), TyKind::FnDef(..)) {
                    self.user_paths.push((self.hir(expr.id), written));
                }
                ty
            }
            ExprKind::Unary(op, inner) => self.unary(expr, *op, inner),
            ExprKind::Binary(op, lhs, rhs) => self.binary(expr, *op, lhs, rhs),
            ExprKind::Assign(op, lhs, rhs) => self.assign(expr, *op, lhs, rhs),
            ExprKind::Call(callee, args) => {
                let ty = match self.format_call(expr, callee, args) {
                    Some(ty) => ty,
                    None => self.call(expr, callee, args, expected),
                };
                self.solve_open_bounds();
                ty
            }
            ExprKind::MethodCall(receiver, name, turbofish, args) => {
                let ty = self.method_call(expr, receiver, name, args, turbofish, expected);
                self.solve_open_bounds();
                self.bind_new_associated();
                ty
            }
            ExprKind::Field(receiver, name) => self.field(receiver, name, expr.span),
            ExprKind::TupleField(receiver, index) => self.tuple_field(receiver, *index, expr.span),
            ExprKind::Index(base, index) => self.index(expr, base, index),
            ExprKind::Try(inner) => self.try_expr(inner, expr.span, expected),
            ExprKind::Cast(inner, ty) => self.cast(inner, ty, expr.span, expected),
            ExprKind::Ref(mutability, inner) => {
                // `&[a, b]` where `&[T]` is expected: the elements expect `T`.
                let inner_expected = match (&inner.kind, expected) {
                    (ExprKind::Array(items), Some(ty)) => {
                        match self.tcx().kind(self.infcx.resolve(ty)) {
                            TyKind::Ref(_, _, pointee) => {
                                match self.tcx().kind(self.infcx.resolve(pointee)) {
                                    TyKind::Slice(elem) | TyKind::Array(elem, _) => {
                                        Some(self.tcx().array(elem, items.len() as u64))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    }
                    // `&mut |x| ..` where `&mut dyn FnMut(i32)` is
                    // expected: the closure's signature comes from the `dyn`.
                    (ExprKind::Closure(..), Some(ty)) => {
                        match self.tcx().kind(self.infcx.resolve(ty)) {
                            TyKind::Ref(_, _, pointee) => {
                                if matches!(
                                    self.tcx().kind_ref(self.infcx.resolve(pointee)),
                                    TyKind::Infer(_)
                                ) {
                                    Some(pointee)
                                } else {
                                    self.boxed_closure = Some(ty);
                                    None
                                }
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let inner_ty = self.check_expr(inner, inner_expected);
                if *mutability == Mutability::Mut {
                    self.check_deref_mut(inner, "borrow as mutable");
                }
                self.tcx()
                    .intern(TyKind::Ref(Region::Erased, *mutability, inner_ty))
            }
            ExprKind::Deref(inner) => self.deref(inner, expr.span),
            ExprKind::Tuple(items) => {
                // An expected tuple type is each item's coercion site.
                let expected_items =
                    expected.and_then(|ty| match self.tcx().kind(self.infcx.resolve(ty)) {
                        TyKind::Tuple(tys) if tys.len() == items.len() => Some(tys),
                        _ => None,
                    });
                let mut tys = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let expected = expected_items.as_ref().map(|tys| tys[index]);
                    let ty = self.check_expr(item, expected);
                    tys.push(self.part_ty(ty, expected, item.span));
                }
                if tys.is_empty() {
                    self.unit()
                } else {
                    self.tcx().intern(TyKind::Tuple(tys))
                }
            }
            ExprKind::Array(items) => self.array(items, expr.span, expected),
            ExprKind::ArrayRepeat(value, len) => {
                // An expected array type is the repeated value's
                // coercion site, so `[id; 3]` may become an array of `fn`
                // pointers.
                //
                // The value is checked once, at the expected element
                // type when there is one, as an array literal's element is.
                // Checking it with no expectation first fixed a generic item's
                // `T` to a variable nothing constrained (`[g; 2]` was E0722)
                // and gave a closure a type `joins_as_pointer` could not use.
                let expected_elem =
                    expected.and_then(|ty| match self.tcx().kind(self.infcx.resolve(ty)) {
                        TyKind::Array(elem, _) => Some(elem),
                        _ => None,
                    });
                let elem = match expected_elem {
                    Some(elem) => {
                        let ty = self.check_expr(value, Some(elem));
                        self.unify_expect(elem, ty, value.span)
                    }
                    None => self.check_expr(value, None),
                };
                let elem = self.part_ty(elem, expected_elem, value.span);
                let count = self.array_len(len);
                // A repeat with a count above 1 copies its operand,
                // so it needs `Copy` unless the operand is a `const` path
                // (which is copied whatever its type). A count of 0 or 1
                // moves the one value.
                let many = self.tcx().const_value(count).is_none_or(|n| n > 1);
                if many && !self.is_const_path(value) {
                    self.push_copy_bound(elem, value.span);
                }
                self.tcx().intern(TyKind::Array(elem, count))
            }
            ExprKind::StructLit(res, args, fields, base) => {
                self.struct_lit(res, args, fields, base, expr.span, expected)
            }
            ExprKind::Block(block) => self.check_block(block, expected, false, false),
            ExprKind::If(cond, then, otherwise) => {
                self.if_expr(cond, then, otherwise, expected, false)
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                self.cond_parts(parts);
                self.if_branches(then, otherwise, expected, false)
            }
            ExprKind::Match(scrutinee, arms) => {
                self.match_expr(scrutinee, arms, expected, expr.span, false)
            }
            ExprKind::Loop(label, block) => self.loop_expr(label.as_ref(), block),
            ExprKind::While(label, cond, block) => {
                self.check_expr(cond, Some(self.bool_ty()));
                self.breaks
                    .push((label.as_ref().map(|l| l.name), self.unit()));
                self.check_unused_block(block);
                self.breaks.pop();
                self.unit()
            }
            ExprKind::WhileChain(label, parts, block) => {
                self.cond_parts(parts);
                self.breaks
                    .push((label.as_ref().map(|l| l.name), self.unit()));
                self.check_unused_block(block);
                self.breaks.pop();
                self.unit()
            }
            ExprKind::For(label, pat, iter, block) => {
                self.for_expr(label.as_ref(), pat, iter, block)
            }
            ExprKind::Closure(is_move, params, ret, def) => {
                self.closure(*is_move, params, ret.as_ref(), *def, expected)
            }
            ExprKind::Return(value) => {
                let ret_ty = self.ret_ty;
                match value {
                    Some(value) => {
                        let ty = self.check_expr(value, Some(ret_ty));
                        self.unify_expect(ret_ty, ty, value.span);
                    }
                    None => {
                        self.unify_expect(ret_ty, self.unit(), expr.span);
                    }
                }
                self.never()
            }
            ExprKind::Break(label, value) => {
                let target = match label {
                    Some(label) => self
                        .breaks
                        .iter()
                        .rev()
                        .find(|(name, _)| *name == Some(label.name))
                        .map(|(_, ty)| *ty),
                    None => self.breaks.last().map(|(_, ty)| *ty),
                };
                match value {
                    Some(value) => {
                        let ty = self.check_expr(value, target);
                        if let Some(target) = target {
                            self.unify_expect(target, ty, value.span);
                        }
                    }
                    None => {
                        if let Some(target) = target {
                            self.unify_expect(target, self.unit(), expr.span);
                        }
                    }
                }
                self.never()
            }
            ExprKind::Continue(_) => self.never(),
            ExprKind::Unsafe(block) => {
                self.unsafe_depth += 1;
                let ty = self.check_block(block, expected, false, false);
                self.unsafe_depth -= 1;
                ty
            }
            ExprKind::Range(start, end, inclusive) => {
                // The endpoints expect the element of an expected `Range<T>`,
                // not the range type itself (a generic `J` would become `i64`).
                let name = range_name(start.is_some(), end.is_some(), *inclusive);
                let expected = expected.and_then(|ty| {
                    let ty = self.infcx.resolve(ty);
                    match self.tcx().kind(ty) {
                        TyKind::Adt(def, substs) if self.ctxt.is_lang(def, name) => substs.ty(0),
                        _ => None,
                    }
                });
                let start_ty = start.as_ref().map(|start| self.check_expr(start, expected));
                let end_ty = end.as_ref().map(|end| self.check_expr(end, expected));
                let elem = match (start_ty, end_ty) {
                    (Some(start), Some(end)) if self.is_never(start) => Some(end),
                    (Some(start), Some(end)) => {
                        self.unify_expect(start, end, expr.span);
                        Some(start)
                    }
                    (Some(ty), None) | (None, Some(ty)) => Some(ty),
                    (None, None) => None,
                };
                let elem = elem.map(|elem| self.part_ty(elem, expected, expr.span));
                self.range_ty(name, elem)
            }
        }
    }
}
