//! Give every node of a generated item one span: offsets into the generated
//! source mean nothing in the real file.

use shiba_ast::visit::MutVisitor;
use shiba_ast::{
    Block, Bound, CondPart, Expr, ExprKind, FnDecl, GenericParam, Generics, Ident, Item, ItemKind,
    Param, PatKind, Path, Pattern, Stmt, StmtKind, StructKind, TraitRef, Type, TypeKind,
};
use shiba_span::Span;

pub(super) fn item(item: &mut Item, span: Span) {
    item.span = span;
    for attr in &mut item.attrs {
        attr.span = span;
        ident(&mut attr.name, span);
        for arg in &mut attr.args {
            arg.span = span;
        }
    }
    match &mut item.kind {
        ItemKind::Impl(decl) => {
            decl.span = span;
            generics(&mut decl.generics, span);
            if let Some(reference) = &mut decl.trait_ {
                trait_ref(reference, span);
            }
            ty(&mut decl.self_ty, span);
            bounds(&mut decl.where_, span);
            for member in &mut decl.members {
                self::item(member, span);
            }
        }
        ItemKind::Fn(decl) => fn_decl(decl, span),
        ItemKind::Struct(decl) => {
            decl.span = span;
            ident(&mut decl.name, span);
            generics(&mut decl.generics, span);
            if let StructKind::Named(fields) = &mut decl.kind {
                for field in fields {
                    field.span = span;
                    ident(&mut field.name, span);
                    ty(&mut field.ty, span);
                }
            }
        }
        ItemKind::TypeAlias(alias) => {
            alias.span = span;
            ident(&mut alias.name, span);
            generics(&mut alias.generics, span);
            for bound in &mut alias.bounds {
                trait_ref(bound, span);
            }
            if let Some(of) = &mut alias.ty {
                ty(of, span);
            }
        }
        _ => {}
    }
}

/// Give each `with` module's `to_json`/`from_json` path the `with` argument's span.
pub(super) fn with_paths(item: &mut Item, with: &[(String, Span)]) {
    struct Spans<'w>(&'w [(String, Span)]);
    impl MutVisitor<'_> for Spans<'_> {
        fn walk_path(&mut self, found: &mut Path) {
            let [module @ .., last] = found.segments.as_slice() else {
                return;
            };
            if !matches!(last.name.as_str(), "to_json" | "from_json") {
                return;
            }
            let text: Vec<&str> = module.iter().map(|segment| segment.name.as_str()).collect();
            let text = text.join("::");
            if let Some((_, span)) = self.0.iter().find(|(name, _)| *name == text) {
                path(found, *span);
            }
        }
    }
    if !with.is_empty() {
        Spans(with).walk_item(item);
    }
}

fn fn_decl(decl: &mut FnDecl, span: Span) {
    decl.span = span;
    ident(&mut decl.name, span);
    generics(&mut decl.generics, span);
    for param in &mut decl.params {
        match param {
            Param::Receiver(receiver) => receiver.span = span,
            Param::Named(named) => {
                named.span = span;
                ident(&mut named.name, span);
                ty(&mut named.ty, span);
            }
        }
    }
    if let Some(ret) = &mut decl.ret {
        ty(ret, span);
    }
    bounds(&mut decl.where_, span);
    if let Some(body) = &mut decl.body {
        block(body, span);
    }
}

fn ident(ident: &mut Ident, span: Span) {
    ident.span = span;
}

fn path(path: &mut Path, span: Span) {
    path.span = span;
    for segment in &mut path.segments {
        ident(segment, span);
    }
}

fn generics(generics: &mut Generics, span: Span) {
    generics.span = span;
    for (_, default) in &mut generics.defaults {
        ty(default, span);
    }
    for param in &mut generics.params {
        match param {
            GenericParam::Lifetime(lifetime) => lifetime.span = span,
            GenericParam::Type(name) => ident(name, span),
            GenericParam::Const(name, of) => {
                ident(name, span);
                ty(of, span);
            }
        }
    }
}

