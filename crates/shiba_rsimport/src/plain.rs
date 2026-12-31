//! R56: whether a build script is plain enough to convert: one `main` of simple statements.
//! What is not on the lists here leaves the script out.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Component, Path};

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens as _;
use syn::punctuated::Punctuated;
use syn::{BinOp, Expr, Lit, Pat, Stmt, UnOp, UseTree};

use crate::rules::{arguments, range};
use crate::scripts::{library, string, walk};
use crate::shown;

/// Why a script is left out, and where in its text.
pub type No = (usize, String);

/// What a variable is in `build.shiba`.
pub enum Given {
    OutDir,
    PackageDir,
    /// On one line, and always there.
    Word,
    /// Only whether it is there is known.
    Flag,
    /// Not what the Rust script gets, with the reason.
    Other(&'static str),
}

/// What is known of a value. An `Option` or `Result` is not told from what it holds.
#[derive(Clone, PartialEq)]
enum Value {
    Text(String),
    /// Below `OUT_DIR`, and whether it is a name in it.
    Out(bool),
    /// Below the package's directory.
    Home(String),
    Word,
    Flag,
    Truth,
    Unit,
    Any,
    /// Of `tauri-build`.
    Crate,
    /// `include_str!` in what goes, with its path from the script.
    Included(String),
}

/// A path that a script gives: from the package's directory, or from where the linker runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Package(String),
    Linker(String),
}

/// A `println!("cargo:key=value")`.
pub struct Say {
    /// The statement.
    pub place: Range<usize>,
    /// The name of the macro.
    pub name: Range<usize>,
    pub literal: Range<usize>,
    /// The line without its blanks.
    pub text: String,
    pub key: String,
    pub value: String,
    /// The value with the paths that its holes stand for, if it ends in one: what is before it,
    /// and the path.
    pub path: Option<(String, Place)>,
    /// Whether `main` always gets here.
    pub is_sure: bool,
    /// Whether a condition for this is on more than the system.
    pub is_odd: bool,
}

/// `env::var("NAME")`.
pub struct Read {
    pub call: Range<usize>,
    pub literal: Range<usize>,
    pub name: String,
    pub is_os: bool,
    /// The call with `.is_ok()` or the like after it, and whether that asks if it is set.
    pub asks: Option<(Range<usize>, bool)>,
}

/// A statement about `tauri-build`.
pub struct Own {
    pub place: Range<usize>,
    /// Whether it is the value of `main`.
    pub is_value: bool,
}

/// What the script gives `tauri-build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Text(String),
    /// A path from the package's directory.
    Home(String),
    /// A file whose text it is, by its path from the script.
    Included(String),
    /// A value of `tauri-build` itself.
    Own,
    Other,
}

/// A function or method of `tauri-build` that is called.
#[derive(Debug, Clone)]
pub struct Setting {
    pub at: usize,
    pub name: String,
    pub first: Option<What>,
    /// As for [`Say`].
    pub is_odd: bool,
}

#[derive(Default)]
pub struct Plain {
    pub says: Vec<Say>,
    pub reads: Vec<Read>,
    pub own: Vec<Own>,
    pub settings: Vec<Setting>,
    /// The `use` of it.
    pub imports: Vec<Range<usize>>,
    /// The files that it reads, from the package's directory.
    pub files: Vec<(usize, String)>,
    /// Whether it writes, reads or may fail.
    pub acts: bool,
}

impl Plain {
    /// The variables that it always sets to one text.
    pub fn given(&self) -> BTreeMap<String, String> {
        let mut given = BTreeMap::new();
        let mut many = BTreeSet::new();
        for say in self.says.iter().filter(|say| say.key == "rustc-env") {
            let (name, value) = say.value.split_once('=').unwrap_or((&say.value, ""));
            // Any may be the one that is made.
            if name.contains('{') {
                return BTreeMap::new();
            }
            let is_text = say.is_sure && !value.contains(['{', '}']);
            let is_new = many.insert(name.to_string());
            given.remove(name);
            if is_new && is_text && say.value.contains('=') {
                given.insert(name.to_string(), value.to_string());
            }
        }
        given
    }
}

