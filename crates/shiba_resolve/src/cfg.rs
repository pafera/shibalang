//! `#[cfg(...)]`: the items a target configuration keeps.
//!
//! The filter runs on the AST before anything is collected, so a dropped item
//! leaves no `DefId` behind: a `#[test]` function is not in a `shibac build`,
//! and a `#[cfg(windows)]` module is not resolved on macOS.

use std::collections::BTreeMap;

use rustc_hash::FxHashSet;
use shiba_ast::cfgscope;
use shiba_ast::{
    Arm, AssignOp, Attr, AttrArg, Block, CondPart, Expr, ExprKind, Field, File, Item, ItemKind,
    Lit, NodeId, Stmt, StmtKind, StructKind, Symbol, Variant, VariantKind,
};
use shiba_diag::{codes, Diagnostic, ErrorSink};

/// What the target configuration answers.
#[derive(Debug, Clone)]
pub struct Config {
    /// `cfg(test)`: set by `shibac test`, and only there.
    pub test: bool,
    /// `cfg(debug_assertions)`: set unless `--release`.
    pub debug_assertions: bool,
    /// `cfg(panic = "...")`: `"abort"` or `"unwind"`, the profile's.
    pub panic: String,
    /// `cfg(target_os = "...")`.
    pub target_os: String,
    /// `cfg(target_arch = "...")`.
    pub target_arch: String,
    /// `cfg(target_env = "...")`, as rustc has it: `"gnu"`, `"musl"`, `"msvc"`, `"p1"`, or
    /// `""` where the system has one C library.
    pub target_env: String,
    /// `cfg(target_pointer_width = "...")`: `"64"` or `"32"`.
    pub target_pointer_width: String,
    /// `cfg(feature = "...")`: the features the package has on.
    pub features: Vec<String>,
    /// The features of each dependency that has any, by its name in the build.
    /// A file's own configuration has its package's in `features`, and none here.
    pub dep_features: BTreeMap<String, Vec<String>>,
    /// The optional dependencies that are off, by the name of their package in
    /// the build (empty for the root), each with what turns it on. None in a
    /// file's own configuration.
    pub off_deps: BTreeMap<String, BTreeMap<String, String>>,
    /// Whether the file being filtered belongs to `std`, whose items alone
    /// may carry `#[may_dangle]` and `#[not_prelude]`.
    pub in_std: bool,
}

/// The `target_env` of this machine.
const HOST_ENV: &str = if cfg!(target_env = "msvc") {
    "msvc"
} else if cfg!(target_env = "gnu") {
    "gnu"
} else if cfg!(target_env = "musl") {
    "musl"
} else {
    ""
};

impl Default for Config {
    fn default() -> Config {
        Config {
            test: false,
            debug_assertions: true,
            panic: String::from("abort"),
            target_os: std::env::consts::OS.to_string(),
            target_arch: std::env::consts::ARCH.to_string(),
            target_env: String::from(HOST_ENV),
            target_pointer_width: usize::BITS.to_string(),
            features: Vec::new(),
            dep_features: BTreeMap::new(),
            off_deps: BTreeMap::new(),
            in_std: false,
        }
    }
}

/// Drop every item, member, field, variant, arm and statement whose
/// `#[cfg(...)]` is false, and report a predicate that cannot be evaluated.
pub fn filter(file: &mut File, config: &Config, sink: &mut ErrorSink) {
    if !config.test {
        file.test_items = test_only(&file.items, config);
    }
    retain(&mut file.items, config, sink);
    // A `cfg` item, `use` or local in scope makes `cfg(..)` an ordinary
    // call — except one written `cfg!(..)`, which is the builtin wherever it
    // stands, as Rust's macro is.
    let mut plain = cfgscope::shadowed_calls(file);
    for call in &file.cfg_bang {
        plain.remove(call);
    }
    for item in &mut file.items {
        filter_item(item, config, &plain, sink);
    }
}

/// The `windows_subsystem` that `file` sets under `config`: the first, as in Rust.
pub fn windows_subsystem(file: &File, config: &Config, sink: &mut ErrorSink) -> Option<String> {
    let mut found = None;
    for attr in &file.attrs {
        if attr.name.name.as_str() == "cfg_attr" && enabled(attr, config, sink) != Some(true) {
            continue;
        }
        let set = (attr.args.iter()).find(|arg| arg.name.name.as_str() == "windows_subsystem");
        if let Some(Lit::Str(value) | Lit::RawStr(value)) = set.and_then(|arg| arg.value.as_ref()) {
            found = found.or(Some(value.clone()));
        }
    }
    found
}

