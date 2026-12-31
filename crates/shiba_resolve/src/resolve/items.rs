//! Lowering items to HIR.

use super::{
    ast, binding_pat, codes, discr_type, first_of_module, hir, is_relative, param_names,
    receiver_ty, returns_opaque_assoc, type_outlives, unit_ty, Ctx, Cursor, DefId, DefKind,
    Diagnostic, HirExpr, ImplHead, Lowering, ModulePath, NameSelf, Old, Res, Resolved, Resolver,
    Span, Symbol, Vis, SYNTHETIC,
};

impl Resolver<'_> {
    // ---- item lowering ----------------------------------------------------

    /// Lower every file's signatures; per file, the definitions given an
    /// item, whether that reported anything, and whether they were lowered.
    /// With `again`, an unedited file whose signatures reported nothing
    /// last time takes its items from the old package instead.
    pub(super) fn lower_files(
        &mut self,
        files: &[(ModulePath, ast::File)],
        mut again: Option<(&mut Old<'_>, &Resolved, &[bool])>,
        order: &[usize],
    ) -> Vec<(Vec<DefId>, bool, bool)> {
        let first = first_of_module(files);
        let mut out: Vec<(Vec<DefId>, bool, bool)> = vec![(Vec::new(), false, false); files.len()];
        for &index in order {
            let (path, file) = &files[index];
            let reported = self.sink.len();
            let taken = match &mut again {
                Some((old, before, edited)) if first[index] && !edited[index] => {
                    let prev = &before.files[index];
                    let take = !prev.items_reported;
                    for &id in prev.items.iter().filter(|_| take) {
                        if let Some(item) = old.take_item(id, index) {
                            self.set_item(id, item);
                        }
                    }
                    take
                }
                _ => false,
            };
            if first[index] && !taken {
                self.lower_file(path, file);
            }
            let items = std::mem::take(&mut self.sig_items);
            out[index] = (items, self.sink.len() > reported, first[index] && !taken);
        }
        out
    }

    /// File every impl under its self type before any signature is
    /// lowered, so `[T; W::K]` in a struct written above `impl W` resolves.
    ///
    /// Only a trait-less impl whose self type is a path is taken here;
    /// `quiet_head` reports nothing. Everything else is left to `set_item`,
    /// which finds the head already filed. With what each type alias
    /// starts with, so `[T; Alias::K]` resolves too.
    pub(super) fn file_impl_heads_early(
        &mut self,
        files: &[(ModulePath, ast::File)],
        order: &[usize],
    ) {
        let first = first_of_module(files);
        for &index in order {
            if !first[index] {
                continue;
            }
            let (path, file) = &files[index];
            let Some(&module) = self.modules.get(path) else {
                continue;
            };
            self.file_impl_heads_in(module, &file.items);
        }
        self.file_alias_impls();
    }

    /// What `ty` starts with, reporting nothing.
    pub(super) fn quiet_head(&self, module: DefId, ty: &ast::Type) -> Option<ImplHead> {
        match &ty.kind {
            ast::TypeKind::Path(path, _) => self.quiet_path(module, path),
            _ => None,
        }
    }

    fn quiet_path(&self, module: DefId, path: &ast::Path) -> Option<ImplHead> {
        let names: Vec<Symbol> = path.segments.iter().map(|segment| segment.name).collect();
        let first = *names.first()?;
        if names.len() == 1 {
            if let Some(prim) = hir::PrimTy::from_name(first.as_str()) {
                return Some(ImplHead::Prim(prim));
            }
        }
        let (used, start) = if first.as_str() == "pkg" {
            (1, self.pkg_root(module))
        } else if is_relative(first) {
            self.relative_head(module, &names)?
        } else {
            (1, self.path_head(module, first)?)
        };
        let found = (names[used..].iter()).try_fold(start, |at, &name| self.child(at, name))?;
        Some(ImplHead::Def(found))
    }

    pub(super) fn file_impl_heads_in(&mut self, module: DefId, items: &[ast::Item]) {
        let mut cursor = Cursor {
            ids: self.package.children(module).to_vec(),
            pos: 0,
        };
        for item in items {
            match &item.kind {
                ast::ItemKind::Use(_) | ast::ItemKind::Import(_) => {}
                ast::ItemKind::Extern(block) => self.file_impl_heads_in(module, &block.items),
                ast::ItemKind::Mod(decl) => {
                    let found = self.package.children(module).iter().copied().find(|&id| {
                        let data = self.package.def(id);
                        data.kind == DefKind::Mod && data.span == decl.name.span
                    });
                    if let Some(inner) = found {
                        self.file_impl_heads_in(inner, &decl.items);
                    }
                }
                ast::ItemKind::Impl(decl) => {
                    let Some(id) = self.next_item(&mut cursor) else {
                        continue;
                    };
                    if decl.trait_.is_some() {
                        self.trait_impls.push(id);
                        continue;
                    }
                    if let Some(head) = self.quiet_head(module, &decl.self_ty) {
                        self.file_impl_head(id, Some(head));
                    }
                }
                ast::ItemKind::TypeAlias(alias) => {
                    let Some(id) = self.next_item(&mut cursor) else {
                        continue;
                    };
                    let own = alias.generics.params.iter().any(|param| {
                        matches!((param, alias.ty.as_ref().map(|ty| &ty.kind)),
                            (ast::GenericParam::Type(param), Some(ast::TypeKind::Path(path, _)))
                                if path.segments.first().is_some_and(|first| first.name == param.name))
                    });
                    let head = (alias.ty.as_ref().filter(|_| !own))
                        .and_then(|ty| self.quiet_head(module, ty));
                    if let Some(head) = head {
                        self.alias_heads.insert(id, head);
                    }
                }
                ast::ItemKind::Trait(decl) => {
                    if let Some(id) = self.next_item(&mut cursor) {
                        self.file_supertraits(module, id, decl);
                        self.file_consts(id);
                    }
                }
                ast::ItemKind::Struct(ast::StructDecl { generics, .. })
                | ast::ItemKind::Enum(ast::EnumDecl { generics, .. }) => {
                    let id = self.next_item(&mut cursor);
                    let mut params = generics.params.iter();
                    let plain = params.all(|one| matches!(one, ast::GenericParam::Lifetime(_)));
                    self.plain_adts.extend(id.filter(|_| plain));
                }
                _ => {
                    self.next_item(&mut cursor);
                }
            }
        }
    }

    /// Add a block's trait to those that `const_traits` has.
    fn file_consts(&mut self, trait_: DefId) {
        if let Some(known) = self.const_traits.get_mut() {
            for &item in self.package.children(trait_) {
                let data = self.package.def(item);
                if data.kind == DefKind::AssocConst {
                    let of = known.entry(data.name).or_default();
                    if !of.contains(&trait_) {
                        of.push(trait_);
                    }
                }
            }
        }
    }

    /// Record a trait's supertraits, for the impls lowered before it.
    fn file_supertraits(&mut self, module: DefId, id: DefId, decl: &ast::TraitDecl) {
        let of_self = (decl.where_.iter()).filter(|bound| bound.self_ty && bound.proj.is_none());
        let supers: Vec<DefId> = (decl.supertraits.iter())
            .chain(of_self.flat_map(|bound| &bound.traits))
            .filter_map(|of| match self.quiet_path(module, &of.path)? {
                ImplHead::Def(def) => Some(def),
                ImplHead::Prim(_) => None,
            })
            .collect();
        if !supers.is_empty() {
            self.supertraits.insert(id, supers);
        }
    }

    pub(super) fn lower_file(&mut self, path: &ModulePath, file: &ast::File) {
        let Some(&module) = self.modules.get(path) else {
            return;
        };
        self.synth_id = SYNTHETIC.0;
        self.home = self.package_of(module);
        let mut cursor = Cursor {
            ids: self.package.children(module).to_vec(),
            pos: 0,
        };
        let ctx = Ctx::new(module);
        let first = file
            .items
            .iter()
            .find(|item| matches!(item.kind, ast::ItemKind::Use(_)))
            .or(file.items.first());
        self.use_at = first.map(|item| Span::new(item.span.file, item.span.lo, item.span.lo));
        for item in &file.items {
            self.lower_item(&ctx, item, &mut cursor);
        }
    }

    /// Lower `mod name { … }`, the module `parent` holds under that name.
    pub(super) fn lower_inline(&mut self, parent: DefId, decl: &ast::ModDecl) {
        let found = self.package.children(parent).iter().copied().find(|&id| {
            let data = self.package.def(id);
            data.kind == DefKind::Mod && data.span == decl.name.span
        });
        let Some(module) = found else {
            return;
        };
        let mut cursor = Cursor {
            ids: self.package.children(module).to_vec(),
            pos: 0,
        };
        let ctx = Ctx::new(module);
        let first = (decl.items.iter())
            .find(|item| matches!(item.kind, ast::ItemKind::Use(_)))
            .or(decl.items.first());
        let outer = self.use_at;
        if !self.package.def(module).is_block() {
            self.use_at = first.map(|item| Span::new(item.span.file, item.span.lo, item.span.lo));
        }
        for item in &decl.items {
            self.lower_item(&ctx, item, &mut cursor);
        }
        self.use_at = outer;
    }

    pub(super) fn next_item(&self, cursor: &mut Cursor) -> Option<DefId> {
        while let Some(&id) = cursor.ids.get(cursor.pos) {
            cursor.pos += 1;
            let data = self.package.def(id);
            let hidden = data.kind == DefKind::AssocType
                && shiba_hir::opaque_assoc_method(data.name).is_some();
            if !hidden
                && !matches!(
                    data.kind,
                    DefKind::Mod | DefKind::TypeParam | DefKind::ConstParam | DefKind::Field
                )
            {
                return Some(id);
            }
        }
        None
    }

    pub(super) fn lower_item(&mut self, ctx: &Ctx, item: &ast::Item, cursor: &mut Cursor) {
        match &item.kind {
            ast::ItemKind::Use(_) | ast::ItemKind::Import(_) => {}
            ast::ItemKind::Extern(block) => {
                for member in &block.items {
                    self.lower_item(ctx, member, cursor);
                }
            }
            ast::ItemKind::Mod(decl) => self.lower_inline(ctx.module, decl),
            _ => {
                if let Some(id) = self.next_item(cursor) {
                    self.lower_known(ctx, item, id);
                }
            }
        }
    }

    /// Lower the bodies of one item, held back by the first pass so that every
    /// impl block is known before an associated path is resolved.
    pub(super) fn lower_body(&mut self, ctx: &Ctx, item: &ast::Item, id: DefId) {
        match &item.kind {
            ast::ItemKind::Fn(decl) => {
                if self.package.item(id).is_none() {
                    self.owns(id);
                    self.lower_fn(ctx, item.span, id, decl);
                }
                let receiver = decl
                    .params
                    .iter()
                    .any(|param| matches!(param, ast::Param::Receiver(_)));
                let inner = self.member_ctx(ctx, id, &decl.generics, None);
                if let Some(block) = &decl.body {
                    self.lower_fn_body(&inner, id, decl, block, receiver);
                } else {
                    self.check_sig_params(decl);
                }
            }
            ast::ItemKind::Impl(decl) => {
                if self.package.item(id).is_none() {
                    self.owns(id);
                    self.lower_impl(ctx, id, decl);
                }
                let inner = self.member_ctx(ctx, id, &decl.generics, Some(id));
                self.lower_members(&inner, id, &decl.members);
            }
            ast::ItemKind::Trait(decl) => {
                if self.package.item(id).is_none() {
                    self.owns(id);
                    self.lower_trait(ctx, id, decl);
                }
                let inner = self.member_ctx(ctx, id, &decl.generics, Some(id));
                self.lower_members(&inner, id, &decl.members);
            }
            ast::ItemKind::Const(decl) => {
                if self.package.item(id).is_none() {
                    self.owns(id);
                    self.lower_const(ctx, id, decl);
                }
                self.lower_stored_init(ctx, id, &decl.value);
            }
            ast::ItemKind::Static(decl) => {
                if self.package.item(id).is_none() {
                    self.owns(id);
                    self.lower_static(ctx, id, decl);
                }
                self.lower_stored_init(ctx, id, &decl.value);
            }
            ast::ItemKind::Extern(block) => self.lower_members(ctx, id, &block.items),
            ast::ItemKind::Enum(decl) => self.lower_discrs(ctx, id, decl),
            _ => {}
        }
    }

    /// Each `= expr` is a constant of its own; the enum's parameters
    /// are not in scope.
    pub(super) fn lower_discrs(&mut self, ctx: &Ctx, id: DefId, decl: &ast::EnumDecl) {
        let variants = self.child_ids(id, DefKind::Variant);
        for (variant, &def_id) in decl.variants.iter().zip(&variants) {
            let discr = self.child_ids(def_id, DefKind::Const).first().copied();
            let (Some(discr), Some(value)) = (discr, &variant.discr) else {
                continue;
            };
            let mut value = value.clone();
            // rustc: no `Self` of a generic enum here.
            if decl.generics.params.is_empty() {
                ast::visit::MutVisitor::walk_expr(&mut NameSelf(decl.name.name), &mut value);
            }
            self.lower_stored_init(ctx, discr, &Some(value));
        }
    }

    pub(super) fn lower_stored_init(&mut self, ctx: &Ctx, id: DefId, value: &Option<ast::Expr>) {
        let Some(value) = value else { return };
        self.owns(id);
        let inner = Ctx {
            owner: id,
            ..ctx.clone()
        };
        let lowered = self.lower_init(&inner, id, value);
        self.set_init(id, lowered);
    }

    /// Lower the items of an impl block, a trait or an `extern` block.
    pub(super) fn lower_members(&mut self, ctx: &Ctx, parent: DefId, members: &[ast::Item]) {
        let mut cursor = Cursor {
            ids: self.package.children(parent).to_vec(),
            pos: 0,
        };
        for member in members {
            self.lower_item(ctx, member, &mut cursor);
        }
    }

    /// The context an item's own parameters are resolved in: its parameters in
    /// front of the ones it inherits.
    pub(super) fn member_ctx(
        &self,
        ctx: &Ctx,
        id: DefId,
        generics: &ast::Generics,
        self_ty: Option<DefId>,
    ) -> Ctx {
        let mut in_scope = param_names(&self.lower_generics(id, generics));
        in_scope.extend(ctx.generics.iter().copied());
        Ctx {
            owner: id,
            generics: in_scope,
            self_ty: self_ty.or(ctx.self_ty),
            ..ctx.clone()
        }
    }

    pub(super) fn lower_known(&mut self, ctx: &Ctx, item: &ast::Item, id: DefId) {
        if self.bodies {
            return self.lower_body(ctx, item, id);
        }
        match &item.kind {
            ast::ItemKind::Fn(decl) => self.lower_fn(ctx, item.span, id, decl),
            ast::ItemKind::Struct(decl) => self.lower_struct(ctx, id, decl),
            ast::ItemKind::Enum(decl) => self.lower_enum(ctx, id, decl),
            ast::ItemKind::Trait(decl) => self.lower_trait(ctx, id, decl),
            ast::ItemKind::Impl(decl) => self.lower_impl(ctx, id, decl),
            ast::ItemKind::Const(decl) => self.lower_const(ctx, id, decl),
            ast::ItemKind::Static(decl) => self.lower_static(ctx, id, decl),
            ast::ItemKind::TypeAlias(alias) => self.lower_alias(ctx, id, alias),
            ast::ItemKind::Use(_)
            | ast::ItemKind::Import(_)
            | ast::ItemKind::Extern(_)
            | ast::ItemKind::Mod(_) => {}
        }
    }

    pub(super) fn lower_fn(&mut self, ctx: &Ctx, span: Span, id: DefId, decl: &ast::FnDecl) {
        let mut generics = self.lower_generics(id, &decl.generics);
        let inner = self.member_ctx(ctx, id, &decl.generics, None);
        let where_ = self.lower_where(&inner, &decl.where_);
        type_outlives(&mut generics, &where_);
        self.pending_bounds.clone_from(&where_);
        // The anonymous parameters `collect` added after the declared ones.
        let anonymous: Vec<DefId> = self
            .child_ids(id, DefKind::TypeParam)
            .into_iter()
            .filter(|def| !generics.params.iter().any(|param| param.def_id == *def))
            .collect();
        for &def_id in &anonymous {
            let data = self.package.def(def_id);
            generics.params.push(hir::GenericParam {
                def_id,
                name: data.name,
                span: data.span,
                is_const: false,
                const_ty: None,
                default: None,
            });
        }
        self.impl_params = anonymous.into_iter().rev().collect();
        let mut inputs = Vec::new();
        for param in &decl.params {
            match param {
                ast::Param::Receiver(self_param) => {
                    inputs.push(match &self_param.ty {
                        Some(ty) => self.ty(&inner, ty),
                        None => receiver_ty(self_param),
                    });
                }
                ast::Param::Named(named) => inputs.push(self.ty(&inner, &named.ty)),
            }
        }
        self.impl_params.clear();
        let impl_bounds = std::mem::take(&mut self.impl_bounds);
        let output = match &decl.ret {
            Some(ty) => match self.opaque_assoc(id, decl) {
                // `-> impl B` in a trait is `-> Self::{hidden}` with `type {hidden}: B`.
                Some(hidden) => {
                    let ast::TypeKind::Impl(refs) = &ty.kind else {
                        unreachable!("an opaque associated type comes from `impl`")
                    };
                    let bounds = refs
                        .iter()
                        .filter_map(|reference| self.trait_ref(&inner, reference))
                        .collect();
                    self.set_item(
                        hidden,
                        hir::ItemKind::TypeAlias(hir::TypeAlias {
                            generics: hir::Generics::empty(ty.span),
                            bounds,
                            unsized_: false,
                            ty: None,
                        }),
                    );
                    hir::HirType {
                        id: ty.id,
                        span: ty.span,
                        kind: hir::TypeKind::Res(Res::Def(hidden), Vec::new()),
                    }
                }
                None => self.ty(&inner, ty),
            },
            None => unit_ty(span),
        };
        self.pending_bounds.clear();
        let mut where_ = where_;
        where_.extend(impl_bounds);
        let sig = hir::FnSig {
            generics,
            inputs,
            output,
            where_,
            abi: decl.abi.as_deref().map(Symbol::intern),
            is_unsafe: decl.is_unsafe,
            is_const: decl.is_const,
            has_self: matches!(decl.params.first(), Some(ast::Param::Receiver(_))),
            span,
        };
        let kind = if self.package.def(id).kind == DefKind::ExternFn {
            hir::ItemKind::ExternFn(sig)
        } else {
            hir::ItemKind::Fn(sig)
        };
        self.set_item(id, kind);
    }

    /// The hidden associated type `collect` gave the trait method `id`.
    pub(super) fn opaque_assoc(&self, id: DefId, decl: &ast::FnDecl) -> Option<DefId> {
        let parent = self.package.def(id).parent?;
        if self.package.def(parent).kind != DefKind::Trait || !returns_opaque_assoc(decl) {
            return None;
        }
        let name = shiba_hir::opaque_assoc_name(decl.name.name);
        self.package
            .children(parent)
            .iter()
            .copied()
            .find(|&child| {
                let data = self.package.def(child);
                data.kind == DefKind::AssocType && data.name == name
            })
    }

    pub(super) fn lower_struct(&mut self, ctx: &Ctx, id: DefId, decl: &ast::StructDecl) {
        let mut generics = self.lower_generics(id, &decl.generics);
        self.lower_defaults(ctx, id, &mut generics, &decl.generics);
        let inner = Ctx {
            owner: id,
            generics: param_names(&generics),
            ..ctx.clone()
        };
        // Its `where` clause, which `I::Item` in a field reads.
        let where_ = self.lower_where(&inner, &decl.where_);
        type_outlives(&mut generics, &where_);
        self.pending_bounds.clone_from(&where_);
        let ids = self.child_ids(id, DefKind::Field);
        let mut fields = Vec::new();
        let reported = self.sink.len();
        let kind = match &decl.kind {
            ast::StructKind::Named(declared) => {
                for (field, &def_id) in declared.iter().zip(ids.iter()) {
                    fields.push(hir::FieldDef {
                        def_id,
                        name: field.name.name,
                        ty: self.ty(&inner, &field.ty),
                        vis: field.vis,
                    });
                }
                // `#[derive(SoA)]` made it, with the types of a struct that has the errors.
                if (declared.first()).is_some_and(|field| field.span == field.ty.span) {
                    self.sink.drop_repeats(reported);
                }
                hir::StructKind::Named
            }
            ast::StructKind::Tuple(declared) => {
                for (field, &def_id) in declared.iter().zip(ids.iter()) {
                    fields.push(hir::FieldDef {
                        def_id,
                        name: field.name.name,
                        ty: self.ty(&inner, &field.ty),
                        vis: field.vis,
                    });
                }
                hir::StructKind::Tuple
            }
            ast::StructKind::Unit => hir::StructKind::Unit,
        };
        self.set_item(
            id,
            hir::ItemKind::Struct(hir::StructDef {
                generics,
                kind,
                fields,
                where_,
            }),
        );
        self.pending_bounds.clear();
    }

    pub(super) fn lower_enum(&mut self, ctx: &Ctx, id: DefId, decl: &ast::EnumDecl) {
        let mut generics = self.lower_generics(id, &decl.generics);
        self.lower_defaults(ctx, id, &mut generics, &decl.generics);
        let inner = Ctx {
            owner: id,
            generics: param_names(&generics),
            ..ctx.clone()
        };
        // Its `where` clause, which `I::Item` in a field reads.
        let where_ = self.lower_where(&inner, &decl.where_);
        type_outlives(&mut generics, &where_);
        self.pending_bounds.clone_from(&where_);
        let variant_ids = self.child_ids(id, DefKind::Variant);
        let mut variants = Vec::new();
        for (variant, &def_id) in decl.variants.iter().zip(variant_ids.iter()) {
            let discr = self.child_ids(def_id, DefKind::Const).first().copied();
            if let (Some(discr), Some(value)) = (discr, &variant.discr) {
                let ty = discr_type(&self.package.def(id).attrs, value);
                self.set_item(discr, hir::ItemKind::Const(hir::Const { ty, value: None }));
            }
            let field_ids = self.child_ids(def_id, DefKind::Field);
            let mut fields = Vec::new();
            let kind = match &variant.kind {
                ast::VariantKind::Unit => hir::VariantKind::Unit,
                ast::VariantKind::Tuple(types) => {
                    for (position, (ty, &field_id)) in
                        types.iter().zip(field_ids.iter()).enumerate()
                    {
                        fields.push(hir::FieldDef {
                            def_id: field_id,
                            name: Symbol::intern(&position.to_string()),
                            ty: self.ty(&inner, ty),
                            vis: Vis::Public,
                        });
                    }
                    hir::VariantKind::Tuple
                }
                ast::VariantKind::Struct(declared) => {
                    for (field, &field_id) in declared.iter().zip(field_ids.iter()) {
                        fields.push(hir::FieldDef {
                            def_id: field_id,
                            name: field.name.name,
                            ty: self.ty(&inner, &field.ty),
                            vis: field.vis,
                        });
                    }
                    hir::VariantKind::Struct
                }
            };
            variants.push(hir::VariantDef {
                def_id,
                name: variant.name.name,
                kind,
                fields,
                discr,
            });
        }
        self.pending_bounds.clear();
        self.set_item(
            id,
            hir::ItemKind::Enum(hir::EnumDef {
                generics,
                variants,
                where_,
            }),
        );
    }

    pub(super) fn lower_trait(&mut self, ctx: &Ctx, id: DefId, decl: &ast::TraitDecl) {
        let mut generics = self.lower_generics(id, &decl.generics);
        // A trait's type parameter may declare a default (`Tr<B = i32>`),
        // which `impl Tr for X` then leaves out. Its own `Self` is in scope
        // (`Tr3<B = Self>`), as it is inside the trait's members.
        let defaults_ctx = Ctx {
            self_ty: Some(id),
            ..ctx.clone()
        };
        self.lower_defaults(&defaults_ctx, id, &mut generics, &decl.generics);
        let inner = self.member_ctx(ctx, id, &decl.generics, Some(id));
        // No `type_outlives` here — a trait cannot declare `T: 'x`
        // (E0201), and its `where` clause is not lowered into `generics`.
        let mut supertraits: Vec<_> = decl
            .supertraits
            .iter()
            .filter_map(|reference| self.trait_ref(&inner, reference))
            .collect();
        let mut self_outlives: Vec<hir::LifetimeParam> = (decl.supertrait_lifetimes.iter())
            .map(|lifetime| hir::LifetimeParam {
                name: lifetime.name,
                span: lifetime.span,
            })
            .collect();
        // `where Self: A + 'a` is `: A + 'a`; the rest are predicates.
        let mut where_ = Vec::new();
        for bound in self.lower_where(&inner, &decl.where_) {
            if bound.self_ty && bound.proj.is_none() {
                supertraits.extend(bound.traits);
                self_outlives.extend(bound.lifetimes);
            } else {
                where_.push(bound);
            }
        }
        let mut def = hir::TraitDef {
            generics,
            supertraits,
            self_outlives,
            where_,
            items: Vec::new(),
            is_unsafe: decl.is_unsafe,
        };
        self.set_item(id, hir::ItemKind::Trait(def.clone()));
        self.lower_members(&inner, id, &decl.members);
        def.items = self.item_children(id);
        self.set_item(id, hir::ItemKind::Trait(def));
    }

    pub(super) fn lower_impl(&mut self, ctx: &Ctx, id: DefId, decl: &ast::ImplDecl) {
        let mut generics = self.lower_generics(id, &decl.generics);
        let inner = self.member_ctx(ctx, id, &decl.generics, Some(id));
        let where_ = self.lower_where(&inner, &decl.where_);
        // An impl's `T: 'x` is what lets a method hand `T` to a `dyn`,
        // so it is recorded here as a fn's is.
        type_outlives(&mut generics, &where_);
        // `I::Item` in the header needs the bound that names it, as in a
        // function's where-clause.
        self.pending_bounds.clone_from(&where_);
        let trait_ref = decl
            .trait_
            .as_ref()
            .and_then(|reference| self.trait_ref(&inner, reference));
        let self_ty = self.ty(&inner, &decl.self_ty);
        self.pending_bounds.clear();
        let mut def = hir::ImplDef {
            generics,
            trait_ref,
            self_ty,
            where_,
            items: Vec::new(),
            is_unsafe: decl.is_unsafe,
        };
        self.set_item(id, hir::ItemKind::Impl(def.clone()));
        self.lower_members(&inner, id, &decl.members);
        def.items = self.item_children(id);
        self.set_item(id, hir::ItemKind::Impl(def));
        // In a body: its block's items are known.
        if self.bodies {
            self.name_header(id);
        }
    }

    /// Names the lifetimes that the headers leave out, once all types are known.
    pub(super) fn name_headers(&mut self) {
        let impls = self.package.iter_defs();
        let impls = impls.filter(|(_, data)| data.kind == DefKind::Impl);
        for id in impls.map(|(id, _)| id).collect::<Vec<_>>() {
            self.name_header(id);
        }
    }

    fn name_header(&mut self, id: DefId) {
        let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
            return;
        };
        let lifetimes = |def| {
            let generics = match self.package.item(def) {
                Some(hir::ItemKind::Struct(def)) => &def.generics,
                Some(hir::ItemKind::Enum(def)) => &def.generics,
                Some(hir::ItemKind::Trait(def)) => &def.generics,
                Some(hir::ItemKind::TypeAlias(def)) => &def.generics,
                _ => return 0,
            };
            generics.lifetimes.len()
        };
        let calls = |def| {
            matches!(
                self.package.def(def).name.as_str(),
                "Fn" | "FnMut" | "FnOnce"
            )
        };
        if let Some(named) = crate::header::named(decl, &lifetimes, &calls) {
            self.package.set_item(id, hir::ItemKind::Impl(named));
        }
    }

    pub(super) fn lower_const(&mut self, ctx: &Ctx, id: DefId, decl: &ast::ConstDecl) {
        let inner = Ctx {
            owner: id,
            ..ctx.clone()
        };
        let ty = self.ty(&inner, &decl.ty);
        self.set_item(id, hir::ItemKind::Const(hir::Const { ty, value: None }));
    }

    pub(super) fn lower_static(&mut self, ctx: &Ctx, id: DefId, decl: &ast::StaticDecl) {
        let inner = Ctx {
            owner: id,
            ..ctx.clone()
        };
        let ty = self.ty(&inner, &decl.ty);
        self.set_item(
            id,
            hir::ItemKind::Static(hir::Static {
                ty,
                value: None,
                is_mut: decl.is_mut,
            }),
        );
    }

    pub(super) fn lower_alias(&mut self, ctx: &Ctx, id: DefId, alias: &ast::TypeAlias) {
        let mut generics = self.lower_generics(id, &alias.generics);
        self.lower_defaults(ctx, id, &mut generics, &alias.generics);
        let mut in_scope = param_names(&generics);
        in_scope.extend(ctx.generics.iter().copied());
        let inner = Ctx {
            owner: id,
            generics: in_scope,
            ..ctx.clone()
        };
        let ty = alias.ty.as_ref().map(|ty| self.ty(&inner, ty));
        let bounds = alias
            .bounds
            .iter()
            .filter_map(|reference| self.trait_ref(&inner, reference))
            .collect();
        self.set_item(
            id,
            hir::ItemKind::TypeAlias(hir::TypeAlias {
                generics,
                bounds,
                unsized_: alias.unsized_,
                ty,
            }),
        );
    }

    /// Lower a constant or static initializer into a body of its own.
    pub(super) fn lower_init(&mut self, ctx: &Ctx, id: DefId, expr: &ast::Expr) -> HirExpr {
        let (value, locals) = {
            let mut lowering = Lowering::seeded(self, ctx.clone(), id, false);
            // A block's constant may name the items beside it.
            lowering.push_scope();
            let value = lowering.expr(expr);
            lowering.pop_scope();
            let scoped = std::mem::take(&mut lowering.scoped);
            (value, (std::mem::take(&mut lowering.locals), scoped))
        };
        let (locals, scoped) = locals;
        self.package.set_body(
            id,
            hir::Body {
                params: Vec::new(),
                value,
                locals,
                scoped,
            },
        );
        self.package.body(id).value.clone()
    }

    /// Put a deferred initializer back on the constant or static it belongs to.
    pub(super) fn set_init(&mut self, id: DefId, value: HirExpr) {
        let Some(item) = self.package.item(id).cloned() else {
            return;
        };
        let kind = match item {
            hir::ItemKind::Const(mut decl) => {
                decl.value = Some(value);
                hir::ItemKind::Const(decl)
            }
            hir::ItemKind::Static(mut decl) => {
                decl.value = Some(value);
                hir::ItemKind::Static(decl)
            }
            _ => return,
        };
        self.set_item(id, kind);
    }

    /// A fn with no body (a trait method, an `extern` fn) names each
    /// parameter once too.
    pub(super) fn check_sig_params(&mut self, decl: &ast::FnDecl) {
        let mut seen: Vec<Symbol> = Vec::new();
        for param in &decl.params {
            let ast::Param::Named(named) = param else {
                continue;
            };
            let name = named.name.name;
            if name.as_str() == "_" {
                continue;
            }
            if seen.contains(&name) {
                let diag = Diagnostic::error(
                    codes::E0404,
                    named.name.span,
                    format!("`{name}` is the name of two parameters"),
                );
                self.sink.emit(diag);
            } else {
                seen.push(name);
            }
        }
    }

    pub(super) fn lower_fn_body(
        &mut self,
        ctx: &Ctx,
        id: DefId,
        decl: &ast::FnDecl,
        block: &ast::Block,
        receiver: bool,
    ) {
        self.owns(id);
        let reported = self.sink.len();
        let (params, value, locals) = {
            let mut lowering = Lowering::seeded(self, ctx.clone(), id, receiver);
            let mut params = Vec::new();
            lowering.push_scope();
            for param in &decl.params {
                match param {
                    ast::Param::Receiver(self_param) => {
                        let name = Symbol::intern("self");
                        let local =
                            lowering.bind(name, self_param.mutability.is_mut(), self_param.span);
                        params.push((local, binding_pat(local, self_param.span)));
                    }
                    ast::Param::Named(named) => {
                        let local = lowering.bind(named.name.name, named.mutable, named.name.span);
                        lowering.check_param_name(named.name.name, named.name.span);
                        params.push((local, binding_pat(local, named.name.span)));
                    }
                }
            }
            let value = lowering.block_value(block);
            let scoped = std::mem::take(&mut lowering.scoped);
            (
                params,
                value,
                (std::mem::take(&mut lowering.locals), scoped),
            )
        };
        // A derived `__json_read` or `__json_own` repeats what is wrong with `from_json`.
        if matches!(decl.name.name.as_str(), "__json_read" | "__json_own") {
            self.sink.drop_repeats(reported);
        }
        let (locals, scoped) = locals;
        self.package.set_body(
            id,
            hir::Body {
                params,
                value,
                locals,
                scoped,
            },
        );
    }
}