pub struct Script<'a> {
    pub text: &'a str,
    /// The names of `tauri-build` in the code.
    pub crates: Vec<String>,
    pub vars: &'a dyn Fn(&str) -> Given,
    /// Whether a file is there; an error if it cannot be copied.
    pub file: &'a dyn Fn(&str) -> Result<bool, String>,
}

pub fn read(script: &Script<'_>, file: &syn::File) -> Result<Plain, No> {
    let mut check = Check {
        script,
        uses: BTreeMap::new(),
        names: Vec::new(),
        depth: 0,
        is_lost: false,
        is_given: false,
        odd: Vec::new(),
        is_odd: false,
        found: Plain::default(),
    };
    check.attributes()?;
    let mut main = None;
    for item in &file.items {
        match item {
            syn::Item::Use(item) => {
                let mut head = Vec::new();
                check.uses(&item.tree, &mut head)?;
                if head
                    .first()
                    .is_some_and(|head| script.crates.contains(head))
                {
                    check.found.imports.push(range(item));
                }
            }
            syn::Item::Fn(item) if item.sig.ident == "main" && main.is_none() => main = Some(item),
            item => return no(item, "it has more than `use` and one `fn main`"),
        }
    }
    let Some(main) = main else {
        return Err((0, "it has no `fn main` of its own".to_string()));
    };
    let sig = &main.sig;
    let is_safe = matches!(sig.safety, syn::Safety::Default);
    if sig.asyncness.is_some() || !is_safe || !sig.generics.params.is_empty() {
        return no(sig, "its `fn main` is no plain function");
    }
    check.block(&main.block)?;
    let is_result = !matches!(sig.output, syn::ReturnType::Default);
    if let (Some(Stmt::Expr(last, None)), true) = (main.block.stmts.last(), is_result) {
        let place = range(last);
        for own in &mut check.found.own {
            own.is_value = own.place == place;
        }
    }
    Ok(check.found)
}

fn no<T>(place: &impl syn::spanned::Spanned, why: impl Into<String>) -> Result<T, No> {
    Err((range(place).start, why.into()))
}

/// Whether `path` goes down only.
pub fn is_below(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && (Path::new(path).components()).all(|part| matches!(part, Component::Normal(_)))
}

/// The names in the holes of a format string, empty for the next argument; `None` for one with
/// a format or a number.
fn holes(text: &str) -> Option<Vec<String>> {
    let text = text.replace("{{", "").replace("}}", "");
    let holes = text.split('{').skip(1).map(|hole| {
        let name = hole.split('}').next()?;
        let plain = |ch: char| ch == '_' || ch.is_alphanumeric();
        let is_name = name.chars().all(plain) && !name.starts_with(|ch: char| ch.is_numeric());
        is_name.then(|| name.to_string())
    });
    holes.collect()
}

struct Check<'a> {
    script: &'a Script<'a>,
    /// What each name of a `use` stands for.
    uses: BTreeMap<String, String>,
    names: Vec<(String, Value)>,
    /// How many `if`s this is in.
    depth: usize,
    /// Whether this is in what may go, so that nothing may be done here.
    is_lost: bool,
    /// Whether this is given to `tauri-build`, which may take the text of a file.
    is_given: bool,
    /// The names whose values are about more than the system.
    odd: Vec<String>,
    /// Whether a condition around this is.
    is_odd: bool,
    found: Plain,
}