/// Whether [`filter`] leaves `item` in its file.
#[must_use]
pub fn kept(item: &Item, config: &Config) -> bool {
    (item.attrs.iter())
        .filter(|attr| attr.name.name.as_str() == "cfg")
        .all(|attr| enabled(attr, config, &mut ErrorSink::new()) != Some(false))
}

/// The names of `items` that a `cfg(test)` build alone keeps.
fn test_only(items: &[Item], config: &Config) -> Vec<Symbol> {
    let test = Config {
        test: true,
        ..config.clone()
    };
    items
        .iter()
        .filter(|item| !kept(item, config) && kept(item, &test))
        .filter_map(|item| match &item.kind {
            ItemKind::Fn(decl) => Some(decl.name.name),
            ItemKind::Struct(decl) => Some(decl.name.name),
            ItemKind::Enum(decl) => Some(decl.name.name),
            ItemKind::Trait(decl) => Some(decl.name.name),
            ItemKind::Const(decl) => Some(decl.name.name),
            ItemKind::Static(decl) => Some(decl.name.name),
            ItemKind::TypeAlias(decl) => Some(decl.name.name),
            ItemKind::Mod(decl) => Some(decl.name.name),
            _ => None,
        })
        .collect()
}

/// The parts of one item that `#[cfg]` can remove.
fn filter_item(item: &mut Item, config: &Config, plain: &FxHashSet<NodeId>, sink: &mut ErrorSink) {
    match &mut item.kind {
        ItemKind::Fn(decl) => {
            if let Some(body) = &mut decl.body {
                filter_block(body, config, plain, sink);
            }
        }
        ItemKind::Struct(decl) => {
            if let StructKind::Named(fields) | StructKind::Tuple(fields) = &mut decl.kind {
                retain(fields, config, sink);
            }
        }
        ItemKind::Enum(decl) => {
            retain(&mut decl.variants, config, sink);
            for variant in &mut decl.variants {
                if let VariantKind::Struct(fields) = &mut variant.kind {
                    retain(fields, config, sink);
                }
                if let Some(discr) = &mut variant.discr {
                    filter_expr(discr, config, plain, sink);
                }
            }
        }
        ItemKind::Trait(decl) => {
            retain(&mut decl.members, config, sink);
            for member in &mut decl.members {
                crate::attrs::check_trait_member(&member.attrs, sink);
                filter_item(member, config, plain, sink);
            }
        }
        ItemKind::Impl(decl) => {
            retain(&mut decl.members, config, sink);
            for member in &mut decl.members {
                if decl.trait_.is_some() {
                    crate::attrs::check_trait_member(&member.attrs, sink);
                }
                filter_item(member, config, plain, sink);
            }
        }
        ItemKind::Extern(block) => {
            retain(&mut block.items, config, sink);
            for member in &mut block.items {
                filter_item(member, config, plain, sink);
            }
        }
        ItemKind::Const(decl) => {
            if let Some(value) = &mut decl.value {
                filter_expr(value, config, plain, sink);
            }
        }
        ItemKind::Static(decl) => {
            if let Some(value) = &mut decl.value {
                filter_expr(value, config, plain, sink);
            }
        }
        ItemKind::TypeAlias(_) | ItemKind::Use(_) => {}
        ItemKind::Import(_) => {}
        ItemKind::Mod(decl) => {
            retain(&mut decl.items, config, sink);
            for member in &mut decl.items {
                filter_item(member, config, plain, sink);
            }
        }
    }
}

/// The statements of a block, filtered, and everything nested inside them.
fn filter_block(
    block: &mut Block,
    config: &Config,
    plain: &FxHashSet<NodeId>,
    sink: &mut ErrorSink,
) {
    retain(&mut block.stmts, config, sink);
    promote_tail(block);
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Let(_, _, value) => {
                if let Some(value) = value {
                    filter_expr(value, config, plain, sink);
                }
            }
            StmtKind::Expr(expr) => filter_expr(expr, config, plain, sink),
            // A statement that is an item carries its own attributes on the
            // `Stmt` (the parser consumed them before `parse_item`), and its
            // body still needs filtering.
            StmtKind::Item(item) => filter_item(item, config, plain, sink),
        }
    }
    if let Some(tail) = &mut block.tail {
        filter_expr(tail, config, plain, sink);
    }
}