fn bounds(bounds: &mut [Bound], span: Span) {
    for bound in bounds {
        bound.span = span;
        ident(&mut bound.ty, span);
        for reference in &mut bound.traits {
            trait_ref(reference, span);
        }
    }
}

fn trait_ref(reference: &mut TraitRef, span: Span) {
    reference.span = span;
    path(&mut reference.path, span);
    for arg in &mut reference.args {
        ty(arg, span);
    }
    for binding in &mut reference.bindings {
        binding.span = span;
        ident(&mut binding.name, span);
        ty(&mut binding.ty, span);
    }
}

fn ty(ty: &mut Type, span: Span) {
    ty.span = span;
    match &mut ty.kind {
        TypeKind::Path(name, args) => {
            path(name, span);
            types(args, span);
        }
        TypeKind::Ref(lifetime, _, inner) => {
            if let Some(lifetime) = lifetime {
                lifetime.span = span;
            }
            self::ty(inner, span);
        }
        TypeKind::Ptr(_, inner) | TypeKind::Slice(inner) | TypeKind::ArrayInfer(inner) => {
            self::ty(inner, span);
        }
        TypeKind::Array(inner, length) => {
            self::ty(inner, span);
            expr(length, span);
        }
        TypeKind::Tuple(items) => types(items, span),
        TypeKind::FnPtr(inputs, output) => {
            types(inputs, span);
            if let Some(output) = output {
                self::ty(output, span);
            }
        }
        TypeKind::Dyn(references, _) | TypeKind::Impl(references) => {
            for reference in references {
                trait_ref(reference, span);
            }
        }
        TypeKind::Const(value) => expr(value, span),
        TypeKind::Qualifier(items) => types(items, span),
        TypeKind::QPath(inner, reference, name) => {
            self::ty(inner, span);
            trait_ref(reference, span);
            name.span = span;
        }
        TypeKind::QSelf(inner, reference) => {
            self::ty(inner, span);
            trait_ref(reference, span);
        }
        TypeKind::Never | TypeKind::Infer => {}
    }
}

fn types(types: &mut [Type], span: Span) {
    for item in types {
        ty(item, span);
    }
}

fn block(block: &mut Block, span: Span) {
    block.span = span;
    for statement in &mut block.stmts {
        stmt(statement, span);
    }
    if let Some(tail) = &mut block.tail {
        expr(tail, span);
    }
}

fn stmt(stmt: &mut Stmt, span: Span) {
    stmt.span = span;
    match &mut stmt.kind {
        StmtKind::Let(pat, annotation, value) => {
            pattern(pat, span);
            if let Some(annotation) = annotation {
                ty(annotation, span);
            }
            if let Some(value) = value {
                expr(value, span);
            }
        }
        StmtKind::Expr(value) => expr(value, span),
        StmtKind::Item(nested) => item(nested, span),
    }
}

fn exprs(exprs: &mut [Expr], span: Span) {
    for item in exprs {
        expr(item, span);
    }
}

fn cond_parts(parts: &mut [CondPart], span: Span) {
    for part in parts {
        match part {
            CondPart::Expr(value) => expr(value, span),
            CondPart::Let(pat, value) => {
                pattern(pat, span);
                expr(value, span);
            }
        }
    }
}

