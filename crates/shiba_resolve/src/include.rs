//! `include_bytes` and `include_str`: the compiler reads the file they name
//! and puts a literal in their place.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};
use shiba_ast::{
    Block, CondPart, Expr, ExprKind, File, FnDecl, Item, ItemKind, Lit, NamedParam, PatKind,
    Pattern, StmtKind,
};
use shiba_diag::{codes, Code, Diagnostic, ErrorSink};
use shiba_span::Span;

/// How large an included file may be.
const LIMIT: u64 = 256 << 20;

/// What `env("N")` reads instead of this process's environment.
static ENV: RwLock<Option<BTreeMap<String, String>>> = RwLock::new(None);

/// Let `env("N")` read `vars`: a daemon builds with its client's environment.
pub fn set_env(vars: BTreeMap<String, String>) {
    *ENV.write().unwrap_or_else(PoisonError::into_inner) = Some(vars);
}

fn env_var(name: &str) -> Option<String> {
    match &*ENV.read().unwrap_or_else(PoisonError::into_inner) {
        Some(vars) => vars.get(name).cloned(),
        None => std::env::var(name).ok(),
    }
}

/// Which of the two functions a call names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Include {
    /// `include_bytes`: the file's bytes.
    Bytes,
    /// `include_str`: the file's text.
    Str,
}

/// Replace every `include_bytes`/`include_str` call in `file` with the
/// literal it names, and record each file read in `used`, with the SHA-256 of
/// what it held, so an edit to it invalidates the build. One that cannot be read is
/// recorded with a hash that no file has, so the next build looks again.
///
/// `dir` is the directory of the file the calls are written in: a relative
/// path is resolved against it, as in Rust. An absolute path is used as it is,
/// and the package directory is not a sandbox.
pub fn expand(
    file: &mut File,
    dir: &Path,
    sink: &mut ErrorSink,
    used: &mut Vec<(PathBuf, [u8; 32])>,
) {
    // A file's own `fn env`/`fn option_env` is what `env("N")` calls.
    let own = file.items.iter().any(
        |item| matches!(&item.kind, ItemKind::Fn(decl) if is_env_name(decl.name.name.as_str())),
    );
    let mut walker = Walker {
        dir,
        sink,
        used,
        bytes: FxHashMap::default(),
        shadowed: own,
    };
    for item in &mut file.items {
        walker.item(item);
    }
}

/// The state of one file's walk.
struct Walker<'a> {
    dir: &'a Path,
    sink: &'a mut ErrorSink,
    used: &'a mut Vec<(PathBuf, [u8; 32])>,
    /// Each file `include_bytes` read, shared by every call naming it.
    bytes: FxHashMap<PathBuf, Arc<[u8]>>,
    /// A binding or item named `env`/`option_env` is in scope: a call of it
    /// is that, not Rust's `env!`.
    shadowed: bool,
}

fn declares_env(items: &[Item]) -> bool {
    items.iter().any(
        |item| matches!(&item.kind, ItemKind::Fn(decl) if is_env_name(decl.name.name.as_str())),
    )
}

fn is_env_name(name: &str) -> bool {
    matches!(name, "env" | "option_env")
}

/// Whether `decl` (its parameters, closures' and every pattern in its body)
/// binds `env` or `option_env`.
fn binds_env(decl: &FnDecl) -> bool {
    use shiba_ast::visit::Visitor;
    struct Find(bool);
    fn pat(p: &Pattern) -> bool {
        match &p.kind {
            PatKind::Bind(_, _, name, sub) => {
                is_env_name(name.name.as_str()) || sub.as_deref().is_some_and(pat)
            }
            PatKind::TupleStruct(_, items) | PatKind::Tuple(items) | PatKind::Slice(items) => {
                items.iter().any(pat)
            }
            PatKind::Or(items) => items.iter().any(pat),
            PatKind::Struct(_, fields, _) => fields.iter().any(|(_, p)| pat(p)),
            PatKind::Ref(_, inner) => pat(inner),
            PatKind::Range(lo, hi, _) => pat(lo) || pat(hi),
            PatKind::Wild | PatKind::Lit(_) | PatKind::Path(_) | PatKind::Rest => false,
        }
    }
    impl<'ast> Visitor<'ast> for Find {
        fn walk_named_param(&mut self, param: &'ast NamedParam) {
            self.0 |= is_env_name(param.name.name.as_str());
        }
        fn walk_pattern(&mut self, p: &'ast Pattern) {
            self.0 |= pat(p);
        }
    }
    let mut find = Find(false);
    find.walk_fn(decl);
    find.0
}

