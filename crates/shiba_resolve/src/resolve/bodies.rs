//! Lowering function bodies to HIR.

use super::{
    ast, binding_pat, codes, collect_bindings, collect_bindings_in, collect_ors, destructures, hir,
    lifetime_arg, pattern_param_lets, receiver_ty, Binding, ByRef, Ctx, DefId, DefKind, Diagnostic,
    ErrorSink, FxHashMap, FxHashSet, HirExpr, HirPat, HirType, ImplHead, LocalId, Lowering,
    Mutability, NodeId, Res, Resolver, Span, Symbol, Vis, SYNTHETIC,
};

impl<'r, 'a> Lowering<'r, 'a> {
    pub(super) fn new(
        r: &'r mut Resolver<'a>,
        ctx: Ctx,
        owner: DefId,
        receiver: bool,
    ) -> Lowering<'r, 'a> {
        Lowering {
            r,
            ctx,
            owner,
            receiver,
            locals: Vec::new(),
            scoped: Vec::new(),
            scopes: Vec::new(),
            local_items: FxHashMap::default(),
            seeds: Vec::new(),
            use_marks: Vec::new(),
            loops: Vec::new(),
            params: Vec::new(),
            param_lets: 0,
        }
    }

    pub(super) fn with_seeds(mut self, seeds: Vec<(Symbol, DefId)>) -> Self {
        self.seeds = seeds;
        self
    }

    /// Seeded from the Resolver's pending body seeds (see `body_seeds`).
    pub(super) fn seeded(r: &'r mut Resolver<'a>, ctx: Ctx, owner: DefId, receiver: bool) -> Self {
        let seeds = r.body_seeds.clone();
        Lowering::new(r, ctx, owner, receiver).with_seeds(seeds)
    }

    /// Two parameters of one fn or closure may not share a name; a
    /// newer binding would hide the older, which is right for two `let`s only.
    pub(super) fn check_param_name(&mut self, name: Symbol, span: Span) {
        if name.as_str() == "_" {
            return;
        }
        if self.params.contains(&name) {
            let diag = Diagnostic::error(
                codes::E0404,
                span,
                format!("`{name}` is the name of two parameters"),
            );
            self.r.sink.emit(diag);
        } else {
            self.params.push(name);
        }
    }

    pub(super) fn push_scope(&mut self) {
        self.scopes.push(FxHashMap::default());
        // A body's outermost scope starts with the block items it was
        // declared among; inner blocks push their own.
        if self.scopes.len() == 1 {
            for &(name, id) in &self.seeds {
                // The fn's own `const N` parameter hides an outer `N`; a
                // type parameter is no value.
                let hides = |&(own, id): &(Symbol, DefId)| own == name && self.r.is_const_param(id);
                if !self.ctx.generics.iter().any(hides) {
                    self.scopes[0].insert(name, Binding::Item(id));
                }
            }
        }
        let marks = (self.r.block_uses.len(), self.r.block_consts.len());
        self.use_marks.push(marks);
    }