/// A `#[cfg]`'d-out statement after an expression made that expression a
/// *statement*, and removing the dead one left the block with no tail — so
/// `fn f() -> i32 { g() #[cfg(other)] { .. } }` answered garbage instead of
/// `g()`. When filtering leaves a block with no tail, the last remaining
/// expression statement becomes the tail, which is what Rust's own
/// cfg-stripping leaves.
fn promote_tail(block: &mut Block) {
    if block.tail.is_some() {
        return;
    }
    let Some(last) = block.stmts.last() else {
        return;
    };
    if !matches!(last.kind, StmtKind::Expr(_)) {
        return;
    }
    if let Some(Stmt {
        kind: StmtKind::Expr(expr),
        ..
    }) = block.stmts.pop()
    {
        block.tail = Some(Box::new(expr));
    }
}

/// The `match` arms inside `expr`, filtered, and its nested blocks.
fn filter_expr(expr: &mut Expr, config: &Config, plain: &FxHashSet<NodeId>, sink: &mut ErrorSink) {
    // `cfg(pred)` is the predicate's value, so a dead branch of the
    // `if` around it is still type-checked — Rust's `cfg!`, with no item
    // dropping. Replacing the call leaves no `cfg` name to resolve.
    //
    // Not where a `cfg` item, `use` or local is in scope — that call is
    // the user's, and name resolution answers it.
    if !plain.contains(&expr.id) && cfg_call(expr, config, sink) {
        return;
    }
    match &mut expr.kind {
        ExprKind::Match(scrutinee, arms) => {
            filter_expr(scrutinee, config, plain, sink);
            retain(arms, config, sink);
            for arm in arms {
                if let Some(guard) = &mut arm.guard {
                    filter_expr(guard, config, plain, sink);
                }
                filter_block(&mut arm.body, config, plain, sink);
            }
        }
        ExprKind::Block(block) => filter_block(block, config, plain, sink),
        ExprKind::If(cond, then, otherwise) => {
            filter_expr(cond, config, plain, sink);
            filter_block(then, config, plain, sink);
            if let Some(otherwise) = otherwise {
                filter_expr(otherwise, config, plain, sink);
            }
        }
        ExprKind::While(_, cond, body) => {
            filter_expr(cond, config, plain, sink);
            filter_block(body, config, plain, sink);
        }
        ExprKind::IfChain(parts, then, otherwise) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                filter_expr(value, config, plain, sink);
            }
            filter_block(then, config, plain, sink);
            if let Some(otherwise) = otherwise {
                filter_expr(otherwise, config, plain, sink);
            }
        }
        ExprKind::WhileChain(_, parts, body) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                filter_expr(value, config, plain, sink);
            }
            filter_block(body, config, plain, sink);
        }
        ExprKind::For(_, _, iter, body) => {
            filter_expr(iter, config, plain, sink);
            filter_block(body, config, plain, sink);
        }
        ExprKind::Loop(_, body) => filter_block(body, config, plain, sink),
        ExprKind::Unsafe(body) => filter_block(body, config, plain, sink),
        ExprKind::Closure(_, _, _, body) => filter_block(body, config, plain, sink),
        // A `cfg(..)` may sit anywhere in an expression, so every operand is
        // walked, not only the ones that hold a block.
        ExprKind::Unary(_, value)
        | ExprKind::Try(value)
        | ExprKind::Cast(value, _)
        | ExprKind::Ref(_, value)
        | ExprKind::Deref(value)
        | ExprKind::Field(value, _)
        | ExprKind::TupleField(value, _) => filter_expr(value, config, plain, sink),
        ExprKind::Binary(_, left, right)
        | ExprKind::Assign(_, left, right)
        | ExprKind::Index(left, right)
        | ExprKind::ArrayRepeat(left, right) => {
            filter_expr(left, config, plain, sink);
            filter_expr(right, config, plain, sink);
        }
        ExprKind::Call(callee, args) => {
            filter_expr(callee, config, plain, sink);
            for arg in args {
                filter_expr(arg, config, plain, sink);
            }
        }
        ExprKind::MethodCall(receiver, _, _, args) => {
            filter_expr(receiver, config, plain, sink);
            for arg in args {
                filter_expr(arg, config, plain, sink);
            }
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            for item in items {
                filter_expr(item, config, plain, sink);
            }
        }
        ExprKind::StructLit(_, _, fields, base) => {
            for (_, value) in fields {
                filter_expr(value, config, plain, sink);
            }
            if let Some(base) = base {
                filter_expr(base, config, plain, sink);
            }
        }
        ExprKind::Return(value) | ExprKind::Break(_, value) => {
            if let Some(value) = value {
                filter_expr(value, config, plain, sink);
            }
        }
        ExprKind::Range(start, end, _) => {
            if let Some(start) = start {
                filter_expr(start, config, plain, sink);
            }
            if let Some(end) = end {
                filter_expr(end, config, plain, sink);
            }
        }
        ExprKind::Lit(_) | ExprKind::Path(..) | ExprKind::Continue(_) | ExprKind::Underscore => {}
    }
}

