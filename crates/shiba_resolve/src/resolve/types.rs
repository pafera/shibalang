//! Types, generics and where clauses.

use super::{
    ast, codes, display_path, hir, lifetime_arg, param_names, Ctx, DefId, DefKind, Diagnostic, Fix,
    HirExpr, HirType, Lowering, Res, Resolver, Span, Symbol, Vis,
};

impl Resolver<'_> {
    // ---- types ------------------------------------------------------------

    /// `W0006`: Rust's `io::Result<T>` is `Result<T, io::Error>`. Gives what
    /// `Result` and `io::Error` name.
    pub(super) fn io_result(
        &mut self,
        ctx: &Ctx,
        ty: &ast::Type,
        path: &ast::Path,
        args: &[ast::Type],
    ) -> Option<(Res, Res)> {
        let [module @ .., io, last] = path.segments.as_slice() else {
            return None;
        };
        if args.len() != 1 || last.name.as_str() != "Result" || io.name.as_str() != "io" {
            return None;
        }
        let mut segments = module.to_vec();
        segments.push(io.clone());
        let prefix: Vec<&str> = segments.iter().map(|part| part.name.as_str()).collect();
        let prefix = prefix.join("::");
        segments.push(ast::Ident {
            name: Symbol::intern("Error"),
            span: last.span,
        });
        let error = self.path_res(ctx, &ast::Path::new(segments, path.span), true);
        let result = self.single(ctx, last.clone(), true);
        let qualifier = Span {
            file: path.span.file,
            lo: path.span.lo,
            hi: last.span.lo,
        };
        let close = Span {
            file: ty.span.file,
            lo: ty.span.hi.saturating_sub(1),
            hi: ty.span.hi.saturating_sub(1),
        };
        let message = format!("`{prefix}::Result<T>` is written `Result<T, {prefix}::Error>`");
        self.sink.emit(
            Diagnostic::warning(codes::W0006, path.span, message)
                .with_extra("spelling", "io_result")
                .with_fix(Fix::delete(qualifier))
                .with_fix(Fix::insert(close, format!(", {prefix}::Error"))),
        );
        Some((result, error))
    }

    /// `W0006`: Rust's `&Path` and `&OsStr`. Here each is a view struct that
    /// holds the borrow, so `&'a Path` is `Path<'a>`.
    pub(super) fn view_ref(
        &mut self,
        ctx: &Ctx,
        ty: &ast::Type,
        lifetime: Option<&ast::Lifetime>,
        mutability: ast::Mutability,
        inner: &HirType,
    ) -> Option<HirType> {
        let hir::TypeKind::Res(Res::Def(def), args) = &inner.kind else {
            return None;
        };
        if !args.is_empty() || mutability.is_mut() {
            return None;
        }
        let name = self.package.def(*def).name;
        let module = match name.as_str() {
            "Path" => "path",
            "OsStr" => "ffi",
            _ => return None,
        };
        let std = self.path_head(ctx.module, Symbol::intern("std"))?;
        let module = self.child(std, Symbol::intern(module))?;
        if self.child(module, name) != Some(*def) {
            return None;
        }
        let amp = Span {
            file: ty.span.file,
            lo: ty.span.lo,
            hi: inner.span.lo,
        };
        let mut diag = Diagnostic::warning(
            codes::W0006,
            ty.span,
            format!("`&{name}` is written `{name}`: it is a view that holds the borrow"),
        )
        .with_extra("spelling", "view_ref")
        .with_fix(Fix::delete(amp));
        let mut args = Vec::new();
        if let Some(lifetime) = lifetime {
            let end = Span {
                file: ty.span.file,
                lo: inner.span.hi,
                hi: inner.span.hi,
            };
            diag = diag.with_fix(Fix::insert(end, format!("<'{}>", lifetime.name)));
            args.push(hir::HirType {
                id: ty.id,
                span: lifetime.span,
                kind: hir::TypeKind::Lifetime(lifetime.name),
            });
        }
        self.sink.emit(diag);
        Some(HirType {
            id: inner.id,
            span: ty.span,
            kind: hir::TypeKind::Res(Res::Def(*def), args),
        })
    }

    pub(super) fn ty(&mut self, ctx: &Ctx, ty: &ast::Type) -> HirType {
        let kind = match &ty.kind {
            ast::TypeKind::Path(path, args) if args.is_empty() && self.names_const(ctx, path) => {
                let value = ast::Expr {
                    id: ty.id,
                    span: ty.span,
                    kind: ast::ExprKind::Path(path.clone(), None),
                };
                hir::TypeKind::Const(Box::new(self.const_expr(ctx, &value)))
            }
            ast::TypeKind::Path(path, args) => {
                let io_error = self.io_result(ctx, ty, path, args);
                let res = match &io_error {
                    Some((result, _)) => *result,
                    None => self.path_res(ctx, path, true),
                };
                // A lifetime argument keeps its name: lowering makes it the
                // region it names, which borrowck reads.
                let mut args: Vec<HirType> = args
                    .iter()
                    .map(|arg| match lifetime_arg(arg) {
                        Some(name) => hir::HirType {
                            id: arg.id,
                            span: arg.span,
                            kind: hir::TypeKind::Lifetime(name),
                        },
                        None => self.ty(ctx, arg),
                    })
                    .collect();
                if let Some((_, error)) = io_error {
                    args.push(hir::HirType {
                        id: ty.id,
                        span: path.span,
                        kind: hir::TypeKind::Res(error, Vec::new()),
                    });
                }
                // `J::It` keeps `J`, so typeck picks `J`'s bound, not `K`'s.
                if let (Res::Def(id), [base, _]) = (res, path.segments.as_slice()) {
                    let param = ctx.generics.iter().find(|(name, _)| *name == base.name);
                    if let Some(&(_, param)) =
                        param.filter(|_| self.package.def(id).kind == DefKind::AssocType)
                    {
                        let base = hir::HirType {
                            id: ty.id,
                            span: base.span,
                            kind: hir::TypeKind::Res(Res::Def(param), Vec::new()),
                        };
                        args.insert(
                            0,
                            hir::HirType {
                                id: ty.id,
                                span: base.span,
                                kind: hir::TypeKind::Qualifier(Box::new(base)),
                            },
                        );
                    }
                }
                hir::TypeKind::Res(res, args)
            }
            ast::TypeKind::Ref(lifetime, mutability, inner) => {
                let lowered = self.ty(ctx, inner);
                if let Some(view) = self.view_ref(ctx, ty, lifetime.as_ref(), *mutability, &lowered)
                {
                    return view;
                }
                let inner = Box::new(lowered);
                hir::TypeKind::Ref(lifetime.as_ref().map(|l| l.name), *mutability, inner)
            }
            ast::TypeKind::Ptr(mutability, inner) => {
                hir::TypeKind::Ptr(*mutability, Box::new(self.ty(ctx, inner)))
            }
            ast::TypeKind::Array(inner, len) => {
                let inner = Box::new(self.ty(ctx, inner));
                let len = Box::new(self.const_expr(ctx, len));
                hir::TypeKind::Array(inner, len)
            }
            ast::TypeKind::ArrayInfer(inner) => {
                hir::TypeKind::ArrayInfer(Box::new(self.ty(ctx, inner)))
            }
            ast::TypeKind::Slice(inner) => hir::TypeKind::Slice(Box::new(self.ty(ctx, inner))),
            ast::TypeKind::Tuple(items) => {
                hir::TypeKind::Tuple(items.iter().map(|item| self.ty(ctx, item)).collect())
            }
            ast::TypeKind::FnPtr(inputs, output) => {
                let inputs = inputs.iter().map(|item| self.ty(ctx, item)).collect();
                let output = output.as_ref().map(|item| Box::new(self.ty(ctx, item)));
                hir::TypeKind::FnPtr(inputs, output)
            }
            ast::TypeKind::Dyn(refs, lifetime) => hir::TypeKind::Dyn(
                refs.iter()
                    .filter_map(|reference| self.trait_ref(ctx, reference))
                    .collect(),
                lifetime.as_ref().map(|lifetime| lifetime.name),
            ),
            ast::TypeKind::Impl(refs) => {
                let param = self.impl_params.pop();
                let traits = refs
                    .iter()
                    .filter_map(|reference| self.trait_ref(ctx, reference))
                    .collect();
                match param {
                    // A parameter's `impl Trait` is its anonymous type
                    // parameter, bounded by the traits.
                    Some(param) => {
                        self.impl_bounds.push(hir::WhereBound {
                            param,
                            self_ty: false,
                            proj: None,
                            traits,
                            lifetimes: Vec::new(),
                            unsized_: false,
                            span: ty.span,
                        });
                        hir::TypeKind::Res(Res::Def(param), Vec::new())
                    }
                    None => hir::TypeKind::Impl(traits),
                }
            }
            ast::TypeKind::Never => hir::TypeKind::Never,
            ast::TypeKind::Infer => hir::TypeKind::Infer,
            ast::TypeKind::Const(value) => {
                hir::TypeKind::Const(Box::new(self.const_expr(ctx, value)))
            }
            // Only `Lowering::expr` meets one where it belongs.
            ast::TypeKind::Qualifier(_) | ast::TypeKind::QSelf(..) => hir::TypeKind::Infer,
            ast::TypeKind::QPath(inner, reference, name) => {
                let inner = self.ty(ctx, inner);
                let Some(reference) = self.trait_ref(ctx, reference) else {
                    return HirType {
                        id: ty.id,
                        span: ty.span,
                        kind: hir::TypeKind::Res(Res::Err, Vec::new()),
                    };
                };
                let found = self
                    .package
                    .children(reference.trait_)
                    .iter()
                    .copied()
                    .find(|&child| {
                        let data = self.package.def(child);
                        data.kind == DefKind::AssocType && data.name == name.name
                    });
                let Some(assoc) = found else {
                    let message = format!(
                        "`{}` has no associated type `{}`",
                        self.package.def(reference.trait_).name,
                        name.name
                    );
                    self.sink
                        .emit(Diagnostic::error(codes::E0409, name.span, message));
                    return HirType {
                        id: ty.id,
                        span: ty.span,
                        kind: hir::TypeKind::Res(Res::Err, Vec::new()),
                    };
                };
                hir::TypeKind::QPath(Box::new(inner), Box::new(reference), assoc)
            }
        };
        HirType {
            id: ty.id,
            span: ty.span,
            kind,
        }
    }

    /// Lower a constant expression, such as an array length, which belongs to
    /// no body of its own.
    pub(super) fn is_const_param(&self, id: DefId) -> bool {
        self.package.def(id).kind == DefKind::ConstParam
    }

    /// Whether a type written as a bare name is a const: a const parameter
    /// in scope, or a `const` item where no type has the name.
    pub(super) fn names_const(&self, ctx: &Ctx, path: &ast::Path) -> bool {
        let [only] = path.segments.as_slice() else {
            return false;
        };
        if let Some(&(_, id)) = ctx.generics.iter().find(|(name, _)| *name == only.name) {
            return self.is_const_param(id);
        }
        let find = |type_ns| {
            self.item_in_scope(ctx.module, only.name, type_ns)
                .or_else(|| self.item_in_scope(self.root(), only.name, type_ns))
        };
        let of_block = self
            .block_values(ctx)
            .into_iter()
            .rfind(|(name, _)| *name == only.name);
        find(true).is_none()
            && (of_block.map(|(_, id)| id).or_else(|| find(false)))
                .is_some_and(|id| self.package.def(id).kind == DefKind::Const)
    }

    pub(super) fn const_expr(&mut self, ctx: &Ctx, expr: &ast::Expr) -> HirExpr {
        let values = self.block_values(ctx);
        let outer = std::mem::replace(&mut self.in_len, true);
        let mut lowering = Lowering::new(self, ctx.clone(), ctx.owner, false);
        lowering.push_scope();
        for (name, id) in values {
            lowering.bind_item(name, id);
        }
        let value = lowering.expr(expr);
        lowering.pop_scope();
        self.in_len = outer;
        value
    }

    /// The constants, statics and fns that the enclosing blocks name, the innermost last.
    fn block_values(&self, ctx: &Ctx) -> Vec<(Symbol, DefId)> {
        let mut own = self.block_consts.iter().peekable();
        let mut all = Vec::new();
        for at in 0..=self.block_uses.len() {
            while let Some(&(id, _, of)) = own.next_if(|(_, from, _)| *from == at) {
                all.push((self.package.def(id).name, id, of));
            }
            all.extend(self.block_uses.get(at));
        }
        all.retain(|&(name, id, of)| {
            let value = matches!(
                self.package.def(id).kind,
                DefKind::Const | DefKind::Static | DefKind::Fn
            );
            value && !self.param_hides(ctx, name, of)
        });
        all.into_iter().map(|(name, id, _)| (name, id)).collect()
    }

    /// Whether a const parameter hides the `name` that a block of the fn `of` gives an item: that
    /// of a fn further in does, and that of `of` or around it does not.
    fn param_hides(&self, ctx: &Ctx, name: Symbol, of: DefId) -> bool {
        let param = (ctx.generics.iter())
            .find(|&&(own, param)| own == name && self.is_const_param(param))
            .and_then(|&(_, param)| self.package.def(param).parent);
        param.is_some_and(|by| {
            !std::iter::successors(Some(of), |&at| self.package.def(at).parent).any(|at| at == by)
        })
    }

    pub(super) fn static_bound(&self, path: &ast::Path) -> Option<DefId> {
        let [only] = path.segments.as_slice() else {
            return None;
        };
        if only.name.as_str() != "'static" {
            return None;
        }
        let std = self.path_head(self.root(), Symbol::intern("std"))?;
        let marker = self.child(std, Symbol::intern("marker"))?;
        self.child(marker, Symbol::intern("Static"))
    }

    pub(super) fn trait_ref(
        &mut self,
        ctx: &Ctx,
        reference: &ast::TraitRef,
    ) -> Option<hir::HirTraitRef> {
        // `'static` is `std::marker::Static`, imported or not.
        let id = match self.static_bound(&reference.path) {
            Some(id) => id,
            None => self.path_res(ctx, &reference.path, true).def()?,
        };
        if self.package.def(id).kind != DefKind::Trait {
            let diag = Diagnostic::error(
                codes::E0409,
                reference.path.span,
                format!(
                    "`{}` is not a trait",
                    display_path(
                        &reference
                            .path
                            .segments
                            .iter()
                            .map(|s| s.name)
                            .collect::<Vec<_>>()
                    )
                ),
            );
            self.sink.emit(diag);
            return None;
        }
        // A trait takes lifetime parameters, as in Rust. A lifetime
        // argument keeps its name, as it does in every other type position:
        // lowering makes it the region it names, which borrowck reads.
        let args = reference
            .args
            .iter()
            .map(|arg| match lifetime_arg(arg) {
                Some(name) => hir::HirType {
                    id: arg.id,
                    span: arg.span,
                    kind: hir::TypeKind::Lifetime(name),
                },
                None => self.ty(ctx, arg),
            })
            .collect();
        let mut bindings = Vec::new();
        for binding in &reference.bindings {
            let mut found = self.assoc_types_through_supers(id, binding.name.name);
            if found.len() > 1 {
                let message = format!(
                    "associated type `{}` is ambiguous in `{}`: its supertraits declare it more than once",
                    binding.name.name,
                    self.package.def(id).name
                );
                self.sink
                    .emit(Diagnostic::error(codes::E0409, binding.name.span, message));
                continue;
            }
            let found = found.pop();
            let Some(assoc) = found else {
                // A name the trait has as a function (or a constant) is
                // the mistake rustc reports as "expected function, found type".
                let named = self.package.def(id).name;
                let mut pending = vec![id];
                let mut seen = Vec::new();
                let mut found = None;
                while let Some(current) = pending.pop() {
                    if seen.contains(&current) {
                        continue;
                    }
                    seen.push(current);
                    found = self
                        .package
                        .children(current)
                        .iter()
                        .copied()
                        .find(|&child| {
                            let data = self.package.def(child);
                            matches!(data.kind, DefKind::AssocFn | DefKind::AssocConst)
                                && data.name == binding.name.name
                        });
                    if found.is_some() {
                        break;
                    }
                    pending.extend(self.supers_of(current));
                }
                let message = match found.map(|child| self.package.def(child).kind) {
                    Some(DefKind::AssocFn) => format!(
                        "`{named}` has no associated type `{}`: it names a function, and only an associated type may be bound",
                        binding.name.name
                    ),
                    Some(_) => format!(
                        "`{named}` has no associated type `{}`: it names a constant, and only an associated type may be bound",
                        binding.name.name
                    ),
                    None => format!("`{named}` has no associated type `{}`", binding.name.name),
                };
                self.sink
                    .emit(Diagnostic::error(codes::E0816, binding.name.span, message));
                continue;
            };
            let ty = self.ty(ctx, &binding.ty);
            bindings.push(hir::HirTraitBinding {
                assoc,
                ty,
                span: binding.span,
            });
        }
        Some(hir::HirTraitRef {
            trait_: id,
            args,
            bindings,
            span: reference.span,
        })
    }

    /// Fill each parameter's default type. A default sees the parameters
    /// declared before it — `struct Q<T, F = fn() -> T>` — and the enclosing
    /// scope, as Rust does.
    pub(super) fn lower_defaults(
        &mut self,
        ctx: &Ctx,
        id: DefId,
        hir: &mut hir::Generics,
        ast: &ast::Generics,
    ) {
        if ast.defaults.is_empty() {
            return;
        }
        let names = param_names(hir);
        for (at, default) in &ast.defaults {
            // Only the parameters before this one, so a default cannot
            // name a parameter it precedes.
            let mut in_scope: Vec<(Symbol, DefId)> = names.iter().take(*at).copied().collect();
            in_scope.extend(ctx.generics.iter().copied());
            let scope = Ctx {
                owner: id,
                generics: in_scope,
                ..ctx.clone()
            };
            let ty = self.ty(&scope, default);
            // A default is a type: a const parameter or a `const` item is not
            // one (`struct S<const N: usize, U = N>`, rustc's E0573).
            if matches!(ty.kind, hir::TypeKind::Const(_)) {
                self.sink.emit(Diagnostic::error(
                    codes::E0202,
                    ty.span,
                    "expected a type, found a const",
                ));
            }
            if let Some(param) = hir.params.get_mut(*at) {
                param.default = Some(ty);
            }
        }
    }

    pub(super) fn lower_generics(&self, owner: DefId, generics: &ast::Generics) -> hir::Generics {
        let ids: Vec<DefId> = (self.package.children(owner).iter().copied())
            .filter(|&id| {
                matches!(
                    self.package.def(id).kind,
                    DefKind::TypeParam | DefKind::ConstParam
                )
            })
            .collect();
        let mut params = Vec::new();
        let const_tys = generics.params.iter().filter_map(|param| match param {
            ast::GenericParam::Type(_) => Some(None),
            ast::GenericParam::Const(_, ty) => Some(match &ty.kind {
                ast::TypeKind::Path(path, _) => path
                    .segments
                    .last()
                    .and_then(|last| hir::PrimTy::from_name(last.name.as_str())),
                _ => None,
            }),
            ast::GenericParam::Lifetime(_) => None,
        });
        for ((param, &def_id), const_ty) in generics.types().zip(ids.iter()).zip(const_tys) {
            let is_const = self.package.def(def_id).kind == DefKind::ConstParam;
            params.push(hir::GenericParam {
                def_id,
                name: param.name,
                span: param.span,
                is_const,
                const_ty: const_ty.filter(|_| is_const),
                default: None,
            });
        }
        let lifetimes = generics
            .params
            .iter()
            .filter_map(|param| match param {
                ast::GenericParam::Lifetime(lifetime) => Some(hir::LifetimeParam {
                    name: lifetime.name,
                    span: lifetime.span,
                }),
                ast::GenericParam::Type(_) | ast::GenericParam::Const(..) => None,
            })
            .collect();
        let param = |lifetime: &ast::Lifetime| hir::LifetimeParam {
            name: lifetime.name,
            span: lifetime.span,
        };
        hir::Generics {
            params,
            lifetimes,
            outlives: (generics.outlives.iter())
                .map(|(long, short)| (param(long), param(short)))
                .collect(),
            type_outlives: Vec::new(),
            span: generics.span,
        }
    }

    /// The `T: 'a` bounds of a `where` clause, moved to the generics
    /// where the region check reads them.
    pub(super) fn lower_where(&mut self, ctx: &Ctx, bounds: &[ast::Bound]) -> Vec<hir::WhereBound> {
        let mut out = Vec::new();
        // Projection bounds last: `I::Item` resolves through `I`'s bounds.
        let ordered = bounds.iter().filter(|b| b.proj.is_none());
        for bound in ordered.chain(bounds.iter().filter(|b| b.proj.is_some())) {
            let param = if bound.self_ty {
                // `where Self: Trait` bounds the impl's or trait's own type.
                let Some(id) = ctx.self_ty else {
                    self.unknown(ctx, bound.ty.clone(), true);
                    continue;
                };
                id
            } else {
                match ctx.generics.iter().find(|(name, _)| *name == bound.ty.name) {
                    Some(&(_, param)) => param,
                    // `Wr<T>: Trait` bounds a type, not a parameter.
                    None if bound.proj.is_some() => ctx.owner,
                    None => {
                        self.unknown(ctx, bound.ty.clone(), true);
                        continue;
                    }
                }
            };
            let proj = bound.proj.as_ref().map(|proj| self.ty(ctx, proj));
            let traits = bound
                .traits
                .iter()
                .filter_map(|reference| self.trait_ref(ctx, reference))
                .collect();
            let lifetimes = (bound.lifetimes.iter())
                .map(|lifetime| hir::LifetimeParam {
                    name: lifetime.name,
                    span: lifetime.span,
                })
                .collect();
            out.push(hir::WhereBound {
                param,
                self_ty: bound.self_ty,
                proj,
                traits,
                lifetimes,
                unsized_: bound.unsized_,
                span: bound.span,
            });
            // A later bound in the same clause may name an associated type an
            // earlier one declares: `I: DoubleEndedIterator + IterExt<I::Item>`.
            self.pending_bounds.clone_from(&out);
        }
        out
    }

    pub(super) fn child_ids(&self, parent: DefId, kind: DefKind) -> Vec<DefId> {
        self.package
            .children(parent)
            .iter()
            .copied()
            .filter(|&id| self.package.def(id).kind == kind)
            .collect()
    }

    pub(super) fn item_children(&self, parent: DefId) -> Vec<DefId> {
        self.package
            .children(parent)
            .iter()
            .copied()
            .filter(|&id| {
                !matches!(
                    self.package.def(id).kind,
                    DefKind::Mod | DefKind::TypeParam | DefKind::ConstParam | DefKind::Field
                )
            })
            .collect()
    }

    /// Allocate a definition for an item written inside a block, which
    /// [`crate::collect`] does not reach. The parser gave `attrs` to its statement.
    pub(super) fn alloc_item(
        &mut self,
        parent: DefId,
        item: &ast::Item,
        attrs: &[ast::Attr],
    ) -> Option<DefId> {
        let (kind, name) = match &item.kind {
            ast::ItemKind::Fn(decl) => (DefKind::Fn, decl.name.name),
            ast::ItemKind::Struct(decl) => (DefKind::Struct, decl.name.name),
            ast::ItemKind::Enum(decl) => (DefKind::Enum, decl.name.name),
            ast::ItemKind::Const(decl) => (DefKind::Const, decl.name.name),
            ast::ItemKind::Static(decl) => (DefKind::Static, decl.name.name),
            ast::ItemKind::TypeAlias(alias) => (DefKind::TypeAlias, alias.name.name),
            _ => return None,
        };
        let id = self.package.alloc(hir::DefData {
            kind,
            name,
            parent: Some(parent),
            vis: item.vis,
            span: item.span,
            // As in Rust, a test in a function never runs.
            attrs: (attrs.iter().chain(&item.attrs))
                .filter(|attr| attr.name.name.as_str() != "test")
                .cloned()
                .collect(),
        });
        let mut generics = None;
        match &item.kind {
            ast::ItemKind::Fn(decl) => generics = Some(&decl.generics),
            ast::ItemKind::Struct(decl) => {
                generics = Some(&decl.generics);
                if let ast::StructKind::Named(fields) | ast::StructKind::Tuple(fields) = &decl.kind
                {
                    for field in fields {
                        self.alloc_field(id, field.name.name, field.span, field.vis);
                    }
                }
            }
            ast::ItemKind::Enum(decl) => {
                generics = Some(&decl.generics);
                for variant in &decl.variants {
                    let variant_id = self.package.alloc(hir::DefData {
                        kind: DefKind::Variant,
                        name: variant.name.name,
                        parent: Some(id),
                        vis: Vis::Public,
                        span: variant.span,
                        attrs: Vec::new(),
                    });
                    if let Some(discr) = &variant.discr {
                        self.package.alloc(hir::DefData {
                            kind: DefKind::Const,
                            name: Symbol::intern(crate::DISCRIMINANT),
                            parent: Some(variant_id),
                            vis: Vis::Private,
                            span: discr.span,
                            attrs: Vec::new(),
                        });
                    }
                    match &variant.kind {
                        ast::VariantKind::Unit => {}
                        ast::VariantKind::Tuple(types) => {
                            for (position, ty) in types.iter().enumerate() {
                                let name = Symbol::intern(&position.to_string());
                                self.alloc_field(variant_id, name, ty.span, Vis::Public);
                            }
                        }
                        ast::VariantKind::Struct(fields) => {
                            for field in fields {
                                self.alloc_field(
                                    variant_id,
                                    field.name.name,
                                    field.span,
                                    field.vis,
                                );
                            }
                        }
                    }
                }
            }
            ast::ItemKind::TypeAlias(alias) => generics = Some(&alias.generics),
            _ => {}
        }
        if let Some(generics) = generics {
            for param in &generics.params {
                let (param, kind) = match param {
                    ast::GenericParam::Type(param) => (param, DefKind::TypeParam),
                    ast::GenericParam::Const(param, _) => (param, DefKind::ConstParam),
                    ast::GenericParam::Lifetime(_) => continue,
                };
                self.package.alloc(hir::DefData {
                    kind,
                    name: param.name,
                    parent: Some(id),
                    vis: Vis::Private,
                    span: param.span,
                    attrs: Vec::new(),
                });
            }
        }
        Some(id)
    }

    pub(super) fn alloc_field(&mut self, parent: DefId, name: Symbol, span: Span, vis: Vis) {
        self.package.alloc(hir::DefData {
            kind: DefKind::Field,
            name,
            parent: Some(parent),
            vis,
            span,
            attrs: Vec::new(),
        });
    }
}
