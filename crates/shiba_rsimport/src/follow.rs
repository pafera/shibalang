//! R56: follows a build script from `main` to all it reaches. Only what is known to do the
//! same as `build.shiba` passes: what is not on the lists here leaves the script out.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use proc_macro2::{Span, TokenTree};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Lit, Pat, Stmt, Token};

use crate::rules::arguments;
use crate::scripts::{main_of, walk, OUT};
use crate::{shown, tree};

/// Why a script is left out, and the line, or 0.
pub type Refused = (usize, String);

/// What a variable is in `build.shiba`.
pub enum Given {
    OutDir,
    PackageDir,
    /// One of these.
    Texts(Vec<String>),
    /// On one line, and there when cargo's is.
    Word,
    /// Cargo sets it, and nothing here does.
    Gone,
    /// It is the user's.
    Own,
}

pub struct Script<'a> {
    pub text: &'a str,
    /// The modules in files, by name.
    pub modules: &'a [(String, String)],
    pub vars: &'a dyn Fn(&str) -> Given,
    /// Where `env::var` of a literal is rewritten.
    pub read: BTreeSet<usize>,
    /// Checks a file that is read, from the package's directory. `Ok(false)`: there is none.
    pub file: &'a dyn Fn(&str) -> Result<bool, String>,
    /// Whether it is a directory.
    pub directory: &'a dyn Fn(&str) -> bool,
}

#[derive(Debug, Default)]
pub struct Found {
    /// The files that it reads, with the line in the script.
    pub files: Vec<(usize, String)>,
    /// The variables that it always sets to a text for the code.
    pub given: BTreeMap<String, String>,
    /// Whether it may set others than those that it names.
    pub sets_more: bool,
    /// The libraries that it always links.
    pub links: BTreeSet<String>,
}

/// What is known of a value. A wrapper as `Option` is not told from what it holds.
#[derive(Clone, PartialEq, Eq)]
enum Kind {
    /// What does not come back, as `return`.
    Never,
    Texts(BTreeSet<String>),
    /// `OUT_DIR`, or the package's directory, with one of these after it.
    Out(BTreeSet<String>),
    Home(BTreeSet<String>),
    List(Box<Val>),
    Tuple(Vec<Val>),
    /// No line break is in it.
    Word,
    /// Nor in this, as far as one can expect of a variable.
    Line,
    Any,
}

#[derive(Clone, PartialEq, Eq)]
struct Val {
    kind: Kind,
    /// The variable without which this is an error or `None`.
    missing: Option<String>,
    /// The variable of cargo that this comes from and that is not set here.
    gone: Option<String>,
}

const MANY: usize = 200;
const STEPS: usize = 50_000;
const DEPTH: usize = 24;
const CARGO: &str = "cargo:";

type Set = BTreeSet<String>;

impl Val {
    fn new(kind: Kind) -> Val {
        Val {
            kind,
            missing: None,
            gone: None,
        }
    }

    fn any() -> Val {
        Val::new(Kind::Any)
    }

    fn text(text: impl Into<String>) -> Val {
        Val::new(Kind::Texts(Set::from([text.into()])))
    }

    fn with(&self, kind: Kind) -> Val {
        Val {
            kind,
            ..self.clone()
        }
    }

    fn is_never(&self) -> bool {
        self.kind == Kind::Never
    }

    /// Without what a check of it took away.
    fn there(mut self) -> Val {
        self.missing = None;
        self
    }

    fn hangs_on(&self) -> Option<String> {
        self.gone.clone().or(self.missing.clone())
    }

    fn join(self, other: Val) -> Val {
        if self.is_never() {
            return other;
        }
        if other.is_never() {
            return self;
        }
        let kind = match (self.kind, other.kind) {
            (a, b) if a == b => a,
            (Kind::Texts(a), Kind::Texts(b)) => set(Kind::Texts, a.into_iter().chain(b)),
            (Kind::Out(a), Kind::Out(b)) => set(Kind::Out, a.into_iter().chain(b)),
            (Kind::Home(a), Kind::Home(b)) => set(Kind::Home, a.into_iter().chain(b)),
            (Kind::List(a), Kind::List(b)) => Kind::List(Box::new(a.join(*b))),
            (Kind::Tuple(a), Kind::Tuple(b)) if a.len() == b.len() => {
                Kind::Tuple(a.into_iter().zip(b).map(|(a, b)| a.join(b)).collect())
            }
            (a, b) => plainer(plain(&a), plain(&b)),
        };
        Val {
            kind,
            missing: self.missing.or(other.missing),
            gone: self.gone.or(other.gone),
        }
    }
}

fn set(kind: fn(Set) -> Kind, all: impl Iterator<Item = String>) -> Kind {
    let all: Set = all.take(MANY + 1).collect();
    if all.len() > MANY {
        plain(&kind(all))
    } else {
        kind(all)
    }
}

/// What is left if only its line breaks count.
fn plain(kind: &Kind) -> Kind {
    match kind {
        Kind::Never => Kind::Never,
        Kind::Texts(all) if all.iter().any(|one| one.contains(['\n', '\r'])) => Kind::Any,
        Kind::Texts(_) | Kind::Out(_) | Kind::Home(_) | Kind::Word => Kind::Word,
        Kind::List(one) => plain(&one.kind),
        Kind::Tuple(all) => all
            .iter()
            .fold(Kind::Word, |kind, one| plainer(kind, plain(&one.kind))),
        Kind::Line => Kind::Line,
        Kind::Any => Kind::Any,
    }
}

fn plainer(a: Kind, b: Kind) -> Kind {
    match (a, b) {
        (Kind::Never, one) | (one, Kind::Never) => one,
        (Kind::Any, _) | (_, Kind::Any) => Kind::Any,
        (Kind::Line, _) | (_, Kind::Line) => Kind::Line,
        _ => Kind::Word,
    }
}

/// A value made of all of `of`.
fn made(of: &[&Val]) -> Val {
    let kind = of
        .iter()
        .fold(Kind::Word, |kind, one| plainer(kind, plain(&one.kind)));
    Val {
        kind,
        missing: None,
        gone: of.iter().find_map(|one| one.gone.clone()),
    }
}

/// `a` with `b` after it, as text.
fn joined(a: &Val, b: &Val) -> Val {
    let pairs = |a: &Set, b: &Set| -> Vec<String> {
        a.iter()
            .flat_map(|a| b.iter().map(move |b| format!("{a}{b}")))
            .take(MANY + 1)
            .collect()
    };
    let kind = match (&a.kind, &b.kind) {
        (Kind::Texts(a), Kind::Texts(b)) => set(Kind::Texts, pairs(a, b).into_iter()),
        (Kind::Out(a), Kind::Texts(b)) => set(Kind::Out, pairs(a, b).into_iter()),
        (Kind::Home(a), Kind::Texts(b)) => set(Kind::Home, pairs(a, b).into_iter()),
        // So that a text can start with a path.
        (Kind::Texts(a), other @ (Kind::Out(_) | Kind::Home(_)))
            if a.iter().all(String::is_empty) =>
        {
            other.clone()
        }
        _ => made(&[a, b]).kind,
    };
    Val {
        kind,
        ..made(&[a, b])
    }
}

/// `a.join(b)` of a path.
fn path(a: &Val, b: &Val) -> Val {
    let Kind::Texts(names) = &b.kind else {
        return made(&[a, b]);
    };
    if names.iter().any(|name| is_whole(name)) {
        return Val {
            kind: Kind::Any,
            ..made(&[a, b])
        };
    }
    let below = |name: &String| format!("/{name}");
    let next = b.with(set(Kind::Texts, names.iter().map(below)));
    match &a.kind {
        Kind::Texts(all) if all.iter().any(String::is_empty) => {
            if all.len() == 1 {
                b.clone()
            } else {
                made(&[a, b])
            }
        }
        _ => joined(a, &next),
    }
}

fn is_whole(path: &str) -> bool {
    path.starts_with(['/', '\\']) || path.contains(':')
}

struct Module<'a> {
    functions: HashMap<String, Vec<&'a syn::ItemFn>>,
    consts: HashMap<String, &'a Expr>,
    types: BTreeSet<String>,
    uses: HashMap<String, Vec<String>>,
}

/// One piece of what a format string gives.
enum Piece {
    Text(String),
    Value(Val),
}

/// The argument of a method.
enum Argument<'a> {
    Value(Val),
    /// A closure, or the name of a function.
    Call(&'a Expr),
}

struct Follow<'a, 's> {
    script: &'s Script<'s>,
    modules: HashMap<String, Module<'a>>,
    /// The module that is read, `""` for the script.
    at: String,
    scopes: Vec<BTreeMap<String, Val>>,
    returned: Vec<Val>,
    depth: usize,
    steps: usize,
    /// How many conditions are around.
    maybe: usize,
    /// Whether the function may have ended before.
    left: bool,
    /// The variable that a condition around hangs on.
    under: Option<String>,
    arguments: HashMap<*const syn::Macro, &'a [Expr]>,
    directories: Vec<(Span, String)>,
    /// The variables that it sets in another way than `Found::given`.
    others: BTreeSet<String>,
    found: Found,
}

type Done<T> = Result<T, Refused>;

/// Follows `main`.
pub fn follow(script: &Script<'_>) -> Done<Found> {
    let parse = |text: &str| {
        syn::parse_file(text).map_err(|why| {
            let line = why.span().start().line;
            (line, format!("it does not parse as Rust ({why})"))
        })
    };
    let own = tree::parse(script.text, parse)?;
    let mut files = Vec::new();
    for (name, text) in script.modules {
        let file = parse(text).map_err(|(_, why)| (0, of_module(name, &why)))?;
        files.push((name.clone(), file));
    }
    let mut follow = Follow {
        script,
        modules: HashMap::new(),
        at: String::new(),
        scopes: vec![BTreeMap::new()],
        returned: Vec::new(),
        depth: 0,
        steps: 0,
        maybe: 0,
        left: false,
        under: None,
        arguments: HashMap::new(),
        directories: Vec::new(),
        others: BTreeSet::new(),
        found: Found::default(),
    };
    follow.module("", &own.attrs, &own.items)?;
    for (name, file) in &files {
        follow.at.clone_from(name);
        follow.module(name, &file.attrs, &file.items)?;
    }
    follow.at = String::new();
    let Some(main) = main_of(&own).filter(|main| main.sig.asyncness.is_none()) else {
        return Err((0, "it has no `main` of its own".to_string()));
    };
    follow.block(&main.block)?;
    for (span, dir) in std::mem::take(&mut follow.directories) {
        let below = |(_, file): &(usize, String)| {
            tree_path(file).is_some_and(|file| {
                tree_path(&dir).is_some_and(|dir| file != dir && file.starts_with(dir))
            })
        };
        if !follow.found.files.iter().any(below) {
            let why = format!(
                "it asks for the directory `{}`, of which nothing is copied",
                shown(&dir)
            );
            return Err(follow.no(span, why));
        }
    }
    let mut found = follow.found;
    if found.sets_more {
        found.given.clear();
    }
    let others = follow.others;
    found.given.retain(|name, _| !others.contains(name));
    Ok(found)
}

