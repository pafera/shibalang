//! Lints on strings, conversions and copies.

use super::{
    after, between, gap, int_range, is_local, postfix_safe, source_mark, Arms, ByRef, Checker,
    DefId, DefKind, ExprKind, Fix, HirBlock, HirExpr, HirPat, Lit, Mutability, NodeId, PatKind,
    PrimTy, Res, Site, Sites, Span, StmtKind, TraitRef, Ty, TyKind, TypeKind, UnOp, Visitor,
};

impl Checker<'_, '_> {
    /// Whether `expr` may end a loop body: a call (its value is dropped), or
    /// an expression every branch of which is `()` or diverges.
    pub(super) fn idiom_ends_unit(&self, expr: &HirExpr, last: bool) -> bool {
        let block = |block: &HirBlock| {
            block
                .tail
                .as_ref()
                .is_none_or(|tail| self.idiom_ends_unit(tail, false))
        };
        match &expr.kind {
            ExprKind::Call(..) | ExprKind::MethodCall(..) if last => true,
            ExprKind::If(_, then, otherwise) => {
                block(then)
                    && otherwise
                        .as_ref()
                        .is_none_or(|other| self.idiom_ends_unit(other, false))
            }
            ExprKind::Match(_, arms) => arms.iter().all(|arm| block(&arm.body)),
            ExprKind::Block(inner) | ExprKind::Unsafe(inner) => block(inner),
            _ => self
                .idiom_ty(expr.id)
                .is_some_and(|ty| self.is_unit(ty) || self.is_never(ty)),
        }
    }

    /// `Err(e) => return Err(f(e))` is `.map_err(fn(e) { f(e) })?`.
    pub(super) fn idiom_map_err(
        &mut self,
        expr: &HirExpr,
        scrutinee: &HirExpr,
        found: &Arms,
        returned: &HirExpr,
        head: Fix,
        close: &str,
    ) -> bool {
        if !found.other_last {
            return false;
        }
        let Some(error) = self.idiom_call(returned, "Result", "Err") else {
            return false;
        };
        let PatKind::TupleStruct(_, inner) = &found.other.pat.kind else {
            return false;
        };
        let (param, own) = match inner.as_slice() {
            [pat @ HirPat {
                kind: PatKind::Bind(ByRef::No, Mutability::Not, local, None),
                ..
            }] => (source_mark(pat.span), Some(*local)),
            [HirPat {
                kind: PatKind::Wild,
                ..
            }] => ("_".to_string(), None),
            _ => return false,
        };
        // A closure's error has no expected type to coerce to or infer from.
        let inferred = matches!(
            &error.kind,
            ExprKind::MethodCall(_, name, _, _)
                if matches!(name.name.as_str(), "into" | "try_into" | "parse" | "collect")
        );
        if inferred || self.idiom_coerced_within(error) || !self.idiom_capturable(error, own) {
            return false;
        }
        // `Err(C(e))` with `C` a path and `e` the error itself is
        // `.map_err(C)?` — no closure at all, so nothing moves.
        if let (Some(local), ExprKind::Call(callee, args)) = (own, &error.kind) {
            if let [arg] = args.as_slice() {
                if is_local(arg, local)
                    && matches!(callee.kind, ExprKind::Res(Res::Def(_), None))
                    && !self.idiom_coerced(arg.id)
                {
                    self.idiom(
                        scrutinee.span,
                        "map_err",
                        "this `match` is `.map_err(…)?`".to_string(),
                        vec![
                            head,
                            Fix::replace(
                                gap(scrutinee.span, callee.span),
                                format!("{close}.map_err("),
                            ),
                            Fix::replace(after(callee.span, expr.span), ")?"),
                        ],
                    );
                    return true;
                }
            }
        }
        self.idiom(
            scrutinee.span,
            "map_err",
            "this `match` is `.map_err(…)?`".to_string(),
            vec![
                head,
                Fix::replace(
                    gap(scrutinee.span, error.span),
                    format!("{close}.map_err(fn({param}) {{ "),
                ),
                Fix::replace(after(error.span, expr.span), " })?"),
            ],
        );
        true
    }

    /// `String`, `&String`, or neither.
    pub(super) fn idiom_string_ref(&self, ty: Ty) -> Option<bool> {
        let string = |ty: Ty| self.is_string(Some(ty));
        match self.tcx().kind(ty) {
            TyKind::Ref(_, Mutability::Not, inner) if string(self.infcx.resolve(inner)) => {
                Some(true)
            }
            _ if string(ty) => Some(false),
            _ => None,
        }
    }

