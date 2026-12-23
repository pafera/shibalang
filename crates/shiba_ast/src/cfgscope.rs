//! Where `cfg(..)` names the builtin and where it names a user item.
//!
//! The `#[cfg]` filter runs before name resolution, so shadowing is decided
//! from the syntax alone: a module that declares `cfg` — an item of that name,
//! or a `use` that brings one in — shadows it, and a parameter, `let`, closure
//! parameter, `for` pattern or match arm named `cfg` shadows it for the rest of
//! its block. An inline `mod` inherits its parents' answer, because shibalang
//! resolves a parent's items inside one (unlike Rust).
//!
//! `cfg!(..)` is the builtin wherever it stands: Rust's macro always wins, so
//! the calls the parser recorded in `File::cfg_bang` are answered as one
//! whatever is in scope.

use rustc_hash::FxHashSet;

use crate::{
    Block, CondPart, Expr, ExprKind, File, Ident, Item, ItemKind, NodeId, Param, PatKind, Pattern,
    StmtKind, UseDecl,
};

/// Every call in `file` whose callee is the bare path `cfg` and where a `cfg`
/// item or binding is in scope: those are ordinary calls, not the builtin.
#[must_use]
pub fn shadowed_calls(file: &File) -> FxHashSet<NodeId> {
    let mut walker = Walker {
        out: FxHashSet::default(),
        module: declares_cfg(&file.items),
        locals: 0,
    };
    for item in &file.items {
        walker.item(item);
    }
    walker.out
}

/// Whether `name` is `cfg`.
#[must_use]
pub fn is_cfg(name: &Ident) -> bool {
    name.name.as_str() == "cfg"
}

/// Whether a module's own item list declares the name `cfg`.
#[must_use]
pub fn declares_cfg(items: &[Item]) -> bool {
    items.iter().any(item_names_cfg)
}

/// Whether `item` declares the name `cfg` at its module's level.
#[must_use]
pub fn item_names_cfg(item: &Item) -> bool {
    match &item.kind {
        ItemKind::Fn(decl) => is_cfg(&decl.name),
        ItemKind::Struct(decl) => is_cfg(&decl.name),
        ItemKind::Enum(decl) => is_cfg(&decl.name),
        ItemKind::Trait(decl) => is_cfg(&decl.name),
        ItemKind::Const(decl) => is_cfg(&decl.name),
        ItemKind::Static(decl) => is_cfg(&decl.name),
        ItemKind::TypeAlias(alias) => is_cfg(&alias.name),
        ItemKind::Mod(decl) => is_cfg(&decl.name),
        ItemKind::Use(decl) => use_names_cfg(decl),
        ItemKind::Impl(_) | ItemKind::Import(_) | ItemKind::Extern(_) => false,
    }
}

/// A `use` that brings `cfg` in, under any of its three spellings.
fn use_names_cfg(decl: &UseDecl) -> bool {
    if decl.alias.as_ref().is_some_and(is_cfg) {
        return true;
    }
    if let Some(list) = &decl.list {
        return list.iter().any(is_cfg);
    }
    decl.path.segments.last().is_some_and(is_cfg)
}

/// Whether a parameter binds the plain name `cfg`.
fn params_bind_cfg(params: &[Param]) -> bool {
    params.iter().any(|param| match param {
        Param::Receiver(_) => false,
        Param::Named(named) => is_cfg(&named.name),
    })
}

/// Whether a pattern binds the plain name `cfg`.
fn pattern_binds_cfg(pat: &Pattern) -> bool {
    match &pat.kind {
        PatKind::Bind(_, _, name, sub) => {
            is_cfg(name) || sub.as_deref().is_some_and(pattern_binds_cfg)
        }
        PatKind::TupleStruct(_, items) | PatKind::Tuple(items) | PatKind::Slice(items) => {
            items.iter().any(pattern_binds_cfg)
        }
        PatKind::Or(items) => items.iter().any(pattern_binds_cfg),
        PatKind::Struct(_, fields, _) => fields.iter().any(|(_, pat)| pattern_binds_cfg(pat)),
        PatKind::Ref(_, inner) => pattern_binds_cfg(inner),
        PatKind::Range(lo, hi, _) => pattern_binds_cfg(lo) || pattern_binds_cfg(hi),
        PatKind::Wild | PatKind::Lit(_) | PatKind::Path(_) | PatKind::Rest => false,
    }
}

/// The state of the walk: the calls found, and what shadows `cfg` here.
struct Walker {
    out: FxHashSet<NodeId>,
    /// An enclosing module of this file declares `cfg`.
    module: bool,
    /// The `cfg` bindings in scope.
    locals: usize,
}

impl Walker {
    fn shadowed(&self) -> bool {
        self.module || self.locals > 0
    }