fn tree_path(path: &str) -> Option<PathBuf> {
    crate::paths::normalize(Path::new(path))
}

fn of_module(name: &str, why: &str) -> String {
    format!("in its module `{}`, {why}", shown(name))
}

/// The names of `std` that a script may use without a path.
const PRELUDE: [&str; 26] = [
    "AsRef", "Box", "Default", "Err", "From", "Into", "None", "Ok", "Option", "Result", "Some",
    "String", "ToOwned", "ToString", "Vec", "char", "drop", "f64", "i32", "i64", "str", "u16",
    "u32", "u64", "u8", "usize",
];

/// Functions that give a value and do nothing else.
const PURE: [&str; 43] = [
    "BTreeMap::from",
    "BTreeMap::new",
    "BTreeSet::from",
    "BTreeSet::new",
    "Default::default",
    "Error::new",
    "Error::other",
    "HashMap::from",
    "HashMap::new",
    "HashMap::with_capacity",
    "HashSet::from",
    "HashSet::new",
    "HashSet::with_capacity",
    "String::default",
    "String::from_utf8",
    "String::from_utf8_lossy",
    "Vec::default",
    "Vec::new",
    "Vec::with_capacity",
    "VecDeque::new",
    "char::from",
    "char::from_digit",
    "char::from_u32",
    "cmp::max",
    "cmp::min",
    "f64::from",
    "i32::from",
    "i64::from",
    "i64::from_str_radix",
    "iter::empty",
    "iter::once",
    "iter::repeat",
    "mem::replace",
    "mem::swap",
    "mem::take",
    "str::from_utf8",
    "u16::from",
    "u16::from_str_radix",
    "u32::from",
    "u32::from_str_radix",
    "u64::from",
    "u64::from_str_radix",
    "usize::from",
];

/// Functions that give what they are given.
const SAME: [&str; 14] = [
    "Box::new",
    "BufReader::new",
    "BufWriter::new",
    "Cow::Borrowed",
    "Cow::Owned",
    "Cow::from",
    "Ok",
    "Option::Some",
    "OsString::from",
    "Path::new",
    "PathBuf::from",
    "Result::Ok",
    "Some",
    "String::from",
];

/// Methods that give what they are called on.
const KEEPS: [&str; 35] = [
    "as_deref",
    "as_os_str",
    "as_path",
    "as_ref",
    "as_slice",
    "as_str",
    "borrow",
    "by_ref",
    "clone",
    "cloned",
    "collect",
    "copied",
    "display",
    "into",
    "into_boxed_path",
    "into_iter",
    "into_os_string",
    "into_owned",
    "into_string",
    "iter",
    "map_err",
    "ok",
    "ok_or",
    "ok_or_else",
    "peekable",
    "rev",
    "to_owned",
    "to_path_buf",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_vec",
    "try_into",
    "into_bytes",
    "as_mut",
];

/// Methods that answer with a number or yes or no.
const ASKS: [&str; 27] = [
    "all",
    "any",
    "capacity",
    "cmp",
    "contains",
    "contains_key",
    "count",
    "ends_with",
    "eq",
    "eq_ignore_ascii_case",
    "is_absolute",
    "is_alphabetic",
    "is_alphanumeric",
    "is_ascii",
    "is_ascii_digit",
    "is_empty",
    "is_err",
    "is_none",
    "is_ok",
    "is_ok_and",
    "is_some",
    "is_some_and",
    "len",
    "ne",
    "position",
    "starts_with",
    "sum",
];

/// Other methods of values, which do nothing but give one.
const GIVES: [&str; 62] = [
    "abs",
    "and",
    "and_then",
    "as_bytes",
    "bytes",
    "chain",
    "char_indices",
    "chars",
    "checked_add",
    "checked_sub",
    "chunks",
    "clamp",
    "concat",
    "entry",
    "enumerate",
    "err",
    "extension",
    "file_name",
    "file_stem",
    "filter",
    "filter_map",
    "find",
    "find_map",
    "first",
    "flat_map",
    "flatten",
    "fold",
    "for_each",
    "get",
    "join",
    "keys",
    "last",
    "lines",
    "map",
    "map_or",
    "map_or_else",
    "max",
    "min",
    "next",
    "nth",
    "or",
    "or_else",
    "parent",
    "parse",
    "pow",
    "repeat",
    "replace",
    "rsplit",
    "saturating_sub",
    "skip",
    "split",
    "split_once",
    "split_whitespace",
    "splitn",
    "strip_prefix",
    "strip_suffix",
    "take",
    "then",
    "then_some",
    "values",
    "zip",
    "rsplit_once",
];

const TRIMS: [&str; 9] = [
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_lowercase",
    "to_uppercase",
    "trim",
    "trim_end",
    "trim_end_matches",
    "trim_start",
    "trim_start_matches",
];

/// Methods that change what they are called on.
const CHANGES: [&str; 32] = [
    "and_modify",
    "append",
    "clear",
    "dedup",
    "drain",
    "extend",
    "extend_from_slice",
    "flush",
    "get_or_insert_with",
    "insert",
    "insert_str",
    "or_default",
    "or_insert",
    "or_insert_with",
    "pop",
    "push",
    "push_back",
    "push_str",
    "read_line",
    "read_to_end",
    "read_to_string",
    "remove",
    "resize",
    "retain",
    "reverse",
    "set_extension",
    "set_file_name",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "truncate",
];

const WRITES: [&str; 3] = ["write", "write_all", "write_str"];

/// Constants of `std`, by their last two names; `*` is any.
const CONSTANTS: [&str; 9] = [
    "consts::*",
    "path::MAIN_SEPARATOR",
    "path::MAIN_SEPARATOR_STR",
    "ErrorKind::*",
    "u8::MAX",
    "u16::MAX",
    "u32::MAX",
    "i64::MAX",
    "usize::MAX",
];

const ATTRIBUTES: [&str; 11] = [
    "allow", "cfg", "cold", "derive", "deny", "doc", "expect", "inline", "must_use", "rustfmt",
    "warn",
];

const DERIVES: [&str; 9] = [
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Eq",
    "Hash",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

/// The variables that `Expr` gives another value, or may through `&mut`.
#[derive(Default)]
struct Changed(BTreeSet<String>);

impl Changed {
    fn root(&mut self, expr: &Expr) {
        self.0.extend(root(expr));
    }
}

impl<'ast> Visit<'ast> for Changed {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Assign(one) => self.root(&one.left),
            Expr::Binary(one) if is_assign(&one.op) => self.root(&one.left),
            Expr::Reference(one) if one.mutability.is_some() => self.root(&one.expr),
            Expr::MethodCall(call) if CHANGES.contains(&&*call.method.to_string()) => {
                self.root(&call.receiver);
            }
            _ => {}
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let all = arguments(call);
        if call.path.is_ident("write") || call.path.is_ident("writeln") {
            if let Some(first) = all.first() {
                self.root(first);
            }
        }
        for one in &all {
            self.visit_expr(one);
        }
    }
}

fn is_assign(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    )
}

/// The variable that a place is in.
fn root(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(path) => Some(path.path.get_ident()?.to_string()),
        Expr::Field(one) => root(&one.base),
        Expr::Index(one) => root(&one.expr),
        Expr::Paren(one) => root(&one.expr),
        Expr::Reference(one) => root(&one.expr),
        Expr::Unary(one) => root(&one.expr),
        Expr::MethodCall(one) => root(&one.receiver),
        _ => None,
    }
}

fn names(path: &syn::Path) -> Vec<String> {
    let name = |part: &syn::PathSegment| part.ident.to_string();
    path.segments.iter().map(name).collect()
}