impl Check<'_> {
    fn attributes(&self) -> Result<(), No> {
        let mut found = None;
        let tokens = self.script.text.parse::<TokenStream>().unwrap_or_default();
        walk(tokens, &mut |all, at| {
            let mut next = all[at + 1..].iter();
            if !matches!(&all[at], TokenTree::Punct(mark) if mark.as_char() == '#') {
                return;
            }
            let group = next.find(|one| !matches!(one, TokenTree::Punct(_)));
            let name = match group {
                Some(TokenTree::Group(group)) => group.stream().into_iter().next(),
                _ => None,
            };
            let name = name.map(|name| name.to_string()).unwrap_or_default();
            if !["allow", "deny", "doc", "expect", "forbid", "warn"].contains(&name.as_str()) {
                let why = format!("it has the attribute `{}`", shown(&name));
                found.get_or_insert((all[at].span().byte_range().start, why));
            }
        });
        found.map_or(Ok(()), Err)
    }

    fn uses(&mut self, tree: &UseTree, above: &mut Vec<String>) -> Result<(), No> {
        let name = match tree {
            UseTree::Path(path) => path.ident.to_string(),
            UseTree::Name(name) => name.ident.to_string(),
            UseTree::Group(group) if !above.is_empty() => {
                let length = above.len();
                for one in &group.items {
                    self.uses(one, above)?;
                    above.truncate(length);
                }
                return Ok(());
            }
            _ => return no(tree, "it has a `use` with `*`, `as` or no first name"),
        };
        if above.is_empty() && name != "std" && !self.script.crates.contains(&name) {
            let why = format!("it uses `{}`, which is not of `std`", shown(&name));
            return no(tree, why);
        }
        if name != "self" {
            above.push(name);
        }
        if let UseTree::Path(path) = tree {
            return self.uses(&path.tree, above);
        }
        let last = above.last().cloned().unwrap_or_default();
        self.uses.insert(last, above.join("::"));
        Ok(())
    }

    fn block(&mut self, block: &syn::Block) -> Result<(), No> {
        let before = self.names.len();
        for stmt in &block.stmts {
            let place = range(stmt);
            let value = match stmt {
                Stmt::Local(local) => {
                    let init = local.init.as_ref().filter(|init| init.diverge.is_none());
                    let (Pat::Ident(name), Some(init)) = (&local.pat, init) else {
                        return no(stmt, "it has a `let` that is more than a name and a value");
                    };
                    if name.by_ref.is_some() || name.subpat.is_some() {
                        return no(stmt, "it has a `let` that is more than a name and a value");
                    }
                    let name = name.ident.to_string();
                    if self.uses.contains_key(&name) || self.names.iter().any(|(is, _)| *is == name)
                    {
                        let why = format!("it gives the name `{}` twice", shown(&name));
                        return no(stmt, why);
                    }
                    let value = self.value(&init.expr)?;
                    if self.asks_more(&init.expr) {
                        self.odd.push(name.clone());
                    }
                    self.names.push((name, value.clone()));
                    value
                }
                Stmt::Macro(call) => {
                    self.tell(&call.mac, place.clone())?;
                    Value::Unit
                }
                Stmt::Expr(Expr::Macro(call), _) => {
                    self.tell(&call.mac, place.clone())?;
                    Value::Unit
                }
                Stmt::Expr(Expr::If(one), _) => {
                    self.branches(one)?;
                    Value::Unit
                }
                Stmt::Expr(Expr::Assign(one), _) => {
                    // Only one that goes, so that a name stands for one value.
                    let (old, new) = (self.value(&one.left)?, self.value(&one.right)?);
                    if !matches!(*one.left, Expr::Path(_)) || !matches!(old, Value::Crate) {
                        return no(stmt, "it assigns a value");
                    }
                    if old != new {
                        return no(stmt, "it assigns another kind of value");
                    }
                    new
                }
                Stmt::Expr(expr, _) => self.value(expr)?,
                Stmt::Item(_) => return no(stmt, "it has an item in `main`"),
            };
            match value {
                Value::Flag => return no(stmt, "it keeps a variable that may not be there"),
                Value::Crate => self.found.own.push(Own {
                    place,
                    is_value: false,
                }),
                _ => {}
            }
        }
        self.names.truncate(before);
        Ok(())
    }

    fn branches(&mut self, one: &syn::ExprIf) -> Result<(), No> {
        if self.value(&one.cond)? != Value::Truth {
            return no(
                &one.cond,
                "it has an `if` that is not on the variables of cargo",
            );
        }
        self.depth += 1;
        let before = self.is_odd;
        self.is_odd |= self.asks_more(&one.cond);
        self.block(&one.then_branch)?;
        match one.else_branch.as_ref().map(|(_, other)| &**other) {
            None => {}
            Some(Expr::If(other)) => self.branches(other)?,
            Some(Expr::Block(other)) if other.label.is_none() => self.block(&other.block)?,
            Some(other) => return no(other, "it has an `else` that is no block"),
        }
        self.depth -= 1;
        self.is_odd = before;
        Ok(())
    }

    /// Whether `expr` asks for more than the system that the build is for.
    fn asks_more(&self, expr: &Expr) -> bool {
        const WORDS: [&str; 4] = ["feature", "target_arch", "PROFILE", "CARGO_CFG_TARGET_ARCH"];
        let mut found = false;
        walk(expr.to_token_stream(), &mut |all, at| {
            let word = string(&all[at]).unwrap_or_else(|| all[at].to_string());
            found |= WORDS.contains(&&*word)
                || word.starts_with("CARGO_FEATURE_")
                || self.odd.contains(&word);
        });
        found
    }

    /// Notes the call of `name` in `tauri-build` with the values `given`.
    fn setting(&mut self, at: usize, name: &str, given: &[Value]) {
        let first = given.first().map(|value| match value {
            Value::Text(text) => What::Text(text.clone()),
            Value::Home(path) => What::Home(path.clone()),
            Value::Included(path) => What::Included(path.clone()),
            Value::Crate => What::Own,
            _ => What::Other,
        });
        self.found.settings.push(Setting {
            at,
            name: name.to_string(),
            first,
            is_odd: self.is_odd,
        });
    }

    /// The value of what goes: nothing is done to get it.
    fn lost(&mut self, expr: &Expr) -> Result<Value, No> {
        let before = std::mem::replace(&mut self.is_lost, true);
        let value = self.value(expr);
        self.is_lost = before;
        value
    }

    /// The values that a call of `tauri-build` gets.
    fn given(&mut self, args: &Punctuated<Expr, syn::Token![,]>) -> Result<Vec<Value>, No> {
        let before = std::mem::replace(&mut self.is_given, true);
        let values = args.iter().map(|one| self.lost(one)).collect();
        self.is_given = before;
        values
    }

    fn value(&mut self, expr: &Expr) -> Result<Value, No> {
        let value = match expr {
            Expr::Lit(one) => match &one.lit {
                Lit::Str(text) => Value::Text(text.value()),
                Lit::Bool(_) => Value::Truth,
                Lit::Char(_) | Lit::Int(_) => Value::Word,
                Lit::ByteStr(_) => Value::Any,
                _ => return no(expr, "it has a number or a text of another kind"),
            },
            Expr::Reference(one) if one.mutability.is_none() => self.value(&one.expr)?,
            Expr::Paren(one) => self.value(&one.expr)?,
            Expr::Tuple(one) if one.elems.is_empty() => Value::Unit,
            Expr::Path(path) => {
                let name = path.path.get_ident().map(ToString::to_string);
                let known = self.names.iter().find(|(is, _)| Some(is) == name.as_ref());
                match known {
                    Some((_, value)) => value.clone(),
                    None => return no(expr, "it uses a name that is not a `let` of `main`"),
                }
            }
            Expr::Array(list) => {
                for one in &list.elems {
                    let value = self.value(one)?;
                    if !self.is_lost && matches!(value, Value::Flag | Value::Crate) {
                        return no(one, "it has a list of values that are not known");
                    }
                }
                Value::Any
            }
            Expr::Try(one) => {
                let value = self.value(&one.expr)?;
                self.opened(expr, value)?
            }
            Expr::Macro(call) if call.mac.path.is_ident("cfg") => {
                let known = [
                    "all",
                    "any",
                    "feature",
                    "not",
                    "target_arch",
                    "target_env",
                    "target_family",
                    "target_os",
                    "unix",
                    "windows",
                ];
                let mut is_known = true;
                walk(call.mac.tokens.clone(), &mut |all, at| {
                    if let TokenTree::Ident(word) = &all[at] {
                        is_known &= known.iter().any(|known| word == known);
                    }
                });
                if !is_known {
                    return no(
                        expr,
                        "it asks a `cfg!` that shiba may answer in another way",
                    );
                }
                Value::Truth
            }
            Expr::Macro(call) if self.is_given && call.mac.path.is_ident("include_str") => {
                let given = arguments(&call.mac);
                match &given[..] {
                    [Expr::Lit(syn::ExprLit {
                        lit: Lit::Str(path),
                        ..
                    })] => Value::Included(path.value()),
                    _ => return Err(unknown(&call.mac)),
                }
            }
            Expr::Macro(call) => return Err(unknown(&call.mac)),
            Expr::Unary(one) if matches!(one.op, UnOp::Not(_)) => {
                if self.value(&one.expr)? != Value::Truth {
                    return no(expr, "it computes a value");
                }
                Value::Truth
            }
            Expr::Binary(one) => {
                let (a, b) = (self.value(&one.left)?, self.value(&one.right)?);
                let is_word = |one: &Value| matches!(one, Value::Text(_) | Value::Word);
                match one.op {
                    BinOp::And(_) | BinOp::Or(_) if (&a, &b) == (&Value::Truth, &Value::Truth) => {}
                    BinOp::Eq(_) | BinOp::Ne(_) if is_word(&a) && is_word(&b) => {}
                    _ => return no(expr, "it computes or compares a value"),
                }
                Value::Truth
            }
            Expr::Call(call) => self.call(call)?,
            Expr::MethodCall(call) => self.method(call)?,
            _ => return no(expr, "it has code of a kind that the import leaves"),
        };
        Ok(value)
    }

    /// After `?`, `unwrap` or `expect`.
    fn opened(&mut self, expr: &Expr, value: Value) -> Result<Value, No> {
        match value {
            Value::Flag => no(expr, "it needs a variable that may not be there"),
            value => {
                self.found.acts |= value == Value::Any;
                Ok(value)
            }
        }
    }

    fn call(&mut self, call: &syn::ExprCall) -> Result<Value, No> {
        let Expr::Path(path) = &*call.func else {
            return no(call, "it calls what is no function by name");
        };
        let mut name: Vec<String> = Vec::new();
        for part in &path.path.segments {
            if !part.arguments.is_empty() || path.qself.is_some() {
                return no(call, "it calls a function with a type");
            }
            name.push(part.ident.to_string());
        }
        if let Some(full) = self.uses.get(&name[0]) {
            name[0].clone_from(full);
        }
        let name = name.join("::");
        let head = name.split("::").next().unwrap_or_default();
        if self.script.crates.iter().any(|name| name == head) {
            let given = self.given(&call.args)?;
            let last = name.rsplit("::").next().unwrap_or_default();
            self.setting(range(call).start, last, &given);
            return Ok(Value::Crate);
        }
        let given: Vec<&Expr> = call.args.iter().collect();
        let is_file = name.starts_with("std::fs::");
        if is_file && self.is_lost {
            return no(call, "it reads or writes a file in what goes with cargo");
        }
        self.found.acts |= is_file;
        match (name.as_str(), &given[..]) {
            ("std::env::var" | "std::env::var_os", [one]) => {
                let is_os = name.ends_with("_os");
                self.variable(call, one, is_os)
            }
            (
                "Ok"
                | "Some"
                | "String::from"
                | "std::path::Path::new"
                | "std::path::PathBuf::from",
                [one],
            ) => self.value(one),
            ("Default::default", []) if self.is_lost => Ok(Value::Any),
            ("std::fs::read" | "std::fs::read_to_string", [one]) => self.file(one),
            ("std::fs::create_dir_all", [to]) => match self.value(to)? {
                Value::Out(_) => Ok(Value::Any),
                _ => no(call, OUTSIDE),
            },
            ("std::fs::write", [to, what]) => {
                let to = self.value(to)?;
                let what = self.value(what)?;
                if to != Value::Out(true) {
                    return no(call, OUTSIDE);
                }
                if matches!(what, Value::Flag | Value::Crate) {
                    return no(call, "it writes a value that is not known");
                }
                Ok(Value::Any)
            }
            ("std::fs::copy", [from, to]) => {
                self.file(from)?;
                match self.value(to)? {
                    Value::Out(true) => Ok(Value::Any),
                    _ => no(call, OUTSIDE),
                }
            }
            _ => no(call, format!("it uses `{}`", shown(&name))),
        }
    }

    fn variable(&mut self, call: &syn::ExprCall, name: &Expr, is_os: bool) -> Result<Value, No> {
        let Value::Text(text) = self.value(name)? else {
            return no(call, "it reads a variable whose name is not a text");
        };
        if !matches!(name, Expr::Lit(_)) {
            return no(call, "it reads a variable whose name is not a text");
        }
        let value = match (self.script.vars)(&text) {
            Given::OutDir => Value::Out(false),
            Given::PackageDir => Value::Home(String::new()),
            Given::Word => Value::Word,
            Given::Flag => Value::Flag,
            Given::Other(why) => {
                return no(call, format!("it reads `{}`, {why}", shown(&text)));
            }
        };
        self.found.reads.push(Read {
            call: range(call),
            literal: range(name),
            name: text,
            is_os,
            asks: None,
        });
        Ok(value)
    }

    /// A file that is read.
    fn file(&mut self, path: &Expr) -> Result<Value, No> {
        let (Value::Text(name) | Value::Home(name)) = self.value(path)? else {
            return no(path, "it reads a path that is not known");
        };
        let why = match (self.script.file)(&name) {
            Ok(true) => {
                self.found.files.push((range(path).start, name));
                return Ok(Value::Any);
            }
            Ok(false) => "which is not in the project".to_string(),
            Err(why) => why,
        };
        no(path, format!("it reads `{}`, {why}", shown(&name)))
    }

    fn method(&mut self, call: &syn::ExprMethodCall) -> Result<Value, No> {
        let of = self.value(&call.receiver)?;
        let whole = range(call);
        let name = call.method.to_string();
        if let Value::Crate = of {
            let given = self.given(&call.args)?;
            self.setting(range(&call.method).start, &name, &given);
            return Ok(of);
        }
        let mut given = Vec::new();
        for one in &call.args {
            given.push(self.value(one)?);
        }
        let is_word = |one: &Value| matches!(one, Value::Text(_) | Value::Word);
        match (name.as_str(), &given[..]) {
            ("unwrap", []) | ("expect", [Value::Text(_)]) => self.opened(&call.receiver, of),
            ("is_ok" | "is_some" | "is_err" | "is_none", []) if of != Value::Any => {
                let receiver = range(&*call.receiver);
                let last = self.found.reads.last_mut();
                let Some(read) = last.filter(|read| read.call == receiver) else {
                    return no(
                        call,
                        "it asks whether something is there that is no variable",
                    );
                };
                read.asks = Some((whole, matches!(name.as_str(), "is_ok" | "is_some")));
                Ok(Value::Truth)
            }
            (
                "as_bytes" | "as_deref" | "as_path" | "as_ref" | "as_str" | "clone" | "display"
                | "ok" | "to_owned" | "to_path_buf" | "to_str" | "to_string" | "to_string_lossy"
                | "unwrap_or_default",
                [],
            ) if of != Value::Flag => Ok(of),
            ("trim", []) if matches!(of, Value::Any | Value::Word) => Ok(of),
            ("join", [Value::Text(name)]) if is_below(name) => match of {
                Value::Out(_) => Ok(Value::Out(true)),
                Value::Home(path) if path.is_empty() => Ok(Value::Home(name.clone())),
                Value::Home(path) => Ok(Value::Home(format!("{path}/{name}"))),
                Value::Text(path) => Ok(Value::Text(format!("{path}/{name}"))),
                _ => no(call, "it joins a path that is not known"),
            },
            ("join", _) => no(call, "it joins a path with what may lead elsewhere"),
            ("contains" | "ends_with" | "starts_with", [one]) if is_word(&of) && is_word(one) => {
                Ok(Value::Truth)
            }
            ("is_empty", []) if is_word(&of) => Ok(Value::Truth),
            _ => no(
                call,
                format!("it uses `{}` in a way that the import leaves", shown(&name)),
            ),
        }
    }

    /// A macro that is a statement.
    fn tell(&mut self, call: &syn::Macro, place: Range<usize>) -> Result<(), No> {
        let name = call.path.get_ident().map(ToString::to_string);
        let name = name.unwrap_or_default();
        if !["eprintln", "panic", "println"].contains(&name.as_str()) {
            return Err(unknown(call));
        }
        let given = arguments(call);
        let first = call.tokens.clone().into_iter().next();
        let text = first.as_ref().map_or(Some(String::new()), string);
        let (Some(text), false) = (text, given.is_empty() && first.is_some()) else {
            return no(call, format!("it has a `{name}!` without a text"));
        };
        let is_line = name == "println";
        let line = text.trim();
        let told = line.strip_prefix("cargo::").or(line.strip_prefix("cargo:"));
        let mut values = Vec::new();
        for one in given.iter().skip(1) {
            values.push(if is_line {
                self.lost(one)?
            } else {
                self.value(one)?
            });
        }
        let is_gone = |value: &Value| matches!(value, Value::Flag | Value::Crate);
        let mut names = self.names.iter().filter(|(_, value)| is_gone(value));
        if values.iter().any(is_gone) || names.any(|(name, _)| text.contains(&format!("{{{name}")))
        {
            return no(call, "it prints what goes with cargo");
        }
        if !is_line {
            self.found.acts |= name == "panic";
            return Ok(());
        }
        let made = "it prints what is made when it runs";
        let holes = holes(&text).ok_or((range(call).start, made.to_string()))?;
        let Some(told) = told else {
            // It may be a line for cargo, or for shiba.
            if !holes.is_empty() || text.contains('\n') || line.starts_with("shiba:") {
                return no(call, made);
            }
            return Ok(());
        };
        let mut given = values.clone().into_iter();
        let filling: Vec<Option<Value>> = (holes.iter())
            .map(|hole| match hole.as_str() {
                "" => given.next(),
                name => (self.names.iter())
                    .find(|(known, _)| known == name)
                    .map(|(_, value)| value.clone()),
            })
            .collect();
        for hole in holes.iter().filter(|hole| !hole.is_empty()) {
            let known = self.names.iter().find(|(name, _)| name == hole);
            values.push(known.map_or(Value::Any, |(_, value)| value.clone()));
        }
        let plain = |ch: char| ch.is_ascii_alphanumeric() || "_-./".contains(ch);
        let is_known = values.iter().all(|value| match value {
            Value::Text(text) => text.chars().all(plain),
            Value::Out(_) | Value::Home(_) | Value::Word => true,
            _ => false,
        });
        let parts = told.split_once('=').filter(|(key, _)| !key.contains('{'));
        let (Some((key, value)), true, false) = (parts, is_known, text.trim().contains('\n'))
        else {
            return no(call, made);
        };
        if key == "rustc-link-search" || key == "rustc-link-lib" && library(value).is_none() {
            let why = format!("its `{key}` may not be of the system alone");
            return no(call, why);
        }
        self.found.says.push(Say {
            place,
            name: range(&call.path),
            literal: first
                .map(|first| first.span().byte_range())
                .unwrap_or_default(),
            text: line.to_string(),
            key: key.to_string(),
            value: value.to_string(),
            path: ending(value, &filling),
            is_sure: self.depth == 0,
            is_odd: self.is_odd,
        });
        Ok(())
    }
}