/// `cfg(pred)` is the predicate's value: the call becomes a `bool`
/// literal. Whether `expr` was such a call.
///
/// A predicate that cannot be evaluated still leaves a value, so the rest of
/// the expression type-checks and `E0506` is the only report.
fn cfg_call(expr: &mut Expr, config: &Config, sink: &mut ErrorSink) -> bool {
    let ExprKind::Call(callee, args) = &expr.kind else {
        return false;
    };
    let ExprKind::Path(path, None) = &callee.kind else {
        return false;
    };
    if path.segments.len() != 1 || path.segments[0].name.as_str() != "cfg" {
        return false;
    }
    let before = sink.len();
    let answer = match args.as_slice() {
        [arg] => predicate(arg).and_then(|arg| evaluate(&arg, config, sink)),
        _ => None,
    };
    if answer.is_none() && sink.len() == before {
        sink.emit(Diagnostic::error(
            codes::E0506,
            expr.span,
            "`cfg(..)` takes one `#[cfg]` predicate",
        ));
    }
    expr.kind = ExprKind::Lit(Lit::Bool(answer.unwrap_or(false)));
    true
}

/// The `#[cfg]` predicate an argument expression spells: `test`, `unix`,
/// `target_os = "linux"`, `all(..)`, `any(..)` or `not(..)`.
fn predicate(expr: &Expr) -> Option<AttrArg> {
    let span = expr.span;
    let bare = |expr: &Expr| match &expr.kind {
        ExprKind::Path(path, None) if path.segments.len() == 1 => Some(path.segments[0].clone()),
        _ => None,
    };
    match &expr.kind {
        ExprKind::Path(..) => Some(AttrArg {
            name: bare(expr)?,
            value: None,
            nested: Vec::new(),
            span,
        }),
        ExprKind::Assign(AssignOp::Assign, key, value) => Some(AttrArg {
            name: bare(key)?,
            value: Some(match &value.kind {
                ExprKind::Lit(lit) => lit.clone(),
                _ => return None,
            }),
            nested: Vec::new(),
            span,
        }),
        ExprKind::Call(callee, args) => {
            let name = bare(callee)?;
            if !matches!(name.name.as_str(), "all" | "any" | "not") {
                return None;
            }
            Some(AttrArg {
                name,
                value: None,
                nested: args.iter().map(predicate).collect::<Option<_>>()?,
                span,
            })
        }
        _ => None,
    }
}

/// Whether `attr` may remove what it is on. `#[test]` and `#[bench]` are `#[cfg(test)]` as well,
/// on any item.
fn removes(attr: &Attr) -> bool {
    matches!(attr.name.name.as_str(), "cfg" | "test" | "bench")
}

/// Whether some configuration leaves `item` out.
#[must_use]
pub fn may_go(item: &Item) -> bool {
    item.attrs.iter().any(removes)
}