impl<'a> Follow<'a, '_> {
    fn no(&self, span: Span, why: impl Into<String>) -> Refused {
        let why = why.into();
        if self.at.is_empty() {
            (span.start().line, why)
        } else {
            (0, of_module(&self.at, &why))
        }
    }

    fn unknown(&self, span: Span, what: &str) -> Refused {
        self.no(
            span,
            format!(
                "it uses `{}`, of which the import does not know what it does in a `{OUT}`",
                shown(what)
            ),
        )
    }

    /// What ends the script, if it hangs on a variable that may not be there.
    fn fails(&self, span: Span) -> Done<()> {
        match &self.under {
            Some(name) => Err(self.lacks(span, name)),
            None => Ok(()),
        }
    }

    fn lacks(&self, span: Span, name: &str) -> Refused {
        self.no(
            span,
            format!(
                "it fails without the variable `{}`, which a `{OUT}` may not have",
                shown(name)
            ),
        )
    }

    fn attributes(&self, all: &[syn::Attribute]) -> Done<bool> {
        let mut is_maybe = false;
        for one in all {
            let name = names(one.path()).swap_remove(0);
            if !ATTRIBUTES.contains(&name.as_str()) {
                return Err(self.unknown(one.span(), &format!("#[{name}]")));
            }
            is_maybe |= name == "cfg";
            if name == "derive" {
                let parse = Punctuated::<syn::Path, Token![,]>::parse_terminated;
                let all = one.parse_args_with(parse).unwrap_or_default();
                let known = |path: &&syn::Path| {
                    (path.segments.last())
                        .is_some_and(|last| DERIVES.contains(&&*last.ident.to_string()))
                };
                if let Some(other) = all.iter().find(|path| !known(path)) {
                    return Err(self.unknown(other.span(), &names(other).join("::")));
                }
            }
        }
        Ok(is_maybe)
    }

    fn module(
        &mut self,
        name: &str,
        attributes: &[syn::Attribute],
        items: &'a [syn::Item],
    ) -> Done<()> {
        self.attributes(attributes)?;
        self.modules.insert(
            name.to_string(),
            Module {
                functions: HashMap::new(),
                consts: HashMap::new(),
                types: BTreeSet::new(),
                uses: HashMap::new(),
            },
        );
        items.iter().try_for_each(|item| self.item(item))
    }

    /// Notes an item, wherever it is in its module.
    fn item(&mut self, item: &'a syn::Item) -> Done<()> {
        let at = self.at.clone();
        let twice = |own: &Self, span: Span, name: &str| {
            own.no(span, format!("`{}` is there twice", shown(name)))
        };
        match item {
            syn::Item::Fn(item) => {
                let is_maybe = self.attributes(&item.attrs)?;
                let name = item.sig.ident.to_string();
                if item.sig.asyncness.is_some() || !matches!(item.sig.safety, syn::Safety::Default)
                {
                    return Err(self.unknown(item.sig.span(), &name));
                }
                for stmt in &item.block.stmts {
                    self.items_in(stmt)?;
                }
                let module = self.modules.get_mut(&at).expect("a module");
                let all = module.functions.entry(name.clone()).or_default();
                all.push(item);
                if all.len() > 1 && !is_maybe {
                    return Err(twice(self, item.sig.ident.span(), &name));
                }
            }
            syn::Item::Const(syn::ItemConst {
                attrs, ident, expr, ..
            })
            | syn::Item::Static(syn::ItemStatic {
                attrs,
                ident,
                expr,
                mutability: syn::StaticMutability::None,
                ..
            }) => {
                self.attributes(attrs)?;
                let module = self.modules.get_mut(&at).expect("a module");
                if module.consts.insert(ident.to_string(), expr).is_some() {
                    return Err(twice(self, ident.span(), &ident.to_string()));
                }
            }
            syn::Item::Struct(syn::ItemStruct { attrs, ident, .. })
            | syn::Item::Enum(syn::ItemEnum { attrs, ident, .. }) => {
                self.attributes(attrs)?;
                let module = self.modules.get_mut(&at).expect("a module");
                module.types.insert(ident.to_string());
            }
            syn::Item::Type(item) => {
                self.attributes(&item.attrs)?;
            }
            syn::Item::Use(item) => {
                self.attributes(&item.attrs)?;
                self.uses(&item.tree, &mut Vec::new())?;
            }
            syn::Item::Mod(item) => {
                self.attributes(&item.attrs)?;
                let name = item.ident.to_string();
                let has = self.script.modules.iter().any(|(own, _)| *own == name);
                let is_cfg = item.attrs.iter().any(|one| one.path().is_ident("cfg"));
                if item.content.is_some() || !at.is_empty() || !has || is_cfg {
                    return Err(self.unknown(item.ident.span(), &format!("mod {name}")));
                }
            }
            other => {
                let what = match other {
                    syn::Item::Impl(_) => "impl",
                    syn::Item::Macro(_) => "macro_rules",
                    syn::Item::Trait(_) => "trait",
                    syn::Item::ExternCrate(_) => "extern crate",
                    syn::Item::ForeignMod(_) => "extern",
                    _ => "an item",
                };
                return Err(self.unknown(other.span(), what));
            }
        }
        Ok(())
    }

    fn items_in(&mut self, stmt: &'a Stmt) -> Done<()> {
        struct Items<'ast>(Vec<&'ast syn::Item>);
        impl<'ast> Visit<'ast> for Items<'ast> {
            fn visit_item(&mut self, item: &'ast syn::Item) {
                self.0.push(item);
            }
        }
        let mut items = Items(Vec::new());
        items.visit_stmt(stmt);
        items.0.into_iter().try_for_each(|item| self.item(item))
    }

    fn uses(&mut self, tree: &syn::UseTree, above: &mut Vec<String>) -> Done<()> {
        let (name, last) = match tree {
            syn::UseTree::Path(path) => {
                above.push(path.ident.to_string());
                self.uses(&path.tree, above)?;
                above.pop();
                return Ok(());
            }
            syn::UseTree::Group(group) => {
                return (group.items.iter()).try_for_each(|one| self.uses(one, above));
            }
            syn::UseTree::Glob(star) => {
                return if above.last().is_some_and(|last| last == "prelude") && above[0] == "std" {
                    Ok(())
                } else {
                    Err(self.unknown(star.span(), &format!("{}::*", above.join("::"))))
                };
            }
            syn::UseTree::Name(name) => (name.ident.to_string(), name.ident.to_string()),
            syn::UseTree::Rename(name) => (name.rename.to_string(), name.ident.to_string()),
        };
        let mut whole = above.clone();
        let name = if last == "self" {
            if name == "self" {
                above.last().cloned().unwrap_or_default()
            } else {
                name
            }
        } else {
            whole.push(last);
            name
        };
        let module = self.modules.get_mut(&self.at).expect("a module");
        let old = module.uses.insert(name.clone(), whole.clone());
        if old.is_some_and(|old| old != whole) {
            return Err(self.no(
                tree.span(),
                format!("`{}` has two meanings in it", shown(&name)),
            ));
        }
        Ok(())
    }

    /// Whole names: `std::..`, `crate::<module>::..`, or one that every program has.
    fn resolved(&self, path: &[String]) -> Option<Vec<String>> {
        let mut path = path.to_vec();
        let module = &self.modules[&self.at];
        let is_own = |name: &String| {
            module.functions.contains_key(name)
                || module.consts.contains_key(name)
                || module.types.contains(name)
        };
        if !is_own(&path[0]) {
            if let Some(whole) = module.uses.get(&path[0]) {
                path.splice(..1, whole.iter().cloned());
            }
        }
        let within = |module: &str, rest: &[String]| {
            let head = ["crate".to_string(), module.to_string()];
            Some(head.iter().chain(rest).cloned().collect())
        };
        let is_module = |name: &String| self.script.modules.iter().any(|(own, _)| own == name);
        match path[0].as_str() {
            "std" | "core" | "alloc" => {
                path[0] = "std".to_string();
                Some(path)
            }
            "self" => within(&self.at, &path[1..]),
            "crate" | "super" if path.len() > 2 && is_module(&path[1]) => {
                within(&path[1], &path[2..])
            }
            "crate" | "super" => within("", &path[1..]),
            _ if is_own(&path[0]) => within(&self.at, &path),
            _ if is_module(&path[0]) && self.at.is_empty() => within(&path[0], &path[1..]),
            name if PRELUDE.contains(&name) => Some(path),
            _ => None,
        }
    }

    fn local(&self, name: &str) -> Option<&Val> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn bind(&mut self, name: String, value: Val) {
        let scope = self.scopes.last_mut().expect("a scope");
        scope.insert(name, value);
    }

    fn assign(&mut self, name: &str, mut value: Val) {
        value.gone = value.gone.or(self.under.clone());
        let mut scopes = self.scopes.iter_mut().rev();
        if let Some(old) = scopes.find_map(|scope| scope.get_mut(name)) {
            *old = value;
        }
    }

    /// Nothing is known any more of the variable `name`.
    fn forget(&mut self, name: &str) {
        if let Some(old) = self.local(name).cloned() {
            self.assign(name, old.with(Kind::Any));
        }
    }

    /// `do_it` under a condition, which hangs on `on`.
    fn under<T>(
        &mut self,
        on: Option<String>,
        do_it: impl FnOnce(&mut Self) -> Done<T>,
    ) -> Done<T> {
        let old = self.under.clone();
        self.under = on.or(old.clone());
        self.maybe += 1;
        let done = do_it(self);
        self.maybe -= 1;
        self.under = old;
        done
    }

    /// What the variables are if `scopes` or those now may hold.
    fn or(&mut self, scopes: Vec<BTreeMap<String, Val>>) {
        for (own, other) in self.scopes.iter_mut().zip(scopes) {
            for (name, value) in other {
                let both = match own.remove(&name) {
                    Some(old) => old.join(value),
                    None => value,
                };
                own.insert(name, both);
            }
        }
    }

    /// `do_it` any number of times; `changes` are what it changes.
    fn repeated(
        &mut self,
        changes: &Changed,
        on: Option<String>,
        do_it: impl FnOnce(&mut Self) -> Done<Val>,
    ) -> Done<Val> {
        for name in &changes.0 {
            self.forget(name);
        }
        let before = self.scopes.clone();
        self.scopes.push(BTreeMap::new());
        let value = self.under(on, do_it)?;
        self.scopes.pop();
        self.or(before);
        Ok(value)
    }

    fn block(&mut self, block: &'a syn::Block) -> Done<Val> {
        self.scopes.push(BTreeMap::new());
        let mut value = Val::any();
        for stmt in &block.stmts {
            value = self.stmt(stmt)?;
            if value.is_never() {
                break;
            }
        }
        if !value.is_never()
            && !matches!(
                block.stmts.last(),
                Some(Stmt::Expr(_, None) | Stmt::Macro(_))
            )
        {
            value = Val::any();
        }
        self.scopes.pop();
        Ok(value)
    }

    fn stmt(&mut self, stmt: &'a Stmt) -> Done<Val> {
        let attributes: &[syn::Attribute] = match stmt {
            Stmt::Local(local) => &local.attrs,
            Stmt::Macro(call) => &call.attrs,
            Stmt::Expr(expr, _) => attributes_of(expr),
            Stmt::Item(_) => return Ok(Val::any()),
        };
        if self.attributes(attributes)? {
            let before = self.scopes.clone();
            let value = self.under(None, |own| own.bare(stmt))?;
            if value.is_never() {
                self.scopes = before;
            } else {
                self.or(before);
            }
            return Ok(Val::any());
        }
        self.bare(stmt)
    }

    fn bare(&mut self, stmt: &'a Stmt) -> Done<Val> {
        match stmt {
            Stmt::Local(local) => {
                let Some(init) = &local.init else {
                    self.pattern(&local.pat, &Val::any());
                    return Ok(Val::any());
                };
                let value = self.eval(&init.expr)?;
                if value.is_never() {
                    return Ok(value);
                }
                if let Some((_, other)) = &init.diverge {
                    let before = self.scopes.clone();
                    self.under(value.hangs_on(), |own| own.eval(other))?;
                    self.scopes = before;
                }
                self.pattern(&local.pat, &value);
                Ok(Val::any())
            }
            Stmt::Expr(expr, _) => self.eval(expr),
            Stmt::Macro(call) => self.makro(&call.mac),
            Stmt::Item(_) => Ok(Val::any()),
        }
    }

    fn pattern(&mut self, pat: &Pat, value: &Val) {
        match (pat, &value.kind) {
            (Pat::Ident(one), _) => self.bind(one.ident.to_string(), value.clone()),
            (Pat::Type(one), _) => self.pattern(&one.pat, value),
            (Pat::Paren(one), _) => self.pattern(&one.pat, value),
            (Pat::Reference(one), _) => self.pattern(&one.pat, value),
            (Pat::Tuple(all), Kind::Tuple(values)) if all.elems.len() == values.len() => {
                for (pat, one) in all.elems.iter().zip(values) {
                    let gone = one.gone.clone().or(value.gone.clone());
                    let one = Val {
                        gone,
                        ..one.clone()
                    };
                    self.pattern(pat, &one);
                }
            }
            (Pat::TupleStruct(one), _) if one.elems.len() == 1 => {
                let last = one.path.segments.last();
                let last = last.map(|last| last.ident.to_string()).unwrap_or_default();
                let held = match last.as_str() {
                    "Ok" | "Some" => value.clone().there(),
                    // The text of an error.
                    "Err" => value.with(Kind::Line).there(),
                    _ => value.with(Kind::Any).there(),
                };
                self.pattern(&one.elems[0], &held);
            }
            _ => {
                struct Names(Vec<String>);
                impl<'ast> Visit<'ast> for Names {
                    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
                        self.0.push(name.ident.to_string());
                        visit::visit_pat_ident(self, name);
                    }
                }
                let mut names = Names(Vec::new());
                names.visit_pat(pat);
                for name in names.0 {
                    self.bind(name, value.with(plain(&value.kind)).there());
                }
            }
        }
    }

    fn all(&mut self, all: impl IntoIterator<Item = &'a Expr>) -> Done<Vec<Val>> {
        all.into_iter().map(|one| self.eval(one)).collect()
    }

    fn eval(&mut self, expr: &'a Expr) -> Done<Val> {
        self.steps += 1;
        if self.steps > STEPS {
            return Err(self.no(expr.span(), "it does too much to follow"));
        }
        let of = |all: &[Val]| made(&all.iter().collect::<Vec<_>>());
        Ok(match expr {
            Expr::Lit(one) => match &one.lit {
                Lit::Str(text) => Val::text(text.value()),
                Lit::Int(_) | Lit::Float(_) | Lit::Bool(_) => Val::new(Kind::Word),
                Lit::Char(one) if !['\n', '\r'].contains(&one.value()) => Val::new(Kind::Word),
                _ => Val::any(),
            },
            Expr::Path(path) if path.qself.is_none() => self.name(&path.path)?,
            Expr::Paren(one) => self.eval(&one.expr)?,
            Expr::Group(one) => self.eval(&one.expr)?,
            Expr::Reference(one) => {
                let value = self.eval(&one.expr)?;
                if one.mutability.is_some() {
                    if let Some(name) = root(&one.expr) {
                        self.forget(&name);
                    }
                }
                value
            }
            Expr::Array(list) => self.list(&list.elems)?,
            Expr::Repeat(one) => {
                let value = self.eval(&one.expr)?;
                self.eval(&one.len)?;
                Val::new(Kind::List(Box::new(value)))
            }
            Expr::Tuple(all) => {
                let all = self.all(&all.elems)?;
                Val::new(Kind::Tuple(all))
            }
            Expr::Struct(one) => {
                let path = self.resolved(&names(&one.path)).unwrap_or_default();
                if path.first().is_none_or(|first| first != "crate") {
                    return Err(self.unknown(one.path.span(), &names(&one.path).join("::")));
                }
                let fields = one.fields.iter().map(|field| &field.expr);
                let all = self.all(fields.chain(one.rest.as_deref()))?;
                of(&all).with(Kind::Any)
            }
            Expr::Field(one) => {
                let value = self.eval(&one.base)?;
                match (&value.kind, &one.member) {
                    (Kind::Tuple(all), syn::Member::Unnamed(at)) => (all.get(at.index as usize))
                        .cloned()
                        .unwrap_or_else(|| value.with(Kind::Any)),
                    _ => value.with(plain(&value.kind)),
                }
            }
            Expr::Index(one) => {
                let value = self.eval(&one.expr)?;
                let at = self.eval(&one.index)?;
                if let Some(name) = value.hangs_on().or(at.hangs_on()) {
                    return Err(self.lacks(one.span(), &name));
                }
                made(&[&value, &at])
            }
            Expr::Range(one) => {
                let ends = one.start.as_deref().into_iter().chain(one.end.as_deref());
                let all = self.all(ends)?;
                of(&all)
            }
            Expr::Unary(one) => {
                let value = self.eval(&one.expr)?;
                match one.op {
                    syn::UnOp::Deref(_) => value,
                    _ => made(&[&value]),
                }
            }
            Expr::Cast(one) => {
                let value = self.eval(&one.expr)?;
                let is_char =
                    matches!(&*one.ty, syn::Type::Path(path) if path.path.is_ident("char"));
                if is_char {
                    value.with(Kind::Any)
                } else {
                    made(&[&value])
                }
            }
            Expr::Binary(one) => {
                let left = self.eval(&one.left)?;
                let right = if matches!(one.op, BinOp::And(_) | BinOp::Or(_)) {
                    let before = self.scopes.clone();
                    let right = self.under(left.hangs_on(), |own| own.eval(&one.right))?;
                    self.or(before);
                    right
                } else {
                    self.eval(&one.right)?
                };
                match one.op {
                    BinOp::Add(_) => joined(&left, &right),
                    _ if is_assign(&one.op) => {
                        match (&*one.left, &one.op) {
                            (Expr::Path(path), BinOp::AddAssign(_)) => {
                                let new = joined(&left, &right);
                                self.assign(&names(&path.path).concat(), new);
                            }
                            (place, _) => {
                                if let Some(name) = root(place) {
                                    self.forget(&name);
                                }
                            }
                        }
                        Val::any()
                    }
                    BinOp::Eq(_)
                    | BinOp::Ne(_)
                    | BinOp::Lt(_)
                    | BinOp::Le(_)
                    | BinOp::Gt(_)
                    | BinOp::Ge(_)
                    | BinOp::And(_)
                    | BinOp::Or(_) => Val {
                        gone: left.hangs_on().or(right.hangs_on()),
                        ..Val::new(Kind::Word)
                    },
                    _ => made(&[&left, &right]),
                }
            }
            Expr::Assign(one) => {
                let value = self.eval(&one.right)?;
                match &*one.left {
                    Expr::Path(path) => self.assign(&names(&path.path).concat(), value),
                    Expr::Infer(_) => {}
                    place => {
                        if let Some(name) = root(place) {
                            self.forget(&name);
                        }
                    }
                }
                Val::any()
            }
            Expr::Block(one) => self.block(&one.block)?,
            Expr::Let(one) => {
                let value = self.eval(&one.expr)?;
                self.pattern(&one.pat, &value);
                Val {
                    gone: value.hangs_on(),
                    ..Val::new(Kind::Word)
                }
            }
            Expr::If(one) => self.branches(one)?,
            Expr::Match(one) => self.arms(one)?,
            Expr::ForLoop(one) => {
                let all = self.eval(&one.expr)?;
                let each = element(&all);
                let mut changes = Changed::default();
                changes.visit_block(&one.body);
                self.repeated(&changes, all.hangs_on(), |own| {
                    own.pattern(&one.pat, &each);
                    own.block(&one.body)
                })?;
                Val::any()
            }
            Expr::While(one) => {
                let mut changes = Changed::default();
                changes.visit_expr_while(one);
                self.repeated(&changes, None, |own| {
                    let on = own.eval(&one.cond)?.hangs_on();
                    own.under(on, |own| own.block(&one.body))
                })?;
                Val::any()
            }
            Expr::Loop(one) => {
                let mut changes = Changed::default();
                changes.visit_block(&one.body);
                self.repeated(&changes, None, |own| own.block(&one.body))?;
                Val::any()
            }
            Expr::Break(one) => {
                self.all(one.expr.as_deref())?;
                Val::new(Kind::Never)
            }
            Expr::Continue(_) => Val::new(Kind::Never),
            Expr::Return(one) => {
                let value = self.all(one.expr.as_deref())?.pop();
                self.left |= self.maybe > 0;
                self.returned.push(value.unwrap_or_else(Val::any));
                Val::new(Kind::Never)
            }
            Expr::Try(one) => {
                let value = self.eval(&one.expr)?;
                if let Some(name) = value.hangs_on() {
                    return Err(self.lacks(one.span(), &name));
                }
                // The caller may go on; `main` ends the build.
                self.left |= self.depth > 0;
                value
            }
            Expr::Closure(one) => {
                let params = vec![Val::any(); one.inputs.len()];
                self.closure(one, &params)?;
                Val::any()
            }
            Expr::Call(call) => {
                let path = match &*call.func {
                    Expr::Path(path) if path.qself.is_none() => path,
                    _ => return Err(self.no(call.span(), "it calls what is no plain function")),
                };
                let all = self.all(&call.args)?;
                if all.iter().any(Val::is_never) {
                    return Ok(Val::new(Kind::Never));
                }
                let literal = call.args.first().and_then(|first| match first {
                    Expr::Lit(one) => Some(one.span().byte_range().start),
                    _ => None,
                });
                self.call(&path.path, all, literal, call.args.first())?
            }
            Expr::MethodCall(call) => {
                let value = self.eval(&call.receiver)?;
                if value.is_never() {
                    return Ok(value);
                }
                let mut given = Vec::new();
                for one in &call.args {
                    let is_call = match one {
                        Expr::Closure(_) => true,
                        Expr::Path(path) => self.is_function(&path.path),
                        _ => false,
                    };
                    given.push(if is_call {
                        Argument::Call(one)
                    } else {
                        Argument::Value(self.eval(one)?)
                    });
                }
                let name = call.method.to_string();
                self.method(
                    &name,
                    value,
                    &given,
                    Some(&call.receiver),
                    call.method.span(),
                )?
            }
            Expr::Macro(call) => self.makro(&call.mac)?,
            other => {
                return Err(self.no(other.span(), "it has code that the import does not follow"))
            }
        })
    }

    fn list(&mut self, all: &'a Punctuated<Expr, Token![,]>) -> Done<Val> {
        let all = self.all(all)?;
        let each = all.into_iter().reduce(Val::join);
        Ok(each.map_or_else(Val::any, |each| Val::new(Kind::List(Box::new(each)))))
    }

    /// Both ends of an `if`.
    fn branches(&mut self, one: &'a syn::ExprIf) -> Done<Val> {
        let before = self.scopes.clone();
        self.scopes.push(BTreeMap::new());
        let on = self.eval(&one.cond)?.hangs_on();
        let then = self.under(on.clone(), |own| own.block(&one.then_branch))?;
        self.scopes.pop();
        let after = std::mem::replace(&mut self.scopes, before);
        let other = match &one.else_branch {
            Some((_, other)) => self.under(on.clone(), |own| own.eval(other))?,
            None => Val::any(),
        };
        if other.is_never() {
            self.scopes = after;
        } else if !then.is_never() {
            self.or(after);
        }
        let mut value = then.join(other);
        value.gone = value.gone.or(on);
        Ok(value)
    }

    fn arms(&mut self, one: &'a syn::ExprMatch) -> Done<Val> {
        let of = self.eval(&one.expr)?;
        let on = of.hangs_on();
        let before = self.scopes.clone();
        let mut after: Option<Vec<BTreeMap<String, Val>>> = None;
        let mut value = Val::new(Kind::Never);
        for arm in &one.arms {
            self.attributes(&arm.attrs)?;
            self.scopes.clone_from(&before);
            self.scopes.push(BTreeMap::new());
            let (pat, guard) = match &arm.pat {
                Pat::Guard(one) => (&*one.pat, Some(&*one.guard)),
                pat => (pat, None),
            };
            self.pattern(pat, &of);
            let done = self.under(on.clone(), |own| {
                own.all(guard)?;
                own.eval(&arm.body)
            })?;
            self.scopes.pop();
            if !done.is_never() {
                if let Some(after) = after.take() {
                    self.or(after);
                }
                after = Some(self.scopes.clone());
            }
            value = value.join(done);
        }
        self.scopes = after.unwrap_or(before);
        if !value.is_never() {
            value.gone = value.gone.or(on);
        }
        Ok(value)
    }

    fn name(&mut self, path: &syn::Path) -> Done<Val> {
        let whole = names(path);
        if let [name] = &whole[..] {
            if let Some(value) = self.local(name) {
                return Ok(value.clone());
            }
        }
        let unknown = || self.unknown(path.span(), &whole.join("::"));
        let known = self.resolved(&whole).ok_or_else(unknown)?;
        if known[0] == "crate" {
            let (module, rest) = (&known[1], &known[2..]);
            let Some(module_) = self.modules.get(module) else {
                return Err(unknown());
            };
            if let Some(value) = rest.first().and_then(|name| module_.consts.get(name)) {
                let value = *value;
                let at = std::mem::replace(&mut self.at, module.clone());
                self.depth += 1;
                if self.depth > DEPTH {
                    return Err(self.no(path.span(), "it is too deep to follow"));
                }
                let done = self.eval(value);
                self.depth -= 1;
                self.at = at;
                return done;
            }
            return if rest
                .first()
                .is_some_and(|name| module_.types.contains(name))
            {
                Ok(Val::any())
            } else {
                Err(unknown())
            };
        }
        let key = last_two(&known);
        let is_known = CONSTANTS.iter().any(|one| {
            *one == key
                || one
                    .strip_suffix('*')
                    .is_some_and(|head| key.starts_with(head))
        });
        if key == "None" || key == "Option::None" {
            Ok(Val::any())
        } else if is_known {
            Ok(Val::new(Kind::Word))
        } else {
            Err(unknown())
        }
    }

    fn is_function(&self, path: &syn::Path) -> bool {
        let whole = names(path);
        if whole.len() == 1 && self.local(&whole[0]).is_some() {
            return false;
        }
        match self.resolved(&whole) {
            Some(known) if known[0] == "crate" => {
                let module = self.modules.get(&known[1]);
                module.is_some_and(|module| {
                    (known.last()).is_some_and(|name| module.functions.contains_key(name))
                })
            }
            Some(known) => {
                let key = last_two(&known);
                let head = key.split("::").next().unwrap_or_default();
                PURE.contains(&&*key)
                    || SAME.contains(&&*key)
                    || head == "fs"
                    || key.contains("::") && METHOD_OF.contains(&head)
            }
            None => false,
        }
    }

    /// Calls the function `path`. `literal` is where its first argument is, if that is a text.
    fn call(
        &mut self,
        path: &syn::Path,
        mut given: Vec<Val>,
        literal: Option<usize>,
        first: Option<&'a Expr>,
    ) -> Done<Val> {
        let whole = names(path);
        let span = path.span();
        if whole.len() == 1 && self.local(&whole[0]).is_some() {
            return Err(self.no(
                span,
                format!("it calls the variable `{}`", shown(&whole[0])),
            ));
        }
        let Some(known) = self.resolved(&whole) else {
            return Err(self.unknown(span, &whole.join("::")));
        };
        if known[0] == "crate" {
            return self.own(&known, given, span);
        }
        let key = last_two(&known);
        let all: Vec<&Val> = given.iter().collect();
        if SAME.contains(&&*key) && given.len() == 1 {
            return Ok(given.remove(0));
        }
        if PURE.contains(&&*key) {
            let value = made(&all);
            return Ok(if given.is_empty() || key.starts_with("char::") {
                value.with(Kind::Any)
            } else {
                value
            });
        }
        match (&*key, &all[..]) {
            ("Err" | "Result::Err", [value]) => {
                self.fails(span)?;
                Ok(value.with(Kind::Any))
            }
            ("String::new" | "PathBuf::new" | "OsString::new", []) => Ok(Val::text("")),
            ("String::with_capacity", [_]) => Ok(Val::text("")),
            ("drop" | "mem::drop", [_]) => Ok(Val::any()),
            ("env::var" | "env::var_os", [name]) => self.variable(name, literal, span),
            ("process::exit", [_]) => {
                let code = first.and_then(|first| match first {
                    Expr::Lit(one) => match &one.lit {
                        Lit::Int(code) => code.base10_parse::<u8>().ok(),
                        _ => None,
                    },
                    _ => None,
                });
                if code.is_none_or(|code| code == 0) {
                    return Err(self.no(span, "it may end with `exit` before it is done"));
                }
                self.fails(span)?;
                Ok(Val::new(Kind::Never))
            }
            ("fs::read" | "fs::read_to_string" | "File::open", [path]) => {
                let path = (*path).clone();
                self.reads(&path, span)?;
                Ok(Val::any())
            }
            ("fs::exists", [path]) => {
                let path = (*path).clone();
                self.asks(&path, span)
            }
            (
                "fs::write" | "File::create" | "File::create_new" | "fs::create_dir"
                | "fs::create_dir_all" | "fs::remove_file" | "fs::remove_dir"
                | "fs::remove_dir_all",
                [path, ..],
            ) => {
                self.writes(path, span)?;
                Ok(Val::any())
            }
            ("fs::copy", [from, to]) => {
                self.writes(to, span)?;
                let from = (*from).clone();
                self.reads(&from, span)?;
                Ok(Val::any())
            }
            ("fs::rename", [from, to]) => {
                self.writes(from, span)?;
                self.writes(to, span)?;
                Ok(Val::any())
            }
            _ => {
                // `str::trim`, `ToString::to_string`.
                let (head, name) = key.split_once("::").unwrap_or(("", &key));
                if given.is_empty() || !METHOD_OF.contains(&head) {
                    return Err(self.unknown(span, &whole.join("::")));
                }
                let value = given.remove(0);
                let given: Vec<Argument<'a>> = given.into_iter().map(Argument::Value).collect();
                self.method(name, value, &given, None, span)
            }
        }
    }

    /// Calls a function of the script.
    fn own(&mut self, known: &[String], given: Vec<Val>, span: Span) -> Done<Val> {
        let (at, rest) = (&known[1], &known[2..]);
        let module = self.modules.get(at);
        let found = module.and_then(|module| {
            let name = rest.first()?;
            let functions = module.functions.get(name).filter(|_| rest.len() == 1);
            Some((functions.cloned(), module.types.contains(name)))
        });
        let functions = match found {
            Some((Some(functions), _)) => functions,
            // `Kind::One(1)`
            Some((None, true)) => {
                let value = made(&given.iter().collect::<Vec<_>>());
                return Ok(value.with(Kind::Any));
            }
            _ => return Err(self.unknown(span, &known[2..].join("::"))),
        };
        if self.depth >= DEPTH {
            return Err(self.no(span, "it is too deep to follow"));
        }
        let mut value = Val::new(Kind::Never);
        // Several if a `cfg` chooses one.
        let maybe = usize::from(functions.len() > 1) + usize::from(self.left);
        for function in functions {
            let scopes = std::mem::replace(&mut self.scopes, vec![BTreeMap::new()]);
            let old = std::mem::replace(&mut self.at, at.clone());
            let returned = std::mem::take(&mut self.returned);
            let left = std::mem::replace(&mut self.left, false);
            for (input, one) in function.sig.inputs.iter().zip(&given) {
                if let syn::FnArg::Typed(input) = input {
                    self.pattern(&input.pat, one);
                }
            }
            self.maybe += maybe;
            self.depth += 1;
            let done = self.block(&function.block)?;
            self.depth -= 1;
            self.maybe -= maybe;
            self.left = left;
            let returned = std::mem::replace(&mut self.returned, returned);
            self.at = old;
            self.scopes = scopes;
            value = returned.into_iter().fold(value.join(done), Val::join);
        }
        Ok(value)
    }

    fn closure(&mut self, one: &'a syn::ExprClosure, given: &[Val]) -> Done<Val> {
        if one.asyncness.is_some() || one.inputs.len() > given.len() {
            return Err(self.no(one.span(), "it has code that the import does not follow"));
        }
        let mut changes = Changed::default();
        changes.visit_expr(&one.body);
        let returned = std::mem::take(&mut self.returned);
        let left = self.left;
        self.depth += 1;
        let value = self.repeated(&changes, None, |own| {
            for (pat, value) in one.inputs.iter().zip(given) {
                own.pattern(pat, value);
            }
            own.eval(&one.body)
        })?;
        self.depth -= 1;
        self.left = left;
        let returned = std::mem::replace(&mut self.returned, returned);
        Ok(returned.into_iter().fold(value, Val::join))
    }

    /// Calls the argument `call` of a method.
    fn apply(&mut self, call: &Argument<'a>, given: &[Val], span: Span) -> Done<Val> {
        match call {
            Argument::Value(value) => Ok(value.clone()),
            Argument::Call(Expr::Closure(one)) => {
                let mut given = given.to_vec();
                given.resize(given.len().max(one.inputs.len()), Val::any());
                self.closure(one, &given)
            }
            Argument::Call(Expr::Path(path)) => {
                let given = given.iter().take(1).cloned().collect();
                self.maybe += 1;
                let value = self.call(&path.path, given, None, None);
                self.maybe -= 1;
                value
            }
            Argument::Call(_) => Err(self.no(span, "it has code that the import does not follow")),
        }
    }

    fn method(
        &mut self,
        name: &str,
        value: Val,
        given: &[Argument<'a>],
        of: Option<&Expr>,
        span: Span,
    ) -> Done<Val> {
        let values: Vec<Val> = given
            .iter()
            .map(|one| match one {
                Argument::Value(value) => value.clone(),
                Argument::Call(_) => Val::new(Kind::Word),
            })
            .collect();
        let all: Vec<&Val> = [&value].into_iter().chain(&values).collect();
        let is_list = matches!(value.kind, Kind::List(_));
        let is_path = matches!(value.kind, Kind::Out(_) | Kind::Home(_));
        // It may be absent for another reason than a variable, which paths do not note.
        let maybe = |value: Val| {
            let is_path = matches!(value.kind, Kind::Out(_) | Kind::Home(_));
            if is_path {
                value.with(Kind::Any)
            } else {
                value
            }
        };
        let done = match (name, given) {
            ("unwrap" | "expect", _) => {
                if let Some(name) = value.hangs_on() {
                    return Err(self.lacks(span, &name));
                }
                value
            }
            ("unwrap_or" | "unwrap_or_else" | "unwrap_or_default", _) => {
                let other = match given {
                    [] => Val::new(Kind::Texts(Set::from([String::new()]))),
                    [one, ..] => {
                        let error = value.with(Kind::Line).there();
                        self.under(value.hangs_on(), |own| own.apply(one, &[error], span))?
                    }
                };
                if is_path && value.missing.is_none() {
                    value
                } else {
                    value.join(other).there()
                }
            }
            ("exists" | "is_file" | "is_dir" | "try_exists", []) => self.asks(&value, span)?,
            ("with_extension", [_]) => match (&value.kind, &values[0].kind) {
                (Kind::Texts(a) | Kind::Out(a) | Kind::Home(a), Kind::Texts(b)) => {
                    let all = a.iter().flat_map(|a| {
                        b.iter()
                            .map(move |b| Path::new(a).with_extension(b).display().to_string())
                    });
                    let kind = match &value.kind {
                        Kind::Texts(_) => Kind::Texts,
                        Kind::Out(_) => Kind::Out,
                        _ => Kind::Home,
                    };
                    value.with(set(
                        kind,
                        all.take(MANY + 1).collect::<Vec<_>>().into_iter(),
                    ))
                }
                _ => made(&all),
            },
            ("join", [Argument::Value(with)])
                if is_path || matches!(value.kind, Kind::Texts(_)) =>
            {
                path(&value, with)
            }
            ("file_name" | "file_stem" | "extension", []) => match &value.kind {
                Kind::Texts(all) => {
                    let part = |one: &String| {
                        let path = Path::new(one);
                        let part = match name {
                            "file_name" => path.file_name(),
                            "file_stem" => path.file_stem(),
                            _ => path.extension(),
                        };
                        part.map(|part| part.to_string_lossy().into_owned())
                    };
                    let parts: Option<Vec<String>> = all.iter().map(part).collect();
                    match parts {
                        Some(parts) => value.with(set(Kind::Texts, parts.into_iter())),
                        None => made(&all.iter().map(|_| &value).collect::<Vec<_>>()),
                    }
                }
                _ => made(&all),
            },
            (_, _) if TRIMS.contains(&name) => match &value.kind {
                Kind::Texts(all) if given.is_empty() => {
                    let new = |one: &String| match name {
                        "to_ascii_lowercase" => one.to_ascii_lowercase(),
                        "to_ascii_uppercase" => one.to_ascii_uppercase(),
                        "to_lowercase" => one.to_lowercase(),
                        "to_uppercase" => one.to_uppercase(),
                        "trim" => one.trim().to_string(),
                        "trim_end" => one.trim_end().to_string(),
                        _ => one.trim_start().to_string(),
                    };
                    value.with(set(Kind::Texts, all.iter().map(new)))
                }
                Kind::List(_) => return Err(self.unknown(span, &format!(".{name}()"))),
                _ => {
                    self.others(given, span)?;
                    made(&all)
                }
            },
            ("replace", [Argument::Value(old), Argument::Value(new)]) => {
                match (&value.kind, &old.kind, &new.kind) {
                    (Kind::Texts(all), Kind::Texts(old), Kind::Texts(new))
                        if old.len() == 1 && new.len() == 1 =>
                    {
                        let (old, new) = (old.first(), new.first());
                        let (old, new) = old.zip(new).expect("one of each");
                        let all = all.iter().map(|one| one.replace(old, new));
                        value.with(set(Kind::Texts, all))
                    }
                    _ => made(&all),
                }
            }
            ("push" | "push_str", [Argument::Value(more)]) => {
                let new = match (name, &value.kind) {
                    ("push_str", _) => joined(&value, more),
                    (_, Kind::Out(_) | Kind::Home(_)) => path(&value, more),
                    _ => made(&all).with(Kind::Any),
                };
                if let Some(Expr::Path(place)) = of {
                    self.assign(&names(&place.path).concat(), new);
                } else if let Some(name) = of.and_then(root) {
                    self.forget(&name);
                }
                Val::any()
            }
            (_, _) if CHANGES.contains(&name) => {
                self.others(given, span)?;
                if let Some(name) = of.and_then(root) {
                    self.forget(&name);
                }
                made(&all).with(Kind::Any)
            }
            (_, _) if WRITES.contains(&name) => {
                self.others(given, span)?;
                Val::any()
            }
            (_, _) if KEEPS.contains(&name) => {
                let error = [value.with(Kind::Line).there()];
                self.under(value.hangs_on(), |own| {
                    (given.iter()).try_for_each(|one| own.apply(one, &error, span).map(drop))
                })?;
                value
            }
            (_, _) if ASKS.contains(&name) => {
                let each = element(&value);
                self.under(value.hangs_on(), |own| {
                    given.iter().try_for_each(|one| {
                        own.apply(one, std::slice::from_ref(&each), span).map(drop)
                    })
                })?;
                Val {
                    gone: all.iter().find_map(|one| one.hangs_on()),
                    ..Val::new(Kind::Word)
                }
            }
            ("map" | "and_then" | "filter_map" | "flat_map" | "for_each", [one]) => {
                let each = element(&value);
                let new = self.under(value.hangs_on(), |own| own.apply(one, &[each], span))?;
                let missing = value.missing.clone().or(new.missing.clone());
                let gone = value.gone.clone().or(new.gone.clone());
                let new = match name {
                    "map" => new,
                    _ => maybe(new),
                };
                if is_list {
                    Val::new(Kind::List(Box::new(new)))
                } else {
                    Val {
                        missing,
                        gone,
                        ..new
                    }
                }
            }
            ("map_or" | "map_or_else", [other, one]) => {
                let each = element(&value);
                let error = value.with(Kind::Line).there();
                let on = value.hangs_on();
                let other = self.under(on.clone(), |own| own.apply(other, &[error], span))?;
                let new = self.under(on.clone(), |own| own.apply(one, &[each], span))?;
                let mut new = new.join(other);
                new.gone = new.gone.or(on);
                new
            }
            ("filter", [one]) => {
                let each = element(&value);
                self.under(value.hangs_on(), |own| own.apply(one, &[each], span))?;
                maybe(value)
            }
            ("skip" | "take", [_]) if is_list => value,
            ("first" | "last" | "next" | "nth" | "get" | "min" | "max", _) if is_list => {
                maybe(element(&value))
            }
            ("find", [one]) if is_list => {
                let each = element(&value);
                self.under(None, |own| {
                    own.apply(one, std::slice::from_ref(&each), span)
                })?;
                maybe(each)
            }
            ("enumerate", []) if is_list => {
                let pair = vec![Val::new(Kind::Word), element(&value)];
                value.with(Kind::List(Box::new(Val::new(Kind::Tuple(pair)))))
            }
            ("zip", [Argument::Value(other)]) if is_list => {
                let pair = vec![element(&value), element(other)];
                value.with(Kind::List(Box::new(Val::new(Kind::Tuple(pair)))))
            }
            ("chain", [Argument::Value(other)]) if is_list => {
                value.clone().join(match &other.kind {
                    Kind::List(_) => other.clone(),
                    _ => Val::any(),
                })
            }
            ("lines" | "split_whitespace", []) => {
                let each = plainer(Kind::Line, plain(&value.kind));
                let each = if each == Kind::Any { Kind::Line } else { each };
                let list = Kind::List(Box::new(value.with(each).there()));
                value.with(list)
            }
            ("then" | "then_some", [one]) => {
                self.under(value.hangs_on(), |own| own.apply(one, &[], span))?;
                value.with(Kind::Any)
            }
            (_, _) if GIVES.contains(&name) => {
                self.under(value.hangs_on(), |own| own.others(given, span))?;
                let has_call = given.iter().any(|one| matches!(one, Argument::Call(_)));
                let new = made(&all);
                let kind = if has_call {
                    Kind::Any
                } else {
                    new.kind.clone()
                };
                Val {
                    kind,
                    missing: value.missing.clone(),
                    ..new
                }
            }
            _ => return Err(self.unknown(span, &format!(".{name}()"))),
        };
        Ok(done)
    }

    /// The closures of a method that gives them what is not known.
    fn others(&mut self, given: &[Argument<'a>], span: Span) -> Done<()> {
        (given.iter())
            .try_for_each(|one| self.apply(one, &[Val::any(), Val::any()], span).map(drop))
    }

    fn variable(&mut self, name: &Val, literal: Option<usize>, span: Span) -> Done<Val> {
        let Kind::Texts(all) = &name.kind else {
            return Err(self.no(
                span,
                "it reads a variable whose name is not known before it runs",
            ));
        };
        let mut value = Val::new(Kind::Never);
        for name in all.clone() {
            let given = (self.script.vars)(&name);
            let is_new = !matches!(given, Given::OutDir | Given::Gone | Given::Own);
            let is_read = literal.is_some_and(|at| self.script.read.contains(&at));
            if is_new && !(is_read && self.at.is_empty()) {
                let why = format!(
                    "it reads `{}` in another way than by `std::env::var` of that text",
                    shown(&name)
                );
                return Err(self.no(span, why));
            }
            let one = match given {
                Given::OutDir => Val::new(Kind::Out(Set::from([String::new()]))),
                Given::PackageDir => Val::new(Kind::Home(Set::from([String::new()]))),
                Given::Texts(all) => Val::new(Kind::Texts(all.into_iter().collect())),
                Given::Word => Val::new(Kind::Word),
                Given::Own => Val {
                    missing: Some(name),
                    ..Val::new(Kind::Line)
                },
                Given::Gone => Val {
                    missing: Some(name.clone()),
                    gone: Some(name),
                    ..Val::new(Kind::Line)
                },
            };
            value = value.join(one);
        }
        Ok(value)
    }

    fn writes(&self, path: &Val, span: Span) -> Done<()> {
        let only = format!("and a `{OUT}` may write in `OUT_DIR` only");
        match &path.kind {
            Kind::Out(all) if all.iter().all(|one| is_below(one)) => Ok(()),
            Kind::Texts(all) | Kind::Home(all) => {
                let name = all.first().map_or("", |one| one.trim_start_matches('/'));
                Err(self.no(span, format!("it writes `{}`, {only}", shown(name))))
            }
            _ => {
                let why = "it writes to a path that is not known to be in `OUT_DIR`";
                Err(self.no(span, format!("{why}, {only}")))
            }
        }
    }

    /// The files that `path` may be, from the package's directory; `None` for what the script
    /// wrote.
    fn places(&self, path: &Val, span: Span) -> Done<Option<Vec<String>>> {
        let unknown = || {
            let why = "it reads a path that is not known before it runs, so the import cannot \
                       copy what is there";
            Err(self.no(span, why))
        };
        match &path.kind {
            Kind::Out(all) if all.iter().all(|one| is_below(one)) => Ok(None),
            Kind::Texts(all) if !all.iter().any(|one| is_whole(one)) => {
                Ok(Some(all.iter().cloned().collect()))
            }
            Kind::Home(all) if all.iter().all(|one| one.is_empty() || one.starts_with('/')) => {
                let own = |one: &String| one.trim_start_matches('/').to_string();
                Ok(Some(all.iter().map(own).collect()))
            }
            _ => unknown(),
        }
    }

    fn reads(&mut self, path: &Val, span: Span) -> Done<()> {
        for one in self.places(path, span)?.unwrap_or_default() {
            match (self.script.file)(&one) {
                Ok(true) => self.needs(span, one),
                Ok(false) => {
                    let why = format!("it reads `{}`, which is not in the project", shown(&one));
                    return Err(self.no(span, why));
                }
                Err(why) => return Err(self.no(span, format!("it reads `{}`, {why}", shown(&one)))),
            }
        }
        Ok(())
    }

    fn needs(&mut self, span: Span, file: String) {
        let line = if self.at.is_empty() {
            span.start().line
        } else {
            0
        };
        self.found.files.push((line, file));
    }

    /// `path.exists()`
    fn asks(&mut self, path: &Val, span: Span) -> Done<Val> {
        for one in self.places(path, span)?.unwrap_or_default() {
            if (self.script.directory)(&one) {
                self.directories.push((span, one));
                continue;
            }
            match (self.script.file)(&one) {
                Ok(true) => self.needs(span, one),
                Ok(false) => {}
                Err(why) => {
                    return Err(self.no(span, format!("it asks for `{}`, {why}", shown(&one))))
                }
            }
        }
        Ok(made(&[path]).with(Kind::Word))
    }

    fn makro(&mut self, call: &'a syn::Macro) -> Done<Val> {
        let whole = names(&call.path);
        let name = whole.last().cloned().unwrap_or_default();
        self.parse(call);
        let unknown = || self.unknown(call.path.span(), &format!("{}!", whole.join("::")));
        if whole.len() > 1 && whole[0] != "std" {
            return Err(unknown());
        }
        let known = self.arguments.get(&std::ptr::from_ref(call)).copied();
        let parsed = || known.ok_or_else(unknown);
        let span = call.path.span();
        Ok(match name.as_str() {
            "cfg" => Val::new(Kind::Word),
            "concat" => {
                let mut text = String::new();
                for one in parsed()? {
                    match one {
                        Expr::Lit(syn::ExprLit {
                            lit: Lit::Str(one), ..
                        }) => text.push_str(&one.value()),
                        _ => return Err(unknown()),
                    }
                }
                Val::text(text)
            }
            "format" => text_of(&self.format(parsed()?, span)?),
            "println" | "print" => {
                let all = parsed()?;
                let mut pieces = self.format(all, span)?;
                if name == "println" {
                    pieces.push(Piece::Text("\n".to_string()));
                }
                let is_said = whole.len() == 1;
                self.prints(&pieces, is_said, span)?;
                Val::any()
            }
            "eprintln" | "eprint" => {
                self.format(parsed()?, span)?;
                Val::any()
            }
            "panic" | "unreachable" | "todo" | "unimplemented" => {
                self.format(parsed()?, span)?;
                self.fails(span)?;
                Val::new(Kind::Never)
            }
            "write" | "writeln" => {
                let all = parsed()?;
                let Some((to, rest)) = all.split_first() else {
                    return Err(unknown());
                };
                self.eval(to)?;
                self.format(rest, span)?;
                if let Some(name) = root(to) {
                    self.forget(&name);
                }
                Val::any()
            }
            "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "debug_assert_eq"
            | "debug_assert_ne" => {
                let all = parsed()?;
                let count = if name.ends_with("assert") { 1 } else { 2 };
                let (tested, rest) = all.split_at(count.min(all.len()));
                let tested = self.all(tested)?;
                self.format(rest, span)?;
                if let Some(name) = tested.iter().find_map(Val::hangs_on) {
                    return Err(self.lacks(span, &name));
                }
                self.fails(span)?;
                Val::any()
            }
            "vec" => {
                let all = self.all(parsed()?)?;
                let each = all.into_iter().reduce(Val::join);
                each.map_or_else(Val::any, |each| Val::new(Kind::List(Box::new(each))))
            }
            "matches" => {
                let parsed = call.parse_body_with(|input: syn::parse::ParseStream<'_>| {
                    let value = input.parse::<Expr>()?;
                    input.parse::<Token![,]>()?;
                    let pat = Pat::parse_multi_with_leading_vert(input)?;
                    let has_if = input.parse::<Option<Token![if]>>()?.is_some();
                    let guard = has_if.then(|| input.parse::<Expr>()).transpose()?;
                    input.parse::<Option<Token![,]>>()?;
                    Ok((value, pat, guard))
                });
                let parsed: &'a (Expr, Pat, Option<Expr>) =
                    Box::leak(Box::new(parsed.map_err(|_| unknown())?));
                let value = self.eval(&parsed.0)?;
                self.scopes.push(BTreeMap::new());
                self.pattern(&parsed.1, &value);
                let on = value.hangs_on();
                self.under(on.clone(), |own| own.all(parsed.2.as_ref()))?;
                self.scopes.pop();
                Val {
                    gone: on,
                    ..Val::new(Kind::Word)
                }
            }
            _ => return Err(unknown()),
        })
    }

    /// Reads the arguments of a macro once. They live as long as the import, as the script's
    /// own code would have to.
    fn parse(&mut self, call: &'a syn::Macro) {
        let key = std::ptr::from_ref(call);
        if self.arguments.contains_key(&key) {
            return;
        }
        let commas = Punctuated::<Expr, Token![,]>::parse_terminated;
        let halves = Punctuated::<Expr, Token![;]>::parse_terminated;
        let list: Vec<Expr> = match call.parse_body_with(commas) {
            Ok(list) => list.into_iter().collect(),
            Err(_) if call.path.is_ident("vec") => match call.parse_body_with(halves) {
                Ok(list) => list.into_iter().collect(),
                Err(_) => return,
            },
            Err(_) => return,
        };
        self.arguments.insert(key, Box::leak(list.into()));
    }

    /// What a format string and its values give.
    fn format(&mut self, all: &'a [Expr], span: Span) -> Done<Vec<Piece>> {
        let Some((first, rest)) = all.split_first() else {
            return Ok(Vec::new());
        };
        let Expr::Lit(syn::ExprLit {
            lit: Lit::Str(text),
            ..
        }) = first
        else {
            return Err(self.no(span, "its format string is no plain text"));
        };
        let text = text.value();
        let mut given = Vec::new();
        for one in rest {
            given.push(match one {
                Expr::Assign(named) => {
                    let Expr::Path(name) = &*named.left else {
                        return Err(self.no(span, "it has code that the import does not follow"));
                    };
                    (names(&name.path).concat(), self.eval(&named.right)?)
                }
                one => (String::new(), self.eval(one)?),
            });
        }
        let mut pieces = Vec::new();
        let mut plain_ = String::new();
        let mut next = 0;
        let mut rest = text.as_str();
        while let Some(at) = rest.find(['{', '}']) {
            plain_.push_str(&rest[..at]);
            let mark = &rest[at..=at];
            rest = &rest[at + 1..];
            if let Some(after) = rest.strip_prefix(mark) {
                plain_.push_str(mark);
                rest = after;
                continue;
            }
            let Some((hole, after)) = rest.split_once('}') else {
                return Err(self.no(span, "its format string does not parse"));
            };
            rest = after;
            pieces.push(Piece::Text(std::mem::take(&mut plain_)));
            let (name, spec) = hole.split_once(':').unwrap_or((hole, ""));
            let name = name.trim();
            if spec.contains(['$', '*']) {
                return Err(self.no(span, "its format string takes a width from a value"));
            }
            let value = if name.is_empty() {
                next += 1;
                given.get(next - 1).map(|(_, value)| value.clone())
            } else if let Ok(at) = name.parse::<usize>() {
                given.get(at).map(|(_, value)| value.clone())
            } else {
                let named = given.iter().find(|(own, _)| own == name);
                match named {
                    Some((_, value)) => Some(value.clone()),
                    None => Some(self.name(&syn::Ident::new(name, span).into())?),
                }
            };
            let Some(value) = value else {
                return Err(self.no(span, "its format string does not parse"));
            };
            pieces.push(Piece::Value(match spec.trim() {
                "" => match value.kind {
                    Kind::List(_) | Kind::Tuple(_) => value.with(Kind::Any),
                    _ => value,
                },
                // Line breaks are written as `\n`.
                "?" => made(&[&value]).with(Kind::Word),
                _ => made(&[&value]),
            }));
        }
        plain_.push_str(rest);
        pieces.push(Piece::Text(plain_));
        Ok(pieces)
    }

    /// What `pieces` tell cargo. `is_said`: the call is one that is rewritten.
    fn prints(&mut self, pieces: &[Piece], is_said: bool, span: Span) -> Done<()> {
        let made = || {
            self.no(
                span,
                "it prints what is made when it runs, and that may tell cargo something: write \
                 `cargo:<key>=` as text at the start of a `println!`",
            )
        };
        let Some(Piece::Text(last)) = pieces.last() else {
            return Ok(());
        };
        if !last.ends_with('\n') {
            return Err(self.no(span, "it prints a part of a line"));
        }
        let head = match pieces.first() {
            Some(Piece::Text(text)) => text.as_str(),
            _ => "",
        };
        let mut told = None;
        if let Some(rest) = head.strip_prefix(CARGO).filter(|_| is_said) {
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            let (key, value) = rest.split_once('=').ok_or_else(made)?;
            told = Some((key.trim_end_matches('\n').to_string(), value.to_string()));
        }
        let mut line = Line(Some(String::new()));
        let mut is_open = false;
        for (at, piece) in pieces.iter().enumerate() {
            let is_fine = match piece {
                Piece::Text(text) if told.is_some() => {
                    if at == 0 {
                        line = Line(None);
                    }
                    !text.trim_end_matches('\n').contains('\n')
                }
                Piece::Text(text) => line.add(text),
                Piece::Value(value) => match &value.kind {
                    Kind::Texts(all) => {
                        let mut after = all.iter().map(|one| {
                            let mut line = line.clone();
                            line.add(one).then_some(line)
                        });
                        let first = after.next().flatten();
                        let is_one = after.all(|one| one == first);
                        let has_more = |one: &String| told.is_some() && one.contains('\n');
                        let is_fine = first.is_some() && is_one && !all.iter().any(has_more);
                        line = first.unwrap_or(line);
                        is_fine
                    }
                    Kind::Out(_) | Kind::Home(_) => line.add("/"),
                    Kind::Word => line.0.is_none(),
                    Kind::Line => {
                        is_open = true;
                        line.0.is_none()
                    }
                    Kind::Never => true,
                    Kind::List(_) | Kind::Tuple(_) | Kind::Any => false,
                },
            };
            if !is_fine {
                return Err(made());
            }
        }
        if told.as_ref().is_some_and(|(key, _)| key.is_empty()) {
            return Err(made());
        }
        self.found.sets_more |= is_open;
        let Some((key, value)) = told else {
            return Ok(());
        };
        let is_text = pieces.iter().all(|one| matches!(one, Piece::Text(_)));
        let is_sure = is_text && self.maybe == 0 && !self.left && self.depth == 0;
        let value = value.trim_end_matches('\n');
        match key.as_str() {
            "rustc-env" => match value.split_once('=') {
                Some((name, value)) if is_sure => {
                    (self.found.given).insert(name.to_string(), value.to_string());
                }
                Some((name, _)) => {
                    self.others.insert(name.to_string());
                }
                None => self.found.sets_more = true,
            },
            "error" => self.fails(span)?,
            "rustc-link-lib" if is_sure => {
                let name = value.rsplit('=').next().unwrap_or(value);
                self.found.links.insert(name.to_string());
            }
            _ => {}
        }
        Ok(())
    }
}

