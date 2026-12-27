//! Read-only HIR traversal with overridable `walk_*` methods.

use crate::{
    Body, ClosureParam, CondPart, Const, EnumDef, ExprKind, FieldDef, FnSig, GenericParam,
    Generics, HirArm, HirBlock, HirExpr, HirPat, HirStmt, HirTraitRef, HirType, ImplDef, ItemKind,
    Package, PatKind, Static, StmtKind, StructDef, TraitDef, TypeAlias, TypeKind, WhereBound,
};
use shiba_ast::{Label, Lit};

/// Depth-first traversal. Override a `walk_*` method to intercept that node
/// type; call the same method on `self` to keep descending.
///
/// `walk_expr`, `walk_type` and `walk_pat` delegate to [`walk`], so an
/// override that wants to both intercept and descend calls e.g.
/// `walk::expr(self, expr)` rather than recursing into itself.
pub trait Visitor<'hir> {
    /// Where closure bodies are read from; `None` skips them.
    fn package(&self) -> Option<&'hir Package> {
        None
    }

    fn walk_package(&mut self, package: &'hir Package) {
        for (id, _) in package.iter_defs() {
            if let Some(item) = package.item(id) {
                self.walk_item(item);
            }
            if let Some(body) = package.bodies.get(&id) {
                self.walk_body(body);
            }
        }
    }

    fn walk_body(&mut self, body: &'hir Body) {
        for (_, pat) in &body.params {
            self.walk_pat(pat);
        }
        self.walk_expr(&body.value);
    }

    fn walk_item(&mut self, item: &'hir ItemKind) {
        match item {
            ItemKind::Fn(sig) | ItemKind::ExternFn(sig) => self.walk_fn_sig(sig),
            ItemKind::Struct(def) => self.walk_struct(def),
            ItemKind::Enum(def) => self.walk_enum(def),
            ItemKind::Trait(def) => self.walk_trait(def),
            ItemKind::Impl(def) => self.walk_impl(def),
            ItemKind::Const(decl) => self.walk_const(decl),
            ItemKind::Static(decl) => self.walk_static(decl),
            ItemKind::TypeAlias(alias) => self.walk_type_alias(alias),
        }
    }

    fn walk_fn_sig(&mut self, sig: &'hir FnSig) {
        self.walk_generics(&sig.generics);
        for input in &sig.inputs {
            self.walk_type(input);
        }
        self.walk_type(&sig.output);
        for bound in &sig.where_ {
            self.walk_where_bound(bound);
        }
    }

    fn walk_generics(&mut self, generics: &'hir Generics) {
        for param in &generics.params {
            self.walk_generic_param(param);
        }
    }

    fn walk_generic_param(&mut self, _param: &'hir GenericParam) {}

    fn walk_where_bound(&mut self, bound: &'hir WhereBound) {
        if let Some(proj) = &bound.proj {
            self.walk_type(proj);
        }
        for tr in &bound.traits {
            self.walk_trait_ref(tr);
        }
    }

    fn walk_trait_ref(&mut self, tr: &'hir HirTraitRef) {
        for arg in &tr.args {
            self.walk_type(arg);
        }
    }

    fn walk_struct(&mut self, def: &'hir StructDef) {
        self.walk_generics(&def.generics);
        for field in &def.fields {
            self.walk_field_def(field);
        }
    }

    fn walk_field_def(&mut self, field: &'hir FieldDef) {
        self.walk_type(&field.ty);
    }

    fn walk_enum(&mut self, def: &'hir EnumDef) {
        self.walk_generics(&def.generics);
        for variant in &def.variants {
            for field in &variant.fields {
                self.walk_field_def(field);
            }
        }
    }

    fn walk_trait(&mut self, def: &'hir TraitDef) {
        self.walk_generics(&def.generics);
        for tr in &def.supertraits {
            self.walk_trait_ref(tr);
        }
        for bound in &def.where_ {
            self.walk_where_bound(bound);
        }
    }

    fn walk_impl(&mut self, def: &'hir ImplDef) {
        self.walk_generics(&def.generics);
        if let Some(tr) = &def.trait_ref {
            self.walk_trait_ref(tr);
        }
        self.walk_type(&def.self_ty);
        for bound in &def.where_ {
            self.walk_where_bound(bound);
        }
    }

    fn walk_const(&mut self, decl: &'hir Const) {
        self.walk_type(&decl.ty);
        if let Some(value) = &decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_static(&mut self, decl: &'hir Static) {
        self.walk_type(&decl.ty);
        if let Some(value) = &decl.value {
            self.walk_expr(value);
        }
    }

    fn walk_type_alias(&mut self, alias: &'hir TypeAlias) {
        self.walk_generics(&alias.generics);
        for tr in &alias.bounds {
            self.walk_trait_ref(tr);
        }
        if let Some(ty) = &alias.ty {
            self.walk_type(ty);
        }
    }

    fn walk_type(&mut self, ty: &'hir HirType) {
        walk::ty(self, ty);
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        walk::expr(self, expr);
    }

    fn walk_closure_param(&mut self, param: &'hir ClosureParam) {
        self.walk_pat(&param.pat);
        if let Some(ty) = &param.ty {
            self.walk_type(ty);
        }
    }

    fn walk_label(&mut self, _label: &'hir Label) {}

    fn walk_lit(&mut self, _lit: &'hir Lit) {}

    fn walk_cond_part(&mut self, part: &'hir CondPart) {
        match part {
            CondPart::Expr(expr) => self.walk_expr(expr),
            CondPart::Let(pat, value) => {
                self.walk_pat(pat);
                self.walk_expr(value);
            }
        }
    }

    fn walk_arm(&mut self, arm: &'hir HirArm) {
        self.walk_pat(&arm.pat);
        if let Some(guard) = &arm.guard {
            self.walk_expr(guard);
        }
        self.walk_block(&arm.body);
    }

    fn walk_block(&mut self, block: &'hir HirBlock) {
        for stmt in &block.stmts {
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
    }

    fn walk_stmt(&mut self, stmt: &'hir HirStmt) {
        match &stmt.kind {
            StmtKind::Let(pat, ty, value) => {
                self.walk_pat(pat);
                if let Some(ty) = ty {
                    self.walk_type(ty);
                }
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            StmtKind::Expr(expr) => self.walk_expr(expr),
            StmtKind::Item(item) => self.walk_item(&item.kind),
        }
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        walk::pat(self, pat);
    }
}

/// The descent helpers the trait's `walk_expr`, `walk_type` and `walk_pat`
/// delegate to, so an override can intercept a node and still walk it.
pub mod walk {
    use super::{ExprKind, HirExpr, HirPat, HirType, PatKind, TypeKind, Visitor};

    pub fn expr<'hir, V: Visitor<'hir> + ?Sized>(visitor: &mut V, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Lit(lit) => visitor.walk_lit(lit),
            ExprKind::Res(_, args) => {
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
            ExprKind::MethodCall(receiver, _, args, call_args) => {
                visitor.walk_expr(receiver);
                for arg in args.iter().flatten() {
                    visitor.walk_type(arg);
                }
                for arg in call_args {
                    visitor.walk_expr(arg);
                }
            }
            ExprKind::Field(receiver, _) | ExprKind::TupleField(receiver, _) => {
                visitor.walk_expr(receiver);
            }
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                for elem in elems {
                    visitor.walk_expr(elem);
                }
            }
            ExprKind::StructLit(_, _, fields, base) => {
                for (_, value) in fields {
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
                visitor.walk_pat(pat);
                visitor.walk_expr(iter);
                visitor.walk_block(block);
            }
            ExprKind::Closure(_, params, ret, def) => {
                for param in params {
                    visitor.walk_closure_param(param);
                }
                if let Some(ret) = ret {
                    visitor.walk_type(ret);
                }
                if let Some(package) = visitor.package() {
                    visitor.walk_block(package.closure_block(*def));
                }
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

    pub fn ty<'hir, V: Visitor<'hir> + ?Sized>(visitor: &mut V, ty: &'hir HirType) {
        match &ty.kind {
            TypeKind::Res(_, args) => {
                for arg in args {
                    visitor.walk_type(arg);
                }
            }
            TypeKind::Ref(_, _, inner) | TypeKind::Ptr(_, inner) | TypeKind::Slice(inner) => {
                visitor.walk_type(inner);
            }
            TypeKind::Array(inner, len) => {
                visitor.walk_type(inner);
                visitor.walk_expr(len);
            }
            TypeKind::ArrayInfer(inner) => visitor.walk_type(inner),
            TypeKind::Const(value) => visitor.walk_expr(value),
            TypeKind::Qualifier(inner) => visitor.walk_type(inner),
            TypeKind::Candidates(through, _) => {
                if let Some(through) = through {
                    visitor.walk_type(through);
                }
            }
            TypeKind::QPath(inner, tr, _, args) => {
                visitor.walk_type(inner);
                visitor.walk_trait_ref(tr);
                for arg in args {
                    visitor.walk_type(arg);
                }
            }
            TypeKind::QSelf(inner, args) => {
                visitor.walk_type(inner);
                for arg in args {
                    visitor.walk_type(arg);
                }
            }
            TypeKind::Tuple(types) => {
                for ty in types {
                    visitor.walk_type(ty);
                }
            }
            TypeKind::FnPtr(inputs, output) => {
                for input in inputs {
                    visitor.walk_type(input);
                }
                if let Some(output) = output {
                    visitor.walk_type(output);
                }
            }
            TypeKind::Dyn(traits, _) | TypeKind::Impl(traits) => {
                for tr in traits {
                    visitor.walk_trait_ref(tr);
                }
            }
            TypeKind::Never | TypeKind::Infer | TypeKind::Lifetime(_) => {}
        }
    }

    pub fn pat<'hir, V: Visitor<'hir> + ?Sized>(visitor: &mut V, pat: &'hir HirPat) {
        match &pat.kind {
            PatKind::Lit(lit) => visitor.walk_lit(lit),
            PatKind::Range(lo, hi, _) => {
                visitor.walk_pat(lo);
                visitor.walk_pat(hi);
            }
            PatKind::Bind(_, _, _, sub) => {
                if let Some(sub) = sub {
                    visitor.walk_pat(sub);
                }
            }
            PatKind::Res(_) => {}
            PatKind::TupleStruct(_, pats) => {
                for pat in pats {
                    visitor.walk_pat(pat);
                }
            }
            PatKind::Struct(_, fields, _) => {
                for (_, pat) in fields {
                    visitor.walk_pat(pat);
                }
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) | PatKind::Or(pats) => {
                for pat in pats {
                    visitor.walk_pat(pat);
                }
            }
            PatKind::Ref(_, inner) => visitor.walk_pat(inner),
            PatKind::Wild | PatKind::Rest => {}
        }
    }
}