impl Walker<'_> {
    fn item(&mut self, item: &mut Item) {
        match &mut item.kind {
            ItemKind::Fn(decl) => {
                let outer = self.shadowed;
                self.shadowed |= binds_env(decl);
                if let Some(body) = &mut decl.body {
                    self.block(body);
                }
                self.shadowed = outer;
            }
            ItemKind::Impl(decl) => {
                for member in &mut decl.members {
                    self.item(member);
                }
            }
            ItemKind::Enum(decl) => {
                for discr in decl.variants.iter_mut().filter_map(|v| v.discr.as_mut()) {
                    self.expr(discr);
                }
            }
            ItemKind::Const(decl) => {
                if let Some(value) = &mut decl.value {
                    self.expr(value);
                }
            }
            ItemKind::Static(decl) => {
                if let Some(value) = &mut decl.value {
                    self.expr(value);
                }
            }
            ItemKind::Trait(decl) => {
                for member in &mut decl.members {
                    self.item(member);
                }
            }
            ItemKind::Mod(decl) => {
                let outer = self.shadowed;
                self.shadowed |= declares_env(&decl.items);
                for member in &mut decl.items {
                    self.item(member);
                }
                self.shadowed = outer;
            }
            _ => {}
        }
    }

    fn block(&mut self, block: &mut Block) {
        for stmt in &mut block.stmts {
            match &mut stmt.kind {
                StmtKind::Let(_, _, value) => {
                    if let Some(value) = value {
                        self.expr(value);
                    }
                }
                StmtKind::Expr(expr) => self.expr(expr),
                StmtKind::Item(item) => self.item(item),
            }
        }
        if let Some(tail) = &mut block.tail {
            self.expr(tail);
        }
    }

    /// `env("NAME")` / `option_env("NAME")` (Rust's `env!`): the variable's
    /// value now. It is recorded in `used` as the pseudo-path `\0env:NAME`
    /// with the hash of what it held, so a changed value rebuilds.
    fn env_call(&mut self, expr: &mut Expr) -> bool {
        if self.shadowed {
            return false;
        }
        let ExprKind::Call(callee, args) = &mut expr.kind else {
            return false;
        };
        let ExprKind::Path(path, _) = &mut callee.kind else {
            return false;
        };
        let optional = match path.segments.as_slice() {
            [one] if one.name.as_str() == "env" => false,
            [one] if one.name.as_str() == "option_env" => true,
            _ => return false,
        };
        let [arg] = args.as_slice() else {
            return false;
        };
        let ExprKind::Lit(Lit::Str(name) | Lit::RawStr(name)) = &arg.kind else {
            return false;
        };
        let name = name.clone();
        let at = arg.span;
        let value = env_var(name.as_str());
        let held = Sha256::digest(match &value {
            Some(text) => format!("1{text}"),
            None => "0".to_string(),
        });
        self.used
            .push((PathBuf::from(format!("\0env:{name}")), held.into()));
        match value {
            Some(text) if optional => {
                path.segments[0].name = shiba_ast::Symbol::intern("Some");
                let ExprKind::Call(_, args) = &mut expr.kind else {
                    return true;
                };
                args[0].kind = ExprKind::Lit(Lit::Str(text));
            }
            Some(text) => expr.kind = ExprKind::Lit(Lit::Str(text)),
            None if optional => {
                path.segments[0].name = shiba_ast::Symbol::intern("None");
                let segments = std::mem::take(&mut path.segments);
                let path = shiba_ast::Path::new(segments, path.span);
                expr.kind = ExprKind::Path(path, None);
            }
            None => self.sink.emit(Diagnostic::error(
                codes::E0750,
                at,
                format!("the environment variable `{name}` is not set"),
            )),
        }
        true
    }

    fn expr(&mut self, expr: &mut Expr) {
        if self.env_call(expr) {
            return;
        }
        if let ExprKind::Call(callee, args) = &mut expr.kind {
            if let Some(which) = include_of(callee) {
                let span = expr.span;
                let fault = if args.len() == 1 {
                    match &args[0].kind {
                        ExprKind::Lit(Lit::Str(path) | Lit::RawStr(path)) => {
                            let named = path.clone();
                            match self.read(which, named.as_str(), args[0].span) {
                                Ok(literal) => {
                                    expr.kind = ExprKind::Lit(literal);
                                    return;
                                }
                                Err(fault) => {
                                    let at = self.resolved(named.as_str());
                                    if !self.used.iter().any(|(path, _)| *path == at) {
                                        self.used.push((at, [0; 32]));
                                    }
                                    Some(fault)
                                }
                            }
                        }
                        _ => Some((
                            codes::E0749,
                            args[0].span,
                            "the path of `include_bytes`/`include_str` must be a string literal"
                                .to_string(),
                        )),
                    }
                } else {
                    Some((
                        codes::E0749,
                        span,
                        "`include_bytes` and `include_str` take one string literal".to_string(),
                    ))
                };
                if let Some((code, at, message)) = fault {
                    self.sink.emit(Diagnostic::error(code, at, message));
                }
                return;
            }
        }
        match &mut expr.kind {
            ExprKind::Lit(_)
            | ExprKind::Path(..)
            | ExprKind::Continue(_)
            | ExprKind::Underscore => {}
            ExprKind::Unary(_, inner)
            | ExprKind::Deref(inner)
            | ExprKind::Try(inner)
            | ExprKind::Ref(_, inner)
            | ExprKind::Cast(inner, _)
            | ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _) => self.expr(inner),
            ExprKind::Binary(_, left, right)
            | ExprKind::Assign(_, left, right)
            | ExprKind::Index(left, right) => {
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
            ExprKind::ArrayRepeat(value, count) => {
                self.expr(value);
                self.expr(count);
            }
            ExprKind::StructLit(_, _, fields, base) => {
                for (_, value) in fields {
                    self.expr(value);
                }
                if let Some(base) = base {
                    self.expr(base);
                }
            }
            ExprKind::Block(block) => self.block(block),
            ExprKind::If(cond, then, otherwise) => {
                self.expr(cond);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise);
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                self.expr(scrutinee);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expr(guard);
                    }
                    self.block(&mut arm.body);
                }
            }
            ExprKind::Loop(_, body) | ExprKind::While(_, _, body) | ExprKind::Unsafe(body) => {
                self.block(body);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                self.cond_parts(parts);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise);
                }
            }
            ExprKind::WhileChain(_, parts, body) => {
                self.cond_parts(parts);
                self.block(body);
            }
            ExprKind::For(_, _, iter, body) => {
                self.expr(iter);
                self.block(body);
            }
            ExprKind::Closure(_, _, _, body) => self.block(body),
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
        }
    }

    fn cond_parts(&mut self, parts: &mut [CondPart]) {
        for part in parts {
            match part {
                CondPart::Expr(value) | CondPart::Let(_, value) => self.expr(value),
            }
        }
    }

    /// The file that `path` names here; an absolute path stays as it is.
    fn resolved(&self, path: &str) -> PathBuf {
        self.dir.join(path)
    }

    /// The literal `path` names, read now.
    fn read(&mut self, which: Include, path: &str, at: Span) -> Result<Lit, (Code, Span, String)> {
        let resolved = self.resolved(path);
        let meta = match std::fs::metadata(&resolved) {
            Ok(meta) => meta,
            Err(why) => {
                return Err((
                    codes::E0750,
                    at,
                    format!("`{}` cannot be read: {why}", resolved.display()),
                ));
            }
        };
        if meta.len() > LIMIT {
            return Err((
                codes::E0750,
                at,
                format!(
                    "`{}` is {} bytes, larger than the {} MiB limit",
                    resolved.display(),
                    meta.len(),
                    LIMIT >> 20
                ),
            ));
        }
        let cannot = |why: std::io::Error| {
            (
                codes::E0750,
                at,
                format!("`{}` cannot be read: {why}", resolved.display()),
            )
        };
        if which == Include::Bytes {
            if let Some(bytes) = self.bytes.get(&resolved) {
                return Ok(Lit::ByteStr(bytes.clone()));
            }
            // Read straight into the shared buffer the literal keeps, so the
            // bytes are never held twice.
            let mut bytes: Arc<[u8]> = std::iter::repeat_n(0, meta.len() as usize).collect();
            let mut file = std::fs::File::open(&resolved).map_err(cannot)?;
            if let Some(buffer) = Arc::get_mut(&mut bytes) {
                file.read_exact(buffer).map_err(cannot)?;
            }
            self.used
                .push((resolved.clone(), Sha256::digest(&bytes).into()));
            self.bytes.insert(resolved, bytes.clone());
            return Ok(Lit::ByteStr(bytes));
        }
        let bytes = std::fs::read(&resolved).map_err(cannot)?;
        self.used
            .push((resolved.clone(), Sha256::digest(&bytes).into()));
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Lit::Str(text)),
            Err(_) => Err((
                codes::E0751,
                at,
                format!(
                    "`{}` is not valid UTF-8; use `include_bytes` for binary data",
                    resolved.display()
                ),
            )),
        }
    }
}

/// Which include the callee path names, when it names one.
fn include_of(callee: &Expr) -> Option<Include> {
    let ExprKind::Path(path, _) = &callee.kind else {
        return None;
    };
    let name = path.segments.last()?.name.as_str();
    // `include_bytes`, `std::include_bytes`, `std::include::include_bytes`.
    let known = match name {
        "include_bytes" => Include::Bytes,
        "include_str" => Include::Str,
        _ => return None,
    };
    if path.segments.len() > 1 {
        let first = path.segments.first()?.name.as_str();
        if first != "std" {
            return None;
        }
    }
    Some(known)
}
