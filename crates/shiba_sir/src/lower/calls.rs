//! Calls, formatting and method receivers.

use super::{
    collect_expr_locals, AggKind, CastKind, ClosureKind, Const, ConstKind, Count, DefId, DefKind,
    ExprKind, Folder, GenericArg, HirExpr, HirId, Lit, Local, Lowerer, MethodResolution,
    Mutability, Operand, Piece, Place, Proj, Region, Res, Rvalue, Spec, Substs, Symbol, Terminator,
    Ty, TyCtxt, TyKind, UintTy,
};

impl Lowerer<'_, '_> {
    // ---- calls ------------------------------------------------------------

    pub(super) fn call(&mut self, func: Operand, args: Vec<Operand>, dest: Place) {
        let ends = self.never_returns(&func, &dest);
        let next = self.new_block();
        self.terminate(Terminator::Call {
            func,
            args,
            dest,
            next,
        });
        self.start(next);
        if ends {
            // What follows is on no path, as after a `return`.
            self.terminate(Terminator::Unreachable);
        }
    }

    /// Whether a call of `func` has the type `!`.
    fn never_returns(&self, func: &Operand, dest: &Place) -> bool {
        let never = |ty: Ty| matches!(self.tcx().kind_ref(ty), TyKind::Never);
        let output = match func {
            Operand::Const(Const {
                kind: ConstKind::FnItem(def, _),
                ..
            }) => self.ctxt.fn_sig(*def).map(|sig| sig.output),
            _ => None,
        };
        output.is_some_and(never) || never(dest.ty(&self.body, self.ctxt))
    }

    /// A tuple-variant constructor used as a call, which builds the value
    /// rather than calling anything.
    pub(super) fn constructor_into(
        &mut self,
        def: DefId,
        args: &[HirExpr],
        expr: &HirExpr,
        dest: &Place,
    ) -> bool {
        // A tuple variant names the variant; a tuple struct names the struct
        // itself, whose single variant is the struct's own.
        let variant = match self.ctxt.pkg().def(def).kind {
            DefKind::Variant => match self.variant_of(&Res::Def(def)) {
                Some(index) => index,
                None => return false,
            },
            DefKind::Struct => 0,
            _ => return false,
        };
        let Some((adt, substs)) = self.adt_of(self.ty_of(expr)) else {
            return false;
        };
        let operands: Vec<Operand> = args.iter().map(|arg| self.pinned(arg)).collect();
        let aggregate = AggKind::Adt(adt, variant, substs);
        self.assign(dest.clone(), Rvalue::Aggregate(aggregate, operands));
        true
    }