    fn item(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Fn(decl) => {
                let outer = self.locals;
                if params_bind_cfg(&decl.params) {
                    self.locals += 1;
                }
                if let Some(body) = &decl.body {
                    self.block(body);
                }
                self.locals = outer;
            }
            ItemKind::Impl(decl) => {
                for member in &decl.members {
                    self.item(member);
                }
            }
            ItemKind::Trait(decl) => {
                for member in &decl.members {
                    self.item(member);
                }
            }
            ItemKind::Extern(block) => {
                for member in &block.items {
                    self.item(member);
                }
            }
            ItemKind::Const(decl) => {
                if let Some(value) = &decl.value {
                    self.expr(value);
                }
            }
            ItemKind::Static(decl) => {
                if let Some(value) = &decl.value {
                    self.expr(value);
                }
            }
            ItemKind::Mod(decl) => {
                let outer = self.module;
                self.module |= declares_cfg(&decl.items);
                for member in &decl.items {
                    self.item(member);
                }
                self.module = outer;
            }
            ItemKind::Struct(_)
            | ItemKind::Enum(_)
            | ItemKind::TypeAlias(_)
            | ItemKind::Use(_)
            | ItemKind::Import(_) => {}
        }
    }

    fn block(&mut self, block: &Block) {
        let outer = self.locals;
        for stmt in &block.stmts {
            match &stmt.kind {
                // The initializer is outside the new binding: `let cfg = cfg(..)`
                // calls whatever `cfg` was before it.
                StmtKind::Let(pat, _, value) => {
                    if let Some(value) = value {
                        self.expr(value);
                    }
                    if pattern_binds_cfg(pat) {
                        self.locals += 1;
                    }
                }
                StmtKind::Expr(expr) => self.expr(expr),
                StmtKind::Item(item) => {
                    self.item(item);
                    if item_names_cfg(item) {
                        self.locals += 1;
                    }
                }
            }
        }
        if let Some(tail) = &block.tail {
            self.expr(tail);
        }
        self.locals = outer;
    }

    fn expr(&mut self, expr: &Expr) {
        if let ExprKind::Call(callee, _) = &expr.kind {
            if let ExprKind::Path(path, None) = &callee.kind {
                if path.segments.len() == 1 && is_cfg(&path.segments[0]) && self.shadowed() {
                    self.out.insert(expr.id);
                }
            }
        }
        match &expr.kind {
            ExprKind::Match(scrutinee, arms) => {
                self.expr(scrutinee);
                for arm in arms {
                    let outer = self.locals;
                    if pattern_binds_cfg(&arm.pat) {
                        self.locals += 1;
                    }
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                    }
                    self.block(&arm.body);
                    self.locals = outer;
                }
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.block(block),
            ExprKind::If(cond, then, otherwise) => {
                self.expr(cond);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise);
                }
            }
            ExprKind::While(_, cond, body) => {
                self.expr(cond);
                self.block(body);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                let outer = self.locals;
                self.cond_parts(parts);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise);
                }
                self.locals = outer;
            }
            ExprKind::WhileChain(_, parts, body) => {
                let outer = self.locals;
                self.cond_parts(parts);
                self.block(body);
                self.locals = outer;
            }
            ExprKind::For(_, pat, iter, body) => {
                self.expr(iter);
                let outer = self.locals;
                if pattern_binds_cfg(pat) {
                    self.locals += 1;
                }
                self.block(body);
                self.locals = outer;
            }
            ExprKind::Loop(_, body) => self.block(body),
            ExprKind::Closure(_, params, _, body) => {
                let outer = self.locals;
                if params_bind_cfg(params) {
                    self.locals += 1;
                }
                self.block(body);
                self.locals = outer;
            }
            ExprKind::Unary(_, value)
            | ExprKind::Try(value)
            | ExprKind::Cast(value, _)
            | ExprKind::Ref(_, value)
            | ExprKind::Deref(value)
            | ExprKind::Field(value, _)
            | ExprKind::TupleField(value, _) => self.expr(value),
            ExprKind::Binary(_, left, right)
            | ExprKind::Assign(_, left, right)
            | ExprKind::Index(left, right)
            | ExprKind::ArrayRepeat(left, right) => {
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Call(callee, args) => {
                self.expr(callee);
                for arg in args {
                    self.expr(arg);
                }
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                self.expr(receiver);
                for arg in args {
                    self.expr(arg);
                }
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => {
                for item in items {
                    self.expr(item);
                }
            }
            ExprKind::StructLit(_, _, fields, base) => {
                for (_, value) in fields {
                    self.expr(value);
                }
                if let Some(base) = base {
                    self.expr(base);
                }
            }
            ExprKind::Return(value) | ExprKind::Break(_, value) => {
                if let Some(value) = value {
                    self.expr(value);
                }
            }
            ExprKind::Range(start, end, _) => {
                if let Some(start) = start {
                    self.expr(start);
                }
                if let Some(end) = end {
                    self.expr(end);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::Path(..)
            | ExprKind::Continue(_)
            | ExprKind::Underscore => {}
        }
    }

    /// The `let`s of a chain head bind for the rest of it and for the block.
    fn cond_parts(&mut self, parts: &[CondPart]) {
        for part in parts {
            match part {
                CondPart::Expr(value) => self.expr(value),
                CondPart::Let(pat, value) => {
                    self.expr(value);
                    if pattern_binds_cfg(pat) {
                        self.locals += 1;
                    }
                }
            }
        }
    }
}
