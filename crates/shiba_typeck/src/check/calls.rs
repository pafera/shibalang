//! Function calls, method calls and format strings.

use shiba_diag::{receiver_mark, source_mark};

use super::{
    bit_method, codes, is_place, os_text_method, parse_template, probe, similar_name, std_fn,
    Checker, ClosureKind, Confidence, DefId, DefKind, Diagnostic, ExprKind, Fix, FloatTy, Folder,
    GenericArg, GlobalCtxt, HirExpr, HirType, InferCtxt, Lit, MethodKind, MethodResolution,
    Mutability, Piece, ReachFlags, Region, Res, SelectionError, Span, Spec, Substs, Symbol,
    TraitRef, Ty, TyCtxt, TyFlags, TyKind, UintTy, VarKind,
};

/// The longest receiver or argument that a message repeats.
const MARK_LIMIT: u32 = 60;

impl Checker<'_, '_> {
    // ---- calls ------------------------------------------------------------

    /// Check a `std::fmt` call whose first argument is a template literal.
    ///
    /// Returns `None` for every other call, which then takes the ordinary path:
    /// that is how `std::fmt`'s own `print` reaches `format(arguments)`.
    pub(super) fn format_call(
        &mut self,
        expr: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
    ) -> Option<Ty> {
        let ExprKind::Res(res, _) = &callee.kind else {
            return None;
        };
        let id = res.def()?;
        if !std_fn(
            self.ctxt,
            id,
            "fmt",
            &["format", "print", "println", "eprint", "eprintln"],
        ) {
            return None;
        }
        let output = self.ctxt.fn_sig(id)?.output;
        let mut faulted = false;
        let (pieces, values) = match args.first() {
            Some(HirExpr {
                kind: ExprKind::Lit(Lit::Str(template) | Lit::RawStr(template)),
                span: template_span,
                ..
            }) => {
                let (pieces, fault) = parse_template(template, *template_span);
                if let Some(mut diag) = fault {
                    // Doubling is certain only when it leaves as many
                    // holes as there are arguments.
                    if crate::format::holes_after_doubling(template) != Some(args.len() - 1) {
                        for fix in &mut diag.fixes {
                            fix.confidence = Confidence::Likely;
                        }
                    }
                    self.sink.emit(diag);
                    faulted = true;
                }
                (pieces, &args[1..])
            }
            // `println(s)`: one non-literal argument prints as `{}`.
            Some(_) if args.len() == 1 && !self.is_arguments(id, &args[0]) => {
                let hole = Piece::Hole {
                    spec: Spec::Display,
                    index: 0,
                };
                (vec![hole], args)
            }
            _ => return None,
        };
        // The arguments the template reads: each hole's, and each `N$`'s.
        let mut counts: Vec<usize> = Vec::new();
        let mut holes = 0;
        for piece in &pieces {
            if let Piece::Hole { spec, index } = piece {
                holes = holes.max(index + 1);
                counts.extend(spec.count_args());
            }
        }
        let holes = counts.iter().fold(holes, |most, index| most.max(index + 1));
        // A malformed template counts only the holes before its fault.
        if holes != values.len() && !faulted {
            let message = format!(
                "this template has {holes} placeholder(s), but {} argument(s) were passed",
                values.len()
            );
            self.emit(codes::E0731, expr.span, message);
        }
        let mut checked: Vec<(Ty, Span)> = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            // A width or precision argument is a `usize`.
            let usize_ty = self.tcx().uint(UintTy::Usize);
            let expected = counts.contains(&index).then_some(usize_ty);
            let ty = self.check_expr(value, expected);
            if expected.is_some() {
                self.unify_expect(usize_ty, ty, value.span);
            }
            checked.push((ty, value.span));
        }
        for piece in &pieces {
            let Piece::Hole { spec, index } = piece else {
                continue;
            };
            if let Some(&(ty, span)) = checked.get(*index) {
                let key = self.hir(values[*index].id);
                self.formats.push((*spec, ty, span, key));
            }
        }
        self.results.format_args.insert(self.hir(expr.id), pieces);
        Some(output)
    }

    /// Whether `arg` is a local of `callee`'s own parameter type
    /// (`format(arguments)` inside `std::fmt`).
    pub(super) fn is_arguments(&mut self, callee: DefId, arg: &HirExpr) -> bool {
        let ExprKind::Res(Res::Local(local), _) = arg.kind else {
            return false;
        };
        let Some(param) = self
            .ctxt
            .fn_sig(callee)
            .and_then(|sig| sig.inputs.first().copied())
        else {
            return false;
        };
        let ty = self.results.local(local);
        self.infcx.resolve(ty) == param
    }

    /// Report `E0732` unless `ty`, or what it refers to, implements the
    /// trait its hole prints with; return how many references to look through.
    pub(super) fn format_obligation(&mut self, spec: Spec, ty: Ty, span: Span) -> u32 {
        let ty = self.normalize(self.infcx.resolve(ty));
        if matches!(self.tcx().kind_ref(ty), TyKind::Error | TyKind::Infer(_)) {
            return 0;
        }
        let name = if spec.is_debug() { "Debug" } else { "Display" };
        // A reference prints as what it points at.
        let mut target = ty;
        let mut derefs = 0;
        loop {
            let Some(obligation) = self.obligation(name, target, &[]) else {
                return 0;
            };
            if !matches!(
                self.solver().select(&obligation, &self.param_env),
                Err(SelectionError::NotImplemented)
            ) {
                if let Some((base, _)) = spec.radix() {
                    let mut pointee = target;
                    while let TyKind::Ref(_, _, inner) = self.tcx().kind(pointee) {
                        pointee = inner;
                    }
                    let integer = matches!(
                        self.tcx().kind_ref(pointee),
                        TyKind::Int(_) | TyKind::Uint(_)
                    );
                    if !integer {
                        let shown = self.show(ty);
                        self.emit(
                            codes::E0732,
                            span,
                            format!(
                                "this hole prints an integer in base {base}, and `{shown}` is not one"
                            ),
                        );
                        return 0;
                    }
                }
                return derefs;
            }
            match self.tcx().kind(target) {
                TyKind::Ref(_, _, inner) => {
                    target = inner;
                    derefs += 1;
                }
                _ => break,
            }
        }
        let shown = self.show(ty);
        // A type that could derive `Debug` gets the derive as a fix.
        let derive = spec
            .is_debug()
            .then(|| self.derive_fix(ty, "Debug"))
            .flatten();
        let message = if derive.is_some() {
            format!("`{shown}` does not implement `Debug`; add `#[derive(Debug)]`")
        } else if spec.is_debug() {
            format!("`{shown}` does not implement `Debug`; implement `Debug` for it")
        } else {
            format!(
                "`{shown}` does not implement `Display`; implement `Display` for it, or use `{{:?}}`"
            )
        };
        let mut diag = Diagnostic::error(codes::E0732, span, message);
        if let Some(fix) = derive {
            diag = diag.with_fix(fix);
        }
        self.sink.emit(diag);
        0
    }

    pub(super) fn call(
        &mut self,
        expr: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
        expected: Option<Ty>,
    ) -> Ty {
        let span = expr.span;
        let captured: Vec<usize> = self.captures.iter().map(|(_, used)| used.len()).collect();
        self.callee = Some(callee.span);
        let callee_ty = self.check_expr(callee, None);
        let callee_ty = self.callable_target(callee_ty, callee.span);
        if let TyKind::Closure(id, _) = self.tcx().kind(callee_ty) {
            let kind = self.results.closure_kinds.get(&id).copied();
            let key = self.hir(expr.id);
            self.results
                .call_kinds
                .insert(key, kind.unwrap_or(ClosureKind::FnOnce));
            if self.deferred_closures.iter().any(|d| d.0 == id) {
                self.deferred_calls.push((id, key));
            }
        }
        if let Some((inputs, output, kind)) = self.fn_bound_sig(callee_ty) {
            // `FnMut` is called through `&mut self` and `FnOnce` consumes it,
            // so neither is reachable through a shared reference.
            if kind != ClosureKind::Fn
                && matches!(
                    self.tcx().kind_ref(callee_ty),
                    TyKind::Ref(_, Mutability::Not, _)
                )
            {
                let what = match kind {
                    ClosureKind::FnMut => "`FnMut`",
                    _ => "`FnOnce`",
                };
                let message = format!("calling {what} through a `&` reference needs `&mut`");
                self.emit(codes::E0710, callee.span, message);
                return self.error_ty();
            }
            let key = self.hir(expr.id);
            self.results.call_kinds.insert(key, kind);
            // Calling an `FnMut` borrows its callee `&mut`, which goes
            // through `IndexMut` when the callee is an index.
            if kind == ClosureKind::FnMut {
                self.check_deref_mut(callee, "call");
            }
            if inputs.len() != args.len() {
                self.arity(inputs.len(), args.len(), span);
            }
            for (index, arg) in args.iter().enumerate() {
                let expected = inputs.get(index).copied();
                let actual = self.check_expr(arg, expected);
                if let Some(expected) = expected {
                    self.unify_expect(expected, actual, arg.span);
                }
            }
            return output;
        }
        match self.tcx().kind(callee_ty) {
            TyKind::FnDef(id, substs) => {
                let output = self.call_fn(id, &substs, args, span, expected);
                self.settle_overlap(callee, output)
            }
            TyKind::FnPtr(inputs, output) => {
                if inputs.len() != args.len() {
                    self.arity(inputs.len(), args.len(), span);
                }
                for (index, arg) in args.iter().enumerate() {
                    let expected = inputs
                        .get(index)
                        .copied()
                        .unwrap_or_else(|| self.error_ty());
                    let actual = self.check_expr(arg, Some(expected));
                    self.unify_expect(expected, actual, arg.span);
                }
                output
            }
            TyKind::Closure(id, _) => {
                let (inputs, output) = self
                    .results
                    .closure_sigs
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| (Vec::new(), self.unit()));
                if inputs.len() != args.len() {
                    self.arity(inputs.len(), args.len(), span);
                }
                for (index, arg) in args.iter().enumerate() {
                    let expected = inputs
                        .get(index)
                        .copied()
                        .unwrap_or_else(|| self.error_ty());
                    let actual = self.check_expr(arg, Some(expected));
                    self.unify_expect(expected, actual, arg.span);
                }
                output
            }
            TyKind::Param(..) => {
                // A value of a type parameter bounded by an `Fn`-family trait.
                // v0.1 cannot write `Fn(A) -> R`, so the bound carries no
                // signature: each argument is checked on its own and the
                // result is a variable that defaults to `()` when the context
                // does not constrain it.
                for arg in args {
                    self.check_expr(arg, None);
                }
                self.infcx.var_at(VarKind::Unit, span)
            }
            TyKind::Infer(_) => {
                self.emit(
                    codes::E0710,
                    callee.span,
                    "cannot infer what is called here; annotate the callee",
                );
                self.error_ty()
            }
            TyKind::Error => self.error_ty(),
            _ => {
                if self.shadowed_builtin(callee).is_some() {
                    // The local is not what is called, so no closure captures it here.
                    for ((_, used), len) in self.captures.iter_mut().zip(captured) {
                        used.truncate(len);
                    }
                }
                if let Some(ty) = self.builtin_for_local(expr, callee, args, expected) {
                    return ty;
                }
                let message = format!("`{}` is not callable", self.show(callee_ty));
                let mut diag = Diagnostic::error(codes::E0710, callee.span, message);
                if let Some((note, at)) = self.shadowed_fn(callee) {
                    diag = diag
                        .with_span(at, "this local shadows the function")
                        .with_extra("note", note);
                }
                self.sink.emit(diag);
                self.error_ty()
            }
        }
    }

    /// The note when a local hides a function of its module by name.
    pub(super) fn shadowed_fn(&self, callee: &HirExpr) -> Option<(String, Span)> {
        let ExprKind::Res(Res::Local(local), _) = callee.kind else {
            return None;
        };
        let pkg = self.ctxt.pkg();
        let data = pkg.body(self.owner).locals.get(local.index())?;
        let name = data.name?;
        let module = self.module_of(self.owner)?;
        let shadows = pkg.children(module).iter().any(|&child| {
            let def = pkg.def(child);
            def.kind == DefKind::Fn && def.name == name
        });
        shadows.then(|| {
            let note =
                format!("the local `{name}` shadows the function `{name}`; rename the local");
            (note, data.span)
        })
    }

    /// A non-callable local named like a builtin does not shadow it:
    /// the call reaches the builtin, as `format!` does in Rust.
    pub(super) fn builtin_for_local(
        &mut self,
        expr: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
        expected: Option<Ty>,
    ) -> Option<Ty> {
        let (name, _) = self.shadowed_builtin(callee)?;
        let module = if matches!(
            name.as_str(),
            "format" | "print" | "println" | "eprint" | "eprintln"
        ) {
            "fmt"
        } else {
            "panic"
        };
        let pkg = self.ctxt.pkg();
        let root = pkg
            .iter_defs()
            .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
            .map(|(id, _)| id)?;
        let find = |parent: DefId, kind: DefKind, name: &str| {
            pkg.children(parent).iter().copied().find(|&child| {
                let data = pkg.def(child);
                data.kind == kind && data.name.as_str() == name
            })
        };
        let std = find(root, DefKind::Mod, "std")?;
        let module = find(std, DefKind::Mod, module)?;
        let def = find(module, DefKind::Fn, &name)?;
        let synthetic = HirExpr {
            id: callee.id,
            span: callee.span,
            kind: ExprKind::Res(Res::Def(def), None),
        };
        let key = self.hir(callee.id);
        self.results.builtin_callees.insert(key, def);
        self.check_expr(&synthetic, None);
        Some(match self.format_call(expr, &synthetic, args) {
            Some(ty) => ty,
            None => self.call(expr, &synthetic, args, expected),
        })
    }

    /// The name and binding of a local callee named like a builtin function.
    pub(super) fn shadowed_builtin(&self, callee: &HirExpr) -> Option<(String, Span)> {
        const BUILTINS: [&str; 11] = [
            "format",
            "print",
            "println",
            "eprint",
            "eprintln",
            "assert",
            "assert_eq",
            "assert_ne",
            "panic",
            "todo",
            "unreachable",
        ];
        let ExprKind::Res(Res::Local(local), _) = callee.kind else {
            return None;
        };
        let pkg = self.ctxt.pkg();
        let data = pkg.body(self.owner).locals.get(local.index())?;
        let name = data.name?;
        BUILTINS
            .contains(&name.as_str())
            .then(|| (name.as_str().to_string(), data.span))
    }

    /// The signature an `Fn`-family bound gives a callee: a type parameter's
    /// where-clause, or the trait of a `dyn` behind a reference or `Box`.
    pub(super) fn fn_bound_sig(&self, ty: Ty) -> Option<(Vec<Ty>, Ty, ClosureKind)> {
        let tcx = self.tcx();
        let ty = self.infcx.resolve(ty);
        let dyn_bounds = |inner: Ty| match tcx.kind(self.infcx.resolve(inner)) {
            TyKind::Dyn(bounds, ..) => Some(bounds),
            _ => None,
        };
        let param_bounds = |ty: Ty| -> Vec<TraitRef> {
            self.param_env
                .iter()
                .filter(|bound| self.infcx.resolve(bound.self_ty) == ty)
                .cloned()
                .collect()
        };
        let bounds: Vec<TraitRef> = match tcx.kind(ty) {
            // A callee that auto-derefed all the way to `dyn Fn*` is
            // called through its own bounds.
            TyKind::Dyn(bounds, ..) => bounds.clone(),
            TyKind::Param(..) => param_bounds(ty),
            TyKind::Opaque(..) => self.solver().opaque_env(ty),
            // A `&mut F` receiver calls through the bound on `F` itself.
            TyKind::Ref(_, _, inner) => {
                let inner = self.infcx.resolve(inner);
                if matches!(tcx.kind_ref(inner), TyKind::Param(..)) {
                    param_bounds(inner)
                } else if let TyKind::Adt(id, substs) = tcx.kind(inner) {
                    // `&Box<dyn Fn>` is called as the `dyn` inside the box.
                    if probe::is_unsize_ptr(self.ctxt, id) {
                        dyn_bounds(substs.ty(0)?)?
                    } else {
                        dyn_bounds(inner)?
                    }
                } else {
                    dyn_bounds(inner)?
                }
            }
            TyKind::Adt(id, substs) if probe::is_unsize_ptr(self.ctxt, id) => {
                dyn_bounds(substs.ty(0)?)?
            }
            _ => return None,
        };
        bounds.iter().find_map(|bound| {
            let kind = match self.ctxt.lang_name(bound.trait_)? {
                "Fn" => ClosureKind::Fn,
                "FnMut" => ClosureKind::FnMut,
                "FnOnce" => ClosureKind::FnOnce,
                _ => return None,
            };
            let mut tys = bound.substs.tys();
            let args = self.infcx.resolve(tys.next()?);
            let output = tys.next()?;
            let inputs = match tcx.kind(args) {
                TyKind::Tuple(items) => items,
                TyKind::Unit => Vec::new(),
                _ => vec![args],
            };
            Some((inputs, output, kind))
        })
    }

    /// What a callee of type `ty` is called as: a reference to a closure is
    /// called as the closure itself, and only an `Fn` one through a shared
    /// reference.
    ///
    /// A call auto-derefs its callee through `&`, `&mut`, `Box`, `Arc`
    /// and `Rc` until it reaches a `fn` pointer, a closure or a `dyn Fn*`, as
    /// Rust does — `Arc<Box<dyn Fn(i32) -> i32>>` is callable.
    pub(super) fn callable_target(&mut self, ty: Ty, span: Span) -> Ty {
        let mut ty = self.infcx.resolve(ty);
        let mut shared_only = false;
        let mut held = false;
        let mut counted = false;
        let mut by_ref = false;
        let mut derefed = false;
        loop {
            let kind = self.tcx().kind(ty);
            match kind {
                TyKind::Ref(_, mutability, inner) => {
                    if matches!(mutability, Mutability::Not) {
                        shared_only = true;
                    }
                    by_ref = true;
                    ty = self.infcx.resolve(inner);
                    derefed = true;
                }
                TyKind::Adt(id, substs) if probe::is_unsize_ptr(self.ctxt, id) => {
                    let Some(inner) = substs.ty(0) else {
                        return ty;
                    };
                    // An `Arc` or `Rc` only lends `&`.
                    held = true;
                    counted |= self.tcx().def_name(id).as_str() != "Box";
                    ty = self.infcx.resolve(inner);
                    derefed = true;
                }
                _ => break,
            }
            // A `dyn Fn*` is the target: calling it needs no further step.
            if matches!(self.tcx().kind_ref(ty), TyKind::Dyn(..)) {
                break;
            }
            // A closure reached through a `&` still obeys the `Fn`/`FnMut` rule
            // below, so stop peeling once one is in hand.
            if matches!(
                self.tcx().kind_ref(ty),
                TyKind::Closure(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Param(..)
            ) {
                break;
            }
        }
        if !derefed {
            return ty;
        }
        // `f(..)` through `&fn(..)`, as Rust's autoderef.
        if matches!(
            self.tcx().kind_ref(ty),
            TyKind::FnPtr(..) | TyKind::FnDef(..)
        ) {
            return ty;
        }
        // `FnMut` is called through `&mut self` and `FnOnce` consumes it, so
        // neither is reachable through a shared reference — however many
        // pointers the shared reference was peeled through (`&Box<dyn FnMut>`).
        let kind = match self.tcx().kind(ty) {
            TyKind::Closure(id, _) => Some(
                self.results
                    .closure_kinds
                    .get(&id)
                    .copied()
                    .unwrap_or(ClosureKind::FnOnce),
            ),
            TyKind::Dyn(..) => self.fn_bound_sig(ty).map(|(_, _, kind)| kind),
            TyKind::Param(..) | TyKind::Opaque(..) => {
                self.fn_bound_sig(ty).map(|(_, _, kind)| kind)
            }
            _ => None,
        };
        let Some(kind) = kind else {
            return ty;
        };
        // A deferred closure's kind is not known yet: judged after settling.
        if let TyKind::Closure(id, _) = self.tcx().kind(ty) {
            if self.deferred_closures.iter().any(|d| d.0 == id) {
                let flags = (shared_only, counted, held, by_ref);
                self.deferred_kind_checks.push((id, flags, span));
                return ty;
            }
        }
        let flags = (shared_only, counted, held, by_ref);
        if self.callee_kind_error(ty, kind, flags, span) {
            return self.error_ty();
        }
        ty
    }

    /// E0710 when a callee of `kind` is reached through pointers that cannot
    /// call it; `flags`: shared, `Arc`/`Rc`, held, by reference.
    pub(super) fn callee_kind_error(
        &mut self,
        ty: Ty,
        kind: ClosureKind,
        flags: ReachFlags,
        span: Span,
    ) -> bool {
        let (shared_only, counted, held, by_ref) = flags;
        // An `FnMut` call does not borrow its callee as `&mut` yet, and
        // an owned `FnOnce` cannot be moved out of a reference.
        // Nor out of a `Box` of its *concrete* type — rustc probes `Fn`
        // first for such a place callee, so `Box<{closure}>` whose closure is
        // only `FnOnce` is E0525. A `Box<F>` with `F` a type parameter bound
        // `FnOnce` still calls (`fn once<F: FnOnce()>(f: Box<F>) { f() }`),
        // because the box is moved out of as a whole; `Box<dyn FnOnce()>` is
        // the same case through a `dyn`.
        let held_owned = !matches!(self.tcx().kind_ref(ty), TyKind::Dyn(..))
            && match kind {
                ClosureKind::FnMut => held,
                ClosureKind::FnOnce => {
                    by_ref || (held && matches!(self.tcx().kind_ref(ty), TyKind::Closure(..)))
                }
                ClosureKind::Fn => false,
            };
        if (shared_only || counted || held_owned) && kind != ClosureKind::Fn {
            let what = match kind {
                ClosureKind::FnMut => "`FnMut`",
                _ => "`FnOnce`",
            };
            let message = if shared_only {
                format!("calling {what} through a `&` reference needs `&mut`")
            } else if counted {
                format!("calling {what} through an `Arc` or `Rc`, which only lends a `&`")
            } else if kind == ClosureKind::FnMut {
                "calling an `FnMut` through a `Box` of its own type is not supported; call it unboxed or as `Box<dyn FnMut>`".to_string()
            } else if held {
                format!(
                    "calling {what} through a `Box` of its own type is not supported; call it unboxed or as `Box<dyn FnOnce()>`"
                )
            } else {
                format!("calling {what} consumes it, so a `&mut` reference to it is not enough")
            };
            self.emit(codes::E0710, span, message);
            return true;
        }
        false
    }

    /// The destructor was called by name (rustc's E0040).
    pub(super) fn destructor_named(&mut self, span: Span) {
        let diag = Diagnostic::error(
            codes::E0813,
            span,
            "`drop` is the destructor, so it may not be called by name",
        )
        .with_extra(
            "note",
            "the compiler runs it when the value goes out of scope; call `drop(x)` to drop it now",
        );
        self.sink.emit(diag);
    }

    /// Whether `def` is the `drop` of a `Drop` impl, which only the
    /// compiler may call (rustc's E0040).
    pub(super) fn is_drop_method(&self, def: DefId) -> bool {
        if self.tcx().def_name(def).as_str() != "drop" {
            return false;
        }
        let Some(parent) = self.ctxt.pkg().def(def).parent else {
            return false;
        };
        // The trait's own `drop` (`Drop::drop(&mut s)`), or the impl's.
        if self.ctxt.pkg().def(parent).kind == DefKind::Trait {
            return self.ctxt.lang_name(parent) == Some("Drop");
        }
        let Some(trait_) = self.ctxt.impl_trait_ref(parent) else {
            return false;
        };
        self.ctxt.lang_name(trait_.trait_) == Some("Drop")
    }

    /// Report a call of `id`, which needs an `unsafe` block, outside one.
    fn unsafe_call(&mut self, id: DefId, foreign: bool, span: Span) {
        if self.unsafe_depth > 0 {
            return;
        }
        let message = format!(
            "calling the {} function `{}` needs an `unsafe` block",
            if foreign { "foreign" } else { "unsafe" },
            self.tcx().def_name(id)
        );
        self.emit(codes::E0719, span, message);
    }

    pub(super) fn call_fn(
        &mut self,
        id: DefId,
        substs: &Substs,
        args: &[HirExpr],
        span: Span,
        expected: Option<Ty>,
    ) -> Ty {
        let Some(sig) = self.ctxt.fn_sig(id).cloned() else {
            return self.ctor_call(id, substs, args, span, expected);
        };
        let inputs: Vec<Ty> = sig
            .inputs
            .iter()
            .map(|&ty| self.instantiate_ty(id, substs, ty))
            .collect();
        let output = self.instantiate_ty(id, substs, sig.output);
        // An expected result fixes the type arguments first, so arguments
        // coerce to them (`Vec::from(&[f])` as `Vec<fn(i32) -> i32>`); a
        // `Box<dyn Trait>` is left to coerce the result instead.
        if expected.is_some_and(|ty| self.boxed_dyn(ty).is_none() && !self.boxed_slice(ty)) {
            let output = self.infcx.resolve(output);
            self.expect_adt(output, expected);
        }
        let foreign = self.ctxt.pkg().def(id).kind == DefKind::ExternFn
            && !(sig.abi.is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
                && safe_intrinsic(self.ctxt.pkg().def(id).name.as_str()));
        if sig.is_unsafe || foreign {
            self.unsafe_call(id, foreign, span);
        }
        if inputs.len() != args.len() {
            if self.assert_arity(id, args, span) {
                // The missing message's type is not asked about again.
                let tcx = self.tcx();
                let str_ref = tcx.intern(TyKind::Ref(
                    Region::Erased,
                    Mutability::Not,
                    tcx.intern(TyKind::Str),
                ));
                for &ty in inputs.iter().skip(args.len()) {
                    if matches!(tcx.kind_ref(self.infcx.resolve(ty)), TyKind::Infer(_)) {
                        self.infcx.unify(ty, str_ref);
                    }
                }
            } else {
                self.arity(inputs.len(), args.len(), span);
            }
        }
        // `assert_eq(a, b)` borrows its operands, as Rust's macro does.
        let autoref = std_fn(self.ctxt, id, "panic", &["assert_eq", "assert_ne"]);
        let boxed_fn =
            expected.filter(|&ty| self.boxed_dyn(ty).is_some() && self.fn_bound_sig(ty).is_some());
        let before = self.sink.len();
        for (index, arg) in closures_last(args) {
            let expected = inputs
                .get(index)
                .copied()
                .unwrap_or_else(|| self.error_ty());
            if autoref {
                if let TyKind::Ref(_, Mutability::Not, inner) =
                    self.tcx().kind(self.infcx.resolve(expected))
                {
                    let actual = self.check_expr(arg, Some(inner));
                    self.unify_expect(inner, actual, arg.span);
                    let key = self.hir(arg.id);
                    self.results.autoref_args.insert(key);
                    continue;
                }
            }
            // Earlier arguments may decide a projection in this one.
            let expected = self.normalize(expected);
            // `Box::new(|x| …)` where a `Box<dyn Fn(&T)>` is expected, and the
            // same of `Arc` and `Rc`: the closure takes its signature from the
            // `dyn`, as Rust's.
            if let Some(boxed) = boxed_fn {
                if matches!(arg.kind, ExprKind::Closure(..)) && self.boxes(output, expected) {
                    self.boxed_closure = Some(boxed);
                }
            }
            let hint = self.hint_for_into(expected, arg);
            // An argument holding a `fn` pointer coerces to the impl's
            // source type, so `[for<'x> fn ..; 1]` is passed as the instance
            // `Vec`'s `T` names (Rust resolves `T` from the argument first).
            let target = if hint.is_none() {
                self.target_of_into(expected)
            } else {
                None
            };
            let wanted = match (hint, target) {
                (Some(hint), _) => Some(hint),
                (None, Some(_)) => None,
                (None, None) => Some(expected),
            };
            let actual = self.check_expr(arg, wanted);
            if self.holds_fn_ptr(actual) {
                let source = match (hint, target) {
                    (Some(hint), _) => Some(hint),
                    (None, Some(target)) => self
                        .source_for_into(self.infcx.resolve(actual), target)
                        .map(|(pattern, ..)| pattern),
                    _ => None,
                };
                if let Some(source) = source {
                    self.infcx.unify(expected, source);
                }
            }
            self.unify_expect(expected, actual, arg.span);
        }
        if self.sink.diagnostics()[before..]
            .iter()
            .any(|diag| diag.code == codes::E0710)
        {
            self.mismatched_calls.push(span);
        }
        output
    }

    /// Whether `output` is `Box<T>`, `Arc<T>` or `Rc<T>` for the variable `item`.
    pub(super) fn boxes(&self, output: Ty, item: Ty) -> bool {
        let item = self.infcx.resolve(item);
        if !matches!(self.tcx().kind_ref(item), TyKind::Infer(_)) {
            return false;
        }
        match self.tcx().kind(self.infcx.resolve(output)) {
            TyKind::Adt(id, substs) => {
                probe::is_unsize_ptr(self.ctxt, id)
                    && substs.ty(0).map(|ty| self.infcx.resolve(ty)) == Some(item)
            }
            _ => false,
        }
    }

    /// `E0713` for an `assert` reached through a function value
    /// (no condition text is there to name it) and `assert_eq(a, b, m, x)`: a
    /// message is one `&str` or a literal template.
    pub(super) fn assert_arity(&mut self, id: DefId, args: &[HirExpr], span: Span) -> bool {
        if std_fn(self.ctxt, id, "panic", &["assert"]) && args.len() == 1 {
            let at = args[0].span;
            let message = "`assert` called as a value takes its message: `assert(cond, \"why\")`";
            let fix = Fix::insert(
                Span::new(at.file, at.hi, at.hi),
                ", \"assertion failed\"".to_string(),
            );
            self.sink
                .emit(Diagnostic::error(codes::E0713, span, message).with_fix(fix));
            return true;
        }
        let pair = std_fn(self.ctxt, id, "panic", &["assert_eq", "assert_ne"]);
        if pair && args.len() > 2 {
            let message = "`assert_eq` and `assert_ne` take one `&str` message or a literal template (`assert_eq(a, b, \"{} differ\", x)`); otherwise use `assert(a == b, message)`";
            self.emit(codes::E0713, args[2].span, message);
            return true;
        }
        false
    }

    pub(super) fn arity(&mut self, expected: usize, found: usize, span: Span) {
        let message = format!("expected {expected} argument(s), found {found}");
        self.emit(codes::E0713, span, message);
    }

    /// Call a tuple struct or tuple variant constructor.
    pub(super) fn ctor_call(
        &mut self,
        id: DefId,
        substs: &Substs,
        args: &[HirExpr],
        span: Span,
        expected: Option<Ty>,
    ) -> Ty {
        let data = self.ctxt.pkg().def(id);
        let adt_id = match data.kind {
            DefKind::Variant => match data.parent {
                Some(parent) => parent,
                None => return self.error_ty(),
            },
            _ => id,
        };
        // Its lifetimes too, as `fresh_adt_ty` gives a literal's, so
        // borrowck sees `G(&s)` may hold a borrow.
        let lifetimes = self.ctxt.generics_of(adt_id).lifetimes.len();
        let has_regions = substs
            .0
            .iter()
            .any(|arg| matches!(arg, GenericArg::Region(_)));
        let substs = if lifetimes > 0 && !has_regions {
            let mut args = vec![GenericArg::Region(Region::Erased); lifetimes];
            args.extend(substs.0.iter().copied());
            Substs::new(args)
        } else {
            substs.clone()
        };
        let adt_ty = self.tcx().intern(TyKind::Adt(adt_id, substs));
        self.expect_adt(adt_ty, expected);
        let declared = self.variant_fields(adt_ty, id);
        if declared.len() != args.len() {
            self.arity(declared.len(), args.len(), span);
        }
        for (index, arg) in args.iter().enumerate() {
            let expected = declared.get(index).copied();
            let actual = self.check_expr(arg, expected);
            if let Some(expected) = expected {
                self.unify_expect(expected, actual, arg.span);
            }
        }
        adt_ty
    }

    /// Take a constructor's type arguments from the expected type, so its
    /// fields are coercion sites: `Some(Box::new(circle))` as
    /// `Option<Box<dyn Shape>>`.
    pub(super) fn expect_adt(&mut self, adt_ty: Ty, expected: Option<Ty>) {
        let Some(expected) = expected else {
            return;
        };
        let expected = self.infcx.resolve(expected);
        if let (TyKind::Adt(want, _), TyKind::Adt(have, _)) =
            (self.tcx().kind(expected), self.tcx().kind(adt_ty))
        {
            if want == have && self.could_unify(adt_ty, expected) {
                self.infcx.unify(adt_ty, expected);
            }
        }
        // `slice::from_ref(m)` as a `&[Value]`: no coercion changes the items.
        if let Some((want, have)) = self.slice_item(expected).zip(self.slice_item(adt_ty)) {
            if matches!(self.tcx().kind_ref(have), TyKind::Infer(_)) {
                self.infcx.unify(have, want);
            }
        }
    }

    /// The `T` of a `&[T]` or `&mut [T]`.
    fn slice_item(&self, ty: Ty) -> Option<Ty> {
        let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) else {
            return None;
        };
        match self.tcx().kind(self.infcx.resolve(inner)) {
            TyKind::Slice(item) => Some(self.infcx.resolve(item)),
            _ => None,
        }
    }

    pub(super) fn variant_fields(&mut self, adt_ty: Ty, variant: DefId) -> Vec<Ty> {
        let TyKind::Adt(adt_id, substs) = self.tcx().kind(adt_ty) else {
            return Vec::new();
        };
        let Some(adt) = self.ctxt.adt_def(adt_id) else {
            return Vec::new();
        };
        let Some(found) = adt.variants.iter().find(|found| found.def_id == variant) else {
            return Vec::new();
        };
        let tys: Vec<Ty> = found
            .fields
            .iter()
            .map(|field| self.ctxt.field_ty(field, &substs))
            .collect();
        tys
    }

    /// The integer type `expected` names, when its method `name` returns it.
    pub(super) fn literal_receiver(&self, expected: Option<Ty>, name: Symbol) -> Option<Ty> {
        let ty = self.infcx.resolve(expected?);
        if !matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_)) {
            return None;
        }
        let candidates = self.solver().method_candidates(ty, name, &self.param_env);
        match candidates.as_slice() {
            [only]
                if self
                    .ctxt
                    .fn_sig(only.def)
                    .is_some_and(|sig| sig.output == ty) =>
            {
                Some(ty)
            }
            _ => None,
        }
    }

    /// `W0006`: `t.f(6)` where `f` is a field holding a `fn` pointer and no
    /// method `f` applies is the call `(t.f)(6)`; Rust rejects it (E0599).
    /// `None`, checking nothing, when `f` is no such field.
    pub(super) fn field_call(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        args: &[HirExpr],
        resolved: Ty,
    ) -> Option<Ty> {
        let ((field, _), raw) =
            self.autoderef_raw(resolved, |ctxt, ty| probe::own_field(ctxt, ty, name.name))?;
        self.check_raw_place(raw, name.span);
        let field = self.infcx.resolve(field);
        // A field holding a `dyn Fn*` (directly or through `Arc`/`Rc`/`Box`)
        // is called the same way a `fn` pointer field is.
        let (inputs, output) = if let TyKind::FnPtr(inputs, output) = self.tcx().kind(field) {
            (inputs, output)
        } else {
            let (inputs, output, _) = self.fn_bound_sig(field)?;
            (inputs, output)
        };
        let key = self.hir(expr.id);
        self.results.field_calls.insert(key);
        let open = Span::new(receiver.span.file, receiver.span.lo, receiver.span.lo);
        let close = Span::new(name.span.file, name.span.hi, name.span.hi);
        let message = format!(
            "`{0}` is a field holding a callable, not a method; calling it is written `(x.{0})(…)`",
            name.name
        );
        self.sink.emit(
            Diagnostic::warning(codes::W0006, name.span, message)
                .with_extra("spelling", "field_call")
                .with_fix(Fix::insert(open, "("))
                .with_fix(Fix::insert(close, ")")),
        );
        if inputs.len() != args.len() {
            self.arity(inputs.len(), args.len(), expr.span);
        }
        for (index, arg) in args.iter().enumerate() {
            let expected = inputs
                .get(index)
                .copied()
                .unwrap_or_else(|| self.error_ty());
            let actual = self.check_expr(arg, Some(expected));
            self.unify_expect(expected, actual, arg.span);
        }
        Some(output)
    }

    /// [`Self::method_call_in_scope`] with the call's traits in scope.
    pub(super) fn method_call(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        args: &[HirExpr],
        turbofish: &Option<Vec<HirType>>,
        expected: Option<Ty>,
    ) -> Ty {
        let pkg = self.ctxt.pkg();
        let scope = (pkg.bodies.get(&self.owner).into_iter())
            .flat_map(|body| &body.scoped)
            .find(|(id, _)| *id == expr.id)
            .map_or(&[][..], |(_, traits)| traits.as_slice());
        let saved = std::mem::replace(&mut self.scope, scope);
        let ty = self.method_call_in_scope(expr, receiver, name, args, turbofish, expected);
        self.scope = saved;
        ty
    }

    pub(super) fn method_call_in_scope(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        args: &[HirExpr],
        turbofish: &Option<Vec<HirType>>,
        expected: Option<Ty>,
    ) -> Ty {
        let mut receiver_ty = self.check_expr(receiver, None);
        // `Trait::f(&x)` returns `<X as Trait>::Out`, which `X`'s impl decides.
        if self
            .tcx()
            .flags(self.infcx.resolve(receiver_ty))
            .intersects(TyFlags::PROJECTION)
        {
            receiver_ty = self.normalize(self.infcx.resolve(receiver_ty));
        }
        let mut resolved = self.infcx.resolve(receiver_ty);
        if resolved.has_error(self.tcx()) {
            for arg in args {
                self.check_expr(arg, None);
            }
            return self.error_ty();
        }
        // An open receiver may be decided by what is pending.
        if self.settle_open_receiver(resolved) {
            receiver_ty = self.infcx.resolve(receiver_ty);
            resolved = receiver_ty;
        }
        // A raw pointer's pointee must be known to call a method on it.
        if let TyKind::Ptr(_, pointee) = self.tcx().kind(resolved) {
            let pointee = self.infcx.resolve(pointee);
            if matches!(self.tcx().kind_ref(pointee), TyKind::Infer(_))
                && self.infcx.var_kind_of(pointee) == Some(VarKind::General)
            {
                let message = format!("type annotations needed for `{}`", self.show(resolved));
                let mut diag = Diagnostic::error(codes::E0722, receiver.span, message);
                // rustc's own repair: suffix the literal.
                if let Some(fix) = self.suffix_literal(receiver, resolved) {
                    diag = diag.with_fix(fix);
                }
                self.sink.emit(diag);
                for arg in args {
                    self.check_expr(arg, None);
                }
                return self.error_ty();
            }
        }
        let into_json;
        let name = if self.json_leaf_moves(expr, receiver, name, args, resolved) {
            into_json = shiba_ast::Ident::new("into_json", name.span);
            &into_json
        } else {
            name
        };
        let mut candidates =
            self.solver()
                .method_candidates(receiver_ty, name.name, &self.param_env);
        // A range of open integers keeps them open while a method applies
        // (`(0..10).step_by(3).collect::<Vec<i32>>()`).
        let first = candidates.first().and_then(|one| one.trait_);
        let one_trait = first.is_some() && candidates.iter().all(|one| one.trait_ == first);
        if (candidates.is_empty() || candidates.len() > 1 && one_trait) && self.is_range(resolved) {
            self.default_range_elem(receiver_ty);
            resolved = self.infcx.resolve(receiver_ty);
            candidates = self
                .solver()
                .method_candidates(receiver_ty, name.name, &self.param_env);
        }
        // Once one in scope applies, no other trait takes the call when the type is known.
        let near = candidates.iter().any(|one| one.near);
        if !near {
            let found = self.vec_into_iter(receiver, resolved, name);
            let better = |found: &[probe::Candidate]| {
                candidates.is_empty() || found.iter().any(|one| one.near)
            };
            if let Some((iter_ty, found)) = found.filter(|(_, found)| better(found)) {
                receiver_ty = iter_ty;
                resolved = iter_ty;
                candidates = found;
            }
        }
        // An unsuffixed literal's receiver that no single method fits takes
        // the expected integer type when the method returns it
        // (`let x: u32 = 1.shl(5)`), else its default (`3.min(4)` is
        // `i64::min`).
        if candidates.len() != 1 {
            let of_literal = self.open_literal_method(resolved, name.name, name.span);
            if let Some(found) = of_literal.filter(|found| found.near || !near) {
                candidates = vec![found];
            } else if self.ambiguous_literal_method(resolved, name.name, expected) {
                // rustc's E0689. The receiver is still `{integer}`/
                // `{float}`, the method is inherent on several primitive
                // types, and nothing pins the type here, so Rust refuses
                // rather than picking one (a later line's annotation is not
                // a reason it can use).
                let message = format!(
                    "can't call method `{}` on ambiguous numeric type `{}`; suffix the literal",
                    name.name,
                    self.show(resolved)
                );
                let mut diag = Diagnostic::error(codes::E0722, receiver.span, message);
                // rustc's own repair: suffix the literal.
                if let Some(fix) = self.suffix_literal(receiver, resolved) {
                    diag = diag.with_fix(fix);
                }
                self.sink.emit(diag);
                for arg in args {
                    self.check_expr(arg, None);
                }
                return self.error_ty();
            } else if let Some((found, inputs, output)) =
                self.open_literal_inherent(resolved, name.name)
            {
                let key = self.hir(expr.id);
                self.results.method_resolutions.insert(
                    key,
                    MethodResolution {
                        def: found.def,
                        substs: found.substs,
                        kind: MethodKind::Inherent,
                    },
                );
                self.open_methods
                    .push((key, name.name, resolved, name.span));
                if inputs.len() != args.len() {
                    self.arity(inputs.len(), args.len(), name.span);
                }
                for (arg, &want) in args.iter().zip(&inputs) {
                    let actual = self.check_expr(arg, Some(want));
                    self.unify_expect(want, actual, arg.span);
                }
                return output;
            }
        }
        if candidates.len() != 1 {
            // The literal itself, or the one a reference points at
            // (`b.cmp(a)` on two `&{integer}`).
            let mut literal = resolved;
            while let TyKind::Ref(_, _, inner) = self.tcx().kind(literal) {
                literal = self.infcx.resolve(inner);
            }
            let kind = self.infcx.var_kind_of(literal);
            let known = match kind {
                Some(VarKind::Int) if literal == resolved => {
                    self.literal_receiver(expected, name.name)
                }
                Some(VarKind::Float) => Some(self.tcx().float(FloatTy::F64)),
                _ => None,
            };
            if known.is_some() || kind == Some(VarKind::Int) {
                match known {
                    Some(known) => self.infcx.unify(literal, known),
                    None => self.infcx.default_int(literal),
                };
                candidates =
                    self.solver()
                        .method_candidates(receiver_ty, name.name, &self.param_env);
                candidates.retain(|one| one.near || !near);
            }
        }
        // A subtrait's body sees `Self: Super` twice, once as a bound and once
        // through `Self: Sub`; the same method is not an ambiguity.
        let mut index = 0;
        while index < candidates.len() {
            let same = candidates[..index].iter().any(|seen| {
                seen.def == candidates[index].def && seen.substs == candidates[index].substs
            });
            if same {
                candidates.remove(index);
            } else {
                index += 1;
            }
        }
        if let Some(found) = self.boxed_get(&candidates, resolved, name, args.len()) {
            candidates = found;
        }
        if candidates.is_empty() {
            if let Some(ty) = self.field_call(expr, receiver, name, args, resolved) {
                return ty;
            }
        }
        // Two traits that Rust has in scope are ambiguous (its E0034).
        if candidates.len() > 1 && candidates.iter().all(|one| one.near) {
            let turbofish = turbofish.is_some();
            if let Some(message) =
                self.two_traits(&candidates, name, receiver, receiver_ty, args, turbofish)
            {
                self.emit(codes::E0714, name.span, message);
                for arg in args {
                    self.check_expr(arg, None);
                }
                return self.error_ty();
            }
        }
        let mut prechecked: Option<Vec<Ty>> = None;
        let candidate = match candidates.len() {
            0 => {
                let message = if matches!(self.tcx().kind_ref(resolved), TyKind::Infer(_)) {
                    format!(
                        "the type of this receiver is not known here, so `{}` cannot be looked up; annotate it",
                        name.name
                    )
                } else {
                    format!(
                        "no method `{}` applies to `{}`",
                        name.name,
                        self.show(receiver_ty)
                    )
                };
                let mut diag = Diagnostic::error(codes::E0715, name.span, message);
                // `x.clone()` of a type that could derive `Clone`.
                let derivable = match name.name.as_str() {
                    "clone" => Some("Clone"),
                    "eq" | "ne" => Some("PartialEq"),
                    "cmp" => Some("Ord"),
                    "partial_cmp" => Some("PartialOrd"),
                    "hash" => Some("Hash"),
                    _ => None,
                };
                if let Some(fix) = derivable.and_then(|name| self.derive_fix(resolved, name)) {
                    let trait_name = derivable.expect("matched");
                    diag = diag
                        .with_extra("note", format!("add `#[derive({trait_name})]`"))
                        .with_fix(fix);
                    self.sink.emit(diag);
                    return self.error_ty();
                }
                if let Some(note) = self.not_in_scope_hint(receiver_ty, name.name) {
                    self.sink.emit(diag.with_extra("note", note));
                    return self.error_ty();
                }
                // A field of that name is read without a call: `m.end()` is
                // `m.end`.
                let field = self
                    .autoderef(resolved, |ctxt, ty| probe::own_field(ctxt, ty, name.name))
                    .is_some();
                if field && args.is_empty() {
                    let at = Span::new(name.span.file, name.span.hi, expr.span.hi);
                    diag = diag
                        .with_label("this is a field, not a method")
                        .with_fix(Fix::delete(at));
                } else if let Some((nearest, def)) = self.nearest_method(resolved, name.name) {
                    let sig = self.ctxt.fn_sig(def).map(|sig| {
                        let inputs: Vec<String> =
                            sig.inputs.iter().map(|&ty| self.show(ty)).collect();
                        let output = match self.tcx().kind(sig.output) {
                            TyKind::Unit => String::new(),
                            _ => format!(" -> {}", self.show(sig.output)),
                        };
                        format!("`fn {nearest}({}){output}`; ", inputs.join(", "))
                    });
                    let hint =
                        os_text_method(self.tcx(), name.name.as_str(), self.peel_refs(resolved))
                            .map_or_else(|| self.api_hint(resolved), str::to_string);
                    diag = diag
                        .with_fix(Fix::replace(name.span, nearest).likely())
                        .with_extra("note", format!("{}{hint}", sig.unwrap_or_default()));
                } else if let Some(note) =
                    os_text_method(self.tcx(), name.name.as_str(), self.peel_refs(resolved))
                {
                    diag = diag.with_extra("note", note);
                } else if !matches!(self.tcx().kind_ref(resolved), TyKind::Infer(_)) {
                    diag = diag.with_extra("note", self.api_hint(resolved));
                }
                self.sink.emit(diag);
                return self.error_ty();
            }
            1 => candidates.into_iter().next().expect("one candidate"),
            count => {
                // Several trait impls (`PartialEq<A>`, `PartialEq<B>`): the
                // arguments pick one.
                let tys: Vec<Ty> = args.iter().map(|arg| self.check_expr(arg, None)).collect();
                let mut fitting = self.fitting(&candidates, &tys);
                // The expected type picks among several applicable
                // methods when exactly one returns it (`let sl: &[u8] =
                // a.borrow()` on `[u8; 3]`, `String`/`Vec` likewise).
                if fitting.len() != 1 {
                    if let Some(only) = self.expected_return_pick(&candidates, expected) {
                        fitting = vec![only];
                    }
                }
                if fitting.len() != 1 && name.name.as_str() == "as_ref" {
                    if let Some(text) = self.text_view(&candidates, self.peel_refs(resolved)) {
                        fitting = vec![text];
                    }
                }
                if fitting.len() != 1 {
                    // One trait's method over impls that differ in a trait
                    // argument (`Extend<T>`, `Extend<&T>`): it stays open for
                    // the bound to settle.
                    let Some(open) = self.one_trait_method(&candidates, name.span) else {
                        let message = format!(
                            "{count} methods named `{}` apply to `{}`",
                            name.name,
                            self.show(receiver_ty)
                        );
                        let mut diag = Diagnostic::error(codes::E0714, name.span, message);
                        if name.name.as_str() == "as_ref" {
                            let note =
                                "state the type of the view: `let view: &Type = value.as_ref()`";
                            diag = diag.with_extra("note", note);
                        }
                        self.sink.emit(diag);
                        return self.error_ty();
                    };
                    fitting = vec![open];
                }
                prechecked = Some(tys);
                fitting.remove(0)
            }
        };
        let mut candidate = candidate;
        // A provided method's impl parameter only the trait's arguments name
        // arrives unknown: `impl<K> Ext<(K, i32)> for S`.
        if self
            .ctxt
            .pkg()
            .def(candidate.def)
            .parent
            .is_some_and(|parent| self.ctxt.pkg().def(parent).kind == DefKind::Trait)
            && candidate.substs.tys().any(|ty| ty.has_error(self.tcx()))
        {
            struct Holes<'s, 'a, 'pkg>(&'s InferCtxt<'a, 'pkg>, Span);
            impl Folder for Holes<'_, '_, '_> {
                fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                    if tcx.kind(ty) == TyKind::Error {
                        return self.0.var_at(VarKind::General, self.1);
                    }
                    shiba_types::fold_ty(self, tcx, ty)
                }
            }
            let substs = candidate.substs.clone();
            candidate.substs = Holes(&self.infcx, name.span).fold_substs(self.tcx(), substs);
        }
        let kind = if candidate.trait_.is_some() {
            MethodKind::Trait
        } else {
            MethodKind::Inherent
        };
        // `Drop::drop` is the compiler's to call (rustc's E0040).
        if self.is_drop_method(candidate.def) {
            self.destructor_named(name.span);
        }
        self.check_deprecated(candidate.def, name.span);
        let Some(sig) = self.ctxt.fn_sig(candidate.def).cloned() else {
            return self.error_ty();
        };
        if !sig.has_self {
            let owner = match probe::adt_of(self.ctxt, resolved) {
                Some((adt, _)) => self.tcx().def_name(adt).to_string(),
                None => self.show(resolved),
            };
            let message = format!(
                "`{}` has no `self` parameter, so it is not a method; call it as `{owner}::{}(...)`",
                name.name, name.name
            );
            self.emit(codes::E0715, name.span, message);
            return self.error_ty();
        }
        if kind == MethodKind::Inherent {
            self.check_item_visible(candidate.def, name.span);
        }
        if sig.is_unsafe {
            self.unsafe_call(candidate.def, false, name.span);
        }
        let substs = self.method_substs(
            candidate.def,
            candidate.substs.clone(),
            turbofish,
            name.span,
        );
        self.register_predicates(candidate.def, &substs, name.span);
        // A method whose own `where Self: …` does not hold is reported
        // by its obligation, and its result is unknown, so the calls after it
        // stay quiet.
        if !self.self_bounds_hold(candidate.def, &substs) {
            return self.error_ty();
        }
        let key = self.hir(expr.id);
        self.results.method_resolutions.insert(
            key,
            MethodResolution {
                def: candidate.def,
                substs: substs.clone(),
                kind,
            },
        );
        self.check_bit_method_spelling(expr, receiver, name, args, candidate.def);
        self.check_guard_unwrap(expr, receiver, name, resolved);
        let mut inputs: Vec<Ty> = sig
            .inputs
            .iter()
            .map(|&ty| self.instantiate_ty(candidate.def, &substs, ty))
            .collect();
        let output = self.instantiate_ty(candidate.def, &substs, sig.output);
        let declared = inputs.remove(0);
        self.check_receiver(receiver, receiver_ty, declared, name);
        let args = self.atomic_ordering_args(args, inputs.len());
        let wanted = expected;
        if inputs.len() != args.len() {
            self.arity(inputs.len(), args.len(), name.span);
        }
        for (index, arg) in closures_last(args) {
            let expected = inputs
                .get(index)
                .copied()
                .unwrap_or_else(|| self.error_ty());
            let Some(tys) = &prechecked else {
                self.slice_result(output, wanted, expected, arg);
                let actual = self.check_expr(arg, Some(expected));
                self.unify_expect(expected, actual, arg.span);
                continue;
            };
            let actual = tys[index];
            let coerced = self.unify_expect(expected, actual, arg.span);
            // An argument `fitting` deref-coerced (`&&String` as `&String`).
            if self.ref_coerced(actual, coerced) {
                let key = self.hir(arg.id);
                self.results.ref_coerced_from.insert(key, actual);
                self.record(arg.id, coerced);
            }
        }
        output
    }

    /// What to say of `candidates` if they are of more than one trait, with the call to write
    /// if it is sure to be right. The text of the receiver and the arguments is a
    /// [`source_mark`] each.
    fn two_traits(
        &self,
        candidates: &[probe::Candidate],
        name: &shiba_ast::Ident,
        receiver: &HirExpr,
        ty: Ty,
        args: &[HirExpr],
        turbofish: bool,
    ) -> Option<String> {
        let of = candidates.first()?.trait_?;
        let other = (candidates.iter().filter_map(|one| one.trait_)).find(|&id| id != of)?;
        let shown = self.trait_paths(&[of, other]);
        let shown_ty = self.show(self.infcx.resolve(ty));
        let mut message = format!(
            "`{}` is a method of both `{}` and `{}` for `{shown_ty}`; name the trait",
            name.name, shown[0], shown[1]
        );
        let callable = [(of, other), (other, of)];
        let path = (callable.into_iter()).find_map(|(id, other)| self.callable(id, other));
        let span = receiver.span;
        let long = |span: Span| span.file != name.span.file || span.hi - span.lo > MARK_LIMIT;
        if let (Some(path), false) = (
            path,
            turbofish || long(span) || args.iter().any(|arg| long(arg.span)),
        ) {
            let solver = self.solver();
            solver.method_candidates(ty, name.name, &self.param_env);
            let (derefs, by) = solver.found_at();
            // Each step but the one from an array to its slice is a `*`.
            let mut at = self.infcx.resolve(ty);
            let mut stars = 0;
            let mut whole = "";
            for _ in 0..derefs {
                if matches!(self.tcx().kind_ref(at), TyKind::Array(..)) {
                    whole = "[..]";
                    break;
                }
                stars += 1;
                let next = probe::deref_once(self.ctxt, at)
                    .or_else(|| Some(solver.overloaded_deref(at, &self.param_env)?.0));
                at = self.infcx.resolve(next?);
            }
            let by = match by {
                Some(Mutability::Not) => "&",
                Some(Mutability::Mut) => "&mut ",
                None => "",
            };
            // `x` is a `&T` as `&*x` is.
            let plain = stars == 1
                && by == "&"
                && whole.is_empty()
                && matches!(
                    self.tcx().kind(self.infcx.resolve(ty)),
                    TyKind::Ref(_, Mutability::Not, _)
                );
            let mut call = if plain || stars == 0 && by.is_empty() {
                source_mark(span)
            } else if whole.is_empty() {
                format!("{by}{}{}", "*".repeat(stars), receiver_mark(span))
            } else if stars == 0 {
                format!("{by}{}{whole}", receiver_mark(span))
            } else {
                format!("{by}({}{}){whole}", "*".repeat(stars), receiver_mark(span))
            };
            for arg in args {
                call.push_str(", ");
                call.push_str(&source_mark(arg.span));
            }
            message.push_str(&format!(", as in `{path}::{}({call})`", name.name));
        }
        Some(message)
    }

    /// `o.map_or(&[], f)` where a `&[T]` is wanted: the array literal is that slice, not
    /// an array the other results must be too.
    fn slice_result(&mut self, output: Ty, wanted: Option<Ty>, param: Ty, arg: &HirExpr) {
        let is_array = matches!(&arg.kind, ExprKind::Ref(_, inner)
            if matches!(inner.kind, ExprKind::Array(_) | ExprKind::ArrayRepeat(..)));
        let (output, param) = (self.infcx.resolve(output), self.infcx.resolve(param));
        let open = matches!(self.tcx().kind_ref(output), TyKind::Infer(_));
        let Some(wanted) = wanted.filter(|_| is_array && open && output == param) else {
            return;
        };
        let wanted = self.infcx.resolve(wanted);
        if let TyKind::Ref(_, _, inner) = self.tcx().kind(wanted) {
            let inner = self.infcx.resolve(inner);
            if matches!(self.tcx().kind_ref(inner), TyKind::Slice(_)) {
                self.infcx.unify(output, wanted);
            }
        }
    }

    /// `W0006`: the `Ordering` arguments Rust's atomics end with. Every
    /// operation is `SeqCst`, so they are checked and not passed. Gives the
    /// arguments that are.
    pub(super) fn atomic_ordering_args<'h>(
        &mut self,
        args: &'h [HirExpr],
        want: usize,
    ) -> &'h [HirExpr] {
        if args.len() <= want {
            return args;
        }
        let pkg = self.ctxt.pkg();
        let is_ordering = |arg: &HirExpr| {
            let ExprKind::Res(Res::Def(id), _) = &arg.kind else {
                return false;
            };
            let Some(owner) = pkg.def(*id).parent else {
                return false;
            };
            let data = pkg.def(owner);
            data.kind == DefKind::Enum
                && data.name.as_str() == "Ordering"
                && data
                    .parent
                    .is_some_and(|module| pkg.def(module).name.as_str() == "atomic")
        };
        let (kept, extra) = args.split_at(want);
        if !extra.iter().all(is_ordering) {
            return args;
        }
        for (index, arg) in extra.iter().enumerate() {
            self.check_expr(arg, None);
            let key = self.hir(arg.id);
            self.results.dropped_args.insert(key);
            let lo = match args.get((want + index).wrapping_sub(1)) {
                Some(before) => before.span.hi,
                None => arg.span.lo,
            };
            let message = "an atomic takes no `Ordering`: every operation is `SeqCst`";
            self.sink.emit(
                Diagnostic::warning(codes::W0006, arg.span, message)
                    .with_extra("spelling", "atomic_ordering")
                    .with_fix(Fix::delete(Span::new(arg.span.file, lo, arg.span.hi))),
            );
        }
        kept
    }

    /// `W0006`: an iterator method on a `Vec` by value goes through
    /// `into_iter()`: `env::args().skip(1)`. Gives the iterator's type and
    /// the method's candidates on it.
    pub(super) fn vec_into_iter(
        &mut self,
        receiver: &HirExpr,
        resolved: Ty,
        name: &shiba_ast::Ident,
    ) -> Option<(Ty, Vec<probe::Candidate>)> {
        let is_vec = matches!(
            self.tcx().kind(resolved),
            TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("Vec")
        );
        if !is_vec {
            return None;
        }
        let into =
            self.solver()
                .method_candidates(resolved, Symbol::intern("into_iter"), &self.param_env);
        let [into] = into.as_slice() else {
            return None;
        };
        let sig = self.ctxt.fn_sig(into.def).cloned()?;
        let substs = self.method_substs(into.def, into.substs.clone(), &None, name.span);
        let output = self.instantiate_ty(into.def, &substs, sig.output);
        let iter_ty = self.normalize(self.infcx.resolve(output));
        if iter_ty.has_error(self.tcx()) || iter_ty.has_infer(self.tcx()) {
            return None;
        }
        let found = self
            .solver()
            .method_candidates(iter_ty, name.name, &self.param_env);
        let first = found.first()?;
        // A method that borrows would borrow the vector's iterator, a
        // temporary: only a value that is one already goes through it.
        let borrows = self.ctxt.fn_sig(first.def).is_some_and(|sig| {
            sig.inputs
                .first()
                .is_some_and(|&ty| matches!(self.tcx().kind_ref(ty), TyKind::Ref(..)))
        });
        if borrows && is_place(receiver) {
            return None;
        }
        let key = self.hir(receiver.id);
        self.results.vec_into_iter.insert(
            key,
            MethodResolution {
                def: into.def,
                substs,
                kind: MethodKind::Trait,
            },
        );
        let message = format!(
            "`{}` is an iterator's method: a `Vec` gives its iterator with `.into_iter()`",
            name.name
        );
        let at = Span::new(receiver.span.file, receiver.span.hi, receiver.span.hi);
        self.sink.emit(
            Diagnostic::warning(codes::W0006, name.span, message)
                .with_extra("spelling", "vec_into_iter")
                .with_fix(Fix::insert(at, ".into_iter()")),
        );
        Some((iter_ty, found))
    }

    /// `W0006`: `m.lock().unwrap()`. A lock gives its guard, not a `Result`
    /// (a poisoned lock panics), so the `.unwrap()` or `.expect(..)` goes.
    pub(super) fn check_guard_unwrap(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        receiver_ty: Ty,
    ) {
        if !matches!(name.name.as_str(), "unwrap" | "expect") {
            return;
        }
        let guard = matches!(
            self.tcx().kind(receiver_ty),
            TyKind::Adt(id, _) if matches!(
                self.ctxt.lang_name(id),
                Some("MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard")
            )
        );
        if !guard {
            return;
        }
        let message = format!(
            "a lock gives its guard, not a `Result`: `.{}(…)` is not needed",
            name.name
        );
        self.sink.emit(
            Diagnostic::warning(codes::W0006, name.span, message)
                .with_extra("spelling", "lock_unwrap")
                .with_fix(Fix::delete(Span::new(
                    expr.span.file,
                    receiver.span.hi,
                    expr.span.hi,
                ))),
        );
    }

    /// `W0006` for the method spelling of a bit operator: `a.bit_and(b)` is
    /// `a & b` (SPEC §5.2), and `shibac fix` rewrites it.
    pub(super) fn check_bit_method_spelling(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        name: &shiba_ast::Ident,
        args: &[HirExpr],
        def: DefId,
    ) {
        let Some(operator) = bit_method(name.name.as_str()) else {
            return;
        };
        // Only the integer `impl`s; a user type may define its own `shl`.
        let integer = self
            .ctxt
            .pkg()
            .def(def)
            .parent
            .and_then(|parent| self.ctxt.type_of(parent))
            .is_some_and(|ty| matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_)));
        if !integer {
            return;
        }
        let file = name.span.file;
        if operator == "!" {
            if !args.is_empty() {
                return;
            }
            // `a.bit_not()` is `(!a)`: the operator and its opening
            // parenthesis go before the receiver, and the call becomes the
            // closing one. The parentheses stay because the call's parent may
            // bind tighter than `!`; `fmt` drops them when it does not.
            let message = format!("`{}` is written `{}`", name.name, operator);
            self.sink.emit(
                Diagnostic::warning(codes::W0006, name.span, message)
                    .with_extra("spelling", "bit_operator")
                    .with_fix(Fix::insert(
                        Span::new(file, receiver.span.lo, receiver.span.lo),
                        format!("({operator}"),
                    ))
                    .with_fix(Fix::replace(
                        Span::new(file, receiver.span.hi, expr.span.hi),
                        ")",
                    )),
            );
            return;
        }
        if args.len() != 1 {
            return;
        }
        // Everything from the receiver's end to the closing `)` is rewritten:
        // `.bit_and(` becomes the operator, and the `)` closes the argument.
        // The whole rewrite is parenthesised, because `as`, `*` and a leading
        // `-` all bind tighter than a bit operator; `fmt` drops what is
        // redundant.
        let head = Span::new(file, receiver.span.hi, args[0].span.lo);
        let tail = Span::new(file, args[0].span.hi, expr.span.hi);
        let message = format!("`{}` is written `{}`", name.name, operator);
        self.sink.emit(
            Diagnostic::warning(codes::W0006, name.span, message)
                .with_extra("spelling", "bit_operator")
                .with_fix(Fix::insert(
                    Span::new(file, receiver.span.lo, receiver.span.lo),
                    "(",
                ))
                .with_fix(Fix::replace(head, format!(" {operator} (")))
                .with_fix(Fix::replace(tail, "))")),
        );
    }

    /// The one candidate whose return type could be `expected`,
    /// when the expected type (a `let` annotation, an argument, a return)
    /// names it and no other candidate's return could be it either. Rust
    /// ranks candidates by the expected type here; without an expected
    /// type, or when two returns both fit, this stays ambiguous.
    pub(super) fn expected_return_pick(
        &self,
        candidates: &[probe::Candidate],
        expected: Option<Ty>,
    ) -> Option<probe::Candidate> {
        let expected = expected?;
        let expected = self.infcx.resolve(expected);
        if matches!(
            self.tcx().kind_ref(expected),
            TyKind::Infer(_) | TyKind::Error
        ) {
            return None;
        }
        let fits: Vec<&probe::Candidate> = candidates
            .iter()
            .filter(|candidate| {
                let Some(sig) = self.ctxt.fn_sig(candidate.def) else {
                    return false;
                };
                let output = candidate.substs.subst(self.tcx(), sig.output);
                let output = self.normalize(output);
                self.could_unify(output, expected)
            })
            .collect();
        match fits.as_slice() {
            [only]
                if candidates.iter().all(|c| c.trait_ == only.trait_)
                    && !matches!(
                        self.tcx().kind_ref(self.infcx.resolve(expected)),
                        TyKind::Infer(_)
                    ) =>
            {
                Some((*only).clone())
            }
            _ => None,
        }
    }

    /// `as_ref()` of a text, where nothing says that its bytes are meant, is the `&str`.
    fn text_view(&self, candidates: &[probe::Candidate], receiver: Ty) -> Option<probe::Candidate> {
        let tcx = self.tcx();
        let is_text = match tcx.kind(receiver) {
            TyKind::Str => true,
            TyKind::Adt(id, _) => self.ctxt.lang_item("String") == Some(id),
            _ => false,
        };
        let text = tcx.intern(TyKind::Str);
        let view = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, text));
        (self.expected_return_pick(candidates, Some(view))).filter(|_| is_text)
    }

    /// Whether `tys`, the argument types, could be passed to `candidate`.
    /// The one trait method `candidates` all name, its type arguments that
    /// differ between impls replaced by fresh variables.
    pub(super) fn one_trait_method(
        &self,
        candidates: &[probe::Candidate],
        at: Span,
    ) -> Option<probe::Candidate> {
        let first = candidates.first()?;
        let same = |other: &probe::Candidate| {
            other.def == first.def
                && other.trait_ == first.trait_
                && other.substs.0.len() == first.substs.0.len()
        };
        if first.trait_.is_none() || !candidates.iter().all(same) {
            return None;
        }
        let mut open = first.clone();
        let mut args = Vec::new();
        for (index, arg) in first.substs.0.iter().enumerate() {
            let GenericArg::Ty(ty) = *arg else {
                args.push(*arg);
                continue;
            };
            let ty = self.infcx.resolve(ty);
            let agree = candidates.iter().all(|other| match other.substs.0[index] {
                GenericArg::Ty(other) => self.infcx.resolve(other) == ty,
                GenericArg::Region(_) => false,
            });
            args.push(GenericArg::Ty(if agree {
                ty
            } else {
                self.infcx.var_at(VarKind::General, at)
            }));
        }
        open.substs = Substs::new(args);
        Some(open)
    }

    /// The candidates `tys` could be passed to; failing that, those
    /// they reach by Rust's deref coercion of `&&X` to `&X`, at the first
    /// step where any fits (`rs.partial_cmp(&&s)` is `String`'s).
    pub(super) fn fitting(
        &self,
        candidates: &[probe::Candidate],
        tys: &[Ty],
    ) -> Vec<probe::Candidate> {
        let tcx = self.tcx();
        let mut tys = tys.to_vec();
        for _ in 0..probe::AUTODEREF_STEPS {
            let fit: Vec<probe::Candidate> = candidates
                .iter()
                .filter(|candidate| self.args_fit(candidate, &tys))
                .cloned()
                .collect();
            if !fit.is_empty() {
                return fit;
            }
            let mut peeled = false;
            for ty in &mut tys {
                if let TyKind::Ref(_, _, inner) = tcx.kind(self.infcx.resolve(*ty)) {
                    if let TyKind::Ref(..) = tcx.kind(self.infcx.resolve(inner)) {
                        *ty = inner;
                        peeled = true;
                    }
                }
            }
            if !peeled {
                break;
            }
        }
        Vec::new()
    }

    pub(super) fn args_fit(&self, candidate: &probe::Candidate, tys: &[Ty]) -> bool {
        let Some(sig) = self.ctxt.fn_sig(candidate.def) else {
            return false;
        };
        let tcx = self.tcx();
        let inputs = sig.inputs.iter().skip(usize::from(sig.has_self));
        inputs.len() == tys.len()
            && inputs
                .zip(tys)
                .all(|(&input, &ty)| self.could_unify(candidate.substs.subst(tcx, input), ty))
    }

    /// Match the receiver with the method's `self` parameter through any
    /// auto-reference or dereference, and refuse a `&mut self` method through
    /// a `&` reference or on a binding that is not `mut`.
    pub(super) fn check_receiver(
        &mut self,
        receiver: &HirExpr,
        actual: Ty,
        declared: Ty,
        name: &shiba_ast::Ident,
    ) {
        let tcx = self.tcx();
        let declared = self.infcx.resolve(declared);
        let (mut want, want_mut) = match tcx.kind(declared) {
            TyKind::Ref(_, mutability, inner) => (inner, Some(mutability)),
            _ => (declared, None),
        };
        let mut current = self.infcx.resolve(actual);
        // The references passed through: `None` while still at the place.
        let mut through: Option<Mutability> = None;
        for _ in 0..probe::AUTODEREF_STEPS {
            // An array is received as the slice of its elements.
            if let (TyKind::Slice(slice), TyKind::Array(element, _)) =
                (tcx.kind(self.infcx.resolve(want)), tcx.kind(current))
            {
                if self.infcx.unify(slice, element) {
                    want = current;
                    break;
                }
            }
            if self.could_unify(want, current) {
                break;
            }
            match tcx.kind(current) {
                TyKind::Ref(_, mutability, inner) => {
                    through = Some(match (through, mutability) {
                        (Some(Mutability::Not), _) | (_, Mutability::Not) => Mutability::Not,
                        _ => Mutability::Mut,
                    });
                    current = inner;
                }
                TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => {
                    let Some(inner) = substs.ty(0) else { break };
                    current = self.infcx.resolve(inner);
                }
                _ => {
                    let Some((target, mutable)) = self.overloaded_deref(current) else {
                        break;
                    };
                    if want_mut == Some(Mutability::Mut) {
                        if !mutable {
                            let message = format!(
                                "`{}` takes `&mut self`, but `{}` implements `Deref` and not `DerefMut`",
                                name.name,
                                self.show(current)
                            );
                            self.emit(codes::E0809, receiver.span, message);
                            return;
                        }
                        // `DerefMut::deref_mut` borrows the source mutably.
                        self.check_mut_receiver(receiver, through, name);
                        through = Some(Mutability::Mut);
                    }
                    current = self.infcx.resolve(target);
                }
            }
        }
        if !self.infcx.unify(want, current) {
            self.mismatch(want, current, receiver.span);
            return;
        }
        if want_mut != Some(Mutability::Mut) {
            return;
        }
        self.check_mut_receiver(receiver, through, name);
    }

    /// The first `Deref`-only type the autoderef from `ty` to what `has`
    /// accepts passes through, as `(type, false)`.
    pub(super) fn deref_only_before(
        &self,
        ty: Ty,
        has: impl Fn(&GlobalCtxt<'_>, Ty) -> bool,
    ) -> Option<(Ty, bool)> {
        let mut current = ty;
        for _ in 0..probe::AUTODEREF_STEPS {
            if has(self.ctxt, current) {
                return None;
            }
            let next = if let Some(inner) = probe::deref_once(self.ctxt, current) {
                inner
            } else {
                let (target, mutable) = self.solver().overloaded_deref(current, &self.param_env)?;
                if !mutable {
                    return Some((current, false));
                }
                target
            };
            current = self.infcx.resolve(next);
        }
        None
    }

    /// Refuse writing or `&mut`-borrowing a place reached through a type that
    /// implements `Deref` but not `DerefMut` (`*read_guard = 1`).
    pub(super) fn check_deref_mut(&mut self, place: &HirExpr, action: &str) {
        let inner = match &place.kind {
            ExprKind::Deref(inner)
            | ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Index(inner, _) => inner,
            _ => return,
        };
        // An overloaded index in a mutable place needs `IndexMut` on the
        // receiver. Checked before the reference bail-out below, because the
        // receiver's own mutability (`&mut M`) is what `IndexMut` would take.
        if let ExprKind::Index(_, _) = &place.kind {
            self.check_index_mut(place);
        }
        let Some(ty) = self.results.expr(self.hir(inner.id)) else {
            return;
        };
        let ty = self.infcx.resolve(ty);
        // Behind a reference its own mutability decides; borrowck checks that.
        if let TyKind::Ref(..) | TyKind::Ptr(..) = self.tcx().kind(ty) {
            return;
        }
        let found = match &place.kind {
            ExprKind::Deref(_) => self
                .solver()
                .overloaded_deref(ty, &self.param_env)
                .map(|found| (ty, found.1)),
            ExprKind::Field(_, name) => self.deref_only_before(ty, |ctxt, ty| {
                probe::own_field(ctxt, ty, name.name).is_some()
            }),
            ExprKind::TupleField(_, index) => self.deref_only_before(ty, |ctxt, ty| {
                probe::own_tuple_field(ctxt, ty, *index).is_some()
            }),
            _ => None,
        };
        if let Some((ty, false)) = found {
            let message = format!(
                "cannot {action} through `{}`: it implements `Deref` but not `DerefMut`",
                self.show(ty)
            );
            self.emit(codes::E0809, place.span, message);
            return;
        }
        self.check_deref_mut(inner, action);
    }

    /// `E0809` for a mutable place index whose receiver implements `Index` but
    /// not `IndexMut` (rustc's E0596/E0594). A builtin index (array, slice) and
    /// a shared index are reads and stay accepted.
    pub(super) fn check_index_mut(&mut self, place: &HirExpr) {
        // Only an overloaded index can miss `IndexMut`; a builtin one is
        // decided by the array or slice itself.
        let Some(resolution) = self.results.method_resolutions.get(&self.hir(place.id)) else {
            return;
        };
        // `record_index` records the arguments as `[index, receiver]`.
        let (Some(index), Some(receiver)) = (resolution.substs.ty(0), resolution.substs.ty(1))
        else {
            return;
        };
        let receiver = self.infcx.resolve(receiver);
        let index = self.infcx.resolve(index);
        if receiver.has_error(self.tcx()) || index.has_error(self.tcx()) {
            return;
        }
        let Some(obligation) = self.obligation("IndexMut", receiver, &[index]) else {
            return;
        };
        if matches!(
            self.solver().select(&obligation, &self.param_env),
            Err(SelectionError::NotImplemented)
        ) {
            let message = format!(
                "cannot index `{}` mutably: it implements `Index` but not `IndexMut`",
                self.show(receiver)
            );
            self.emit(codes::E0809, place.span, message);
        }
    }

    /// `ty`'s `Deref::Target` through a user impl, recorded for SIR, and
    /// whether `DerefMut` is implemented too.
    pub(super) fn overloaded_deref(&mut self, ty: Ty) -> Option<(Ty, bool)> {
        let found = self.solver().overloaded_deref(ty, &self.param_env)?;
        self.results
            .overloaded_derefs
            .push((self.infcx.resolve(ty), found.0, found.1));
        Some(found)
    }

    /// Whether `actual` reaches `want` through derefs — builtin ones (a
    /// reference, `Box`) and user `Deref` impls — which is what makes
    /// `&String` usable as `&str`. Every user step is recorded by
    /// [`Self::overloaded_deref`], so SIR emits the calls.
    pub(super) fn deref_chain(&mut self, actual: Ty, want: Ty, mutability: Mutability) -> bool {
        let want = self.infcx.resolve(want);
        let start = self.infcx.resolve(actual);
        let mut current = start;
        // As far as SIR walks (eight steps); `&Rc<String>` as `&str` needs two
        // user steps.
        for _ in 0..8 {
            if self.infcx.unify(current, want) {
                return current != start;
            }
            // Only an explicit `*p` in `unsafe` goes through a raw pointer.
            if matches!(self.tcx().kind_ref(current), TyKind::Ptr(..)) {
                return false;
            }
            if let Some(inner) = probe::deref_once(self.ctxt, current) {
                current = self.infcx.resolve(inner);
                continue;
            }
            let Some((target, has_mut)) = self.overloaded_deref(current) else {
                return false;
            };
            // `&mut U` from a `Deref`-only step would write through a shared
            // reference.
            if mutability.is_mut() && !has_mut {
                return false;
            }
            current = self.infcx.resolve(target);
        }
        false
    }

    /// Refuse mutable access to a receiver reached through `through` (`None`
    /// while still at the place) when that is behind `&` or not `mut`.
    pub(super) fn check_mut_receiver(
        &mut self,
        receiver: &HirExpr,
        through: Option<Mutability>,
        name: &shiba_ast::Ident,
    ) {
        match through {
            Some(Mutability::Not) => {
                let message = format!(
                    "`{}` takes `&mut self`, but the receiver is behind a `&` reference",
                    name.name
                );
                self.emit(codes::E0809, receiver.span, message);
            }
            Some(Mutability::Mut) => {}
            None => {
                if let Some(binding) = self.immutable_root(receiver) {
                    let message = format!(
                        "`{}` takes `&mut self`, but `{binding}` is not declared `mut`",
                        name.name
                    );
                    self.emit(codes::E0809, receiver.span, message);
                }
            }
        }
    }

    /// Whether two types could be made equal, without binding anything.
    pub(super) fn could_unify(&self, a: Ty, b: Ty) -> bool {
        let tcx = self.tcx();
        let a = self.infcx.shallow(a);
        let b = self.infcx.shallow(b);
        if a == b {
            return true;
        }
        // An integer or float literal's variable fits only its own kind.
        let literal = |var: Ty, other: &TyKind| match self.infcx.var_kind_of(var) {
            Some(VarKind::Int) => matches!(other, TyKind::Int(_) | TyKind::Uint(_)),
            Some(VarKind::Float) => matches!(other, TyKind::Float(_)),
            _ => true,
        };
        match (tcx.kind(a), tcx.kind(b)) {
            (TyKind::Infer(_), TyKind::Infer(_)) => true,
            (TyKind::Infer(_), other) => literal(a, &other),
            (other, TyKind::Infer(_)) => literal(b, &other),
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => {
                x == y && xs.tys().zip(ys.tys()).all(|(x, y)| self.could_unify(x, y))
            }
            (TyKind::Ref(_, ma, x), TyKind::Ref(_, mb, y)) => ma == mb && self.could_unify(x, y),
            (TyKind::Ptr(ma, x), TyKind::Ptr(mb, y)) => ma == mb && self.could_unify(x, y),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(&ys).all(|(&x, &y)| self.could_unify(x, y))
            }
            (TyKind::Array(x, n), TyKind::Array(y, m)) => {
                self.could_unify(n, m) && self.could_unify(x, y)
            }
            (TyKind::Slice(x), TyKind::Slice(y)) => self.could_unify(x, y),
            (TyKind::Dyn(xs, bx, ..), TyKind::Dyn(ys, by, ..)) => {
                xs.len() == ys.len()
                    && xs.iter().zip(&ys).all(|(x, y)| x.trait_ == y.trait_)
                    && bx.len() == by.len()
                    && bx
                        .iter()
                        .zip(&by)
                        .all(|(&(a, x), &(b, y))| a == b && self.could_unify(x, y))
            }
            (x, y) => std::mem::discriminant(&x) == std::mem::discriminant(&y) && x == y,
        }
    }

    /// The binding a place is rooted in, when it is not `mut` and no `&mut`
    /// or raw pointer lies between it and the place.
    pub(super) fn immutable_root(&self, place: &HirExpr) -> Option<Symbol> {
        match &place.kind {
            ExprKind::Res(Res::Local(local), _) => {
                let data = self.ctxt.pkg().body(self.owner).local(*local);
                let ty = self.infcx.resolve(self.results.local(*local));
                // A local holding a `&mut` hands out mutable access itself.
                if data.mutable
                    || matches!(self.tcx().kind_ref(ty), TyKind::Ref(..) | TyKind::Ptr(..))
                {
                    return None;
                }
                data.name
            }
            ExprKind::Field(base, _) | ExprKind::TupleField(base, _) | ExprKind::Index(base, _) => {
                let base_ty = self
                    .results
                    .expr(self.hir(base.id))
                    .map(|ty| self.infcx.resolve(ty));
                match base_ty.map(|ty| self.tcx().kind(ty)) {
                    Some(TyKind::Ref(..) | TyKind::Ptr(..)) => None,
                    _ => self.immutable_root(base),
                }
            }
            _ => None,
        }
    }

    /// Report a use of a private item or method from outside its module.
    pub(super) fn check_item_visible(&mut self, item: DefId, span: Span) {
        let data = self.ctxt.pkg().def(item);
        if self.visible_from_here(item) {
            return;
        }
        // A trait's items are as visible as the trait.
        if let Some(parent) = data.parent {
            if self.ctxt.pkg().def(parent).kind == DefKind::Trait
                || self.ctxt.impl_trait_ref(parent).is_some()
            {
                return;
            }
        }
        let whose = match data.vis {
            shiba_ast::Vis::Package => "package",
            _ => "module",
        };
        let message = format!("`{}` is private to its {whose}", data.name);
        self.emit(codes::E0407, span, message);
    }

    /// Whether `item` is visible from the body being checked: a private one where the
    /// body sits in the item's module or one nested in it, a `pub(package)` one in its package.
    pub(super) fn visible_from_here(&self, item: DefId) -> bool {
        probe::visible_in(self.ctxt.pkg(), self.owner, item)
    }

    /// `ty` with every reference layer peeled.
    /// A receiver still a general variable settles the pending bounds
    /// (`collect` into `Vec<_>`, `or_insert_with(Vec::new)`) before lookup.
    pub(super) fn settle_open_receiver(&mut self, resolved: Ty) -> bool {
        let peeled = self.peel_refs(resolved);
        if matches!(self.infcx.var_kind_of(peeled), Some(VarKind::General)) {
            self.settle_waiting_result(peeled);
        }
        self.settle_open_bounds(resolved) || self.peel_refs(resolved) != peeled
    }

    /// The same by what the bounds say alone: no literal takes its default.
    pub(super) fn settle_open_bounds(&mut self, resolved: Ty) -> bool {
        let before = self.infcx.resolve(resolved);
        self.settle_ready_result(before);
        // `Box<_>` only for a waiting call: its method may be that of what it holds.
        let open = |this: &Self| {
            let mut inner = this.peel_refs(resolved);
            while let Some(next) = probe::deref_once(this.ctxt, inner) {
                if this.waiting_calls.is_empty() {
                    break;
                }
                inner = this.infcx.resolve(next);
            }
            matches!(this.infcx.var_kind_of(inner), Some(VarKind::General))
        };
        if open(self) {
            self.solve_open_receiver(resolved);
            // A bound (`collect`) may lead from a waiting call to this type.
            while open(self) && self.settle_waiting_calls() {
                self.solve_open_receiver(resolved);
            }
        }
        self.infcx.resolve(resolved) != before
    }

    fn solve_open_receiver(&mut self, resolved: Ty) {
        self.match_fn_bounds(false);
        self.extend_by_value(true);
        self.solve_open_bounds();
        self.solve_open_selves();
        self.bind_new_associated();
        // `I: Iterator<Item = F>` may have said what `F: FnOnce() -> T` is about.
        if matches!(
            self.tcx().kind_ref(self.peel_refs(resolved)),
            TyKind::Infer(_)
        ) {
            self.match_fn_bounds(false);
        }
    }

    pub(super) fn peel_refs(&self, ty: Ty) -> Ty {
        let mut ty = self.infcx.resolve(ty);
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
        }
        ty
    }

    /// Where `shibac api` lists the methods of `receiver`.
    pub(super) fn api_hint(&self, receiver: Ty) -> String {
        let mut peeled = receiver;
        while let Some(inner) = probe::deref_once(self.ctxt, peeled) {
            peeled = inner;
        }
        let path = match self.tcx().kind(peeled) {
            TyKind::Str => "std::str".to_string(),
            TyKind::Slice(_) | TyKind::Array(..) => "std::slice".to_string(),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char => {
                "std::prim".to_string()
            }
            TyKind::Adt(id, _) => {
                let pkg = self.ctxt.pkg();
                let mut names = vec![pkg.def(id).name.as_str().to_string()];
                let mut at = pkg.def(id).parent;
                while let Some(parent) = at {
                    let name = pkg.def(parent).name.as_str();
                    names.push(name.to_string());
                    if name == "std" {
                        break;
                    }
                    at = pkg.def(parent).parent;
                }
                if names.last().map(String::as_str) != Some("std") {
                    return "`shibac api <path>` lists a type's methods".to_string();
                }
                names.reverse();
                names.join("::")
            }
            _ => return "`shibac api <path>` lists a type's methods".to_string(),
        };
        format!("`shibac api {path}` lists its methods")
    }

    /// The closest method name to `name` among those the receiver type has.
    pub(super) fn nearest_method(&self, receiver: Ty, name: Symbol) -> Option<(String, DefId)> {
        let wanted = name.as_str();
        let tcx = self.tcx();
        let mut peeled = receiver;
        while let Some(inner) = probe::deref_once(self.ctxt, peeled) {
            peeled = inner;
        }
        let mut best: Option<(usize, String, DefId)> = None;
        for &id in probe::impls(self.ctxt) {
            let Some(self_ty) = self
                .ctxt
                .impl_trait_ref(id)
                .map(|reference| reference.self_ty)
                .or_else(|| self.ctxt.type_of(id))
            else {
                continue;
            };
            let same = match (tcx.kind(peeled), tcx.kind(self_ty)) {
                (TyKind::Adt(a, _), TyKind::Adt(b, _)) => a == b,
                (TyKind::Param(..) | TyKind::Infer(_), _) => false,
                _ => peeled == self_ty,
            };
            if !same {
                continue;
            }
            for &child in self.ctxt.pkg().children(id) {
                let data = self.ctxt.pkg().def(child);
                if data.kind != DefKind::AssocFn || data.name == name {
                    continue;
                }
                if !self.ctxt.fn_sig(child).is_some_and(|sig| sig.has_self) {
                    continue;
                }
                let Some(distance) = similar_name(wanted, data.name.as_str()) else {
                    continue;
                };
                if best.as_ref().is_none_or(|(best, ..)| distance < *best) {
                    best = Some((distance, data.name.as_str().to_string(), child));
                }
            }
        }
        best.map(|(_, name, def)| (name, def))
    }
}

/// Whether every call of this `shiba-intrinsic` is sound, so that it needs no
/// `unsafe`: it reads no memory that its arguments do not already allow.
fn safe_intrinsic(name: &str) -> bool {
    name.starts_with("int_")
        || name.starts_with("float_")
        || matches!(
            name,
            "size_of"
                | "align_of"
                | "caller_location"
                | "discriminant_value"
                | "abort"
                | "needs_drop"
                | "is_copy"
                | "type_name"
                | "type_key"
                | "slice_len"
                | "slice_ptr"
                | "slice_ptr_mut"
                | "str_bytes"
        )
}

/// `args` with their places, closures after the others: as in rustc, those may say what
/// a closure's parameters are.
fn closures_last(args: &[HirExpr]) -> impl Iterator<Item = (usize, &HirExpr)> {
    let closure = |arg: &HirExpr| matches!(arg.kind, ExprKind::Closure(..));
    let others = args
        .iter()
        .enumerate()
        .filter(move |(_, arg)| !closure(arg));
    others.chain(args.iter().enumerate().filter(move |(_, arg)| closure(arg)))
}
