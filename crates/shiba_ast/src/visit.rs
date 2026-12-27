//! Read-only and read-write AST traversal with overridable `walk_*` methods.

use crate::{
    Arm, Attr, AttrArg, Block, Bound, Comment, CondPart, ConstDecl, EnumDecl, Expr, ExprKind,
    ExternBlock, Field, File, FnDecl, GenericParam, Generics, Ident, ImplDecl, ImportDecl, Item,
    ItemKind, Label, Lifetime, Lit, NamedParam, Param, PatKind, Path, Pattern, SelfParam,
    StaticDecl, Stmt, StmtKind, StructDecl, StructKind, TraitDecl, TraitRef, Type, TypeAlias,
    TypeKind, UseDecl, Variant, VariantKind,
};

/// Depth-first traversal. Override a `walk_*` method to intercept that node
/// type; call the same method on `self` to keep descending.
pub trait Visitor<'ast> {
    fn walk_file(&mut self, file: &'ast File) {
        for item in &file.items {
            self.walk_item(item);
        }
        for comment in &file.comments {
            self.walk_comment(comment);
        }
    }

    fn walk_comment(&mut self, _comment: &'ast Comment) {}

    fn walk_item(&mut self, item: &'ast Item) {
        walk::item(self, item);
    }

    fn walk_fn(&mut self, decl: &'ast FnDecl) {
        self.walk_ident(&decl.name);
        self.walk_generics(&decl.generics);
        for param in &decl.params {
            self.walk_param(param);
        }
        if let Some(ret) = &decl.ret {
            self.walk_type(ret);
        }
        for bound in &decl.where_ {
            self.walk_bound(bound);
        }
        if let Some(body) = &decl.body {
            self.walk_block(body);
        }
    }

    fn walk_struct(&mut self, decl: &'ast StructDecl) {
        self.walk_ident(&decl.name);
        self.walk_generics(&decl.generics);
        match &decl.kind {
            StructKind::Named(fields) | StructKind::Tuple(fields) => {
                for field in fields {
                    self.walk_field(field);
                }
            }
            StructKind::Unit => {}
        }
    }

    fn walk_field(&mut self, field: &'ast Field) {
        self.walk_ident(&field.name);
        self.walk_type(&field.ty);
    }

    fn walk_enum(&mut self, decl: &'ast EnumDecl) {
        self.walk_ident(&decl.name);
        self.walk_generics(&decl.generics);
        for variant in &decl.variants {
            self.walk_variant(variant);
        }
    }

    fn walk_variant(&mut self, variant: &'ast Variant) {
        self.walk_ident(&variant.name);
        match &variant.kind {
            VariantKind::Unit => {}
            VariantKind::Tuple(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            VariantKind::Struct(fields) => {
                for field in fields {
                    self.walk_field(field);
                }
            }
        }
        if let Some(discr) = &variant.discr {
            self.walk_expr(discr);
        }
    }

    fn walk_trait(&mut self, decl: &'ast TraitDecl) {
        self.walk_ident(&decl.name);
        self.walk_generics(&decl.generics);
        for tr in &decl.supertraits {
            self.walk_trait_ref(tr);
        }
        for member in &decl.members {
            self.walk_item(member);
        }
    }

    fn walk_impl(&mut self, decl: &'ast ImplDecl) {
        self.walk_generics(&decl.generics);
        if let Some(tr) = &decl.trait_ {
            self.walk_trait_ref(tr);
        }
        self.walk_type(&decl.self_ty);
        for bound in &decl.where_ {
            self.walk_bound(bound);
        }
        for member in &decl.members {
            self.walk_item(member);
        }
    }

    fn walk_const(&mut self, decl: &'ast ConstDecl) {
        self.walk_ident(&decl.name);
        self.walk_type(&decl.ty);
        if let Some(value) = &decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_static(&mut self, decl: &'ast StaticDecl) {
        self.walk_ident(&decl.name);
        self.walk_type(&decl.ty);
        if let Some(value) = &decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_type_alias(&mut self, alias: &'ast TypeAlias) {
        self.walk_ident(&alias.name);
        self.walk_generics(&alias.generics);
        for tr in &alias.bounds {
            self.walk_trait_ref(tr);
        }
        if let Some(ty) = &alias.ty {
            self.walk_type(ty);
        }
    }

    fn walk_use(&mut self, decl: &'ast UseDecl) {
        self.walk_path(&decl.path);
        for ident in decl.list.iter().flatten() {
            self.walk_ident(ident);
        }
        if let Some(alias) = &decl.alias {
            self.walk_ident(alias);
        }
    }

    fn walk_import(&mut self, decl: &'ast ImportDecl) {
        if let Some(alias) = &decl.alias {
            self.walk_ident(alias);
        }
        for option in &decl.options {
            self.walk_ident(&option.name);
        }
    }

    fn walk_extern(&mut self, block: &'ast ExternBlock) {
        for item in &block.items {
            self.walk_item(item);
        }
    }

    fn walk_attr(&mut self, attr: &'ast Attr) {
        self.walk_ident(&attr.name);
        for arg in &attr.args {
            self.walk_attr_arg(arg);
        }
    }

    fn walk_attr_arg(&mut self, arg: &'ast AttrArg) {
        self.walk_ident(&arg.name);
        if let Some(value) = &arg.value {
            self.walk_lit(value);
        }
    }

    fn walk_generics(&mut self, generics: &'ast Generics) {
        for param in &generics.params {
            self.walk_generic_param(param);
        }
    }

    fn walk_generic_param(&mut self, param: &'ast GenericParam) {
        match param {
            GenericParam::Lifetime(lifetime) => self.walk_lifetime(lifetime),
            GenericParam::Type(ident) => self.walk_ident(ident),
            GenericParam::Const(ident, ty) => {
                self.walk_ident(ident);
                self.walk_type(ty);
            }
        }
    }

    fn walk_lifetime(&mut self, _lifetime: &'ast Lifetime) {}

    fn walk_bound(&mut self, bound: &'ast Bound) {
        self.walk_ident(&bound.ty);
        if let Some(proj) = &bound.proj {
            self.walk_type(proj);
        }
        for tr in &bound.traits {
            self.walk_trait_ref(tr);
        }
        for lifetime in &bound.lifetimes {
            self.walk_lifetime(lifetime);
        }
    }

    fn walk_trait_ref(&mut self, tr: &'ast TraitRef) {
        self.walk_path(&tr.path);
        for arg in &tr.args {
            self.walk_type(arg);
        }
    }

    fn walk_param(&mut self, param: &'ast Param) {
        match param {
            Param::Receiver(receiver) => self.walk_self_param(receiver),
            Param::Named(named) => self.walk_named_param(named),
        }
    }

    fn walk_self_param(&mut self, _receiver: &'ast SelfParam) {}

    fn walk_named_param(&mut self, param: &'ast NamedParam) {
        self.walk_ident(&param.name);
        self.walk_type(&param.ty);
    }

    fn walk_ident(&mut self, _ident: &'ast Ident) {}

    fn walk_path(&mut self, path: &'ast Path) {
        for segment in &path.segments {
            self.walk_ident(segment);
        }
    }

    fn walk_type(&mut self, ty: &'ast Type) {
        match &ty.kind {
            TypeKind::Path(path, args) => {
                self.walk_path(path);
                for arg in args {
                    self.walk_type(arg);
                }
            }
            TypeKind::Ref(lifetime, _, inner) => {
                if let Some(lifetime) = lifetime {
                    self.walk_lifetime(lifetime);
                }
                self.walk_type(inner);
            }
            TypeKind::Ptr(_, inner) | TypeKind::Slice(inner) | TypeKind::ArrayInfer(inner) => {
                self.walk_type(inner);
            }
            TypeKind::Array(inner, len) => {
                self.walk_type(inner);
                self.walk_expr(len);
            }
            TypeKind::Tuple(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            TypeKind::FnPtr(types, ret) => {
                for ty in types {
                    self.walk_type(ty);
                }
                if let Some(ret) = ret {
                    self.walk_type(ret);
                }
            }
            TypeKind::Dyn(traits, _) | TypeKind::Impl(traits) => {
                for tr in traits {
                    self.walk_trait_ref(tr);
                }
            }
            TypeKind::Const(value) => self.walk_expr(value),
            TypeKind::QPath(inner, tr, name, args) => {
                self.walk_type(inner);
                self.walk_trait_ref(tr);
                self.walk_ident(name);
                for arg in args {
                    self.walk_type(arg);
                }
            }
            TypeKind::QSelf(inner, tr) => {
                self.walk_type(inner);
                self.walk_trait_ref(tr);
            }
            TypeKind::Qualifier(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            TypeKind::Never | TypeKind::Infer => {}
        }
    }

    fn walk_expr(&mut self, expr: &'ast Expr) {
        walk::expr(self, expr);
    }

    fn walk_label(&mut self, _label: &'ast Label) {}

    fn walk_lit(&mut self, _lit: &'ast Lit) {}

    fn walk_cond_part(&mut self, part: &'ast CondPart) {
        match part {
            CondPart::Expr(expr) => self.walk_expr(expr),
            CondPart::Let(pat, value) => {
                self.walk_pattern(pat);
                self.walk_expr(value);
            }
        }
    }

    fn walk_arm(&mut self, arm: &'ast Arm) {
        self.walk_pattern(&arm.pat);
        if let Some(guard) = &arm.guard {
            self.walk_expr(guard);
        }
        self.walk_block(&arm.body);
    }

    fn walk_block(&mut self, block: &'ast Block) {
        for stmt in &block.stmts {
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
    }

    fn walk_stmt(&mut self, stmt: &'ast Stmt) {
        match &stmt.kind {
            StmtKind::Let(pat, ty, value) => {
                self.walk_pattern(pat);
                if let Some(ty) = ty {
                    self.walk_type(ty);
                }
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            StmtKind::Expr(expr) => self.walk_expr(expr),
            StmtKind::Item(item) => self.walk_item(item),
        }
    }

    fn walk_pattern(&mut self, pat: &'ast Pattern) {
        match &pat.kind {
            PatKind::Lit(lit) => self.walk_lit(lit),
            PatKind::Range(lo, hi, _) => {
                self.walk_pattern(lo);
                self.walk_pattern(hi);
            }
            PatKind::Bind(_, _, name, sub) => {
                self.walk_ident(name);
                if let Some(sub) = sub {
                    self.walk_pattern(sub);
                }
            }
            PatKind::Path(path) => self.walk_path(path),
            PatKind::TupleStruct(path, pats) => {
                self.walk_path(path);
                for pat in pats {
                    self.walk_pattern(pat);
                }
            }
            PatKind::Struct(path, fields, _) => {
                self.walk_path(path);
                for (name, pat) in fields {
                    self.walk_ident(name);
                    self.walk_pattern(pat);
                }
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) | PatKind::Or(pats) => {
                for pat in pats {
                    self.walk_pattern(pat);
                }
            }
            PatKind::Ref(_, inner) => self.walk_pattern(inner),
            PatKind::Wild | PatKind::Rest => {}
        }
    }
}

/// The descent [`Visitor::walk_expr`] does, so an override can intercept an
/// expression and still walk it.
pub mod walk {
    use super::{Expr, ExprKind, Item, ItemKind, Visitor};

    /// The descent [`Visitor::walk_item`] does.
    pub fn item<'ast, V: Visitor<'ast> + ?Sized>(visitor: &mut V, item: &'ast Item) {
        for attr in &item.attrs {
            visitor.walk_attr(attr);
        }
        match &item.kind {
            ItemKind::Fn(decl) => visitor.walk_fn(decl),
            ItemKind::Struct(decl) => visitor.walk_struct(decl),
            ItemKind::Enum(decl) => visitor.walk_enum(decl),
            ItemKind::Trait(decl) => visitor.walk_trait(decl),
            ItemKind::Impl(decl) => visitor.walk_impl(decl),
            ItemKind::Const(decl) => visitor.walk_const(decl),
            ItemKind::Static(decl) => visitor.walk_static(decl),
            ItemKind::TypeAlias(alias) => visitor.walk_type_alias(alias),
            ItemKind::Use(use_decl) => visitor.walk_use(use_decl),
            ItemKind::Import(decl) => visitor.walk_import(decl),
            ItemKind::Extern(block) => visitor.walk_extern(block),
            ItemKind::Mod(decl) => {
                visitor.walk_ident(&decl.name);
                for item in &decl.items {
                    visitor.walk_item(item);
                }
            }
        }
    }

    pub fn expr<'ast, V: Visitor<'ast> + ?Sized>(visitor: &mut V, expr: &'ast Expr) {
        match &expr.kind {
            ExprKind::Lit(lit) => visitor.walk_lit(lit),
            ExprKind::Path(path, args) => {
                visitor.walk_path(path);
                for arg in args.iter().flatten() {
                    visitor.walk_type(arg);
                }
            }
            ExprKind::Unary(_, inner) | ExprKind::Deref(inner) | ExprKind::Ref(_, inner) => {
                visitor.walk_expr(inner);
            }
            ExprKind::Try(inner) => visitor.walk_expr(inner),
            ExprKind::Binary(_, lhs, rhs)
            | ExprKind::Assign(_, lhs, rhs)
            | ExprKind::Index(lhs, rhs)
            | ExprKind::ArrayRepeat(lhs, rhs) => {
                visitor.walk_expr(lhs);
                visitor.walk_expr(rhs);
            }
            ExprKind::Cast(inner, ty) => {
                visitor.walk_expr(inner);
                visitor.walk_type(ty);
            }
            ExprKind::Call(callee, args) => {
                visitor.walk_expr(callee);
                for arg in args {
                    visitor.walk_expr(arg);
                }
            }
            ExprKind::MethodCall(receiver, name, args, call_args) => {
                visitor.walk_expr(receiver);
                visitor.walk_ident(name);
                for arg in args.iter().flatten() {
                    visitor.walk_type(arg);
                }
                for arg in call_args {
                    visitor.walk_expr(arg);
                }
            }
            ExprKind::Field(receiver, name) => {
                visitor.walk_expr(receiver);
                visitor.walk_ident(name);
            }
            ExprKind::TupleField(receiver, _) => visitor.walk_expr(receiver),
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                for elem in elems {
                    visitor.walk_expr(elem);
                }
            }
            ExprKind::StructLit(path, args, fields, base) => {
                visitor.walk_path(path);
                for arg in args.iter().flatten() {
                    visitor.walk_type(arg);
                }
                for (name, value) in fields {
                    visitor.walk_ident(name);
                    visitor.walk_expr(value);
                }
                if let Some(base) = base {
                    visitor.walk_expr(base);
                }
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => visitor.walk_block(block),
            ExprKind::If(cond, then, otherwise) => {
                visitor.walk_expr(cond);
                visitor.walk_block(then);
                if let Some(otherwise) = otherwise {
                    visitor.walk_expr(otherwise);
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                visitor.walk_expr(scrutinee);
                for arm in arms {
                    visitor.walk_arm(arm);
                }
            }
            ExprKind::Loop(label, block) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
                visitor.walk_block(block);
            }
            ExprKind::While(label, cond, block) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
                visitor.walk_expr(cond);
                visitor.walk_block(block);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                for part in parts {
                    visitor.walk_cond_part(part);
                }
                visitor.walk_block(then);
                if let Some(otherwise) = otherwise {
                    visitor.walk_expr(otherwise);
                }
            }
            ExprKind::WhileChain(label, parts, block) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
                for part in parts {
                    visitor.walk_cond_part(part);
                }
                visitor.walk_block(block);
            }
            ExprKind::For(label, pat, iter, block) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
                visitor.walk_pattern(pat);
                visitor.walk_expr(iter);
                visitor.walk_block(block);
            }
            ExprKind::Closure(_, params, ret, body) => {
                for param in params {
                    visitor.walk_param(param);
                }
                if let Some(ret) = ret {
                    visitor.walk_type(ret);
                }
                visitor.walk_block(body);
            }
            ExprKind::Return(value) => {
                if let Some(value) = value {
                    visitor.walk_expr(value);
                }
            }
            ExprKind::Break(label, value) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
                if let Some(value) = value {
                    visitor.walk_expr(value);
                }
            }
            ExprKind::Continue(label) => {
                if let Some(label) = label {
                    visitor.walk_label(label);
                }
            }
            ExprKind::Underscore => {}
            ExprKind::Range(lo, hi, _) => {
                if let Some(lo) = lo {
                    visitor.walk_expr(lo);
                }
                if let Some(hi) = hi {
                    visitor.walk_expr(hi);
                }
            }
        }
    }
}

/// The mutable counterpart of [`Visitor`].
pub trait MutVisitor<'ast> {
    fn walk_file(&mut self, file: &'ast mut File) {
        for item in &mut file.items {
            self.walk_item(item);
        }
        for comment in &mut file.comments {
            self.walk_comment(comment);
        }
    }

    fn walk_comment(&mut self, _comment: &'ast mut Comment) {}

    fn walk_item(&mut self, item: &'ast mut Item) {
        for attr in &mut item.attrs {
            self.walk_attr(attr);
        }
        match &mut item.kind {
            ItemKind::Fn(decl) => self.walk_fn(decl),
            ItemKind::Struct(decl) => self.walk_struct(decl),
            ItemKind::Enum(decl) => self.walk_enum(decl),
            ItemKind::Trait(decl) => self.walk_trait(decl),
            ItemKind::Impl(decl) => self.walk_impl(decl),
            ItemKind::Const(decl) => self.walk_const(decl),
            ItemKind::Static(decl) => self.walk_static(decl),
            ItemKind::TypeAlias(alias) => self.walk_type_alias(alias),
            ItemKind::Use(use_decl) => self.walk_use(use_decl),
            ItemKind::Import(decl) => self.walk_import(decl),
            ItemKind::Extern(block) => self.walk_extern(block),
            ItemKind::Mod(decl) => {
                self.walk_ident(&mut decl.name);
                for item in &mut decl.items {
                    self.walk_item(item);
                }
            }
        }
    }

    fn walk_fn(&mut self, decl: &'ast mut FnDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_generics(&mut decl.generics);
        for param in &mut decl.params {
            self.walk_param(param);
        }
        if let Some(ret) = &mut decl.ret {
            self.walk_type(ret);
        }
        for bound in &mut decl.where_ {
            self.walk_bound(bound);
        }
        if let Some(body) = &mut decl.body {
            self.walk_block(body);
        }
    }

    fn walk_struct(&mut self, decl: &'ast mut StructDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_generics(&mut decl.generics);
        match &mut decl.kind {
            StructKind::Named(fields) | StructKind::Tuple(fields) => {
                for field in fields {
                    self.walk_field(field);
                }
            }
            StructKind::Unit => {}
        }
    }

    fn walk_field(&mut self, field: &'ast mut Field) {
        self.walk_ident(&mut field.name);
        self.walk_type(&mut field.ty);
    }

    fn walk_enum(&mut self, decl: &'ast mut EnumDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_generics(&mut decl.generics);
        for variant in &mut decl.variants {
            self.walk_variant(variant);
        }
    }

    fn walk_variant(&mut self, variant: &'ast mut Variant) {
        self.walk_ident(&mut variant.name);
        match &mut variant.kind {
            VariantKind::Unit => {}
            VariantKind::Tuple(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            VariantKind::Struct(fields) => {
                for field in fields {
                    self.walk_field(field);
                }
            }
        }
        if let Some(discr) = &mut variant.discr {
            self.walk_expr(discr);
        }
    }

    fn walk_trait(&mut self, decl: &'ast mut TraitDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_generics(&mut decl.generics);
        for tr in &mut decl.supertraits {
            self.walk_trait_ref(tr);
        }
        for member in &mut decl.members {
            self.walk_item(member);
        }
    }

    fn walk_impl(&mut self, decl: &'ast mut ImplDecl) {
        self.walk_generics(&mut decl.generics);
        if let Some(tr) = &mut decl.trait_ {
            self.walk_trait_ref(tr);
        }
        self.walk_type(&mut decl.self_ty);
        for bound in &mut decl.where_ {
            self.walk_bound(bound);
        }
        for member in &mut decl.members {
            self.walk_item(member);
        }
    }

    fn walk_const(&mut self, decl: &'ast mut ConstDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_type(&mut decl.ty);
        if let Some(value) = &mut decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_static(&mut self, decl: &'ast mut StaticDecl) {
        self.walk_ident(&mut decl.name);
        self.walk_type(&mut decl.ty);
        if let Some(value) = &mut decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_type_alias(&mut self, alias: &'ast mut TypeAlias) {
        self.walk_ident(&mut alias.name);
        self.walk_generics(&mut alias.generics);
        for tr in &mut alias.bounds {
            self.walk_trait_ref(tr);
        }
        if let Some(ty) = &mut alias.ty {
            self.walk_type(ty);
        }
    }

    fn walk_use(&mut self, decl: &'ast mut UseDecl) {
        self.walk_path(&mut decl.path);
        for ident in decl.list.iter_mut().flatten() {
            self.walk_ident(ident);
        }
        if let Some(alias) = &mut decl.alias {
            self.walk_ident(alias);
        }
    }

    fn walk_import(&mut self, decl: &'ast mut ImportDecl) {
        if let Some(alias) = &mut decl.alias {
            self.walk_ident(alias);
        }
        for option in &mut decl.options {
            self.walk_ident(&mut option.name);
        }
    }

    fn walk_extern(&mut self, block: &'ast mut ExternBlock) {
        for item in &mut block.items {
            self.walk_item(item);
        }
    }

    fn walk_attr(&mut self, attr: &'ast mut Attr) {
        self.walk_ident(&mut attr.name);
        for arg in &mut attr.args {
            self.walk_attr_arg(arg);
        }
    }

    fn walk_attr_arg(&mut self, arg: &'ast mut AttrArg) {
        self.walk_ident(&mut arg.name);
        if let Some(value) = &mut arg.value {
            self.walk_lit(value);
        }
    }

    fn walk_generics(&mut self, generics: &'ast mut Generics) {
        for param in &mut generics.params {
            self.walk_generic_param(param);
        }
    }

    fn walk_generic_param(&mut self, param: &'ast mut GenericParam) {
        match param {
            GenericParam::Lifetime(lifetime) => self.walk_lifetime(lifetime),
            GenericParam::Type(ident) => self.walk_ident(ident),
            GenericParam::Const(ident, ty) => {
                self.walk_ident(ident);
                self.walk_type(ty);
            }
        }
    }

    fn walk_lifetime(&mut self, _lifetime: &'ast mut Lifetime) {}

    fn walk_bound(&mut self, bound: &'ast mut Bound) {
        self.walk_ident(&mut bound.ty);
        if let Some(proj) = &mut bound.proj {
            self.walk_type(proj);
        }
        for tr in &mut bound.traits {
            self.walk_trait_ref(tr);
        }
        for lifetime in &mut bound.lifetimes {
            self.walk_lifetime(lifetime);
        }
    }

    fn walk_trait_ref(&mut self, tr: &'ast mut TraitRef) {
        self.walk_path(&mut tr.path);
        for arg in &mut tr.args {
            self.walk_type(arg);
        }
    }

    fn walk_param(&mut self, param: &'ast mut Param) {
        match param {
            Param::Receiver(receiver) => self.walk_self_param(receiver),
            Param::Named(named) => self.walk_named_param(named),
        }
    }

    fn walk_self_param(&mut self, _receiver: &'ast mut SelfParam) {}

    fn walk_named_param(&mut self, param: &'ast mut NamedParam) {
        self.walk_ident(&mut param.name);
        self.walk_type(&mut param.ty);
    }

    fn walk_ident(&mut self, _ident: &'ast mut Ident) {}

    fn walk_path(&mut self, path: &'ast mut Path) {
        for segment in &mut path.segments {
            self.walk_ident(segment);
        }
    }

    fn walk_type(&mut self, ty: &'ast mut Type) {
        match &mut ty.kind {
            TypeKind::Path(path, args) => {
                self.walk_path(path);
                for arg in args {
                    self.walk_type(arg);
                }
            }
            TypeKind::Ref(lifetime, _, inner) => {
                if let Some(lifetime) = lifetime {
                    self.walk_lifetime(lifetime);
                }
                self.walk_type(inner);
            }
            TypeKind::Ptr(_, inner) | TypeKind::Slice(inner) | TypeKind::ArrayInfer(inner) => {
                self.walk_type(inner);
            }
            TypeKind::Array(inner, len) => {
                self.walk_type(inner);
                self.walk_expr(len);
            }
            TypeKind::Tuple(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            TypeKind::FnPtr(types, ret) => {
                for ty in types {
                    self.walk_type(ty);
                }
                if let Some(ret) = ret {
                    self.walk_type(ret);
                }
            }
            TypeKind::Dyn(traits, _) | TypeKind::Impl(traits) => {
                for tr in traits {
                    self.walk_trait_ref(tr);
                }
            }
            TypeKind::Const(value) => self.walk_expr(value),
            TypeKind::QPath(inner, tr, name, args) => {
                self.walk_type(inner);
                self.walk_trait_ref(tr);
                self.walk_ident(name);
                for arg in args {
                    self.walk_type(arg);
                }
            }
            TypeKind::QSelf(inner, tr) => {
                self.walk_type(inner);
                self.walk_trait_ref(tr);
            }
            TypeKind::Qualifier(types) => {
                for ty in types {
                    self.walk_type(ty);
                }
            }
            TypeKind::Never | TypeKind::Infer => {}
        }
    }

    fn walk_expr(&mut self, expr: &'ast mut Expr) {
        match &mut expr.kind {
            ExprKind::Lit(lit) => self.walk_lit(lit),
            ExprKind::Path(path, args) => {
                self.walk_path(path);
                for arg in args.iter_mut().flatten() {
                    self.walk_type(arg);
                }
            }
            ExprKind::Unary(_, inner) | ExprKind::Deref(inner) | ExprKind::Ref(_, inner) => {
                self.walk_expr(inner);
            }
            ExprKind::Try(inner) => self.walk_expr(inner),
            ExprKind::Binary(_, lhs, rhs)
            | ExprKind::Assign(_, lhs, rhs)
            | ExprKind::Index(lhs, rhs)
            | ExprKind::ArrayRepeat(lhs, rhs) => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
            }
            ExprKind::Cast(inner, ty) => {
                self.walk_expr(inner);
                self.walk_type(ty);
            }
            ExprKind::Call(callee, args) => {
                self.walk_expr(callee);
                for arg in args {
                    self.walk_expr(arg);
                }
            }
            ExprKind::MethodCall(receiver, name, args, call_args) => {
                self.walk_expr(receiver);
                self.walk_ident(name);
                for arg in args.iter_mut().flatten() {
                    self.walk_type(arg);
                }
                for arg in call_args {
                    self.walk_expr(arg);
                }
            }
            ExprKind::Field(receiver, name) => {
                self.walk_expr(receiver);
                self.walk_ident(name);
            }
            ExprKind::TupleField(receiver, _) => self.walk_expr(receiver),
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                for elem in elems {
                    self.walk_expr(elem);
                }
            }
            ExprKind::StructLit(path, args, fields, base) => {
                self.walk_path(path);
                for arg in args.iter_mut().flatten() {
                    self.walk_type(arg);
                }
                for (name, value) in fields {
                    self.walk_ident(name);
                    self.walk_expr(value);
                }
                if let Some(base) = base {
                    self.walk_expr(base);
                }
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.walk_block(block),
            ExprKind::If(cond, then, otherwise) => {
                self.walk_expr(cond);
                self.walk_block(then);
                if let Some(otherwise) = otherwise {
                    self.walk_expr(otherwise);
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                self.walk_expr(scrutinee);
                for arm in arms {
                    self.walk_arm(arm);
                }
            }
            ExprKind::Loop(label, block) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
                self.walk_block(block);
            }
            ExprKind::While(label, cond, block) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
                self.walk_expr(cond);
                self.walk_block(block);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                for part in parts {
                    self.walk_cond_part(part);
                }
                self.walk_block(then);
                if let Some(otherwise) = otherwise {
                    self.walk_expr(otherwise);
                }
            }
            ExprKind::WhileChain(label, parts, block) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
                for part in parts {
                    self.walk_cond_part(part);
                }
                self.walk_block(block);
            }
            ExprKind::For(label, pat, iter, block) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
                self.walk_pattern(pat);
                self.walk_expr(iter);
                self.walk_block(block);
            }
            ExprKind::Closure(_, params, ret, body) => {
                for param in params {
                    self.walk_param(param);
                }
                if let Some(ret) = ret {
                    self.walk_type(ret);
                }
                self.walk_block(body);
            }
            ExprKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            ExprKind::Break(label, value) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            ExprKind::Continue(label) => {
                if let Some(label) = label {
                    self.walk_label(label);
                }
            }
            ExprKind::Underscore => {}
            ExprKind::Range(lo, hi, _) => {
                if let Some(lo) = lo {
                    self.walk_expr(lo);
                }
                if let Some(hi) = hi {
                    self.walk_expr(hi);
                }
            }
        }
    }

    fn walk_label(&mut self, _label: &'ast mut Label) {}

    fn walk_lit(&mut self, _lit: &'ast mut Lit) {}

    fn walk_cond_part(&mut self, part: &'ast mut CondPart) {
        match part {
            CondPart::Expr(expr) => self.walk_expr(expr),
            CondPart::Let(pat, value) => {
                self.walk_pattern(pat);
                self.walk_expr(value);
            }
        }
    }

    fn walk_arm(&mut self, arm: &'ast mut Arm) {
        self.walk_pattern(&mut arm.pat);
        if let Some(guard) = &mut arm.guard {
            self.walk_expr(guard);
        }
        self.walk_block(&mut arm.body);
    }

    fn walk_block(&mut self, block: &'ast mut Block) {
        for stmt in &mut block.stmts {
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &mut block.tail {
            self.walk_expr(tail);
        }
    }

    fn walk_stmt(&mut self, stmt: &'ast mut Stmt) {
        match &mut stmt.kind {
            StmtKind::Let(pat, ty, value) => {
                self.walk_pattern(pat);
                if let Some(ty) = ty {
                    self.walk_type(ty);
                }
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            StmtKind::Expr(expr) => self.walk_expr(expr),
            StmtKind::Item(item) => self.walk_item(item),
        }
    }

    fn walk_pattern(&mut self, pat: &'ast mut Pattern) {
        match &mut pat.kind {
            PatKind::Lit(lit) => self.walk_lit(lit),
            PatKind::Range(lo, hi, _) => {
                self.walk_pattern(lo);
                self.walk_pattern(hi);
            }
            PatKind::Bind(_, _, name, sub) => {
                self.walk_ident(name);
                if let Some(sub) = sub {
                    self.walk_pattern(sub);
                }
            }
            PatKind::Path(path) => self.walk_path(path),
            PatKind::TupleStruct(path, pats) => {
                self.walk_path(path);
                for pat in pats {
                    self.walk_pattern(pat);
                }
            }
            PatKind::Struct(path, fields, _) => {
                self.walk_path(path);
                for (name, pat) in fields {
                    self.walk_ident(name);
                    self.walk_pattern(pat);
                }
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) | PatKind::Or(pats) => {
                for pat in pats {
                    self.walk_pattern(pat);
                }
            }
            PatKind::Ref(_, inner) => self.walk_pattern(inner),
            PatKind::Wild | PatKind::Rest => {}
        }
    }
}