    /// Expand a recognized `std::fmt` call into calls on a `Formatter`.
    ///
    /// Typeck recorded the template's pieces; this builds a formatter, writes
    /// each run of text, prints each hole with its argument's `Display` or
    /// `Debug`, and hands the result to the caller or to `io::write`.
    /// `assert(cond, message)` evaluates `message` only when `cond`
    /// fails, once, as Rust's macro does.
    pub(super) fn assert_into(
        &mut self,
        expr: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
        dest: &Place,
    ) -> bool {
        let ExprKind::Res(Res::Def(def), _) = &callee.kind else {
            return false;
        };
        let pkg = self.ctxt.pkg();
        let data = pkg.def(*def);
        let in_std_panic = data.name.as_str() == "assert"
            && data.parent.is_some_and(|parent| {
                let module = pkg.def(parent);
                module.name.as_str() == "panic"
                    && module
                        .parent
                        .is_some_and(|root| pkg.def(root).name.as_str() == "std")
            });
        if !in_std_panic || args.len() != 2 {
            return false;
        }
        let flag = self.temp(self.tcx().bool());
        self.enter_temps();
        let value = self.expr(&args[0]);
        self.assign(Place::new(flag), Rvalue::Use(value));
        self.exit_scope();
        let pass = self.new_block();
        let fail = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::SwitchInt(
            Operand::Copy(Place::new(flag)),
            vec![(1, pass)],
            fail,
        ));
        // The passing path writes `()` too: `return assert(..)` reads it.
        self.start(pass);
        let unit = self.unit();
        self.assign(dest.clone(), Rvalue::Use(unit));
        self.goto(join);
        self.start(fail);
        self.enter_temps();
        let func = self.callee(expr, callee);
        let message = self.arg(&args[1]);
        let operands = vec![Operand::Copy(Place::new(flag)), message];
        self.call(func, operands, dest.clone());
        self.exit_scope();
        // It panicked, so what the message moved is still there on the other path.
        self.terminate(Terminator::Unreachable);
        self.start(join);
        true
    }

    /// Evaluate one `format` argument: its place, a reference to it, and its
    /// type past the references typeck looked through.
    fn format_arg(&mut self, value: &HirExpr) -> (Place, Local, Ty) {
        let mut value_ty = self.ty_of(value);
        let mut place = self.place(value);
        let evaluated = place.is_none();
        let mut target = place.take().unwrap_or_else(|| {
            let operand = self.expr(value);
            let slot = self.temp(value_ty);
            self.assign(slot, Rvalue::Use(operand));
            Place::new(slot)
        });
        // Typeck found the impl through this many references.
        let derefs = self
            .results
            .format_derefs
            .get(&HirId::new(self.hir_owner, value.id))
            .copied()
            .unwrap_or(0);
        for _ in 0..derefs {
            if let TyKind::Ref(_, _, inner) = self.ctxt.tcx().kind(value_ty) {
                value_ty = inner;
                target = target.deref();
            }
        }
        // Borrowing a scalar local would keep it in memory for the whole body,
        // so a copy is borrowed instead.
        let scalar = matches!(
            self.ctxt.tcx().kind_ref(value_ty),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
        );
        if scalar && !evaluated && target.proj.is_empty() {
            let copy = self.temp(value_ty);
            self.assign(copy, Rvalue::Use(Operand::Copy(target)));
            target = Place::new(copy);
        }
        // A hole borrows its argument: moving a `String` into the formatter
        // would empty the caller's local.
        let reference_ty =
            (self.ctxt.tcx()).intern(TyKind::Ref(Region::Erased, Mutability::Not, value_ty));
        let reference = self.temp(reference_ty);
        self.assign(reference, Rvalue::Ref(Mutability::Not, target.clone()));
        (target, reference, value_ty)
    }

    pub(super) fn format_into(
        &mut self,
        expr: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
        dest: &Place,
    ) -> bool {
        let key = HirId::new(self.hir_owner, expr.id);
        let Some(mut pieces) = self.results.format_args.get(&key).cloned() else {
            return false;
        };
        let ExprKind::Res(res, _) = &callee.kind else {
            return false;
        };
        let Some(def) = res.def() else {
            return false;
        };
        let name = self.ctxt.pkg().def(def).name.as_str().to_string();
        // The newline is part of the text: one `write` per line, which a line
        // of another thread cannot get into.
        if name.ends_with("ln") {
            match pieces.last_mut() {
                Some(Piece::Text(text)) => {
                    *text = Symbol::intern(&format!("{}\n", text.as_str()));
                }
                _ => pieces.push(Piece::Text(Symbol::intern("\n"))),
            }
        }
        // `println(s)` has no template: its one argument is the only hole.
        let skip = usize::from(matches!(
            args.first().map(|arg| &arg.kind),
            Some(ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)))
        ));
        let Some(formatter_adt) = self.std_item(&["std", "fmt"], "Formatter") else {
            return false;
        };
        let Some(string_adt) = self.std_item(&["std", "string"], "String") else {
            return false;
        };
        let (Some(new), Some(write_literal), Some(finish)) = (
            self.inherent_fn(formatter_adt, "new"),
            self.inherent_fn(formatter_adt, "write_literal"),
            self.inherent_fn(formatter_adt, "finish"),
        ) else {
            return false;
        };
        let tcx = self.ctxt.tcx();
        let formatter_substs = self.ctxt.generics_of(formatter_adt).identity(tcx);
        let formatter_ty = tcx.intern(TyKind::Adt(formatter_adt, formatter_substs.clone()));
        let formatter_ref = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Mut, formatter_ty));
        let str_ty = tcx.intern(TyKind::Ref(
            Region::Static,
            Mutability::Not,
            tcx.intern(TyKind::Str),
        ));
        let unit_ty = tcx.unit();
        // Each argument is evaluated once, however many holes use it: the
        // written ones in order, then the names in holes, which the parser
        // gives the template's span.
        let template = args.first().filter(|_| skip == 1).map(|arg| arg.span);
        let shown_args = args.get(skip..).unwrap_or_default();
        let mut shown = vec![None; shown_args.len()];
        for in_hole in [false, true] {
            for (at, value) in shown_args.iter().enumerate() {
                if (Some(value.span) == template) == in_hole {
                    shown[at] = Some(self.format_arg(value));
                }
            }
        }
        let formatter = self.temp(formatter_ty);
        let item = self.fn_item(new, &formatter_substs);
        let fresh = Place::new(formatter);
        self.call(item, Vec::new(), fresh);
        for piece in &pieces {
            match piece {
                Piece::Text(text) => {
                    let literal = Operand::Const(Const {
                        ty: str_ty,
                        kind: ConstKind::Str(*text),
                        written: None,
                    });
                    let reference = self.borrow(Mutability::Mut, formatter, formatter_ref);
                    let item = self.fn_item(write_literal, &formatter_substs);
                    let sink = self.temp(unit_ty);
                    let target = Place::new(sink);
                    self.call(item, vec![reference, literal], target);
                }
                Piece::Hole { spec, index } => {
                    let Some((_, reference, value_ty)) = shown.get(*index).cloned().flatten()
                    else {
                        continue;
                    };
                    if let Spec::General(format) = spec {
                        let tcx = self.ctxt.tcx();
                        let usize_ty = tcx.uint(UintTy::Usize);
                        let count = |count: Option<Count>| match count {
                            Some(Count::Is(value)) => {
                                Operand::Const(Const::int(usize_ty, u128::from(value)))
                            }
                            Some(Count::Arg(at)) => match shown.get(at).and_then(Option::as_ref) {
                                Some((place, _, _)) => Operand::Copy(place.clone()),
                                None => Operand::Const(Const::int(usize_ty, 0)),
                            },
                            None => Operand::Const(Const::int(usize_ty, 0)),
                        };
                        let width = count(format.width);
                        let precision = count(format.precision);
                        let flags = Operand::Const(Const::int(
                            tcx.uint(UintTy::U32),
                            u128::from(format.flags()),
                        ));
                        let fill = Operand::Const(Const {
                            ty: tcx.intern(TyKind::Char),
                            kind: ConstKind::Char(format.fill),
                            written: None,
                        });
                        self.formatter_call(
                            formatter_adt,
                            "set_spec",
                            formatter,
                            formatter_ref,
                            vec![flags, fill, width, precision],
                        );
                    } else {
                        self.format_spec(formatter_adt, *spec, formatter, formatter_ref);
                    }
                    let trait_name = if spec.is_debug() { "Debug" } else { "Display" };
                    let Some(trait_) = self.std_item(&["std", "fmt"], trait_name) else {
                        return false;
                    };
                    let Some(fmt_fn) = self.trait_fn(trait_, "fmt") else {
                        return false;
                    };
                    let substs = Substs::new(vec![GenericArg::Ty(value_ty)]);
                    let reference = Operand::Copy(Place::new(reference));
                    let writer = self.borrow(Mutability::Mut, formatter, formatter_ref);
                    let item = self.fn_item(fmt_fn, &substs);
                    let sink = self.temp(unit_ty);
                    let target = Place::new(sink);
                    self.call(item, vec![reference, writer], target);
                    if !matches!(spec, Spec::Display | Spec::Debug) {
                        self.formatter_call(
                            formatter_adt,
                            "clear_spec",
                            formatter,
                            formatter_ref,
                            Vec::new(),
                        );
                    }
                }
            }
        }
        let string_substs = self.ctxt.generics_of(string_adt).identity(self.ctxt.tcx());
        let string_ty = self
            .ctxt
            .tcx()
            .intern(TyKind::Adt(string_adt, string_substs.clone()));
        let text = self.temp(string_ty);
        let receiver = self.borrow(Mutability::Mut, formatter, formatter_ref);
        let item = self.fn_item(finish, &formatter_substs);
        let target = Place::new(text);
        self.call(item, vec![receiver], target);
        if name == "format" {
            let value = Operand::Move(Place::new(text));
            self.assign(dest.clone(), Rvalue::Use(value));
            return true;
        }
        let Some(as_str) = self.inherent_fn(string_adt, "as_str") else {
            return false;
        };
        let string_ref =
            self.ctxt
                .tcx()
                .intern(TyKind::Ref(Region::Erased, Mutability::Not, string_ty));
        let slice = self.temp(str_ty);
        let item = self.fn_item(as_str, &string_substs);
        let receiver = self.borrow(Mutability::Not, text, string_ref);
        let target = Place::new(slice);
        self.call(item, vec![receiver], target);
        let stream = if name.starts_with("eprint") {
            "stderr"
        } else {
            "stdout"
        };
        // The stream's descriptor: `stdout_fd()`/`stderr_fd()` where std has
        // them, else the older `stdout()`/`stderr()` that returned the `i32`
        // itself. The lowering assumes a nullary function returning the fd, so
        // a stream handle's own signature must never be used here.
        let descriptor = if name.starts_with("eprint") {
            "stderr_fd"
        } else {
            "stdout_fd"
        };
        let stream_fn = match self.std_item(&["std", "io"], descriptor) {
            Some(found) => Some(found),
            None => self.std_item(&["std", "io"], stream),
        };
        let Some(write) = self.std_item(&["std", "io"], "write") else {
            return false;
        };
        let Some(stream_fn) = stream_fn else {
            return false;
        };
        let empty = Substs::new(Vec::new());
        let i32_ty = self.ctxt.tcx().int(shiba_types::IntTy::I32);
        let fd = self.temp(i32_ty);
        let item = self.fn_item(stream_fn, &empty);
        let target = Place::new(fd);
        self.call(item, Vec::new(), target);
        let mut written = vec![Operand::Copy(Place::new(fd))];
        written.push(Operand::Copy(Place::new(slice)));
        let item = self.fn_item(write, &empty);
        let sink = self.temp(unit_ty);
        let target = Place::new(sink);
        self.call(item, written, target);
        let value = self.unit();
        self.assign(dest.clone(), Rvalue::Use(value));
        true
    }

    /// Ask the formatter to pad or truncate the hole it is about to print.
    pub(super) fn format_spec(
        &mut self,
        formatter_adt: DefId,
        spec: Spec,
        formatter: Local,
        formatter_ref: Ty,
    ) {
        let tcx = self.ctxt.tcx();
        let usize_ty = tcx.uint(UintTy::Usize);
        let (width, right) = match spec.columns() {
            Some((width, right)) => (Some(width), right),
            None => (None, false),
        };
        if let Some((base, upper)) = spec.radix() {
            let u8_ty = tcx.uint(UintTy::U8);
            let base = Operand::Const(Const::int(u8_ty, u128::from(base)));
            let upper = Operand::Const(Const::bool(tcx.bool(), upper));
            let zero = Operand::Const(Const::bool(tcx.bool(), spec.is_zero_filled()));
            self.formatter_call(
                formatter_adt,
                "set_radix",
                formatter,
                formatter_ref,
                vec![base, upper, zero],
            );
        } else if spec.is_zero_filled() {
            let on = Operand::Const(Const::bool(tcx.bool(), true));
            self.formatter_call(
                formatter_adt,
                "set_zero",
                formatter,
                formatter_ref,
                vec![on],
            );
        }
        if let Spec::Precision(precision) = spec {
            let argument = Operand::Const(Const::int(usize_ty, u128::from(precision)));
            self.formatter_call(
                formatter_adt,
                "set_precision",
                formatter,
                formatter_ref,
                vec![argument],
            );
        }
        if let Some(width) = width {
            let columns = Operand::Const(Const::int(usize_ty, u128::from(width)));
            let align = Operand::Const(Const::bool(tcx.bool(), right));
            self.formatter_call(
                formatter_adt,
                "set_width",
                formatter,
                formatter_ref,
                vec![columns, align],
            );
        }
    }

    /// Call one of a formatter's own methods with `formatter` as its receiver.
    pub(super) fn formatter_call(
        &mut self,
        formatter_adt: DefId,
        name: &str,
        formatter: Local,
        formatter_ref: Ty,
        args: Vec<Operand>,
    ) {
        let Some(method) = self.inherent_fn(formatter_adt, name) else {
            return;
        };
        let substs = self
            .ctxt
            .generics_of(formatter_adt)
            .identity(self.ctxt.tcx());
        let reference = self.borrow(Mutability::Mut, formatter, formatter_ref);
        let unit = self.ctxt.tcx().unit();
        let sink = self.temp(unit);
        let item = self.fn_item(method, &substs);
        let mut operands = vec![reference];
        operands.extend(args);
        let target = Place::new(sink);
        self.call(item, operands, target);
    }

    /// A reference to `local`, held in a temporary.
    pub(super) fn borrow(&mut self, mutability: Mutability, local: Local, ty: Ty) -> Operand {
        let temp = self.temp(ty);
        self.assign(temp, Rvalue::Ref(mutability, Place::new(local)));
        Operand::Move(Place::new(temp))
    }

    /// The item called `name` in `module` under the package root.
    pub(super) fn std_item(&self, path: &[&str], name: &str) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let mut module = pkg
            .iter_defs()
            .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
            .map(|(id, _)| id)?;
        for segment in path {
            module = pkg.children(module).iter().copied().find(|child| {
                let data = pkg.def(*child);
                data.kind == DefKind::Mod && data.name.as_str() == *segment
            })?;
        }
        pkg.children(module)
            .iter()
            .copied()
            .find(|child| pkg.def(*child).name.as_str() == name)
    }

    /// The inherent method called `name` of `adt`.
    pub(super) fn inherent_fn(&self, adt: DefId, name: &str) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        for &impl_id in self.ctxt.inherent_impls_of(adt) {
            for &child in pkg.children(impl_id) {
                let data = pkg.def(child);
                if data.kind == DefKind::AssocFn && data.name.as_str() == name {
                    return Some(child);
                }
            }
        }
        None
    }

    /// The method called `name` of `trait_`.
    pub(super) fn trait_fn(&self, trait_: DefId, name: &str) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        pkg.children(trait_).iter().copied().find(|child| {
            let data = pkg.def(*child);
            data.kind == DefKind::AssocFn && data.name.as_str() == name
        })
    }

    pub(super) fn call_method(
        &mut self,
        resolution: &MethodResolution,
        args: Vec<Operand>,
        dest: Place,
    ) {
        self.call_method_written(resolution, args, dest, None);
    }

    /// A method call whose turbofish the caller wrote.
    pub(super) fn call_method_written(
        &mut self,
        resolution: &MethodResolution,
        args: Vec<Operand>,
        dest: Place,
        written: Option<std::sync::Arc<[bool]>>,
    ) {
        let func = self.fn_item_written(resolution.def, &resolution.substs, written);
        self.call(func, args, dest);
    }

    /// The function of a call. A callable value is not consumed by calling it,
    /// so a local that holds one is read rather than moved — unless it is
    /// called as `FnOnce`, which consumes it.
    /// The builtin a callee that names a non-callable local reaches.
    pub(super) fn builtin_callee(&self, callee: &HirExpr) -> Option<HirExpr> {
        let key = HirId::new(self.hir_owner, callee.id);
        let def = *self.results.builtin_callees.get(&key)?;
        Some(HirExpr {
            id: callee.id,
            span: callee.span,
            kind: ExprKind::Res(Res::Def(def), None),
        })
    }

    pub(super) fn callee(&mut self, call: &HirExpr, expr: &HirExpr) -> Operand {
        let key = HirId::new(self.hir_owner, call.id);
        let once = self.results.call_kinds.get(&key) == Some(&ClosureKind::FnOnce);
        // An `FnMut` call is `call_mut(&mut callee, ..)`.
        let by_mut = self.results.call_kinds.get(&key) == Some(&ClosureKind::FnMut);
        // `(&c)(..)` with `c` a smart pointer is `(*&c)(..)`, so the
        // borrowed place is peeled like `c` itself would be.
        let borrowed = match &expr.kind {
            ExprKind::Ref(_, inner) if self.refs_unsize_ptr(self.ty_of(inner)) => Some(
                self.callee_place(inner, by_mut)
                    .unwrap_or_else(|| self.base_place(inner)),
            ),
            _ => None,
        };
        // A callable held by smart pointers is called through them.
        if let Some(target) = self.held_callable(self.ty_of(expr)) {
            let mut place = match borrowed {
                Some(place) => place,
                None => self
                    .callee_place(expr, by_mut)
                    .unwrap_or_else(|| self.base_place(expr)),
            };
            if let TyKind::FnDef(def, substs) = self.tcx().kind(target) {
                return self.fn_item(def, &substs);
            }
            loop {
                let ty = place.ty(&self.body, self.ctxt);
                if matches!(self.tcx().kind_ref(ty), TyKind::Ref(..)) {
                    place = place.deref();
                } else if self.is_unsize_ptr(ty) && once {
                    // An `FnOnce` is moved out of its box.
                    let value = self.take(place.deref());
                    let temp = self.temp(self.boxed(ty).unwrap_or(target));
                    self.assign(temp, Rvalue::Use(value));
                    place = Place::new(temp);
                } else if self.is_unsize_ptr(ty) {
                    place = place.field(0).deref();
                } else if once {
                    return self.read(place);
                } else if !matches!(self.tcx().kind_ref(target), TyKind::FnPtr(..)) {
                    if by_mut {
                        return self.mut_callee(place);
                    }
                    return self.shared_callee(call, place);
                } else {
                    // Read before the arguments run, which may drop it.
                    let temp = self.temp(target);
                    self.assign(Place::new(temp), Rvalue::Use(Operand::Copy(place)));
                    return Operand::Move(Place::new(temp));
                }
            }
        }
        if let Some(mut place) = borrowed.or_else(|| self.callee_place(expr, by_mut)) {
            // A `&` in front of a smart-pointer chain is peeled first,
            // as `callable_target` peels it — `&Arc<Box<dyn Fn>>` is called
            // through the `Box`. A `&` straight to a closure, fn item or fn
            // pointer is left to the path below.
            for _ in 0..8 {
                let ty = place.ty(&self.body, self.ctxt);
                if let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
                    if !self.refs_unsize_ptr(inner) {
                        break;
                    }
                    place = place.deref();
                    continue;
                }
                // A callee held by a smart pointer inside another
                // (`Arc<Box<dyn Fn>>`, `Rc<Arc<dyn Fn>>`) is called through
                // the inner one, exactly as a plain `Box<dyn Fn>` callee is.
                let TyKind::Adt(id, substs) = self.tcx().kind(ty) else {
                    break;
                };
                if !matches!(self.tcx().def_name(id).as_str(), "Box" | "Arc" | "Rc") {
                    break;
                }
                let Some(inner) = substs.ty(0) else { break };
                if matches!(self.tcx().kind_ref(inner), TyKind::Dyn(..)) {
                    break;
                }
                let TyKind::Adt(inner_id, inner_substs) = self.tcx().kind(inner) else {
                    break;
                };
                if !matches!(self.tcx().def_name(inner_id).as_str(), "Box" | "Arc" | "Rc") {
                    break;
                }
                let holds_fn = inner_substs
                    .ty(0)
                    .is_some_and(|held| matches!(self.tcx().kind_ref(held), TyKind::Dyn(..)));
                if !holds_fn {
                    break;
                }
                place = place.field(0).deref();
            }
            // `r(..)` with `r: &Box<dyn Fn(..)>` is `(*r)(..)`.
            let ty = place.ty(&self.body, self.ctxt);
            if let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
                let boxed = self.boxed(inner).map(|inner| self.tcx().kind(inner));
                // And `f(..)` with `f: &fn(..)` is `(*f)(..)`.
                if matches!(boxed, Some(TyKind::Dyn(..)))
                    || matches!(self.tcx().kind_ref(inner), TyKind::FnPtr(..))
                {
                    place = place.deref();
                }
            }
            let ty = place.ty(&self.body, self.ctxt);
            if matches!(self.tcx().kind_ref(ty), TyKind::FnPtr(..)) {
                // Read before the arguments run, which may assign or move it.
                let temp = self.temp(ty);
                self.assign(Place::new(temp), Rvalue::Use(Operand::Copy(place)));
                return Operand::Move(Place::new(temp));
            }
            if once || !self.kept_callee(ty) {
                return self.read(place);
            }
            if by_mut {
                return self.mut_callee(place);
            }
            return self.shared_callee(call, place);
        }
        // A named fn is called as a constant, so mono can turn a trait
        // method on a `dyn` receiver into a vtable call.
        if let ExprKind::Res(Res::Def(_), _) = expr.kind {
            if let TyKind::FnDef(def, substs) = self.tcx().kind(self.ty_of(expr)) {
                let written = self.path_written(expr);
                return self.fn_item_written(def, &substs, written);
            }
        }
        // A temporary `&fn(..)` is called through.
        if let TyKind::Ref(_, _, inner) = self.tcx().kind(self.ty_of(expr)) {
            if matches!(self.tcx().kind_ref(inner), TyKind::FnPtr(..)) {
                let place = self.base_place(expr).deref();
                return Operand::Copy(place);
            }
        }
        // A temporary callee is kept too, and dropped when the statement ends.
        if !once && self.kept_callee(self.ty_of(expr)) {
            return Operand::Copy(self.base_place(expr));
        }
        self.expr(expr)
    }

    /// The place a callee expression names. An `FnMut` call borrows the
    /// callee mutably, so an index in it goes through `IndexMut` — which makes
    /// a `&`-reached index an error, as rustc's E0596.
    pub(super) fn callee_place(&mut self, expr: &HirExpr, by_mut: bool) -> Option<Place> {
        if !by_mut {
            return self.place(expr);
        }
        let outer = std::mem::replace(&mut self.mutable_place, true);
        let place = self.place(expr);
        self.mutable_place = outer;
        place
    }

    /// An `FnMut` call takes `&mut` of its callee place, so it conflicts
    /// with a live borrow and needs a `mut` binding. The reference is a
    /// temporary, so the place stays where it was.
    ///
    /// A callee that is already a `&mut` is called through it — `(*say)(..)` —
    /// so the borrow is a reborrow through the reference, which needs no `mut`
    /// on the binding (`say: &mut dyn FnMut(..)` in a parameter).
    ///
    /// The operand is the reference, not the place behind it: `deref` would
    /// make it unsized, and mono's callee match reads the reference's type
    /// (`&mut Closure`, `&mut dyn FnMut`) to pick the call.
    pub(super) fn mut_callee(&mut self, place: Place) -> Operand {
        let ty = place.ty(&self.body, self.ctxt);
        let place = match self.tcx().kind(ty) {
            TyKind::Ref(_, Mutability::Mut, _) => place.deref(),
            _ => place,
        };
        let ty = place.ty(&self.body, self.ctxt);
        let reference = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, Mutability::Mut, ty));
        let temp = self.temp(reference);
        self.assign(temp, Rvalue::Ref(Mutability::Mut, place));
        Operand::Copy(Place::new(temp))
    }

    /// The callee is borrowed while its arguments run, so an argument
    /// that assigns to or moves it is an error (rustc's E0506/E0505).
    ///
    /// The borrow is taken only when an argument actually mentions the place's
    /// local — directly or through a projection, so `(s.f)({ s.f = .. })` is
    /// caught too. A borrow nobody needs would still add a temporary, and
    /// `death_order` sorts a scope's unnamed locals by when they were
    /// initialised — so one more of them reorders the drops of the temporaries
    /// already there (`f(make(66).id)` dropped its `D`s in the wrong order).
    pub(super) fn shared_callee(&mut self, call: &HirExpr, place: Place) -> Operand {
        let ExprKind::Call(_, args) = &call.kind else {
            return Operand::Copy(place);
        };
        // A callee that is itself a reference is called through a *copy* of
        // that reference (`(*f)(..)`), so the binding is not borrowed and an
        // argument may assign to it.
        if matches!(
            self.tcx().kind_ref(place.ty(&self.body, self.ctxt)),
            TyKind::Ref(..)
        ) {
            return self.read(place);
        }
        let mut mentioned = Vec::new();
        for arg in args {
            collect_expr_locals(self.ctxt.pkg(), arg, &mut mentioned);
        }
        // A capture is not the outer local, so a closure callee reached through
        // its environment is never mentioned: it is read, not borrowed.
        let mentioned = mentioned
            .iter()
            .any(|id| self.locals.get(id) == Some(&place.local));
        if !mentioned || self.behind_shared(&place) {
            return Operand::Copy(place);
        }
        let ty = place.ty(&self.body, self.ctxt);
        let reference = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
        let temp = self.temp(reference);
        self.assign(temp, Rvalue::Ref(Mutability::Not, place));
        Operand::Copy(Place::new(temp))
    }

    /// Whether `place` is reached only through shared references, so a `&mut`
    /// of it is refused (borrowck's `Denied::Shared`).
    pub(super) fn behind_shared(&self, place: &Place) -> bool {
        for index in (0..place.proj.len()).rev() {
            if !matches!(place.proj[index], Proj::Deref) {
                continue;
            }
            let prefix = Place {
                local: place.local,
                proj: place.proj[..index].to_vec(),
            };
            if matches!(
                self.tcx().kind_ref(prefix.ty(&self.body, self.ctxt)),
                TyKind::Ref(_, Mutability::Not, _)
            ) {
                return true;
            }
        }
        false
    }

    /// Whether calling a value of type `ty` leaves it in place.
    pub(super) fn kept_callee(&self, ty: Ty) -> bool {
        // Calling through an `Arc` or an `Rc` of a `dyn Fn` shares the
        // value it holds, as calling a `Box` of one does.
        if let TyKind::Adt(id, substs) = self.tcx().kind(ty) {
            if matches!(self.tcx().def_name(id).as_str(), "Box" | "Arc" | "Rc")
                && substs
                    .ty(0)
                    .is_some_and(|inner| matches!(self.tcx().kind_ref(inner), TyKind::Dyn(..)))
            {
                return true;
            }
        }
        matches!(
            self.tcx().kind_ref(ty),
            TyKind::Param(..)
                | TyKind::Opaque(..)
                | TyKind::FnPtr(..)
                | TyKind::FnDef(..)
                | TyKind::Closure(..)
                | TyKind::Ref(..)
                // Calling a `dyn Fn`/`dyn FnMut` does not consume it,
                // so `(**g)()` is a call through the reference, not a move out
                // of it (`once` above has already taken the `FnOnce` case).
                | TyKind::Dyn(..)
        )
    }

    /// Whether `ty` is a `Box`, `Arc` or `Rc` — a pointer the call auto-derefs.
    pub(super) fn is_unsize_ptr(&self, ty: Ty) -> bool {
        match self.tcx().kind(ty) {
            TyKind::Adt(id, _) => matches!(self.tcx().def_name(id).as_str(), "Box" | "Arc" | "Rc"),
            _ => false,
        }
    }

    /// The `fn` pointer or item, closure, or callable of unknown type that a
    /// smart pointer `ty`, or a reference to one, holds.
    pub(super) fn held_callable(&self, ty: Ty) -> Option<Ty> {
        let (mut ty, mut held) = (ty, false);
        loop {
            match self.tcx().kind(ty) {
                TyKind::Ref(_, _, inner) => ty = inner,
                TyKind::Adt(_, substs) if self.is_unsize_ptr(ty) => {
                    ty = substs.ty(0)?;
                    held = true;
                }
                TyKind::FnPtr(..)
                | TyKind::FnDef(..)
                | TyKind::Closure(..)
                | TyKind::Param(..)
                | TyKind::Opaque(..) => return held.then_some(ty),
                _ => return None,
            }
        }
    }

    /// Whether `ty` is a smart pointer, or a reference to one, that a call
    /// auto-derefs.
    pub(super) fn refs_unsize_ptr(&self, ty: Ty) -> bool {
        let mut ty = ty;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = inner;
        }
        self.is_unsize_ptr(ty)
    }

    /// What a `Box<T>` holds.
    pub(super) fn boxed(&self, ty: Ty) -> Option<Ty> {
        match self.tcx().kind(ty) {
            TyKind::Adt(id, substs) if self.tcx().def_name(id).as_str() == "Box" => substs.ty(0),
            _ => None,
        }
    }

    pub(super) fn method_into(
        &mut self,
        expr: &HirExpr,
        receiver: &HirExpr,
        args: &[HirExpr],
        dest: Place,
    ) {
        // `t.f(6)` on a fn-pointer field: `(t.f)(6)`.
        if let ExprKind::MethodCall(_, name, _, _) = &expr.kind {
            if self
                .results
                .field_calls
                .contains(&HirId::new(self.hir_owner, expr.id))
            {
                let base = self.base_place(receiver);
                let func = Operand::Copy(self.field_place(base, name.name));
                let args: Vec<Operand> = args.iter().map(|arg| self.pinned(arg)).collect();
                self.call(func, args, dest);
                return;
            }
        }
        let Some(resolution) = self.method_resolution(expr) else {
            let value = self.unit();
            self.assign(dest, Rvalue::Use(value));
            return;
        };
        let first = self.receiver(receiver, &resolution);
        let mut operands = vec![self.pin(first)];
        for arg in args {
            // An atomic's `Ordering` is not passed.
            let key = HirId::new(self.hir_owner, arg.id);
            if !self.results.dropped_args.contains(&key) {
                let operand = self.expr(arg);
                operands.push(self.pin(operand));
            }
        }
        if let Some(owned) = self.str_to_string(&resolution) {
            let receiver = operands.remove(0);
            let text = self.peel_to_str(receiver, resolution.substs.ty(0));
            let func = self.fn_item(owned.0, &owned.1);
            self.call(func, vec![text], dest);
            return;
        }
        let written = self.method_written(expr);
        self.call_method_written(&resolution, operands, dest, written);
    }

    /// `str::to_owned` for a `ToString::to_string` of a `str` behind any
    /// number of references: a copy, not a trip through `Display`.
    pub(super) fn str_to_string(&self, resolution: &MethodResolution) -> Option<(DefId, Substs)> {
        let pkg = self.ctxt.pkg();
        if pkg.def(resolution.def).name.as_str() != "to_string" {
            return None;
        }
        let trait_ = self.std_item(&["std", "convert"], "ToString")?;
        let parent = pkg.def(resolution.def).parent?;
        let from_trait = parent == trait_
            || self
                .ctxt
                .impl_trait_ref(parent)
                .is_some_and(|r| r.trait_ == trait_);
        if !from_trait {
            return None;
        }
        let mut ty = resolution.substs.ty(0)?;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = inner;
        }
        if !matches!(self.tcx().kind_ref(ty), TyKind::Str) {
            return None;
        }
        self.find_method(ty, "to_owned")
    }

    /// `receiver`, a `&Self` where `Self` is `str` behind references, as `&str`.
    pub(super) fn peel_to_str(&mut self, receiver: Operand, self_ty: Option<Ty>) -> Operand {
        let Some(mut ty) = self_ty else {
            return receiver;
        };
        let mut operand = receiver;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            let outer = self
                .tcx()
                .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
            let temp = self.temp(outer);
            self.assign(temp, Rvalue::Use(operand));
            operand = Operand::Copy(Place::new(temp).deref());
            ty = inner;
        }
        operand
    }

    /// The receiver of a method call, borrowed or dereferenced to match the
    /// method's `self` parameter.
    pub(super) fn receiver(
        &mut self,
        receiver: &HirExpr,
        resolution: &MethodResolution,
    ) -> Operand {
        let Some(sig) = self.ctxt.fn_sig(resolution.def) else {
            return self.expr(receiver);
        };
        let Some(&first) = sig.inputs.first() else {
            return self.expr(receiver);
        };
        let self_ty = resolution.substs.subst(self.tcx(), first);
        let key = HirId::new(self.hir_owner, receiver.id);
        let into_iter = self.results.vec_into_iter.get(&key).cloned();
        let iterator = into_iter.and_then(|into| {
            let ty = self.fn_output(into.def, &into.substs)?;
            Some((into, ty))
        });
        let mut place = match (iterator, self.tcx().kind(self_ty)) {
            // A `Vec` an iterator method was called on: its `into_iter()`.
            (Some((into, ty)), _) => {
                let value = self.expr(receiver);
                let temp = self.temp(ty);
                self.call_method(&into, vec![value], Place::new(temp));
                Place::new(temp)
            }
            (None, TyKind::Ref(_, Mutability::Mut, _)) => self.mut_place(receiver),
            // A closure may hold only what the reference points to: it has a
            // reference of its own to that, which serves as the receiver.
            (None, _) => match (self.upvar_place(receiver), self.upvar_pointee(receiver)) {
                (None, Some(mut pointee)) => {
                    if matches!(pointee.proj.last(), Some(Proj::Deref)) {
                        pointee.proj.pop();
                    }
                    pointee
                }
                _ => self.base_place(receiver),
            },
        };
        for _ in 0..8 {
            let ty = place.ty(&self.body, self.ctxt);
            if self.receiver_ty(ty, self_ty, resolution.def) {
                return self.reborrow(place, self_ty);
            }
            // An array is received as the slice of its elements.
            if let (TyKind::Array(element, _), TyKind::Ref(_, mutability, target)) =
                (self.tcx().kind(ty), self.tcx().kind(self_ty))
            {
                if matches!(self.tcx().kind(target), TyKind::Slice(slice) if slice == element) {
                    let source = self
                        .tcx()
                        .intern(TyKind::Ref(Region::Erased, mutability, ty));
                    let temp = self.temp(source);
                    self.assign(temp, Rvalue::Ref(mutability, place));
                    let view = self.temp(self_ty);
                    let cast =
                        Rvalue::Cast(CastKind::Unsize, Operand::Move(Place::new(temp)), self_ty);
                    self.assign(view, cast);
                    return Operand::Move(Place::new(view));
                }
            }
            // An impl on a reference type (`impl Trait for &str`) takes the
            // reference itself by reference, so try that before looking through it.
            if let (TyKind::Ref(..), TyKind::Ref(_, mutability, inner)) =
                (self.tcx().kind(ty), self.tcx().kind(self_ty))
            {
                if self.same_ty(inner, ty) {
                    let by_ref = self
                        .tcx()
                        .intern(TyKind::Ref(Region::Erased, mutability, ty));
                    let temp = self.temp(by_ref);
                    self.assign(temp, Rvalue::Ref(mutability, place));
                    return Operand::Move(Place::new(temp));
                }
            }
            if let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
                place = place.deref();
                if self.receiver_ty(inner, self_ty, resolution.def) {
                    return self.reborrow(place, self_ty);
                }
                continue;
            }
            if let TyKind::Ref(_, mutability, inner) = self.tcx().kind(self_ty) {
                let by_ref = self
                    .tcx()
                    .intern(TyKind::Ref(Region::Erased, mutability, ty));
                if self.same_ty(inner, ty) || self.receiver_ty(by_ref, self_ty, resolution.def) {
                    let temp = self.temp(by_ref);
                    self.assign(temp, Rvalue::Ref(mutability, place));
                    return Operand::Move(Place::new(temp));
                }
            }
            // A method of the boxed value: look through the box's pointer.
            if let TyKind::Adt(id, _) = self.tcx().kind(ty) {
                if self.tcx().def_name(id).as_str() == "Box" {
                    place = place.field(0).deref();
                    continue;
                }
            }
            // A method of a user `Deref`'s target (`arc.lock()`).
            let mutable = matches!(
                self.tcx().kind_ref(self_ty),
                TyKind::Ref(_, Mutability::Mut, _)
            );
            if self.overloaded(ty).is_some() {
                place = self
                    .overloaded_deref(place.clone(), mutable)
                    .unwrap_or(place);
                continue;
            }
            // `&Option<K::Item>` wanted of an `Option<U>`: one type once the
            // projection is decided, so the receiver is borrowed, not read.
            if let TyKind::Ref(_, mutability, inner) = self.tcx().kind(self_ty) {
                let open = shiba_types::TyFlags::PROJECTION;
                let adt = |ty| match self.tcx().kind(ty) {
                    TyKind::Adt(id, _) => Some(id),
                    _ => None,
                };
                if self.tcx().flags(inner).intersects(open)
                    && adt(inner).is_some()
                    && adt(inner) == adt(ty)
                {
                    let by_ref = self
                        .tcx()
                        .intern(TyKind::Ref(Region::Erased, mutability, ty));
                    let temp = self.temp(by_ref);
                    self.assign(temp, Rvalue::Ref(mutability, place));
                    return Operand::Move(Place::new(temp));
                }
            }
            return self.read(place);
        }
        self.read(place)
    }

    /// Whether two types are equal, ignoring lifetimes (`&'static str` is `&str`).
    pub(super) fn same_ty(&self, a: Ty, b: Ty) -> bool {
        struct Erase;
        impl Folder for Erase {
            fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
                Region::Erased
            }
        }
        a == b || Erase.fold_ty(self.tcx(), a) == Erase.fold_ty(self.tcx(), b)
    }

    /// Whether a receiver of type `ty` matches the `self` parameter's type. A
    /// `dyn Trait` receiver's `self` parameter names the trait's own `Self`
    /// placeholder rather than the object, so the two never compare equal.
    pub(super) fn receiver_ty(&self, ty: Ty, self_ty: Ty, def: DefId) -> bool {
        if self.same_ty(ty, self_ty) {
            return true;
        }
        let tcx = self.tcx();
        let (TyKind::Ref(_, ma, a), TyKind::Ref(_, mb, b)) = (tcx.kind(ty), tcx.kind(self_ty))
        else {
            return false;
        };
        if ma != mb {
            return false;
        }
        let (TyKind::Dyn(bounds, ..), TyKind::Param(..)) = (tcx.kind(a), tcx.kind(b)) else {
            return false;
        };
        let Some(trait_) = self.ctxt.pkg().def(def).parent else {
            return false;
        };
        bounds
            .first()
            .is_some_and(|reference| reference.trait_ == trait_)
    }

    /// A receiver whose place already has the `self` parameter's type. A `&mut`
    /// receiver is reborrowed rather than moved, so the caller keeps its own.
    pub(super) fn reborrow(&mut self, place: Place, self_ty: Ty) -> Operand {
        if !matches!(
            self.tcx().kind_ref(self_ty),
            TyKind::Ref(_, Mutability::Mut, _)
        ) {
            return self.read(place);
        }
        let temp = self.temp(self_ty);
        self.assign(temp, Rvalue::Ref(Mutability::Mut, place.deref()));
        Operand::Move(Place::new(temp))
    }
}