/// The path that `value` ends with after a `:`, where `filling` is what its holes stand for.
fn ending(value: &str, filling: &[Option<Value>]) -> Option<(String, Place)> {
    let (before, end) = value.split_once(':')?;
    if before.contains('{') || value.contains("{{") {
        return None;
    }
    let mut left = filling.iter();
    let mut parts = end.split('{');
    let mut path = parts.next()?.to_string();
    let mut is_home = false;
    for part in parts {
        let (_, text) = part.split_once('}')?;
        match left.next()?.as_ref()? {
            Value::Home(home) if path.is_empty() => {
                is_home = true;
                path.push_str(home);
            }
            Value::Text(text) => path.push_str(text),
            _ => return None,
        }
        path.push_str(text);
    }
    let place = if is_home {
        Place::Package(path.trim_start_matches('/').to_string())
    } else {
        Place::Linker(path)
    };
    Some((before.to_string(), place))
}

const OUTSIDE: &str = "it writes to what is not known to be a name in `OUT_DIR`, the only place \
                       where a `build.shiba` may write";

fn unknown(call: &syn::Macro) -> No {
    let name = call.path.segments.last().map(|part| part.ident.to_string());
    let name = shown(&name.unwrap_or_default());
    let why = if name.starts_with("include") || name.ends_with("env") {
        format!("it has `{name}!`, which reads something when it is compiled")
    } else {
        format!("it uses `{name}!`")
    };
    (range(call).start, why)
}