/// What a line starts with, as long as it may still tell cargo something.
#[derive(Clone, PartialEq, Eq)]
struct Line(Option<String>);

impl Line {
    /// Whether no line tells cargo something with `text` after it.
    fn add(&mut self, text: &str) -> bool {
        for (at, part) in text.split('\n').enumerate() {
            if at > 0 {
                self.0 = Some(String::new());
            }
            let Some(start) = &mut self.0 else {
                continue;
            };
            start.push_str(part);
            if start.starts_with(CARGO) {
                return false;
            }
            if !CARGO.starts_with(start.as_str()) {
                self.0 = None;
            }
        }
        true
    }
}

/// The types and traits whose methods are called by their name too.
const METHOD_OF: [&str; 12] = [
    "AsRef", "Into", "Option", "Path", "PathBuf", "Result", "String", "ToOwned", "ToString", "Vec",
    "char", "str",
];

/// Whether what stands after a directory names something in it.
fn is_below(after: &str) -> bool {
    let marks = ['/', '\\'];
    let mut parts = Path::new(after.trim_start_matches(marks)).components();
    (after.is_empty() || after.starts_with(marks))
        && parts.all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn last_two(path: &[String]) -> String {
    path[path.len().saturating_sub(2)..].join("::")
}

/// What one of `value` is.
fn element(value: &Val) -> Val {
    match &value.kind {
        Kind::List(one) => Val {
            gone: one.gone.clone().or(value.gone.clone()),
            ..(**one).clone()
        },
        _ => value.clone().there(),
    }
}

fn text_of(pieces: &[Piece]) -> Val {
    pieces.iter().fold(Val::text(""), |text, piece| {
        joined(
            &text,
            &match piece {
                Piece::Text(text) => Val::text(text.as_str()),
                Piece::Value(value) => value.clone(),
            },
        )
    })
}

fn attributes_of(expr: &Expr) -> &[syn::Attribute] {
    match expr {
        Expr::Block(one) => &one.attrs,
        Expr::Call(one) => &one.attrs,
        Expr::If(one) => &one.attrs,
        Expr::Macro(one) => &one.attrs,
        Expr::Match(one) => &one.attrs,
        Expr::MethodCall(one) => &one.attrs,
        Expr::ForLoop(one) => &one.attrs,
        Expr::Assign(one) => &one.attrs,
        _ => &[],
    }
}

/// The first `include!` or `env!` in `text`, which reads something when it is compiled.
pub fn compiles_with(text: &str) -> Option<(usize, String)> {
    let mut found = None;
    let names = [
        "include",
        "include_str",
        "include_bytes",
        "env",
        "option_env",
    ];
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        if let [TokenTree::Ident(word), TokenTree::Punct(mark), ..] = &all[at..] {
            if mark.as_char() == '!' && names.iter().any(|name| word == name) {
                found.get_or_insert((word.span().start().line, word.to_string()));
            }
        }
    });
    found
}