/// Whatever `attrs` keeps; the rest is dropped from `list`.
fn retain<T: HasAttrs>(list: &mut Vec<T>, config: &Config, sink: &mut ErrorSink) {
    let mut kept = Vec::with_capacity(list.len());
    for value in list.drain(..) {
        let mut keep = true;
        // This walk reaches every node that carries attributes, so the closed
        // set of SPEC §7 is checked here too.
        crate::attrs::check(value.attrs(), config.in_std, T::VARIANT, sink);
        for attr in value.attrs().iter().filter(|attr| removes(attr)) {
            // `#[test]` and `#[bench]`, as in rustc's test harness, are no part
            // of a normal build, which keeps `shibac build` free of them without
            // the harness stripping them, and keeps the privacy relaxation for
            // test modules out of it.
            if attr.name.name.as_str() != "cfg" {
                keep = keep && config.test;
                continue;
            }
            if let Some(answer) = enabled(attr, config, sink) {
                keep = keep && answer;
            }
        }
        if keep {
            kept.push(value);
        }
    }
    *list = kept;
}

/// A node that carries attributes.
trait HasAttrs {
    /// Whether the node is an enum variant, where `#[default]` is known.
    const VARIANT: bool = false;
    fn attrs(&self) -> &[Attr];
}

impl HasAttrs for Item {
    fn attrs(&self) -> &[Attr] {
        &self.attrs
    }
}

impl HasAttrs for Field {
    fn attrs(&self) -> &[Attr] {
        &self.attrs
    }
}

impl HasAttrs for Variant {
    const VARIANT: bool = true;
    fn attrs(&self) -> &[Attr] {
        &self.attrs
    }
}

impl HasAttrs for Arm {
    fn attrs(&self) -> &[Attr] {
        &self.attrs
    }
}

impl HasAttrs for Stmt {
    fn attrs(&self) -> &[Attr] {
        &self.attrs
    }
}

/// Whether `attr` holds, or `None` when it cannot be evaluated — which keeps
/// the node, so a typo never silently deletes code.
fn enabled(attr: &Attr, config: &Config, sink: &mut ErrorSink) -> Option<bool> {
    let arg = attr.args.first()?;
    evaluate(arg, config, sink)
}

/// Whether one predicate holds.
fn evaluate(arg: &AttrArg, config: &Config, sink: &mut ErrorSink) -> Option<bool> {
    let name = arg.name.name.as_str();
    match name {
        "all" => {
            let mut answer = Some(true);
            for child in &arg.nested {
                let child = evaluate(child, config, sink);
                answer = match (answer, child) {
                    (Some(a), Some(b)) => Some(a && b),
                    _ => None,
                };
            }
            answer
        }
        "any" => {
            let mut answer = Some(false);
            for child in &arg.nested {
                let child = evaluate(child, config, sink);
                answer = match (answer, child) {
                    (Some(a), Some(b)) => Some(a || b),
                    _ => None,
                };
            }
            answer
        }
        "not" => {
            let child = arg.nested.first()?;
            evaluate(child, config, sink).map(|value| !value)
        }
        "test" => Some(config.test),
        "debug_assertions" => Some(config.debug_assertions),
        "panic" => literal(arg).map(|wanted| wanted == config.panic),
        "target_os" => literal(arg).map(|wanted| wanted == config.target_os),
        "unix" | "windows" => Some(family(&config.target_os) == name),
        "target_family" => literal(arg).map(|wanted| wanted == family(&config.target_os)),
        "target_arch" => literal(arg).map(|wanted| wanted == config.target_arch),
        "target_env" => literal(arg).map(|wanted| wanted == config.target_env),
        "target_pointer_width" => literal(arg).map(|wanted| wanted == config.target_pointer_width),
        "feature" => {
            let wanted = literal(arg)?;
            Some(config.features.iter().any(|name| name == &wanted))
        }
        _ => {
            sink.emit(Diagnostic::error(
                codes::E0506,
                arg.span,
                format!("`{name}` is not a `#[cfg]` predicate"),
            ));
            None
        }
    }
}

/// Rust's `target_family` of an OS: `unix`, `windows` or `wasm`.
fn family(os: &str) -> &'static str {
    match os {
        "windows" => "windows",
        "wasi" | "unknown" | "none" => "wasm",
        _ => "unix",
    }
}

/// The string a predicate compares with.
fn literal(arg: &AttrArg) -> Option<String> {
    match &arg.value {
        Some(Lit::Str(text) | Lit::RawStr(text)) => Some(text.clone()),
        _ => None,
    }
}