    /// Name an item of the blocks around in the innermost scope.
    pub(super) fn bind_item(&mut self, name: Symbol, id: DefId) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, Binding::Item(id));
        }
    }

    pub(super) fn pop_scope(&mut self) {
        self.scopes.pop();
        if let Some((uses, consts)) = self.use_marks.pop() {
            self.r.block_uses.truncate(uses);
            self.r.block_consts.truncate(consts);
        }
    }

    /// `use` in a block binds its names until the block ends, as Rust.
    pub(super) fn block_use(&mut self, decl: &ast::UseDecl) {
        let mut path = decl.path.clone();
        if decl.glob {
            let Res::Def(target) = self.r.path_res(&self.ctx, &path, true) else {
                return;
            };
            for (name, id) in self.r.glob_names(self.ctx.module, target) {
                let data = self.r.package.def(id);
                let named = matches!(
                    data.kind,
                    DefKind::Variant
                        | DefKind::Fn
                        | DefKind::Struct
                        | DefKind::Enum
                        | DefKind::Trait
                        | DefKind::TypeAlias
                        | DefKind::Const
                        | DefKind::Static
                        | DefKind::ExternFn
                        | DefKind::ExternStatic
                        | DefKind::Mod
                );
                if named && self.r.visible_to(self.ctx.module, id, false) {
                    self.r.block_uses.push((name, id, self.owner));
                    if is_value(data.kind) {
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.insert(name, Binding::Item(id));
                        }
                    }
                }
            }
            return;
        }
        let mut targets = Vec::new();
        if let Some(names) = &decl.list {
            for name in names {
                let mut one = path.clone();
                one.segments.push(name.clone());
                one.span = one.span.merge(name.span);
                targets.push((name.name, one));
            }
        } else if let Some(last) = path.segments.last() {
            let bound = decl.alias.as_ref().map_or(last.name, |alias| alias.name);
            path.span = decl.path.span;
            targets.push((bound, path));
        }
        for (name, path) in targets {
            let res = match self.r.path_res(&self.ctx, &path, true) {
                Res::Def(id) => Res::Def(id),
                _ => self.r.path_res(&self.ctx, &path, false),
            };
            // A trait `use`d as `_` is in scope; `_` names nothing.
            if let (Res::Def(id), true) = (res, name.as_str() == "_") {
                self.r.block_uses.push((name, id, self.owner));
            }
            if let (Res::Def(id), false) = (res, name.as_str() == "_") {
                self.r.block_uses.push((name, id, self.owner));
                // A value it names hides an outer local.
                let kind = self.r.package.def(id).kind;
                if is_value(kind) {
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(name, Binding::Item(id));
                    }
                }
            }
        }
    }

    pub(super) fn bind(&mut self, name: Symbol, mutable: bool, span: Span) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(hir::LocalData {
            name: Some(name),
            mutable,
            span,
        });
        // A second `let` of a name shadows the first from here on: `lookup`
        // walks the scopes, and the newest binding is the one in the map.
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, Binding::Local(id));
        }
        id
    }

    pub(super) fn lookup(&self, name: Symbol) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(&name).copied())
    }

    /// What a user `cfg` is, when `callee` is the bare path `cfg` and it takes the call.
    pub(super) fn cfg_shadow_of(&self, callee: &ast::Expr) -> Option<&'static str> {
        let ast::ExprKind::Path(path, None) = &callee.kind else {
            return None;
        };
        let [ident] = path.segments.as_slice() else {
            return None;
        };
        if ident.name.as_str() != "cfg" {
            return None;
        }
        match self.lookup(ident.name) {
            Some(Binding::Local(_)) => Some("the local `cfg`"),
            Some(Binding::Item(_)) => Some("the item `cfg`"),
            None => {
                (self.r.item_in_scope(self.ctx.module, ident.name, false)).map(|_| "the item `cfg`")
            }
        }
    }

    pub(super) fn block(&mut self, block: &ast::Block) -> hir::HirBlock {
        self.push_scope();
        let module = self.ctx.module;
        self.enter_block(block);
        // A block's `use` names its items in the whole block, ahead of
        // an outer local; a `let` of this block still shadows it.
        let mut globs = Vec::new();
        let mut named = Vec::new();
        for stmt in &block.stmts {
            if let ast::StmtKind::Item(ast::Item {
                kind: ast::ItemKind::Use(decl),
                ..
            }) = &stmt.kind
            {
                let from = self.r.block_uses.len();
                self.block_use(decl);
                let bound = from..self.r.block_uses.len();
                if decl.glob { &mut globs } else { &mut named }.extend(bound);
            }
        }
        self.hide_glob_traits(&globs, &named);
        // Block-local fn/const/static items are in scope for the whole block,
        // as in Rust: allocate them (and bind their names) before lowering
        // any statement, so a call ahead of the item's statement resolves
        // and a nested fn can call itself or a sibling. A `let` below still
        // shadows the name from its point on.
        for stmt in &block.stmts {
            if let ast::StmtKind::Item(item) = &stmt.kind {
                let plain = matches!(
                    item.kind,
                    ast::ItemKind::Fn(_) | ast::ItemKind::Const(_) | ast::ItemKind::Static(_)
                );
                if plain {
                    if let Some(id) = self.r.alloc_item(self.owner, item, &stmt.attrs) {
                        self.local_items.insert(item.id, id);
                        let uses = self.r.block_uses.len();
                        self.r.block_consts.push((id, uses, self.owner));
                        let name = self.r.package.def(id).name;
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.insert(name, Binding::Item(id));
                        }
                    }
                }
            }
        }
        let mut stmts = Vec::new();
        for stmt in &block.stmts {
            self.stmt(stmt, &mut stmts);
        }
        let tail = block.tail.as_ref().map(|expr| Box::new(self.expr(expr)));
        self.ctx.module = module;
        self.pop_scope();
        hir::HirBlock {
            id: block.id,
            span: block.span,
            stmts,
            tail,
            continues: block.lead == ast::TailLead::Continues,
        }
    }

    /// Take the traits out of the `block_uses` at `globs` whose name a type,
    /// trait or module at `named` has.
    fn hide_glob_traits(&mut self, globs: &[usize], named: &[usize]) {
        if globs.is_empty() || named.is_empty() {
            return;
        }
        let kind = |id: DefId| self.r.package.def(id).kind;
        let uses = &self.r.block_uses;
        let hidden: Vec<usize> = (globs.iter().copied())
            .filter(|&at| kind(uses[at].1) == DefKind::Trait)
            .filter(|&at| {
                (named.iter().map(|&by| uses[by]))
                    .any(|(name, id, _)| name == uses[at].0 && kind(id).in_type_ns())
            })
            .collect();
        for at in hidden.into_iter().rev() {
            self.r.block_uses.remove(at);
        }
    }

    /// What the hidden module of `block` holds is in scope in all of it.
    pub(super) fn enter_block(&mut self, block: &ast::Block) {
        let Some(ast::StmtKind::Item(ast::Item {
            kind: ast::ItemKind::Mod(decl),
            ..
        })) = block.stmts.first().map(|stmt| &stmt.kind)
        else {
            return;
        };
        let name = decl.name.name;
        let Some(module) = self.r.package.child_named(self.ctx.module, name, true) else {
            return;
        };
        self.ctx.module = module;
        let mut items: Vec<(Symbol, DefId)> = (self.r.package.children(module).iter())
            .map(|&id| (self.r.package.def(id).name, id))
            .collect();
        if let Some(imports) = self.r.imports.get(&module) {
            items.extend(imports.value_ns.iter().map(|(&name, &id)| (name, id)));
            items.extend(imports.type_ns.iter().map(|(&name, &id)| (name, id)));
        }
        for (name, id) in items {
            match self.r.package.def(id).kind {
                DefKind::Impl => continue,
                // A value hides an outer local.
                kind if is_value(kind) => {
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(name, Binding::Item(id));
                    }
                }
                _ => {}
            }
            // And an outer block's `use`.
            self.r.block_uses.push((name, id, self.owner));
        }
    }

    pub(super) fn block_value(&mut self, block: &ast::Block) -> HirExpr {
        let block = self.block(block);
        HirExpr {
            id: block.id,
            span: block.span,
            kind: hir::ExprKind::Block(block),
        }
    }

    pub(super) fn stmt(&mut self, stmt: &ast::Stmt, out: &mut Vec<hir::HirStmt>) {
        let kind = match &stmt.kind {
            ast::StmtKind::Let(pat, ty, init) => {
                let init = init.as_ref().map(|init| self.expr(init));
                let ty = ty.as_ref().map(|ty| self.r.ty(&self.ctx, ty));
                let pat = self.pat(pat);
                if self.param_lets > 0 {
                    self.param_lets -= 1;
                    let mut names = Vec::new();
                    collect_bindings(&self.locals, &pat, &mut names);
                    // A name repeated inside the pattern is reported once, above.
                    let mut seen: Vec<Symbol> = Vec::new();
                    for (name, span) in names {
                        if !seen.contains(&name) {
                            seen.push(name);
                            self.check_param_name(name, span);
                        }
                    }
                }
                hir::StmtKind::Let(pat, ty, init)
            }
            ast::StmtKind::Expr(expr) => hir::StmtKind::Expr(self.expr(expr)),
            ast::StmtKind::Item(ast::Item {
                kind: ast::ItemKind::Use(_) | ast::ItemKind::Mod(_),
                ..
            }) => return,
            ast::StmtKind::Item(item) => match self.local_item(item, &stmt.attrs) {
                Some(item) => hir::StmtKind::Item(item),
                None => return,
            },
        };
        out.push(hir::HirStmt {
            id: stmt.id,
            span: stmt.span,
            kind,
            assign_desugar: false,
        });
    }

    pub(super) fn local_item(
        &mut self,
        item: &ast::Item,
        attrs: &[ast::Attr],
    ) -> Option<hir::Item> {
        // Allocated by `block` ahead of the block's statements, when this
        // item's kind is one a block holds directly (not a hoisted module's).
        let id = match self.local_items.get(&item.id) {
            Some(&id) => id,
            None => self.r.alloc_item(self.owner, item, attrs)?,
        };
        let name = self.r.package.def(id).name;
        if let Some(scope) = self.scopes.last_mut() {
            // Lowering a nested item must not overwrite a
            // `let` binding of the same name in the enclosing scope.
            scope.entry(name).or_insert(Binding::Item(id));
        }
        let nested = Ctx {
            owner: id,
            generics: Vec::new(),
            self_ty: None,
            outer: (self.ctx.generics.iter().map(|(name, _)| *name))
                .chain(self.ctx.outer.iter().copied())
                .collect(),
            outer_self: self.ctx.self_ty.is_some() || self.ctx.outer_self,
            ..self.ctx.clone()
        };
        // The item's own lowering (in `lower_known`, via `Lowering::new` on
        // the Resolver) starts from the block items declared around it: put
        // them on the Resolver for that lowering, then take them back. The
        // item itself is among them (this block pre-allocated it), which is
        // what makes recursion resolve.
        // Of a name bound more than once the innermost counts, and a `let`
        // is not one a nested fn may read (rustc refuses the capture). A
        // block that is closed has left `scopes` with its items.
        let mut seeds: FxHashMap<Symbol, Binding> = FxHashMap::default();
        for scope in &self.scopes {
            seeds.extend(scope.iter().map(|(&name, &binding)| (name, binding)));
        }
        let seeds = (seeds.into_iter())
            .filter_map(|(name, binding)| match binding {
                Binding::Item(id) => Some((name, id)),
                Binding::Local(_) => None,
            })
            .collect();
        let saved = std::mem::take(&mut self.r.body_seeds);
        self.r.body_seeds = seeds;
        self.r.lower_known(&nested, item, id);
        self.r.body_seeds = saved;
        let kind = self.r.package.item(id)?.clone();
        Some(hir::Item { def_id: id, kind })
    }

    /// A struct literal's or pattern's path; `Self` is the impl's type.
    pub(super) fn ctor_res(&mut self, path: &ast::Path) -> Res {
        let res = self.r.path_res(&self.ctx, path, true);
        let (Res::SelfTy, Some(imp)) = (res, self.ctx.self_ty) else {
            return res;
        };
        match self.r.package.item(imp) {
            Some(hir::ItemKind::Impl(def)) => match def.self_ty.kind {
                hir::TypeKind::Res(Res::Def(adt), _) => Res::Def(self.r.unaliased(adt)),
                _ => res,
            },
            _ => res,
        }
    }

    pub(super) fn turbofish(
        &mut self,
        path: &ast::Path,
        args: Option<&[ast::Type]>,
    ) -> Option<Vec<HirType>> {
        args.map(|args| {
            args.iter()
                .map(|arg| match &arg.kind {
                    ast::TypeKind::Qualifier(types) => self.qualifier(path, arg, types),
                    ast::TypeKind::QSelf(inner, reference) => {
                        let inner = Box::new(self.r.ty(&self.ctx, inner));
                        let args = reference.args.iter().map(|a| self.trait_arg(a)).collect();
                        HirType {
                            id: arg.id,
                            span: arg.span,
                            kind: hir::TypeKind::QSelf(inner, args),
                        }
                    }
                    _ => self.r.ty(&self.ctx, arg),
                })
                .collect()
        })
    }

    /// A let-chain head; each `let` opens a scope the caller pops
    /// after the body, so the `else` sees none of its bindings.
    pub(super) fn cond_parts(&mut self, parts: &[ast::CondPart]) -> (Vec<hir::CondPart>, usize) {
        let mut scopes = 0;
        let parts = parts
            .iter()
            .map(|part| match part {
                ast::CondPart::Expr(value) => hir::CondPart::Expr(self.expr(value)),
                ast::CondPart::Let(pat, value) => {
                    let value = self.expr(value);
                    self.push_scope();
                    scopes += 1;
                    hir::CondPart::Let(self.pat(pat), value)
                }
            })
            .collect();
        (parts, scopes)
    }

    pub(super) fn expr(&mut self, expr: &ast::Expr) -> HirExpr {
        let kind = match &expr.kind {
            ast::ExprKind::Lit(lit) => hir::ExprKind::Lit(lit.clone()),
            ast::ExprKind::Path(path, turbofish) => {
                let mut res = self.expr_path(path);
                let alias = self.r.via_alias.take();
                let unsure = std::mem::take(&mut self.r.unsure_inherent);
                if unsure && self.r.in_len {
                    self.r.unsure_self(path);
                    res = Res::Err;
                }
                res = self.scoped_fn(path, res);
                let mut args = self.turbofish(path, turbofish.as_deref());
                let own = self.ctx.self_ty.and_then(|id| self.r.impl_adt(id));
                let through_self = path.segments[0].name.as_str() == "Self"
                    && (res == Res::SelfTy || (alias.is_some() && alias == self.ctx.self_ty));
                if let (true, Some(adt)) = (through_self, own) {
                    if res == Res::SelfTy && self.r.package.def(adt).kind == DefKind::Struct {
                        res = Res::Def(adt);
                    }
                    if res != Res::SelfTy {
                        args = Some(vec![self.self_qualifier(expr, path)]);
                    }
                }
                // `Self::S` reads an impl's const through `Self`, as `H::<'a>::S`.
                let args = match (args, res) {
                    (None, Res::Def(id))
                        if self.self_impl_item(path, id, DefKind::AssocConst)
                            || self.self_trait_const(path, id) =>
                    {
                        Some(vec![self.self_qualifier(expr, path)])
                    }
                    // `Self::f::<A>` keeps the impl's own arguments too.
                    (args, Res::Def(id)) if self.self_impl_item(path, id, DefKind::AssocFn) => {
                        let mut through = vec![self.self_qualifier(expr, path)];
                        through.extend(args.into_iter().flatten());
                        Some(through)
                    }
                    (args, _) => args,
                };
                let args = match args {
                    args if through_self => args,
                    args if alias.is_some() => self.alias_qualifier(expr, path, res, alias, args),
                    None => self.trait_const_qualifier(expr, path, res),
                    Some(args) => Some(self.trait_fn_qualifier(expr, path, res, args)),
                };
                let args = self.assoc_candidates(expr, path, res, args);
                hir::ExprKind::Res(res, args)
            }
            ast::ExprKind::Unary(op, inner) => {
                hir::ExprKind::Unary(*op, Box::new(self.expr(inner)))
            }
            ast::ExprKind::Binary(op, left, right) => {
                let left = Box::new(self.expr(left));
                let right = Box::new(self.expr(right));
                hir::ExprKind::Binary(*op, left, right)
            }
            ast::ExprKind::Assign(ast::AssignOp::Assign, left, right) if destructures(left) => {
                return self.destructure(expr, left, right);
            }
            ast::ExprKind::Underscore => {
                self.r.sink.emit(Diagnostic::error(
                    codes::E0010,
                    expr.span,
                    "in expressions, `_` can only be used on the left-hand side of an assignment",
                ));
                hir::ExprKind::Res(Res::Err, None)
            }
            ast::ExprKind::Assign(op, left, right) => {
                let left = Box::new(self.expr(left));
                let right = Box::new(self.expr(right));
                // `U = e` with a unit struct or variant `U` is a pattern.
                if let (ast::AssignOp::Assign, Some(res)) = (op, self.ctor(&left)) {
                    let pat = HirPat {
                        id: self.fresh_id(),
                        span: left.span,
                        kind: hir::PatKind::Res(res),
                    };
                    let stmt = hir::HirStmt {
                        id: self.fresh_id(),
                        span: expr.span,
                        kind: hir::StmtKind::Let(pat, None, Some(*right)),
                        assign_desugar: true,
                    };
                    let block = hir::HirBlock {
                        id: self.fresh_id(),
                        span: expr.span,
                        stmts: vec![stmt],
                        tail: None,
                        continues: false,
                    };
                    hir::ExprKind::Block(block)
                } else {
                    hir::ExprKind::Assign(*op, left, right)
                }
            }
            ast::ExprKind::Call(callee, args) => {
                // The callee's lowering sees the call's parentheses, so
                // a fix naming a unit variant can drop them.
                let saved = self.r.call_paren.take();
                if args.is_empty() {
                    self.r.call_paren =
                        Some(Span::new(expr.span.file, callee.span.hi, expr.span.hi));
                }
                let shadow = self.cfg_shadow_of(callee);
                let callee = Box::new(self.expr(callee));
                self.r.call_paren = saved;
                let saved_shadow = std::mem::replace(&mut self.r.cfg_shadow, shadow);
                let args = args.iter().map(|arg| self.expr(arg)).collect();
                self.r.cfg_shadow = saved_shadow;
                hir::ExprKind::Call(callee, args)
            }
            ast::ExprKind::MethodCall(receiver, name, turbofish, args) => {
                let mut scoped = self.r.not_prelude_in_scope(self.ctx.module, name.name);
                for id in (self.r).traits_near(self.ctx.module, self.ctx.self_ty, name.name) {
                    if !scoped.contains(&id) {
                        scoped.push(id);
                    }
                }
                if !scoped.is_empty() {
                    self.scoped.push((expr.id, scoped));
                }
                let receiver = Box::new(self.expr(receiver));
                let args = args.iter().map(|arg| self.expr(arg)).collect();
                let turbofish = turbofish.as_ref().map(|args| {
                    args.iter()
                        .map(|arg| self.r.ty(&self.ctx, arg))
                        .collect::<Vec<_>>()
                });
                hir::ExprKind::MethodCall(receiver, name.clone(), turbofish, args)
            }
            ast::ExprKind::Field(inner, name) => {
                hir::ExprKind::Field(Box::new(self.expr(inner)), name.clone())
            }
            ast::ExprKind::TupleField(inner, index) => {
                hir::ExprKind::TupleField(Box::new(self.expr(inner)), *index)
            }
            ast::ExprKind::Index(inner, index) => {
                let inner = Box::new(self.expr(inner));
                let index = Box::new(self.expr(index));
                hir::ExprKind::Index(inner, index)
            }
            ast::ExprKind::Try(inner) => hir::ExprKind::Try(Box::new(self.expr(inner))),
            ast::ExprKind::Cast(inner, ty) => {
                let inner = Box::new(self.expr(inner));
                let ty = self.r.ty(&self.ctx, ty);
                hir::ExprKind::Cast(inner, ty)
            }
            ast::ExprKind::Ref(mutability, inner) => {
                hir::ExprKind::Ref(*mutability, Box::new(self.expr(inner)))
            }
            ast::ExprKind::Deref(inner) => hir::ExprKind::Deref(Box::new(self.expr(inner))),
            ast::ExprKind::Tuple(items) => {
                hir::ExprKind::Tuple(items.iter().map(|item| self.expr(item)).collect())
            }
            ast::ExprKind::Array(items) => {
                hir::ExprKind::Array(items.iter().map(|item| self.expr(item)).collect())
            }
            ast::ExprKind::ArrayRepeat(value, count) => {
                let value = Box::new(self.expr(value));
                let outer = std::mem::replace(&mut self.r.in_len, true);
                let count = Box::new(self.expr(count));
                self.r.in_len = outer;
                hir::ExprKind::ArrayRepeat(value, count)
            }
            ast::ExprKind::StructLit(path, turbofish, fields, base) => {
                let mut res = self.ctor_res(path);
                let alias = self.r.via_alias.take();
                let mut args = self.turbofish(path, turbofish.as_deref());
                if alias.is_some() {
                    args = self.alias_qualifier(expr, path, res, alias, args);
                }
                // `Q { .. }` with `type Q = S<i64>` is an `S<i64>`.
                if let Res::Def(id) = res {
                    let target = self.r.unaliased(id);
                    if target != id {
                        args = Some(vec![self.alias_itself(
                            expr,
                            path,
                            id,
                            turbofish.as_deref(),
                        )]);
                        res = Res::Def(target);
                    }
                }
                let fields = fields
                    .iter()
                    .map(|(name, value)| (name.clone(), self.expr(value)))
                    .collect();
                let base = match base.as_deref() {
                    Some(ast::Expr {
                        kind: ast::ExprKind::Underscore,
                        span,
                        ..
                    }) => {
                        let message = "base expression required after `..`";
                        self.r
                            .sink
                            .emit(Diagnostic::error(codes::E0010, *span, message));
                        Some(Box::new(HirExpr {
                            id: self.fresh_id(),
                            span: *span,
                            kind: hir::ExprKind::Res(Res::Err, None),
                        }))
                    }
                    base => base.map(|base| Box::new(self.expr(base))),
                };
                hir::ExprKind::StructLit(res, args, fields, base)
            }
            ast::ExprKind::Block(block) => hir::ExprKind::Block(self.block(block)),
            ast::ExprKind::If(condition, then, otherwise) => {
                let condition = Box::new(self.expr(condition));
                let then = self.block(then);
                let otherwise = otherwise.as_ref().map(|arm| Box::new(self.expr(arm)));
                hir::ExprKind::If(condition, then, otherwise)
            }
            ast::ExprKind::Match(scrutinee, arms) => {
                let scrutinee = Box::new(self.expr(scrutinee));
                let arms = arms
                    .iter()
                    .map(|arm| {
                        self.push_scope();
                        let pat = self.pat(&arm.pat);
                        let guard = arm.guard.as_ref().map(|guard| Box::new(self.expr(guard)));
                        let body = self.block(&arm.body);
                        self.pop_scope();
                        hir::HirArm {
                            pat,
                            guard,
                            body,
                            span: arm.span,
                            diverges: arm.diverges,
                            sugar: arms.iter().any(|arm| !arm.sugar.is_none()),
                        }
                    })
                    .collect();
                hir::ExprKind::Match(scrutinee, arms)
            }
            ast::ExprKind::Loop(label, block) => {
                self.loops.push(label.as_ref().map(|label| label.name));
                let block = self.block(block);
                self.loops.pop();
                hir::ExprKind::Loop(label.clone(), block)
            }
            ast::ExprKind::While(label, condition, block) => {
                self.loops.push(label.as_ref().map(|label| label.name));
                let condition = Box::new(self.expr(condition));
                let block = self.block(block);
                self.loops.pop();
                hir::ExprKind::While(label.clone(), condition, block)
            }
            ast::ExprKind::IfChain(parts, then, otherwise) => {
                let (parts, scopes) = self.cond_parts(parts);
                let then = self.block(then);
                for _ in 0..scopes {
                    self.pop_scope();
                }
                let otherwise = otherwise.as_ref().map(|arm| Box::new(self.expr(arm)));
                hir::ExprKind::IfChain(parts, then, otherwise)
            }
            ast::ExprKind::WhileChain(label, parts, block) => {
                self.loops.push(label.as_ref().map(|label| label.name));
                let (parts, scopes) = self.cond_parts(parts);
                let block = self.block(block);
                for _ in 0..scopes {
                    self.pop_scope();
                }
                self.loops.pop();
                hir::ExprKind::WhileChain(label.clone(), parts, block)
            }
            ast::ExprKind::For(label, pat, iter, block) => {
                self.loops.push(label.as_ref().map(|label| label.name));
                self.push_scope();
                let iter = Box::new(self.expr(iter));
                let pat = self.pat(pat);
                let block = self.block(block);
                self.pop_scope();
                self.loops.pop();
                hir::ExprKind::For(label.clone(), pat, iter, block)
            }
            ast::ExprKind::Closure(is_move, params, ret, block) => {
                self.closure(expr, *is_move, params, ret, block)
            }
            ast::ExprKind::Return(value) => {
                hir::ExprKind::Return(value.as_ref().map(|value| Box::new(self.expr(value))))
            }
            ast::ExprKind::Break(label, value) => {
                self.check_label(label.as_ref(), expr.span, "break");
                let value = value.as_ref().map(|value| Box::new(self.expr(value)));
                hir::ExprKind::Break(label.clone(), value)
            }
            ast::ExprKind::Continue(label) => {
                self.check_label(label.as_ref(), expr.span, "continue");
                hir::ExprKind::Continue(label.clone())
            }
            ast::ExprKind::Unsafe(block) => hir::ExprKind::Unsafe(self.block(block)),
            ast::ExprKind::Range(start, end, inclusive) => {
                let start = start.as_ref().map(|start| Box::new(self.expr(start)));
                let end = end.as_ref().map(|end| Box::new(self.expr(end)));
                hir::ExprKind::Range(start, end, *inclusive)
            }
        };
        HirExpr {
            id: expr.id,
            span: expr.span,
            kind,
        }
    }

    pub(super) fn closure(
        &mut self,
        expr: &ast::Expr,
        is_move: bool,
        params: &[ast::Param],
        ret: &Option<ast::Type>,
        block: &ast::Block,
    ) -> hir::ExprKind {
        let id = self.r.package.alloc(hir::DefData {
            kind: DefKind::Closure,
            name: Symbol::intern(""),
            parent: Some(self.owner),
            vis: Vis::Private,
            span: expr.span,
            attrs: Vec::new(),
        });
        self.push_scope();
        // A closure's parameters are its own; two closures in one body do
        // not share a parameter list.
        let outer_params = std::mem::take(&mut self.params);
        let synthetic = pattern_param_lets(params, block);
        let outer_lets = std::mem::replace(&mut self.param_lets, synthetic.len());
        let mut body_params = Vec::new();
        let mut closure_params = Vec::new();
        for param in params {
            match param {
                ast::Param::Named(named) => {
                    let local = self.bind(named.name.name, named.mutable, named.name.span);
                    if !synthetic.contains(&named.name.name) {
                        self.check_param_name(named.name.name, named.name.span);
                    }
                    let pat = binding_pat(local, named.name.span);
                    let ty = (!matches!(named.ty.kind, ast::TypeKind::Infer))
                        .then(|| self.r.ty(&self.ctx, &named.ty));
                    closure_params.push(hir::ClosureParam {
                        pat: pat.clone(),
                        ty,
                        span: named.span,
                    });
                    body_params.push((local, pat));
                }
                ast::Param::Receiver(self_param) => {
                    let ty = match &self_param.ty {
                        Some(written) => self.r.ty(&self.ctx, written),
                        None => receiver_ty(self_param),
                    };
                    closure_params.push(hir::ClosureParam {
                        pat: HirPat {
                            id: SYNTHETIC,
                            span: self_param.span,
                            kind: hir::PatKind::Wild,
                        },
                        ty: Some(ty),
                        span: self_param.span,
                    });
                }
            }
        }
        let output = ret.as_ref().map(|ty| self.r.ty(&self.ctx, ty));
        let body = self.block(block);
        self.pop_scope();
        self.params = outer_params;
        self.param_lets = outer_lets;
        let value = HirExpr {
            id: body.id,
            span: body.span,
            kind: hir::ExprKind::Block(body),
        };
        // Its locals are numbered in the enclosing body, which holds them.
        self.r.package.set_body(
            id,
            hir::Body {
                params: body_params,
                value,
                locals: Vec::new(),
                scoped: Vec::new(),
            },
        );
        hir::ExprKind::Closure(is_move, closure_params, output, id)
    }

    pub(super) fn fresh_id(&mut self) -> NodeId {
        self.r.synth_id -= 1;
        NodeId(self.r.synth_id)
    }

    /// `L = e` as rustc's `lower_expr_assign`: `{ let P = e; l0 = t0; .. }`,
    /// `P` being `L` with each place leaf `li` replaced by a fresh local `ti`.
    pub(super) fn destructure(
        &mut self,
        expr: &ast::Expr,
        left: &ast::Expr,
        right: &ast::Expr,
    ) -> HirExpr {
        let value = self.expr(right);
        let mut leaves = Vec::new();
        let pat = self.assignee(left, &mut leaves);
        let mut stmts = vec![hir::HirStmt {
            id: self.fresh_id(),
            span: expr.span,
            kind: hir::StmtKind::Let(pat, None, Some(value)),
            assign_desugar: true,
        }];
        for (local, place) in leaves {
            let span = place.span;
            let read = HirExpr {
                id: self.fresh_id(),
                span,
                kind: hir::ExprKind::Res(Res::Local(local), None),
            };
            let assign = HirExpr {
                id: self.fresh_id(),
                span,
                kind: hir::ExprKind::Assign(ast::AssignOp::Assign, Box::new(place), Box::new(read)),
            };
            stmts.push(hir::HirStmt {
                id: self.fresh_id(),
                span,
                kind: hir::StmtKind::Expr(assign),
                assign_desugar: false,
            });
        }
        let block = hir::HirBlock {
            id: self.fresh_id(),
            span: expr.span,
            stmts,
            tail: None,
            continues: false,
        };
        HirExpr {
            id: expr.id,
            span: expr.span,
            kind: hir::ExprKind::Block(block),
        }
    }

    /// The pattern an assignee stands for; its place leaves go to `leaves`.
    pub(super) fn assignee(
        &mut self,
        expr: &ast::Expr,
        leaves: &mut Vec<(LocalId, HirExpr)>,
    ) -> HirPat {
        let kind = match &expr.kind {
            ast::ExprKind::Underscore => hir::PatKind::Wild,
            ast::ExprKind::Tuple(items) => hir::PatKind::Tuple(self.assignees(items, leaves)),
            ast::ExprKind::Array(items) => hir::PatKind::Slice(self.assignees(items, leaves)),
            ast::ExprKind::StructLit(path, _, fields, base) => {
                if let Some(base) = base.as_deref() {
                    if !matches!(base.kind, ast::ExprKind::Underscore) {
                        let message =
                            "functional record updates are not allowed in destructuring assignments";
                        self.r
                            .sink
                            .emit(Diagnostic::error(codes::E0010, base.span, message));
                    }
                }
                let res = match self.ctor_res(path) {
                    Res::Def(id) => Res::Def(self.r.unaliased(id)),
                    res => res,
                };
                let fields = fields
                    .iter()
                    .map(|(name, value)| (name.clone(), self.assignee(value, leaves)))
                    .collect();
                hir::PatKind::Struct(res, fields, base.is_some())
            }
            ast::ExprKind::Call(callee, args) if matches!(callee.kind, ast::ExprKind::Path(..)) => {
                let callee = self.expr(callee);
                if let Some(res) = self.ctor(&callee) {
                    hir::PatKind::TupleStruct(res, self.assignees(args, leaves))
                } else {
                    let args = args.iter().map(|arg| self.expr(arg)).collect();
                    let place = HirExpr {
                        id: expr.id,
                        span: expr.span,
                        kind: hir::ExprKind::Call(Box::new(callee), args),
                    };
                    self.leaf(place, leaves)
                }
            }
            _ => {
                let place = self.expr(expr);
                match self.ctor(&place) {
                    // A unit struct or variant is matched, as rustc does.
                    Some(res) if matches!(expr.kind, ast::ExprKind::Path(..)) => {
                        hir::PatKind::Res(res)
                    }
                    _ => self.leaf(place, leaves),
                }
            }
        };
        HirPat {
            id: self.fresh_id(),
            span: expr.span,
            kind,
        }
    }

    /// Tuple, array or tuple-struct elements, where a bare `..` is the rest.
    pub(super) fn assignees(
        &mut self,
        items: &[ast::Expr],
        leaves: &mut Vec<(LocalId, HirExpr)>,
    ) -> Vec<HirPat> {
        let mut pats = Vec::new();
        for item in items {
            if let ast::ExprKind::Range(None, None, false) = item.kind {
                let id = self.fresh_id();
                pats.push(HirPat {
                    id,
                    span: item.span,
                    kind: hir::PatKind::Rest,
                });
            } else {
                pats.push(self.assignee(item, leaves));
            }
        }
        pats
    }

    /// A fresh unnamed local, assigned to `place` after the `let`.
    pub(super) fn leaf(
        &mut self,
        place: HirExpr,
        leaves: &mut Vec<(LocalId, HirExpr)>,
    ) -> hir::PatKind {
        let local = LocalId(self.locals.len() as u32);
        self.locals.push(hir::LocalData {
            name: None,
            mutable: false,
            span: place.span,
        });
        leaves.push((local, place));
        hir::PatKind::Bind(ByRef::No, Mutability::Not, local, None)
    }

    /// The struct or variant a lowered path names, as a pattern would.
    pub(super) fn ctor(&self, expr: &HirExpr) -> Option<Res> {
        let hir::ExprKind::Res(Res::Def(id), _) = expr.kind else {
            return None;
        };
        matches!(
            self.r.package.def(id).kind,
            DefKind::Struct | DefKind::Variant
        )
        .then_some(Res::Def(id))
    }

    pub(super) fn check_label(&mut self, label: Option<&ast::Label>, span: Span, what: &str) {
        match label {
            Some(label) => {
                if !self.loops.iter().flatten().any(|name| *name == label.name) {
                    let diag = Diagnostic::error(
                        codes::E0410,
                        label.span,
                        format!("`{what}` names the undefined label `'{}`", label.name),
                    );
                    self.r.sink.emit(diag);
                }
            }
            None => {
                if self.loops.is_empty() {
                    let diag =
                        Diagnostic::error(codes::E0411, span, format!("`{what}` outside any loop"));
                    self.r.sink.emit(diag);
                }
            }
        }
    }

    /// `Buf::<16>::new`: the type `Buf<16>` the path goes through.
    pub(super) fn qualifier(
        &mut self,
        path: &ast::Path,
        at: &ast::Type,
        args: &[ast::Type],
    ) -> HirType {
        let head = &path.segments[..path.segments.len().saturating_sub(1)];
        let span = head.first().map_or(path.span, |first| first.span);
        let span = head.last().map_or(span, |last| span.merge(last.span));
        let through = ast::Type {
            id: at.id,
            span,
            kind: ast::TypeKind::Path(ast::Path::new(head.to_vec(), span), args.to_vec()),
        };
        // `Tr::<'a>::m` is `<_ as Tr<'a>>::m`.
        if let [only] = head {
            let found = self
                .r
                .item_in_scope(self.ctx.module, only.name, true)
                .or_else(|| self.r.item_in_scope(self.r.root(), only.name, true));
            if found.is_some_and(|id| self.r.package.def(id).kind == DefKind::Trait) {
                let hole = |kind| HirType {
                    id: at.id,
                    span,
                    kind,
                };
                let args = args.iter().map(|a| self.trait_arg(a)).collect();
                let kind = hir::TypeKind::QSelf(Box::new(hole(hir::TypeKind::Infer)), args);
                return hole(kind);
            }
        }
        let inner = self.r.ty(&self.ctx, &through);
        HirType {
            id: at.id,
            span: at.span,
            kind: hir::TypeKind::Qualifier(Box::new(inner)),
        }
    }

    /// A trait reference's argument: a lifetime keeps its name.
    pub(super) fn trait_arg(&mut self, a: &ast::Type) -> HirType {
        match lifetime_arg(a) {
            Some(name) => HirType {
                id: a.id,
                span: a.span,
                kind: hir::TypeKind::Lifetime(name),
            },
            None => self.r.ty(&self.ctx, a),
        }
    }

    /// `B::f` with `type B = S<i64>` goes through the type `B`.
    pub(super) fn alias_qualifier(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        res: Res,
        alias: Option<DefId>,
        args: Option<Vec<HirType>>,
    ) -> Option<Vec<HirType>> {
        let (alias, def) = (alias?, res.def()?);
        let pkg = &self.r.package;
        // A const of an impl block has no type arguments to fix.
        let inherent = pkg.def(def).kind == DefKind::AssocConst
            && (pkg.def(def).parent).is_some_and(|parent| pkg.def(parent).kind == DefKind::Impl);
        let written = args.as_ref().and_then(|args| args.first());
        if inherent
            || written.is_some_and(|first| matches!(first.kind, hir::TypeKind::Qualifier(_)))
        {
            return args;
        }
        let holes = self.alias_holes(expr, path, alias);
        let at = ast::Type {
            id: expr.id,
            span: path.span,
            kind: ast::TypeKind::Qualifier(Vec::new()),
        };
        let mut through = vec![self.qualifier(path, &at, &holes)];
        through.extend(args.into_iter().flatten());
        Some(through)
    }

    /// The trait of the impl around, which a fn's path has in scope.
    fn trait_around(&self, kind: DefKind) -> Option<DefId> {
        let imp = self.ctx.self_ty.filter(|_| kind == DefKind::AssocFn)?;
        self.r.impl_trait(imp)
    }

    /// `H::f` found by its name in an impl whose trait is not in scope: the `f` of the
    /// one trait in scope that gives `H` one. The trait of the impl around is in scope.
    fn scoped_fn(&mut self, path: &ast::Path, res: Res) -> Res {
        let (Res::Def(id), [prefix @ .., last]) = (res, &path.segments[..]) else {
            return res;
        };
        let (Some(first), Some(end)) = (prefix.first(), prefix.last()) else {
            return res;
        };
        if self.r.package.def(id).kind != DefKind::AssocFn || first.name.as_str() == "Self" {
            return res;
        }
        let module = self.ctx.module;
        let of = (self.r.package.def(id).parent).and_then(|imp| self.r.impl_trait(imp));
        let around = self.trait_around(DefKind::AssocFn);
        if of.is_none_or(|of| around == Some(of) || self.r.trait_in_scope(module, of)) {
            return res;
        }
        let prefix = ast::Path::new(prefix.to_vec(), first.span.merge(end.span));
        let head = match self.quiet_type_res(&prefix) {
            Res::Prim(prim) => ImplHead::Prim(prim),
            Res::Def(ty) => match self.r.alias_head(ty) {
                Some(head) => head,
                None => ImplHead::Def(ty),
            },
            _ => return res,
        };
        let traits = (self.r).assoc_traits(module, around, head, last.name, DefKind::AssocFn);
        // Of two, typeck picks: `assoc_candidates`.
        let [of] = traits[..] else {
            return res;
        };
        let impls = self.r.impls.get(&head).into_iter().flatten();
        let item = (impls.filter(|&&imp| self.r.impl_trait(imp) == Some(of)))
            .find_map(|&imp| self.r.child(imp, last.name))
            .or_else(|| self.r.child(of, last.name));
        item.map_or(res, Res::Def)
    }

    /// `H::S` where a trait in scope gives `H` a const `S` (one too):
    /// those traits go last in the arguments, for typeck to keep the ones
    /// whose impl applies at the path's type.
    pub(super) fn assoc_candidates(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        res: Res,
        args: Option<Vec<HirType>>,
    ) -> Option<Vec<HirType>> {
        let Some(id) = res.def() else { return args };
        let data = self.r.package.def(id);
        let name = data.name;
        let qualified = args.as_ref().and_then(|args| args.first());
        // A fn too.
        let kind = data.kind;
        if !matches!(kind, DefKind::AssocConst | DefKind::AssocFn)
            || path.segments.len() < 2
            || qualified.is_some_and(|first| matches!(first.kind, hir::TypeKind::QSelf(..)))
        {
            return args;
        }
        let n = path.segments.len() - 1;
        let span = path.segments[0].span.merge(path.segments[n - 1].span);
        let prefix = ast::Path::new(path.segments[..n].to_vec(), span);
        let mut alias = None;
        let head = match self.quiet_type_res(&prefix) {
            // `T::S` with `T: A + B`; typeck asks the bounds.
            Res::Def(param) if self.r.package.def(param).kind == DefKind::TypeParam => {
                let traits = self.r.bound_traits(param, name, kind);
                if traits.len() < 2 {
                    return args;
                }
                let written = HirType {
                    id: expr.id,
                    span: prefix.span,
                    kind: hir::TypeKind::Res(Res::Def(param), Vec::new()),
                };
                let mut args = args.unwrap_or_default();
                args.push(HirType {
                    id: expr.id,
                    span: path.span,
                    kind: hir::TypeKind::Candidates(Some(Box::new(written)), traits),
                });
                return Some(args);
            }
            // `T::Out::f` with `type Out: A + B`, the same.
            Res::Def(assoc) if self.r.package.def(assoc).kind == DefKind::AssocType => {
                let base = ast::Path::new(path.segments[..n - 1].to_vec(), span);
                let head = match self.quiet_type_res(&base) {
                    Res::Def(head) => Some(head),
                    Res::SelfTy => self.ctx.self_ty,
                    _ => None,
                };
                let traits = head.map_or_else(Vec::new, |head| {
                    self.r.assoc_type_traits(&self.ctx, head, assoc, name)
                });
                if traits.len() < 2 {
                    return args;
                }
                let at = ast::Type {
                    id: expr.id,
                    span: prefix.span,
                    kind: ast::TypeKind::Path(prefix, Vec::new()),
                };
                let written = self.r.ty(&self.ctx, &at);
                let mut args = args.unwrap_or_default();
                args.push(HirType {
                    id: expr.id,
                    span: path.span,
                    kind: hir::TypeKind::Candidates(Some(Box::new(written)), traits),
                });
                return Some(args);
            }
            Res::Def(ty) => {
                if self.r.package.def(ty).kind == DefKind::TypeAlias {
                    alias = Some(ty);
                }
                let ty = self.r.unaliased(ty);
                match self.r.package.def(ty).kind {
                    DefKind::Struct | DefKind::Enum => ImplHead::Def(ty),
                    // `type C = i64`: as `i64::f`.
                    DefKind::TypeAlias => match self.r.alias_head(ty) {
                        Some(head @ ImplHead::Prim(_)) => head,
                        _ => return args,
                    },
                    _ => return args,
                }
            }
            Res::Prim(prim) => ImplHead::Prim(prim),
            Res::SelfTy => {
                match (self.ctx.self_ty).and_then(|imp| self.r.impl_heads.get(&imp).copied()) {
                    Some(head) => head,
                    // A trait's default body: `Self::S` through its supertraits.
                    None => {
                        return self.self_bound_candidates(
                            expr,
                            path,
                            prefix.span,
                            name,
                            kind,
                            args,
                        );
                    }
                }
            }
            _ => return args,
        };
        // A primitive's own item wins over every trait's (rustc), and is in one impl.
        let own = (self.r.package.def(id).parent).is_some_and(|imp| self.r.inherent(imp));
        if own && matches!(head, ImplHead::Prim(_)) {
            return args;
        }
        // One trait too, for typeck to pick the impl that applies.
        let around = self.trait_around(kind);
        let traits = (self.r).assoc_traits(self.ctx.module, around, head, name, kind);
        // Typeck reads one trait's fn through the resolver's item.
        let fewest = if kind == DefKind::AssocFn { 2 } else { 1 };
        // An inherent const with no trait beside it still goes to
        // typeck, which picks the inherent impl that applies at the type.
        let inherent_here = kind == DefKind::AssocConst
            && (self.r.impls.get(&head).into_iter().flatten()).any(|&imp| {
                self.r.inherent(imp)
                    && self
                        .r
                        .child(imp, name)
                        .is_some_and(|item| self.r.package.def(item).kind == DefKind::AssocConst)
            });
        if traits.len() < fewest && !inherent_here {
            return args;
        }
        // `type X = G<i32>; X::S` is `G<i32>`'s, not any `G`'s: an impl's
        // const keeps no qualifier, so the alias's type goes along.
        let alias = alias.map(|alias| {
            let hir::TypeKind::Qualifier(inner) = self.alias_itself(expr, path, alias, None).kind
            else {
                unreachable!("alias_itself is a qualifier")
            };
            inner
        });
        let mut args = args.unwrap_or_default();
        args.push(HirType {
            id: expr.id,
            span: path.span,
            kind: hir::TypeKind::Candidates(alias, traits),
        });
        Some(args)
    }

    /// `path` in the type namespace again, its diagnostics already reported
    /// by the path it prefixes (`RefCell::new` warned W0006 twice).
    pub(super) fn quiet_type_res(&mut self, path: &ast::Path) -> Res {
        let saved = std::mem::replace(&mut *self.r.sink, ErrorSink::new());
        let res = self.r.path_res(&self.ctx, path, true);
        *self.r.sink = saved;
        res
    }

    /// `Self::S` in a trait's body where it and its supertraits give
    /// more than one const `S` (rustc E0034); typeck asks the bounds.
    /// A fn `Self::f` too.
    pub(super) fn self_bound_candidates(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        span: Span,
        name: Symbol,
        kind: DefKind,
        args: Option<Vec<HirType>>,
    ) -> Option<Vec<HirType>> {
        let Some(trait_) = self.ctx.self_ty else {
            return args;
        };
        if self.r.package.def(trait_).kind != DefKind::Trait {
            return args;
        }
        let mut traits = Vec::new();
        (self.r).traits_through_supers(&mut vec![trait_], name, kind, &mut traits);
        if traits.len() < 2 {
            return args;
        }
        let written = HirType {
            id: expr.id,
            span,
            kind: hir::TypeKind::Res(Res::SelfTy, Vec::new()),
        };
        let mut args = args.unwrap_or_default();
        args.push(HirType {
            id: expr.id,
            span: path.span,
            kind: hir::TypeKind::Candidates(Some(Box::new(written)), traits),
        });
        Some(args)
    }

    /// `Self::C` where `C` is a `kind` of an impl.
    pub(super) fn self_impl_item(&self, path: &ast::Path, id: DefId, kind: DefKind) -> bool {
        let pkg = &self.r.package;
        let data = pkg.def(id);
        path.segments.len() == 2
            && path.segments[0].name.as_str() == "Self"
            && data.kind == kind
            && data
                .parent
                .is_some_and(|p| pkg.def(p).kind == DefKind::Impl)
    }

    /// `Self::C` in an impl's header, where typeck is to find the impl that has the trait's
    /// const `id`.
    fn self_trait_const(&self, path: &ast::Path, id: DefId) -> bool {
        let pkg = &self.r.package;
        let data = pkg.def(id);
        let of = |id: Option<DefId>| id.map(|id| pkg.def(id).kind);
        self.r.in_len
            && path.segments.len() == 2
            && path.segments[0].name.as_str() == "Self"
            && data.kind == DefKind::AssocConst
            && of(data.parent) == Some(DefKind::Trait)
            && of(self.ctx.self_ty) == Some(DefKind::Impl)
    }

    /// `Self` as the type a constructor's path goes through.
    pub(super) fn self_qualifier(&self, expr: &ast::Expr, path: &ast::Path) -> HirType {
        let ty = |kind| HirType {
            id: expr.id,
            span: path.span,
            kind,
        };
        let inner = ty(hir::TypeKind::Res(Res::SelfTy, Vec::new()));
        ty(hir::TypeKind::Qualifier(Box::new(inner)))
    }

    /// The type a struct literal's path names through the alias `alias`.
    pub(super) fn alias_itself(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        alias: DefId,
        args: Option<&[ast::Type]>,
    ) -> HirType {
        let args = match args {
            Some(args) => args.to_vec(),
            None => self.alias_holes(expr, path, alias),
        };
        let args = args.iter().map(|arg| self.r.ty(&self.ctx, arg)).collect();
        let ty = |kind| HirType {
            id: expr.id,
            span: path.span,
            kind,
        };
        let inner = ty(hir::TypeKind::Res(Res::Def(alias), args));
        ty(hir::TypeKind::Qualifier(Box::new(inner)))
    }

    /// A `_` for each type and const parameter of `alias`.
    pub(super) fn alias_holes(
        &self,
        expr: &ast::Expr,
        path: &ast::Path,
        alias: DefId,
    ) -> Vec<ast::Type> {
        let holes = self.r.child_ids(alias, DefKind::TypeParam).len()
            + self.r.child_ids(alias, DefKind::ConstParam).len();
        let hole = ast::Type {
            id: expr.id,
            span: path.span,
            kind: ast::TypeKind::Infer,
        };
        vec![hole; holes]
    }

    /// `T::f::<A>`: [`Self::trait_const_qualifier`]'s `T` before `A`.
    pub(super) fn trait_fn_qualifier(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        res: Res,
        mut args: Vec<HirType>,
    ) -> Vec<HirType> {
        let qualified = args.first().is_some_and(|first| {
            matches!(
                first.kind,
                hir::TypeKind::Qualifier(_) | hir::TypeKind::QSelf(..)
            )
        });
        if !qualified {
            if let Some(mut through) = self.trait_const_qualifier(expr, path, res) {
                through.append(&mut args);
                return through;
            }
        }
        args
    }

    /// `T::N`, `Self::N`: a trait's const keeps the type it is read through;
    /// so does `T::f`, else `Self` came from the expected type.
    pub(super) fn trait_const_qualifier(
        &mut self,
        expr: &ast::Expr,
        path: &ast::Path,
        res: Res,
    ) -> Option<Vec<HirType>> {
        let id = res.def()?;
        let data = self.r.package.def(id);
        let data_kind = data.kind;
        let trait_ = data.parent?;
        let [.., head, _] = path.segments.as_slice() else {
            return None;
        };
        let pkg = &self.r.package;
        if !matches!(data.kind, DefKind::AssocConst | DefKind::AssocFn)
            || pkg.def(trait_).kind != DefKind::Trait
            || head.name == pkg.def(trait_).name
        {
            return None;
        }
        // The trait under another name (`use m::Tag as Tg`; `Tg::N`).
        let by_head = head.name.as_str() != "Self"
            && !self.ctx.generics.iter().any(|(name, _)| *name == head.name);
        if by_head {
            let n = path.segments.len() - 1;
            let span = path.segments[0].span.merge(path.segments[n - 1].span);
            let prefix = ast::Path::new(path.segments[..n].to_vec(), span);
            // Nor a fn through a trait that has it as a supertrait.
            let through = self.r.path_res(&self.ctx, &prefix, true).def();
            if through.is_some_and(|id| {
                id == trait_
                    || data_kind == DefKind::AssocFn
                        && self.r.package.def(id).kind == DefKind::Trait
            }) {
                return None;
            }
        }
        let at = ast::Type {
            id: expr.id,
            span: path.span,
            kind: ast::TypeKind::Qualifier(Vec::new()),
        };
        // `V::f` leaves `V`'s arguments to inference.
        let mut holes = Vec::new();
        if data_kind == DefKind::AssocFn && by_head {
            let n = path.segments.len() - 1;
            let span = path.segments[0].span.merge(path.segments[n - 1].span);
            let prefix = ast::Path::new(path.segments[..n].to_vec(), span);
            if let Some(id) = self.r.path_res(&self.ctx, &prefix, true).def() {
                if matches!(self.r.package.def(id).kind, DefKind::Struct | DefKind::Enum) {
                    let params = self.r.child_ids(id, DefKind::TypeParam).len()
                        + self.r.child_ids(id, DefKind::ConstParam).len();
                    holes.resize_with(params, || ast::Type {
                        id: expr.id,
                        span,
                        kind: ast::TypeKind::Infer,
                    });
                }
            }
        }
        Some(vec![self.qualifier(path, &at, &holes)])
    }

    pub(super) fn expr_path(&mut self, path: &ast::Path) -> Res {
        if let Some(ident) = path.segments.first().cloned() {
            if path.segments.len() == 1 {
                if ident.name.as_str() == "self" {
                    if self.receiver {
                        return Res::SelfValue;
                    }
                    return self.r.unknown(&self.ctx, ident, false);
                }
                match self.lookup(ident.name) {
                    Some(Binding::Local(local)) => return Res::Local(local),
                    Some(Binding::Item(id)) => {
                        let module = self.ctx.module;
                        self.r.check_ambiguous(module, &ident, false, id);
                        return Res::Def(id);
                    }
                    None => {}
                }
                let name = ident.name;
                let root = self.r.root();
                if self.r.item_in_scope(self.ctx.module, name, false).is_none()
                    && self.r.item_in_scope(root, name, false).is_none()
                {
                    // Unresolved: let the error suggest a local too.
                    self.r.near_locals = (self.scopes.iter().flat_map(|scope| scope.iter()))
                        .filter(|(_, binding)| matches!(binding, Binding::Local(_)))
                        .map(|(name, _)| *name)
                        .collect();
                    let res = self.r.path_res(&self.ctx, path, false);
                    self.r.near_locals.clear();
                    return res;
                }
            }
        }
        self.r.path_res(&self.ctx, path, false)
    }

    pub(super) fn pat(&mut self, pat: &ast::Pattern) -> HirPat {
        let lowered = self.pat_in(pat);
        self.check_bound_twice(&lowered);
        lowered
    }

    /// One pattern binds a name at most once (`let (a, a)`, `x @ Some(x)`).
    /// A `|` alternative binds it once for the whole pattern, so only its first
    /// alternative's names count; a bare name that names a `const` is a path,
    /// not a binding, and the HIR says which it was.
    /// Each later alternative is checked too, in place of the first.
    pub(super) fn check_bound_twice(&mut self, pat: &HirPat) {
        let mut ors = Vec::new();
        collect_ors(pat, &mut ors);
        let mut choices = vec![None];
        for &or in &ors {
            if let hir::PatKind::Or(items) = &or.kind {
                choices.extend((1..items.len()).map(|alt| Some((std::ptr::from_ref(or), alt))));
            }
        }
        let mut reported: Vec<Span> = Vec::new();
        for choice in choices {
            let mut names: Vec<(Symbol, Span)> = Vec::new();
            collect_bindings_in(&self.locals, pat, choice, &mut names);
            let mut seen: FxHashSet<Symbol> = FxHashSet::default();
            for (name, span) in names {
                if !seen.insert(name) && !reported.contains(&span) {
                    reported.push(span);
                    let diag = Diagnostic::error(
                        codes::E0404,
                        span,
                        format!("`{name}` is bound twice in this pattern"),
                    );
                    self.r.sink.emit(diag);
                }
            }
        }
    }

    pub(super) fn pat_in(&mut self, pat: &ast::Pattern) -> HirPat {
        let kind = match &pat.kind {
            ast::PatKind::Wild => hir::PatKind::Wild,
            ast::PatKind::Lit(lit) => hir::PatKind::Lit(lit.clone()),
            ast::PatKind::Range(lo, hi, inclusive) => hir::PatKind::Range(
                Box::new(self.pat_in(lo)),
                Box::new(self.pat_in(hi)),
                *inclusive,
            ),
            ast::PatKind::Bind(by_ref, mutability, ident, sub) => {
                let local = self.bind(ident.name, mutability.is_mut(), ident.span);
                let sub = sub.as_ref().map(|sub| Box::new(self.pat_in(sub)));
                hir::PatKind::Bind(*by_ref, *mutability, local, sub)
            }
            ast::PatKind::Path(path) => self.pat_path(path),
            ast::PatKind::TupleStruct(path, items) => {
                let res = self.ctor_res(path);
                let items = items.iter().map(|item| self.pat_in(item)).collect();
                hir::PatKind::TupleStruct(res, items)
            }
            ast::PatKind::Struct(path, fields, rest) => {
                let res = match self.ctor_res(path) {
                    Res::Def(id) => Res::Def(self.r.unaliased(id)),
                    res => res,
                };
                let fields = fields
                    .iter()
                    .map(|(name, value)| (name.clone(), self.pat_in(value)))
                    .collect();
                hir::PatKind::Struct(res, fields, *rest)
            }
            ast::PatKind::Tuple(items) => {
                hir::PatKind::Tuple(items.iter().map(|item| self.pat_in(item)).collect())
            }
            ast::PatKind::Slice(items) => {
                hir::PatKind::Slice(items.iter().map(|item| self.pat_in(item)).collect())
            }
            ast::PatKind::Rest => hir::PatKind::Rest,
            ast::PatKind::Ref(mutability, inner) => {
                hir::PatKind::Ref(*mutability, Box::new(self.pat_in(inner)))
            }
            ast::PatKind::Or(items) => {
                hir::PatKind::Or(items.iter().map(|item| self.pat_in(item)).collect())
            }
        };
        HirPat {
            id: pat.id,
            span: pat.span,
            kind,
        }
    }

    /// A path pattern: a lowercase name that names nothing binds a new local.
    pub(super) fn pat_path(&mut self, path: &ast::Path) -> hir::PatKind {
        if path.segments.len() == 1 {
            let ident = path.segments[0].clone();
            let name = ident.name;
            let lower = name
                .as_str()
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_lowercase());
            if lower
                && self.lookup(name).is_none()
                && self.r.item_in_scope(self.ctx.module, name, false).is_none()
            {
                let local = self.bind(name, false, ident.span);
                return hir::PatKind::Bind(ByRef::No, Mutability::Not, local, None);
            }
        }
        // A constant lives in the value namespace.
        if path.segments.len() == 1 {
            let name = path.segments[0].name;
            if let Some(id) = self.block_const(name) {
                return hir::PatKind::Res(Res::Def(id));
            }
            let ctx = &self.ctx;
            let in_types = self.r.item_in_scope(ctx.module, name, true).is_some()
                || self.r.item_in_scope(self.r.root(), name, true).is_some();
            if !in_types && self.r.item_in_scope(ctx.module, name, false).is_some() {
                return hir::PatKind::Res(self.r.path_res(&self.ctx, path, false));
            }
        }
        let outer = std::mem::replace(&mut self.r.in_pat, true);
        let res = self.r.path_res(&self.ctx, path, true);
        self.r.in_pat = outer;
        if std::mem::take(&mut self.r.unsure_inherent) {
            self.r.unsure_self(path);
            return hir::PatKind::Res(Res::Err);
        }
        let res = self.ambiguous_pat_const(path, res);
        let res = self.param_pat_const(path, res);
        hir::PatKind::Res(res)
    }

    /// The constant of a block that `name` is in a pattern. A `use` further in
    /// may have named a variant, a struct or another constant so.
    fn block_const(&self, name: Symbol) -> Option<DefId> {
        let Some(Binding::Item(id)) = self.lookup(name) else {
            return None;
        };
        if self.r.package.def(id).kind != DefKind::Const {
            return None;
        }
        let uses = &self.r.block_uses;
        let own = self.r.block_consts.iter().rfind(|(own, ..)| *own == id);
        let from = match own {
            Some(&(_, from, _)) => from,
            None => {
                uses.iter()
                    .rposition(|&(bound, to, _)| (bound, to) == (name, id))?
                    + 1
            }
        };
        let hidden = uses[from..].iter().any(|&(bound, other, _)| {
            let kind = self.r.package.def(other).kind;
            bound == name && matches!(kind, DefKind::Variant | DefKind::Struct | DefKind::Const)
        });
        (!hidden).then_some(id)
    }

    /// `T::K`, or `Self::K` in a trait, as a pattern: no one value (rustc E0158).
    pub(super) fn param_pat_const(&mut self, path: &ast::Path, res: Res) -> Res {
        let [head, .., last] = path.segments.as_slice() else {
            return res;
        };
        let pkg = &self.r.package;
        let of = |id: DefId| pkg.def(id).kind;
        let in_trait = res.def().is_some_and(|id| {
            of(id) == DefKind::AssocConst
                && (pkg.def(id).parent).is_some_and(|parent| of(parent) == DefKind::Trait)
        });
        let open = self.ctx.generics.iter().any(|(name, _)| *name == head.name)
            || head.name.as_str() == "Self"
                && (self.ctx.self_ty).is_some_and(|id| of(id) == DefKind::Trait);
        if !(in_trait && open) {
            return res;
        }
        let message = format!(
            "the value of `{}::{}` depends on a type parameter, so it is not a pattern; compare with `==` in a guard",
            head.name, last.name
        );
        (self.r.sink).emit(Diagnostic::error(codes::E0710, path.span, message));
        Res::Err
    }

    /// `H::S` as a pattern where two traits in scope give `H` a const
    /// `S` (rustc E0034). A pattern carries no type for typeck to ask, so this
    /// counts only what certainly applies: a non-generic `H`'s own impls
    /// without generics or `where`; a blanket impl is not counted.
    /// With exactly one certain trait, the pattern reads *its* const:
    /// the resolver's first impl may be an out-of-scope trait's.
    pub(super) fn ambiguous_pat_const(&mut self, path: &ast::Path, res: Res) -> Res {
        let Some(id) = res.def() else { return res };
        let data = self.r.package.def(id);
        if data.kind != DefKind::AssocConst || path.segments.len() < 2 {
            return res;
        }
        // An inherent const wins in a pattern too, as in an expression.
        let parent_trait = data.parent.and_then(|imp| match self.r.package.item(imp) {
            Some(hir::ItemKind::Impl(decl)) => decl.trait_ref.as_ref().map(|r| r.trait_),
            _ => None,
        });
        let inherent = data.parent.is_some_and(|imp| {
            matches!(self.r.package.item(imp), Some(hir::ItemKind::Impl(decl))
                if decl.trait_ref.is_none())
        });
        if inherent {
            return res;
        }
        let name = data.name;
        let n = path.segments.len() - 1;
        let span = path.segments[0].span.merge(path.segments[n - 1].span);
        let prefix = ast::Path::new(path.segments[..n].to_vec(), span);
        let head = match self.quiet_type_res(&prefix) {
            Res::Def(ty) => ImplHead::Def(self.r.unaliased(ty)),
            Res::Prim(prim) => ImplHead::Prim(prim),
            Res::SelfTy => {
                match (self.ctx.self_ty).and_then(|imp| self.r.impl_heads.get(&imp).copied()) {
                    Some(head) => head,
                    None => return res,
                }
            }
            _ => return res,
        };
        let generic = |id: DefId| match self.r.package.item(id) {
            Some(hir::ItemKind::Struct(def)) => !def.generics.params.is_empty(),
            Some(hir::ItemKind::Enum(def)) => !def.generics.params.is_empty(),
            _ => true,
        };
        if matches!(head, ImplHead::Def(ty) if generic(ty)) {
            return res;
        }
        let traits = (self.r).assoc_traits(self.ctx.module, None, head, name, DefKind::AssocConst);
        let certain_impl = |trait_: DefId| {
            (self.r.impls.get(&head).into_iter().flatten())
                .copied()
                .find(|&imp| {
                    matches!(self.r.package.item(imp), Some(hir::ItemKind::Impl(decl))
                    if decl.trait_ref.as_ref().is_some_and(|r| r.trait_ == trait_)
                        && decl.generics.params.is_empty()
                        && decl.where_.is_empty())
                        && self.r.child(imp, name).is_some_and(|item| {
                            self.r.package.def(item).kind == DefKind::AssocConst
                        })
                })
        };
        let certain: Vec<DefId> = traits
            .into_iter()
            .filter(|&t| certain_impl(t).is_some())
            .collect();
        if certain.len() >= 2 {
            let names: Vec<String> = (certain.iter())
                .map(|&trait_| format!("`{}`", self.r.package.def(trait_).name))
                .collect();
            let message = format!(
                "`{name}` is ambiguous: {} each give this type one; write `<Type as Trait>::{name}` to pick one",
                names.join(" and ")
            );
            self.r
                .sink
                .emit(Diagnostic::error(codes::E0724, path.span, message));
            return res;
        }
        if let [trait_] = certain[..] {
            if parent_trait != Some(trait_) {
                if let Some(item) = certain_impl(trait_).and_then(|imp| self.r.child(imp, name)) {
                    return Res::Def(item);
                }
            }
        }
        res
    }
}

/// Whether such an item in a block, or a `use` of it, hides an outer local.
pub(super) fn is_value(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::Const | DefKind::Static | DefKind::Fn | DefKind::ExternFn | DefKind::ExternStatic
    )
}