#[cfg(test)]
mod tests {
    use super::{follow, Found, Given, Refused, Script};
    use std::collections::BTreeSet;

    /// Of a script in a package that has the file `a`.
    fn of(text: &str) -> Result<Found, Refused> {
        follow(&Script {
            text,
            modules: &[],
            vars: &|name| match name {
                "OUT_DIR" => Given::OutDir,
                "CARGO_MANIFEST_DIR" => Given::PackageDir,
                "TARGET" => Given::Word,
                "HOST" => Given::Gone,
                _ => Given::Own,
            },
            read: (0..text.len()).collect::<BTreeSet<_>>(),
            file: &|path| Ok(path == "a"),
            directory: &|_| false,
        })
    }

    #[test]
    fn a_value_counts_if_it_is_text_that_is_always_printed() {
        let one = "println!(\"cargo:rustc-env=A=b {{c}} =d\");";
        let main = |body: &str| format!("fn main() {{ {body} }}");
        let all = |text: &str| -> Vec<(String, String)> {
            of(text).map_or_else(|_| Vec::new(), |found| found.given.into_iter().collect())
        };
        let is = [("A".to_string(), "b {c} =d".to_string())];
        for text in [
            main(one),
            main(&format!(
                "let x = std::fs::read(\"a\").unwrap(); {one} return;"
            )),
            main(&format!(
                "{one} println!(\"cargo:rustc-env=B={{}}\", 1 + 1);"
            )),
            main(&format!("println!(\"cargo::rustc-env=A=1\"); {one}")),
        ] {
            assert_eq!(all(&text), is, "{text}");
        }
        for text in [
            main(&format!("if x {{ {one} }}")),
            main(&format!("if x {{ return; }} {one}")),
            main(&format!("std::process::exit(0); {one}")),
            main(&format!("#[cfg(unix)] {one}")),
            main(&format!("let _ = x && {{ {one} true }};")).replace("x &&", "cfg!(unix) &&"),
            main(&format!("// {one}")),
            main(&format!("eprint!(\"\"); e{one}")),
            main(&format!("{one} println!(\"cargo:rustc-env=A={{}}\", x);")),
            main(&format!("{one} println!(\"cargo:rustc-env={{}}=2\", x);")),
            main(&format!("{one} println!(\"cargo:{{}}\", x);")),
            main("println!(\"cargo:rustc-env=A={x}\");"),
            main("println!(\"cargo:rustc-env=A={}\", \"b\");"),
            format!("mod other; {}", main(one)),
            format!(
                "fn f() {{ std::process::exit(0) }} {}",
                main(&format!("f(); {one}"))
            ),
            format!("macro_rules! println {{ () => {{}} }} {}", main(one)),
        ] {
            assert_eq!(all(&text), [], "{text}");
        }
    }
}