    pub(super) fn idiom_str_ref(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind(ty),
            TyKind::Ref(_, Mutability::Not, inner)
                if matches!(self.tcx().kind(self.infcx.resolve(inner)), TyKind::Str)
        )
    }

    /// Whether `ty` is `&str` with no named lifetime — elided or an
    /// inference variable. A parameter written `&'a str` is not one: `&s`
    /// would borrow the local for `'a`, which the caller does not allow.
    pub(super) fn idiom_elided_str_ref(&self, ty: Ty) -> bool {
        match self.tcx().kind(ty) {
            TyKind::Ref(region, Mutability::Not, inner) => {
                matches!(
                    region,
                    shiba_types::Region::Erased | shiba_types::Region::Infer(_)
                ) && matches!(self.tcx().kind_ref(self.infcx.resolve(inner)), TyKind::Str)
            }
            _ => false,
        }
    }

    /// `s.as_str()` on a `String` or `&String`, written `s.as_str()`: `s`,
    /// and whether it is a `&String`.
    pub(super) fn idiom_as_str<'hir>(&self, expr: &'hir HirExpr) -> Option<(&'hir HirExpr, bool)> {
        let ExprKind::MethodCall(receiver, name, None, args) = &expr.kind else {
            return None;
        };
        if name.name.as_str() != "as_str"
            || !args.is_empty()
            || !postfix_safe(receiver)
            || name.span.lo != receiver.span.hi + 1
        {
            return None;
        }
        let borrowed = self.idiom_string_ref(self.idiom_ty(receiver.id)?)?;
        Some((receiver, borrowed))
    }

    /// `String::from(s.as_str())` is `s.clone()`.
    pub(super) fn idiom_string_call(&mut self, expr: &HirExpr, literals: &[Span]) {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return;
        };
        let ([arg], ExprKind::Res(Res::Def(id), None)) = (args.as_slice(), &callee.kind) else {
            return;
        };
        let data = self.ctxt.pkg().def(*id);
        if data.name.as_str() != "from"
            || data.kind != DefKind::AssocFn
            || !self.idiom_std_def(*id)
            || !self.is_string(self.idiom_ty(expr.id))
            || literals.contains(&expr.span)
            || self.idiom_coerced(arg.id)
            || !self
                .idiom_ty(arg.id)
                .is_some_and(|ty| self.idiom_str_ref(ty))
        {
            return;
        }
        if let Some((receiver, _)) = self.idiom_as_str(arg) {
            self.idiom(
                expr.span,
                "clone",
                "`String::from(s.as_str())` is `s.clone()`".to_string(),
                vec![
                    Fix::replace(between(expr.span, receiver.span), ""),
                    Fix::replace(after(receiver.span, expr.span), ".clone()"),
                ],
            );
        }
    }

    /// `Value::uint(x as u64)`, `Value::Number(Number::from_i64(x))`,
    /// `Value::Bool(b)`, `Value::String(s.to_string())` and the like are
    /// `x.to_json()`, which builds the same `Value`.
    pub(super) fn idiom_json_value(&mut self, expr: &HirExpr) -> Option<Span> {
        let Some(("Value", _)) = self.idiom_std_adt(expr.id) else {
            return None;
        };
        let (name, arg) = self.idiom_ctor(expr)?;
        let value = match name {
            "Bool"
                if self
                    .idiom_ty(arg.id)
                    .is_some_and(|ty| matches!(self.tcx().kind_ref(ty), TyKind::Bool)) =>
            {
                Some(arg)
            }
            "String" => self.idiom_text(arg),
            "Number" => self.idiom_number(arg),
            "uint" | "int" => self.idiom_whole(arg, name == "int"),
            _ => None,
        };
        let value = value?;
        let text = if postfix_safe(value)
            || matches!(value.kind, ExprKind::Lit(Lit::Bool(_) | Lit::Str(_)))
        {
            source_mark(value.span)
        } else {
            format!("({})", source_mark(value.span))
        };
        self.idiom(
            expr.span,
            "json_value",
            "`.to_json()` builds this `Value`".to_string(),
            vec![Fix::replace(expr.span, format!("{text}.to_json()"))],
        );
        Some(arg.span)
    }

    /// `x` of `Number::from_u64(x as u64)` or `Number::from_i64(x as i64)`.
    pub(super) fn idiom_number<'hir>(&self, arg: &'hir HirExpr) -> Option<&'hir HirExpr> {
        let (name, call) = self.idiom_ctor(arg)?;
        let ("Number", _) = self.idiom_std_adt(arg.id)? else {
            return None;
        };
        self.idiom_whole(
            call,
            match name {
                "from_i64" => true,
                "from_u64" => false,
                _ => return None,
            },
        )
    }

    /// The std ADT `id` has as its type: its name and `DefId`.
    pub(super) fn idiom_std_adt(&self, id: NodeId) -> Option<(&str, DefId)> {
        let ty = self.idiom_ty(id)?;
        let TyKind::Adt(def, _) = self.tcx().kind(ty) else {
            return None;
        };
        let name = self.ctxt.pkg().def(def).name.as_str();
        self.idiom_std_def(def).then_some((name, def))
    }

    /// A call `f(arg)` of a std function or variant: its name and `arg`.
    pub(super) fn idiom_ctor<'hir>(&self, expr: &'hir HirExpr) -> Option<(&str, &'hir HirExpr)> {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return None;
        };
        let ([arg], ExprKind::Res(Res::Def(id), None)) = (args.as_slice(), &callee.kind) else {
            return None;
        };
        let data = self.ctxt.pkg().def(*id);
        (self.idiom_std_def(*id) && matches!(data.kind, DefKind::Variant | DefKind::AssocFn))
            .then_some((data.name.as_str(), arg))
    }

    /// `s` of `s.to_string()` or `String::from(s)` where `s` is a string.
    pub(super) fn idiom_text<'hir>(&self, arg: &'hir HirExpr) -> Option<&'hir HirExpr> {
        let text = |expr: &HirExpr| {
            let mut ty = self.idiom_ty(expr.id)?;
            while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
                ty = self.infcx.resolve(inner);
            }
            Some(matches!(self.tcx().kind_ref(ty), TyKind::Str) || self.is_string(Some(ty)))
        };
        match &arg.kind {
            ExprKind::MethodCall(receiver, name, None, args)
                if name.name.as_str() == "to_string"
                    && args.is_empty()
                    && text(receiver) == Some(true) =>
            {
                Some(receiver)
            }
            ExprKind::Call(..) => {
                let (name, inner) = self.idiom_ctor(arg)?;
                (name == "from"
                    && self.is_string(self.idiom_ty(arg.id))
                    && self
                        .idiom_ty(inner.id)
                        .is_some_and(|ty| self.idiom_str_ref(ty)))
                .then_some(inner)
            }
            _ => None,
        }
    }

    /// `x` of the `u64`/`i64` argument `x as u64`/`x as i64` (or `x` as is)
    /// when `x` is a non-literal integer of the same sign that `as` keeps
    /// whole, so `x.to_json()` is the same number.
    pub(super) fn idiom_whole<'hir>(
        &self,
        arg: &'hir HirExpr,
        signed: bool,
    ) -> Option<&'hir HirExpr> {
        let value = match &arg.kind {
            ExprKind::Cast(inner, _) => inner,
            _ => arg,
        };
        if matches!(value.kind, ExprKind::Lit(_) | ExprKind::Unary(UnOp::Neg, _)) {
            return None;
        }
        // A source typed by later code would be an `i64` receiver: the cast stays.
        if self.open_casts.contains(&value.id) {
            return Some(arg);
        }
        let ty = self.idiom_ty(value.id)?;
        let kind = self.tcx().kind(ty);
        let (from, to) = (
            int_range(kind)?,
            int_range(self.tcx().kind(self.idiom_ty(arg.id)?))?,
        );
        let fits = from.1 .0 >= to.0 .0 && from.1 .1 <= to.0 .1;
        (self.idiom_int_bits(ty)? <= 64 && (from.0 .0 < 0) == signed && fits).then_some(value)
    }

    /// `E0744` for `Value::from(p)` where `p` has no `IntoValue` but is
    /// `Serialize`: `p.to_json()` (a likely fix).
    pub(in crate::check) fn idiom_into_value_fix(
        &mut self,
        obligation: &TraitRef,
        span: Span,
    ) -> Option<Fix> {
        if self.ctxt.pkg().def(obligation.trait_).name.as_str() != "IntoValue" {
            return None;
        }
        let serialize = self.obligation("Serialize", obligation.self_ty, &[])?;
        self.solver().select(&serialize, &self.param_env).ok()?;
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
        sites.walk_expr(&self.ctxt.pkg().body(self.owner).value);
        let call = sites.found.iter().find_map(|site| match site {
            Site::Call(call) => match &call.kind {
                ExprKind::Call(callee, args) if callee.span == span && args.len() == 1 => {
                    Some((*call, &args[0]))
                }
                _ => None,
            },
            _ => None,
        })?;
        let (call, arg) = call;
        let (name, _) = self.idiom_ctor(call)?;
        if name != "from" {
            return None;
        }
        let arg = match &arg.kind {
            ExprKind::Ref(Mutability::Not, inner) => inner,
            _ => arg,
        };
        let text = if postfix_safe(arg) {
            source_mark(arg.span)
        } else {
            format!("({})", source_mark(arg.span))
        };
        Some(Fix::replace(call.span, format!("{text}.to_json()")).likely())
    }

    /// `W0008` `match_as_str`: `match s.as_str()` of a `String`
    /// place whose arms are string literals or `_` is `match s`.
    pub(super) fn idiom_match_as_str(&mut self, expr: &HirExpr) {
        let ExprKind::Match(scrutinee, arms) = &expr.kind else {
            return;
        };
        let Some((receiver, _)) = self.idiom_as_str(scrutinee) else {
            return;
        };
        let mut root = receiver;
        while let ExprKind::Field(base, _) | ExprKind::TupleField(base, _) = &root.kind {
            root = base;
        }
        fn text(pat: &HirPat) -> bool {
            match &pat.kind {
                PatKind::Wild | PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => true,
                PatKind::Or(alts) => alts.iter().all(text),
                _ => false,
            }
        }
        if !matches!(root.kind, ExprKind::Res(Res::Local(_), _))
            || !arms.iter().all(|arm| text(&arm.pat))
        {
            return;
        }
        self.idiom(
            scrutinee.span,
            "match_as_str",
            "a `String` matches string literals as it is: `.as_str()` is not needed".to_string(),
            vec![Fix::replace(after(receiver.span, scrutinee.span), "")],
        );
    }

    /// Whether a call to `def` dispatches on the argument's own type alone.
    ///
    /// A method an impl supplies for a *generic* trait is dispatched through
    /// that trait's type parameter, so the rewrite is unsound there:
    /// `d.eat(s.as_str())` selects `impl Eat<&str> for D`, while `d.eat(&s)`
    /// infers `X = &String` and selects `impl Eat<&String> for D` — a
    /// different method with a different body. `true` for an inherent method,
    /// and for one whose trait declares no type parameters.
    pub(super) fn idiom_as_str_dispatch(&self, def: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        let mut current = pkg.def(def).parent;
        while let Some(id) = current {
            if let Some(reference) = self.ctxt.impl_trait_ref(id) {
                return self.ctxt.generics_of(reference.trait_).params.is_empty();
            }
            current = pkg.def(id).parent;
        }
        true
    }

    /// `W0008` `as_str_arg`: `s.as_str()` where the parameter's type
    /// is exactly `&str` is `&s` for a `String` and `s` for a `&String`.
    ///
    /// Only an argument of a non-generic callee: there `&s` would infer
    /// `&String`, and `Some(s.as_str())`/`vec![s.as_str()]` would change the
    /// type. A method receiver, `==` and `match` have their own idioms.
    pub(super) fn idiom_as_str_arg(&mut self, expr: &HirExpr) {
        let (inputs, args, offset) = match &expr.kind {
            ExprKind::Call(callee, args) => {
                let ExprKind::Res(Res::Def(id), None) = &callee.kind else {
                    return;
                };
                if !self.ctxt.generics_of(*id).params.is_empty() || !self.idiom_as_str_dispatch(*id)
                {
                    return;
                }
                let Some(sig) = self.ctxt.fn_sig(*id) else {
                    return;
                };
                (sig.inputs.clone(), args.as_slice(), 0)
            }
            ExprKind::MethodCall(_, _, _, args) => {
                let Some(resolution) = self.results.method_resolutions.get(&self.hir(expr.id))
                else {
                    return;
                };
                if !self.ctxt.generics_of(resolution.def).params.is_empty()
                    || !self.idiom_as_str_dispatch(resolution.def)
                {
                    return;
                }
                let Some(sig) = self.ctxt.fn_sig(resolution.def) else {
                    return;
                };
                (sig.inputs.clone(), args.as_slice(), 1)
            }
            _ => return,
        };
        for (index, arg) in args.iter().enumerate() {
            let Some(&want) = inputs.get(index + offset) else {
                continue;
            };
            if !self.idiom_elided_str_ref(want) {
                continue;
            }
            let Some((receiver, borrowed)) = self.idiom_as_str_any(arg) else {
                continue;
            };
            let drop = after(receiver.span, arg.span);
            if self.idiom_touched(drop) || self.idiom_coerced(receiver.id) {
                continue;
            }
            let mut fixes = Vec::with_capacity(2);
            if !borrowed {
                fixes.push(Fix::insert(
                    Span::new(receiver.span.file, receiver.span.lo, receiver.span.lo),
                    "&",
                ));
            }
            fixes.push(Fix::replace(drop, ""));
            self.idiom(
                arg.span,
                "as_str_arg",
                "a `String` coerces to `&str` where one is expected: `.as_str()` is not needed"
                    .to_string(),
                fixes,
            );
        }
    }

    // Only a `&String` place coerces to `&str`
    // *as a value*; a bare `String` does not pass where `&str` is expected
    // (E0710, whose fix is `&s`). The `as_str_arg` fix above therefore
    // inserts `&` for a `String` receiver, so its advice always compiles.

    /// `W0008` `as_str_arg` for a `let` whose annotation is exactly `&str`:
    /// `let s: &str = a.as_str()` is `let s: &str = &a`.
    pub(super) fn idiom_as_str_arg_let(&mut self, block: &HirBlock, at: usize) {
        let Some(stmt) = block.stmts.get(at) else {
            return;
        };
        let StmtKind::Let(_, Some(annotation), Some(init)) = &stmt.kind else {
            return;
        };
        // The annotation must be `&str` exactly — elided lifetime, not
        // `&'a str` (where `&s` would borrow the local for the wrong region).
        let TypeKind::Ref(None, Mutability::Not, inner) = &annotation.kind else {
            return;
        };
        if !matches!(inner.kind, TypeKind::Res(Res::Prim(PrimTy::Str), _)) {
            return;
        }
        let Some((receiver, borrowed)) = self.idiom_as_str_any(init) else {
            return;
        };
        let drop = after(receiver.span, init.span);
        if self.idiom_touched(drop) || self.idiom_coerced(receiver.id) {
            return;
        }
        let mut fixes = Vec::with_capacity(2);
        if !borrowed {
            fixes.push(Fix::insert(
                Span::new(receiver.span.file, receiver.span.lo, receiver.span.lo),
                "&",
            ));
        }
        fixes.push(Fix::replace(drop, ""));
        self.idiom(
            init.span,
            "as_str_arg",
            "a `String` coerces to `&str` where one is expected: `.as_str()` is not needed"
                .to_string(),
            fixes,
        );
    }

    /// [`Self::idiom_as_str`] that also takes `&mut String`; `Some(true)` when
    /// the receiver is a reference (so `s` alone coerces).
    pub(super) fn idiom_as_str_any<'hir>(
        &self,
        expr: &'hir HirExpr,
    ) -> Option<(&'hir HirExpr, bool)> {
        let ExprKind::MethodCall(receiver, name, None, args) = &expr.kind else {
            return None;
        };
        if name.name.as_str() != "as_str"
            || !args.is_empty()
            || !postfix_safe(receiver)
            || name.span.lo != receiver.span.hi + 1
        {
            return None;
        }
        let ty = self.idiom_ty(receiver.id)?;
        let string = |ty: Ty| self.is_string(Some(ty));
        match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) if string(self.infcx.resolve(inner)) => Some((receiver, true)),
            _ if string(ty) => Some((receiver, false)),
            _ => None,
        }
    }

    /// `W0008` `owned_copy`: `.to_string()`, `.into_owned()`,
    /// `.to_owned()` or `.clone()` of a call's `String` is that `String`.
    pub(super) fn idiom_owned_copy(&mut self, expr: &HirExpr) {
        let ExprKind::MethodCall(receiver, name, None, args) = &expr.kind else {
            return;
        };
        if !matches!(
            name.name.as_str(),
            "to_string" | "into_owned" | "to_owned" | "clone"
        ) || !args.is_empty()
            || !matches!(receiver.kind, ExprKind::Call(..) | ExprKind::MethodCall(..))
            || name.span.lo != receiver.span.hi + 1
            || self.idiom_coerced(receiver.id)
            || !self.is_string(self.idiom_ty(receiver.id))
            || !self.is_string(self.idiom_ty(expr.id))
        {
            return;
        }
        let Some(resolution) = self.results.method_resolutions.get(&self.hir(expr.id)) else {
            return;
        };
        if !self.idiom_std_def(resolution.def) {
            return;
        }
        let drop = after(receiver.span, expr.span);
        if self.idiom_touched(drop) {
            return;
        }
        self.idiom(
            expr.span,
            "owned_copy",
            format!("`.{}()` copies a `String` nothing else holds", name.name),
            vec![Fix::replace(drop, "")],
        );
    }
}