fn expr(expr: &mut Expr, span: Span) {
    expr.span = span;
    match &mut expr.kind {
        ExprKind::Lit(_) | ExprKind::Continue(_) | ExprKind::Underscore => {}
        ExprKind::Path(name, args) => {
            path(name, span);
            if let Some(args) = args {
                types(args, span);
            }
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Try(inner)
        | ExprKind::Ref(_, inner)
        | ExprKind::Deref(inner) => self::expr(inner, span),
        ExprKind::Binary(_, left, right)
        | ExprKind::Assign(_, left, right)
        | ExprKind::Index(left, right)
        | ExprKind::ArrayRepeat(left, right) => {
            self::expr(left, span);
            self::expr(right, span);
        }
        ExprKind::Call(callee, args) => {
            self::expr(callee, span);
            exprs(args, span);
        }
        ExprKind::MethodCall(receiver, name, turbofish, args) => {
            self::expr(receiver, span);
            ident(name, span);
            if let Some(turbofish) = turbofish {
                types(turbofish, span);
            }
            exprs(args, span);
        }
        ExprKind::Field(base, name) => {
            self::expr(base, span);
            ident(name, span);
        }
        ExprKind::TupleField(base, _) => self::expr(base, span),
        ExprKind::Cast(value, target) => {
            self::expr(value, span);
            ty(target, span);
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => exprs(items, span),
        ExprKind::StructLit(name, args, fields, base) => {
            path(name, span);
            if let Some(args) = args {
                types(args, span);
            }
            for (field, value) in fields {
                ident(field, span);
                self::expr(value, span);
            }
            if let Some(base) = base {
                self::expr(base, span);
            }
        }
        ExprKind::Block(inner) | ExprKind::Unsafe(inner) | ExprKind::Loop(_, inner) => {
            block(inner, span);
        }
        ExprKind::If(condition, then, otherwise) => {
            self::expr(condition, span);
            block(then, span);
            if let Some(otherwise) = otherwise {
                self::expr(otherwise, span);
            }
        }
        ExprKind::Match(scrutinee, arms) => {
            self::expr(scrutinee, span);
            for arm in arms {
                arm.span = span;
                pattern(&mut arm.pat, span);
                if let Some(guard) = &mut arm.guard {
                    self::expr(guard, span);
                }
                block(&mut arm.body, span);
            }
        }
        ExprKind::While(_, condition, body) => {
            self::expr(condition, span);
            block(body, span);
        }
        ExprKind::IfChain(parts, then, otherwise) => {
            cond_parts(parts, span);
            block(then, span);
            if let Some(otherwise) = otherwise {
                self::expr(otherwise, span);
            }
        }
        ExprKind::WhileChain(_, parts, body) => {
            cond_parts(parts, span);
            block(body, span);
        }
        ExprKind::For(_, pat, iterable, body) => {
            pattern(pat, span);
            self::expr(iterable, span);
            block(body, span);
        }
        ExprKind::Closure(_, params, ret, body) => {
            for param in params {
                if let Param::Named(named) = param {
                    named.span = span;
                    ident(&mut named.name, span);
                    ty(&mut named.ty, span);
                }
            }
            if let Some(ret) = ret {
                ty(ret, span);
            }
            block(body, span);
        }
        ExprKind::Return(value) | ExprKind::Break(_, value) => {
            if let Some(value) = value {
                self::expr(value, span);
            }
        }
        ExprKind::Range(start, end, _) => {
            for bound in [start, end].into_iter().flatten() {
                self::expr(bound, span);
            }
        }
    }
}

fn pattern(pattern: &mut Pattern, span: Span) {
    pattern.span = span;
    match &mut pattern.kind {
        PatKind::Wild | PatKind::Lit(_) | PatKind::Rest => {}
        PatKind::Bind(_, _, name, sub) => {
            ident(name, span);
            if let Some(sub) = sub {
                self::pattern(sub, span);
            }
        }
        PatKind::Path(name) => path(name, span),
        PatKind::TupleStruct(name, items) => {
            path(name, span);
            patterns(items, span);
        }
        PatKind::Struct(name, fields, _) => {
            path(name, span);
            for (field, value) in fields {
                ident(field, span);
                self::pattern(value, span);
            }
        }
        PatKind::Tuple(items) | PatKind::Slice(items) | PatKind::Or(items) => patterns(items, span),
        PatKind::Ref(_, inner) => self::pattern(inner, span),
        PatKind::Range(lo, hi, _) => {
            self::pattern(lo, span);
            self::pattern(hi, span);
        }
    }
}

fn patterns(patterns: &mut [Pattern], span: Span) {
    for item in patterns {
        pattern(item, span);
    }
}
