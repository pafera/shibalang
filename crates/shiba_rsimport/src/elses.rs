//! R30: a value in a block of its own: that of an object in `json!`, where Rust drops what it
//! leaves, such as a lock, and shiba does not; and that of a `let P: T = e else`, whose type
//! shiba does not read. Also what an `if let` may hold, for `PORT.md`.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Pat};

use crate::behaviour::{bare, guards};
use crate::edits::Edits;
use crate::futures::{is_made, root};
use crate::names::Crate;
use crate::rules::{arguments, count, range, Counts, Rewritten};
use crate::tree;

const RULE: &str = "R30 values in their own block";

/// The crate, and whether a value here may be one of any type that does something when it is
/// dropped.
#[derive(Clone, Copy)]
pub struct Seen<'a> {
    crates: &'a Crate,
    owns: bool,
}

impl<'a> From<&'a Crate> for Seen<'a> {
    fn from(crates: &'a Crate) -> Self {
        let owns = crates.owns;
        Self { crates, owns }
    }
}

impl std::ops::Deref for Seen<'_> {
    type Target = Crate;

    fn deref(&self) -> &Crate {
        self.crates
    }
}

/// Functions and methods whose value drops nothing but memory.
const QUIET: [&str; 71] = [
    "as_bytes",
    "as_deref",
    "as_millis",
    "as_mut",
    "as_os_str",
    "as_path",
    "as_ref",
    "as_secs",
    "as_slice",
    "as_str",
    "bytes",
    "char_indices",
    "chars",
    "chunks",
    "collect",
    "components",
    "concat",
    "count",
    "create_dir_all",
    "current_dir",
    "display",
    "enumerate",
    "file_name",
    "file_type",
    "filter",
    "first",
    "flush",
    "format",
    "from_utf8_lossy",
    "into_iter",
    "is_empty",
    "iter",
    "iter_mut",
    "join",
    "keys",
    "len",
    "lines",
    "now",
    "parent",
    "peekable",
    "pointer",
    "remove_file",
    "rename",
    "replace",
    "rev",
    "rsplit",
    "skip",
    "split",
    "split_ascii_whitespace",
    "split_whitespace",
    "splitn",
    "strong_count",
    "sum",
    "temp_dir",
    "to_lowercase",
    "to_owned",
    "to_path_buf",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "to_vec",
    "trim",
    "trim_end",
    "trim_matches",
    "trim_start",
    "values",
    "weak_count",
    "windows",
    "with_extension",
    "write_all",
];

/// Functions and methods whose value, if another than the pattern asks for, holds nothing.
const EMPTY: [&str; 35] = [
    "as_array",
    "as_bool",
    "as_deref",
    "as_f64",
    "as_i64",
    "as_mut",
    "as_object",
    "as_ref",
    "as_slice",
    "as_str",
    "as_u64",
    "canonicalize",
    "checked_add",
    "checked_div",
    "checked_mul",
    "checked_sub",
    "duration_since",
    "elapsed",
    "first",
    "from_slice",
    "from_str",
    "from_utf8",
    "from_value",
    "get",
    "get_mut",
    "metadata",
    "parse",
    "read_to_string",
    "split_once",
    "strip_prefix",
    "strip_suffix",
    "to_str",
    "to_string",
    "to_value",
    "var",
];

/// Methods that take what they are called on, so that it is no temporary.
const TAKING: [&str; 9] = [
    "collect",
    "count",
    "enumerate",
    "filter",
    "map",
    "peekable",
    "rev",
    "skip",
    "sum",
];

/// Methods whose value may be the one they are called on.
const SAME: [&str; 9] = [
    "clone",
    "cloned",
    "copied",
    "expect",
    "ok",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
];

/// Methods that take a lock or a borrow, whatever else the project calls so.
const LOCKS: [&str; 21] = [
    "acquire",
    "acquire_many",
    "acquire_many_owned",
    "acquire_owned",
    "borrow",
    "borrow_and_update",
    "borrow_mut",
    "lock",
    "lock_owned",
    "read",
    "read_owned",
    "try_acquire",
    "try_acquire_owned",
    "try_borrow",
    "try_borrow_mut",
    "try_lock",
    "try_lock_owned",
    "try_read",
    "try_write",
    "write",
    "write_owned",
];

/// Functions whose value may hold one of any type, or the error of one.
const HOLDING: [&str; 10] = [
    "collect",
    "concat",
    "from_slice",
    "from_str",
    "from_value",
    "into_iter",
    "parse",
    "replace",
    "to_owned",
    "to_vec",
];

/// Whether what `call` gives may hold a value of the project's own.
fn holds(call: &Expr, crates: Seen) -> bool {
    let (name, given) = match call {
        Expr::MethodCall(call) => (&call.method, call.turbofish.as_ref()),
        Expr::Call(call) => match &*call.func {
            Expr::Path(path) => match path.path.segments.last() {
                Some(last) => match &last.arguments {
                    syn::PathArguments::AngleBracketed(given) => (&last.ident, Some(given)),
                    _ => (&last.ident, None),
                },
                None => return false,
            },
            _ => return false,
        },
        _ => return false,
    };
    // `str::replace` has two arguments, as the function has, but gives a new text.
    let is_text = matches!(call, Expr::MethodCall(call) if call.method == "replace");
    crates.owns
        && !is_text
        && HOLDING.iter().any(|holding| name == holding)
        // The error of a type of the project's own may be another such.
        && !given.is_some_and(|given| {
            let parses = name == "parse" || name == "from_str";
            crates.asyncs.are_plain(given) && !(parses && crates.asyncs.has_own(given))
        })
}

/// Whether `pat` is `Some(a)`, which only `None` is not.
fn is_some(pat: &Pat) -> bool {
    fn takes_all(pat: &Pat) -> bool {
        match pat {
            Pat::Ident(name) => name.subpat.is_none() && is_name(&name.ident),
            Pat::Wild(_) | Pat::Rest(_) => true,
            Pat::Tuple(parts) => parts.elems.iter().all(takes_all),
            Pat::Paren(inner) => takes_all(&inner.pat),
            Pat::Reference(inner) => takes_all(&inner.pat),
            _ => false,
        }
    }
    matches!(pat, Pat::TupleStruct(some)
        if some.path.segments.last().is_some_and(|last| last.ident == "Some")
            && some.elems.iter().all(takes_all))
}

/// Whether dropping `value` may do something, as far as names tell.
fn acts(value: &Expr, crates: Seen) -> bool {
    let is_empty = |name: &syn::Ident, own: bool| is_plain(name, own, &EMPTY, crates);
    match bare(value) {
        value if holds(value, crates) => true,
        Expr::MethodCall(call) if call.method == "get" && crates.lends => true,
        Expr::MethodCall(call) if is_empty(&call.method, on_self(call)) => false,
        Expr::Call(call) if called(call).is_some_and(|name| is_empty(name, true)) => false,
        Expr::Await(value) => acts(&value.base, crates),
        Expr::Tuple(parts) => parts.elems.iter().any(|part| acts(part, crates)),
        Expr::Array(parts) => parts.elems.iter().any(|part| acts(part, crates)),
        Expr::Lit(_) | Expr::Reference(_) | Expr::Closure(_) => false,
        value => !is_quiet(value, crates),
    }
}

/// Whether what a function `name` gives is plain: it is one of `names`, or, where it is the
/// project's `own`, its type tells.
fn is_plain(name: &syn::Ident, own: bool, names: &[&str], crates: Seen) -> bool {
    !LOCKS.iter().any(|lock| name == lock)
        && match crates.asyncs.gives_plain(&name.to_string()) {
            Some(false) => false,
            Some(true) if own => true,
            _ => names.iter().any(|plain| name == plain),
        }
}

/// Whether `call` is of a method of `self`.
fn on_self(call: &syn::ExprMethodCall) -> bool {
    matches!(bare(&call.receiver), Expr::Path(path) if path.path.is_ident("self"))
}

/// The last name of what `call` calls.
fn called(call: &syn::ExprCall) -> Option<&syn::Ident> {
    match &*call.func {
        Expr::Path(path) => path.path.segments.last().map(|last| &last.ident),
        _ => None,
    }
}

/// Whether `call` is of a plain type of `std`: `Path::new(a)`, `u8::try_from(a)`.
fn is_std(call: &syn::ExprCall, crates: Seen) -> bool {
    const PLAIN: [&str; 24] = [
        "Duration",
        "Instant",
        "Path",
        "PathBuf",
        "String",
        "SystemTime",
        "Vec",
        "bool",
        "char",
        "f32",
        "f64",
        "i128",
        "i16",
        "i32",
        "i64",
        "i8",
        "isize",
        "str",
        "u128",
        "u16",
        "u32",
        "u64",
        "u8",
        "usize",
    ];
    matches!(&*call.func, Expr::Path(path)
        if path.path.segments.iter().rev().nth(1)
            .is_some_and(|of| PLAIN.iter().any(|plain| of.ident == plain)
                && !crates.asyncs.has_type(&of.ident.to_string())))
}

/// Whether `name` in a pattern is a binding, not a constant or a variant.
fn is_name(name: &syn::Ident) -> bool {
    !name.to_string().starts_with(char::is_uppercase)
}

/// Whether making `value` leaves a temporary whose drop may do something.
pub fn keeps<'a>(value: &Expr, crates: impl Into<Seen<'a>>) -> bool {
    let crates = crates.into();
    struct Keeps<'a>(bool, Seen<'a>);
    impl<'ast> Visit<'ast> for Keeps<'_> {
        fn visit_expr(&mut self, value: &'ast Expr) {
            let on = match value {
                Expr::MethodCall(call) => {
                    let takes = TAKING.iter().any(|name| call.method == name)
                        && !self.1.asyncs.lends(&call.method.to_string());
                    (!takes).then_some(&*call.receiver)
                }
                Expr::Reference(value) => Some(&*value.expr),
                Expr::Field(_) | Expr::Index(_) => Some(value),
                Expr::Unary(one) if matches!(one.op, syn::UnOp::Deref(_)) => Some(value),
                Expr::Match(choice) => Some(&*choice.expr),
                Expr::Let(test) => Some(&*test.expr),
                // A closure that holds something.
                Expr::Call(call) if !matches!(&*call.func, Expr::Path(_)) => Some(&*call.func),
                Expr::Closure(_) | Expr::Async(_) => return,
                // They let go of theirs.
                Expr::Binary(both) if is_lazy(&both.op) => return,
                Expr::Binary(both) if compares(both, self.1) => {
                    self.0 |= leaves(&both.left, self.1);
                    Some(&*both.right)
                }
                value if formatted(value).is_some() => return,
                // Only one that is an object makes each value in a statement.
                Expr::Macro(call) if json(value).is_some() => {
                    self.0 |= match syn::parse2(call.mac.tokens.clone()) {
                        Ok(Expr::Array(parts)) => {
                            parts.elems.iter().any(|part| leaves(part, self.1))
                        }
                        Ok(given) => leaves(&given, self.1),
                        Err(_) => false,
                    };
                    None
                }
                _ => None,
            };
            // The elements that these join are texts or slices.
            let joins = matches!(value, Expr::MethodCall(call)
                if call.method == "join" || call.method == "concat");
            let collects =
                |on: &Expr| matches!(bare(on), Expr::MethodCall(on) if on.method == "collect");
            self.0 |= on.is_some_and(|on| !(joins && collects(on)) && leaves(on, self.1));
            visit::visit_expr(self, value);
        }

        fn visit_macro(&mut self, call: &'ast syn::Macro) {
            let given = arguments(call);
            // `matches!` is a `match`.
            let name = call.path.segments.last().map(|last| last.ident.to_string());
            let name = name.unwrap_or_default();
            self.0 |= name == "matches" && given.first().is_some_and(|on| leaves(on, self.1));
            // The others may borrow each, as `write!` does.
            self.0 |= !DONE.contains(&name.as_str())
                && given.iter().any(|given| leaves(named(given), self.1));
            for given in &given {
                self.visit_expr(given);
            }
        }
    }
    let mut found = Keeps(false, crates);
    found.visit_expr(value);
    found.0
}

/// Macros that let go of what they are given, or take it.
const DONE: [&str; 14] = [
    "assert",
    "debug_assert",
    "eprint",
    "eprintln",
    "format",
    "json",
    "matches",
    "panic",
    "print",
    "println",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
];

/// The value of `name = value`.
fn named(given: &Expr) -> &Expr {
    match given {
        Expr::Assign(named) => &named.right,
        given => given,
    }
}

/// Whether `both` borrows its sides, and one may do something when it is dropped.
fn compares(both: &syn::ExprBinary, crates: Seen) -> bool {
    let is_literal = |side: &Expr| matches!(bare(side), Expr::Lit(_));
    // `1` is compared with a number.
    let plain = is_literal(&both.left) || is_literal(&both.right);
    is_test(&both.op) && crates.owns && (crates.compares || !plain)
}

/// Whether `on`, borrowed or looked at, is a temporary whose drop may do something.
fn leaves(on: &Expr, crates: Seen) -> bool {
    match root(on) {
        Expr::Path(path) => crates.asyncs.is_acting(&path.path),
        on => is_made(on) && !is_quiet(on, crates),
    }
}

/// Whether `value`, one of a `json!`, may do something when it is dropped.
fn remains(value: &Expr, crates: Seen) -> bool {
    match bare(value) {
        // `Value::from(a)` of `serde_json` holds only such.
        Expr::Call(call) if is_value(call, crates) => false,
        Expr::Binary(both) => !is_test(&both.op) && !is_lazy(&both.op) && crates.sums,
        Expr::Unary(one) if !matches!(one.op, syn::UnOp::Deref(_)) => crates.sums,
        value => leaves(value, crates),
    }
}

/// Whether `call` makes a `Value` of `serde_json`.
fn is_value(call: &syn::ExprCall, crates: Seen) -> bool {
    const MADE: [&str; 6] = ["Array", "Bool", "Number", "Object", "String", "from"];
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let mut names = path
        .path
        .segments
        .iter()
        .rev()
        .map(|part| part.ident.to_string());
    names.next().is_some_and(|name| MADE.contains(&name.as_str()))
        && names.next().is_some_and(|of| of == "Value")
        // `Self::Value` is given elsewhere.
        && !names.next().is_some_and(|of| of.starts_with(char::is_uppercase))
        && !crates.asyncs.has_value()
}

/// Whether `value`, moved into a temporary, may do something when that is dropped.
fn fills(value: &Expr, crates: Seen) -> bool {
    let is_local = matches!(bare(value), Expr::Path(_)) && crates.owns;
    is_local || leaves(value, crates)
}

/// Whether an `else` after `test` could see something held.
pub fn passes<'a>(test: &syn::ExprLet, crates: impl Into<Seen<'a>>) -> bool {
    let crates = crates.into();
    crates.drops
        && (keeps(&test.expr, crates)
            || leaves(&test.expr, crates) && !is_some(&test.pat) && acts(&test.expr, crates))
}

/// Whether dropping `value`, which is new, only frees memory, as far as names tell.
fn is_quiet(value: &Expr, crates: Seen) -> bool {
    let by_name = |name: &syn::Ident, own: bool| {
        is_plain(name, own, &QUIET, crates) || is_plain(name, own, &EMPTY, crates)
    };
    match value {
        value if holds(value, crates) => false,
        Expr::MethodCall(call) if call.method.to_string().starts_with("get") && crates.lends => {
            false
        }
        Expr::MethodCall(call) if SAME.iter().any(|same| call.method == same) => {
            let on = root(&call.receiver);
            is_made(on) && is_quiet(on, crates)
        }
        // `pool.get()`, not `map.get(k)`.
        Expr::MethodCall(call) if call.method == "get" && call.args.is_empty() => {
            is_plain(&call.method, on_self(call), &[], crates)
        }
        Expr::MethodCall(call) => by_name(&call.method, on_self(call)),
        Expr::Call(call) if is_std(call, crates) => {
            !call.args.iter().any(|given| leaves(given, crates))
        }
        // `Some(a)`, `Own(a)`.
        Expr::Call(call) if called(call).is_some_and(|name| !is_name(name)) => {
            let own = match &*call.func {
                Expr::Path(path) => crates.asyncs.makes_plain(&path.path),
                _ => None,
            };
            let is_std = called(call)
                .is_some_and(|name| ["Some", "Ok", "Err"].iter().any(|std| name == std));
            own.unwrap_or(is_std) && !call.args.iter().any(|given| fills(given, crates))
        }
        Expr::Call(call) => called(call).is_some_and(|name| by_name(name, true)),
        Expr::Await(value) => is_quiet(bare(&value.base), crates),
        Expr::Try(value) => is_quiet(bare(&value.expr), crates),
        Expr::Macro(call) if call.mac.path.is_ident("vec") => {
            !(arguments(&call.mac).iter()).any(|given| fills(given, crates))
        }
        Expr::Macro(_) => formatted(value).is_some() || json(value).is_some(),
        Expr::Array(parts) => !parts.elems.iter().any(|given| fills(given, crates)),
        Expr::Tuple(parts) => !parts.elems.iter().any(|given| fills(given, crates)),
        Expr::Binary(_) | Expr::Unary(_) => !(crates.owns && crates.operates),
        Expr::Range(range) => {
            !([&range.start, &range.end].into_iter().flatten()).any(|side| fills(side, crates))
        }
        Expr::Cast(_) => true,
        _ => false,
    }
}

/// Whether `op` compares.
fn is_test(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq(_) | BinOp::Ne(_) | BinOp::Lt(_) | BinOp::Le(_) | BinOp::Gt(_) | BinOp::Ge(_)
    )
}

fn is_lazy(op: &BinOp) -> bool {
    matches!(op, BinOp::And(_) | BinOp::Or(_))
}

/// The arguments of `value`, a `format!`.
fn formatted(value: &Expr) -> Option<Vec<Expr>> {
    match value {
        Expr::Call(call) if matches!(&*call.func, Expr::Path(path) if path.path.is_ident("format")) => {
            Some(call.args.iter().cloned().collect())
        }
        Expr::Macro(call) if call.mac.path.is_ident("format") => Some(arguments(&call.mac)),
        _ => None,
    }
}

/// The values of the objects in `value`, a `json!`.
fn json(value: &Expr) -> Option<Vec<Expr>> {
    match value {
        Expr::Macro(call) if call.mac.path.segments.last()?.ident == "json" => {
            let mut found = Vec::new();
            json_values(call.mac.tokens.clone(), false, &mut found);
            Some(found)
        }
        _ => None,
    }
}

/// `inside`: `tokens` are of a value of an object.
fn json_values(tokens: TokenStream, inside: bool, found: &mut Vec<Expr>) {
    let all: Vec<TokenTree> = tokens.clone().into_iter().collect();
    // An array without objects is one value.
    let whole = (syn::parse2::<Expr>(tokens.clone()).ok())
        .filter(|value| inside && matches!(value, Expr::Array(_)));
    let is = |token: &TokenTree, mark: char| matches!(token, TokenTree::Punct(one) if one.as_char() == mark);
    if let [TokenTree::Group(group)] = all.as_slice() {
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        for part in inner.split(|token| is(token, ',')) {
            // The first `:` that is not of a `::`.
            let key = (0..part.len()).find(|&at| {
                is(&part[at], ':')
                    && !part.get(at + 1).is_some_and(|next| is(next, ':'))
                    && !(at > 0 && is(&part[at - 1], ':'))
            });
            match (group.delimiter(), key) {
                (Delimiter::Brace, Some(key)) => {
                    json_values(part[key + 1..].iter().cloned().collect(), true, found);
                }
                (Delimiter::Bracket, _) if whole.is_none() => {
                    json_values(part.iter().cloned().collect(), inside, found);
                }
                _ => {}
            }
        }
    }
    if whole.is_some() {
        found.extend(whole);
    } else if inside
        && !matches!(all.as_slice(), [TokenTree::Group(group)] if group.delimiter() != Delimiter::Parenthesis)
    {
        found.extend(syn::parse2::<Expr>(tokens));
    }
}

struct Early<'a> {
    text: &'a str,
    crates: &'a Crate,
    edits: &'a mut Edits,
    times: usize,
}

impl Early<'_> {
    /// `value` between these.
    fn put(&mut self, value: &Expr, before: String, after: &str) {
        let place = range(value);
        self.edits.before(place.start, before);
        self.visit_expr(value);
        self.edits.after(place.end, after.to_string());
        self.times += 1;
    }
}

impl<'ast> Visit<'ast> for Early<'_> {
    fn visit_local(&mut self, local: &'ast syn::Local) {
        match (&local.pat, &local.init) {
            (Pat::Type(typed), Some(init)) if init.diverge.is_some() => {
                let ty = &self.text[range(&*typed.ty)];
                let made = format!("({{ let made: {ty} = ");
                let end = range(&*typed.pat).end..range(&*typed.ty).end;
                self.edits.replace(end, "");
                self.put(&init.expr, made, "; made })");
                if let Some((_, other)) = &init.diverge {
                    self.visit_expr(other);
                }
            }
            _ => visit::visit_local(self, local),
        }
    }

    fn visit_expr(&mut self, value: &'ast Expr) {
        let (Some(given), Expr::Macro(call)) = (json(value), value) else {
            return visit::visit_expr(self, value);
        };
        // Each value of an object is a statement of its own, which borrows it.
        let name = &self.text[range(&call.mac.path)];
        for given in &given {
            let acts = self.crates.owns && self.crates.writes && remains(given, self.crates.into());
            if keeps(given, self.crates) || guards(given) || acts {
                self.put(given, format!("({{ let made = {name}!("), "); made })");
            } else {
                self.visit_expr(given);
            }
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for given in &arguments(call) {
            self.visit_expr(given);
        }
    }
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut early = Early {
        text,
        crates,
        edits,
        times: 0,
    };
    early.visit_file(file);
    let times = early.times;
    count(&mut out.counts, RULE, times);
}

const HELD: &str = "R52 `if let` that holds a lock in its `else`";

/// `text` of a crate before the 2024 edition, with a `match` for each `if let` whose `else`
/// Rust runs before it lets go of what the `if let` looks at: a `match` does that here too.
/// `behaviour` tells of those that stay.
pub fn held(text: &str, crates: &Crate, edition: u16, counts: &mut Counts) -> Option<String> {
    if edition >= 2024 || !text.contains("else") {
        return None;
    }
    let file = tree::parse(text, syn::parse_file).ok()?;
    // A `match` that is not needed does no harm, so in doubt a value may hold something.
    let crates = Seen {
        crates,
        owns: crates.drops,
    };
    let mut found = Holding {
        text,
        crates,
        edits: Edits::default(),
        turned: BTreeSet::new(),
    };
    found.visit_file(&file);
    let new = (!found.turned.is_empty()).then(|| found.edits.apply(text))??;
    // One rule must not cost the file the others.
    tree::parse(&new, syn::parse_file).ok()?;
    count(counts, HELD, found.turned.len());
    Some(new)
}

struct Holding<'a> {
    text: &'a str,
    crates: Seen<'a>,
    edits: Edits,
    /// Where each `if` starts that is a `match` now.
    turned: BTreeSet<usize>,
}

impl<'ast> Visit<'ast> for Holding<'_> {
    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        visit::visit_expr_if(self, branch);
        self.turn(branch);
        let start = |branch: &syn::ExprIf| range(&branch.if_token).start;
        // An `else` takes a block or an `if`.
        if let (false, Some((_, other))) =
            (self.turned.contains(&start(branch)), &branch.else_branch)
        {
            if matches!(&**other, Expr::If(other) if self.turned.contains(&start(other))) {
                let place = range(&**other);
                self.edits.before(place.start, "{ ");
                self.edits.after(place.end, " }");
            }
        }
    }
}

impl Holding<'_> {
    fn turn(&mut self, branch: &syn::ExprIf) {
        let (Expr::Let(head), Some((word, _))) = (&*branch.cond, &branch.else_branch) else {
            return;
        };
        if !guards(&head.expr) && !passes(head, self.crates) {
            return;
        }
        let (whole, value) = (range(branch), range(&*head.expr));
        let (start, pat) = (range(&branch.if_token).start, range(&*head.pat));
        let between = [start..pat.start, pat.end..value.start];
        // A comment there would be lost.
        let is_bare = |gap: &std::ops::Range<usize>| {
            (self.text[gap.clone()].split_whitespace())
                .all(|word| matches!(word, "if" | "let" | "="))
        };
        if !branch.attrs.is_empty() || !between.iter().all(is_bare) {
            return;
        }
        // What comes after stays on its line, for what tells of it.
        let lines = self.text[start..value.start].matches('\n').count();
        let pat = &self.text[pat];
        if pat.contains('\n') && (pat.contains('"') || pat.contains("//")) {
            return;
        }
        let pat = if pat.contains('\n') {
            pat.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            pat.to_string()
        };
        self.edits
            .replace(start..value.start, format!("match {}", "\n".repeat(lines)));
        self.edits.after(value.end, format!(" {{ {pat} =>"));
        self.edits.replace(range(word), "_ =>");
        self.edits.after(whole.end, " }");
        self.turned.insert(start);
    }
}

#[cfg(test)]
mod tests {
    use super::held;
    use crate::names::Crate;
    use crate::rules::{rewrite, Counts};

    #[test]
    fn the_value_of_an_object_lets_go_of_its_own() {
        for (old, wanted) in [
            ("g(json!([n().len()]), b);", ""),
            (
                "let a = json!({ \"n\": n().len(), A::B: 1 });",
                "let a = json!({ \"n\": ({ let made = json!(n().len()); made }), A::B: 1 });",
            ),
            (
                "g(json!({ \"n\": [n().len()] }), b);",
                "g(json!({ \"n\": ({ let made = json!([n().len()]); made }) }), b);",
            ),
            ("g(json!({ \"n\": s.trim().len() }), b);", ""),
            ("let a = n().len() > 1 && g(format(\"{}\", n().len()));", ""),
        ] {
            let text = |line: &str| format!("fn f() {{\n    {line}\n}}\n");
            let wanted = if wanted.is_empty() { old } else { wanted };
            assert_eq!(new(&text(old)), text(wanted));
        }
    }

    #[test]
    fn a_let_else_with_a_type_makes_its_value_first() {
        for (old, wanted) in [
            (
                "let Ok([a, b]): Result<[u8; 2], _> = v.try_into() else {",
                "let Ok([a, b]) = ({ let made: Result<[u8; 2], _> = v.try_into(); made }) else {",
            ),
            ("let Ok(a) = s.parse() else {", ""),
        ] {
            let text = |line: &str| format!("fn f() {{\n    {line} g(); return; }};\n}}\n");
            let wanted = if wanted.is_empty() { old } else { wanted };
            assert_eq!(new(&text(old)), text(wanted));
        }
    }

    #[test]
    fn an_if_let_holds_its_lock_in_the_else_as_before_2024() {
        let new = |line: &str, edition: u16| {
            let text = format!("fn f() {{\n    {line}\n}}\n");
            let new = held(&text, &Crate::default(), edition, &mut Counts::default())?;
            let new = new.strip_prefix("fn f() {\n    ")?.strip_suffix("\n}\n")?;
            Some(new.to_string())
        };
        for (old, wanted) in [
            (
                "if let Some(a) = m.lock().unwrap().pop() { g(a) } else { h() }",
                "match m.lock().unwrap().pop() { Some(a) => { g(a) } _ => { h() } }",
            ),
            (
                "let b = if let Some(1 | 2) = m.borrow().get(0) { 1 } /* c */ else { 2 };",
                "let b = match m.borrow().get(0) { Some(1 | 2) => { 1 } /* c */ _ => { 2 } };",
            ),
            (
                "if n == 4 { 1 } else if let Some(2) = m.lock().unwrap().first() { 2 } else { 3 }",
                "if n == 4 { 1 } else { match m.lock().unwrap().first() { Some(2) => { 2 } \
                 _ => { 3 } } }",
            ),
            (
                "if let (\n    Some(a),\n    1,\n) = m.borrow().get(0) { 1 } else { 2 }",
                "match \n\n\nm.borrow().get(0) { ( Some(a), 1, ) => { 1 } _ => { 2 } }",
            ),
            (
                "if let Some(a) = m.lock().unwrap().pop() { g(a) } else if let Ok(b) = \
                 n.read().unwrap().get() { h(b) } else { i() }",
                "match m.lock().unwrap().pop() { Some(a) => { g(a) } _ => match \
                 n.read().unwrap().get() { Ok(b) => { h(b) } _ => { i() } } }",
            ),
        ] {
            assert_eq!(new(old, 2021).as_deref(), Some(wanted));
            assert_eq!(new(old, 2024), None);
        }
        for old in [
            "if let Some(a) = m.lock().unwrap().pop() { g(a) }",
            "if let Some(a) = v.pop() { g(a) } else { h() }",
            "if let Some(a) = /* c */ m.lock().unwrap().pop() { g(a) } else { h() }",
        ] {
            assert_eq!(new(old, 2021), None, "{old}");
        }
    }

    /// `Loud` has a `Drop`; `Kind` has none in it.
    #[test]
    fn what_a_drop_may_be_in_is_told() {
        let types = "struct Unit; impl Drop for Unit { fn drop(&mut self) {} } \
                     struct Path(Unit); trait Load { fn load() -> Self::Value; } \
                     struct Loud(u8); struct Kind(u8); const C: Loud = Loud(1); \
                     const K: Kind = Kind(1); impl Drop for Loud { fn drop(&mut self) {} } \
                     fn made() -> Loud { C }";
        let mut crates = Crate {
            drops: true,
            owns: true,
            operates: true,
            ..Crate::default()
        };
        crates.asyncs.add(&syn::parse_file(types).expect("Rust"));
        let keeps = |value: &str, crates: &Crate| {
            super::keeps(&syn::parse_str(value).expect("Rust"), crates)
        };
        for value in [
            "Loud(1).len()",
            "Unit.len()",
            "Self(1).len()",
            "Path::new(a).len()",
            "json!(made())",
            "json!([made()])",
            "load().len()",
            "(made()..made()).start.len()",
            "len(&Loud(1))",
            "Some(Loud(1)).is_some()",
            "Some(a).is_some()",
            "Loud(1).0.len()",
            "vec![Loud(1)].len()",
            "made() == made()",
            "write!(s, \"{}\", made())",
            "write!(s, \"{a}\", a = made())",
            "(&a + &b).size()",
            "C.go()",
            "s.parse::<Loud>().is_ok()",
            "s.parse::<Kind>().is_ok()",
            "v.iter().map(f).collect::<Vec<_>>().len()",
        ] {
            assert!(keeps(value, &crates), "{value}");
        }
        for value in [
            "Kind(1).len()",
            "Some(1).is_some()",
            "K.go()",
            "json!({ \"a\": made() })",
            "println!(\"{}\", made())",
            "s.parse::<u8>().is_ok()",
            "v.iter().map(f).collect::<Vec<String>>().len()",
            "v.iter().map(f).collect::<Vec<_>>().join(a)",
            "s.trim().replace(a, b).len() == 1",
        ] {
            assert!(!keeps(value, &crates), "{value}");
        }
        crates.owns = false;
        for value in ["(&a + &b).size()", "Some(a).is_some()", "s.parse().is_ok()"] {
            assert!(!keeps(value, &crates), "{value}");
        }
        crates.lends = true;
        assert!(keeps("m.get(k).is_some()", &crates));
    }

    /// `Loud` has a `Drop`; `line` stands in a `json!` with `types` beside it.
    #[test]
    fn a_value_of_an_object_that_does_nothing_stays() {
        let is_put = |types: &str, value: &str| {
            let loud = "struct Loud(u8); impl Drop for Loud { fn drop(&mut self) {} }";
            let text = format!(
                "{loud}\n{types}\nfn f() {{\n    let a = json!({{ \"a\": {value} }});\n}}\n"
            );
            let mut crates = Crate {
                drops: true,
                owns: true,
                operates: true,
                ..Crate::default()
            };
            crates.asyncs.add(&syn::parse_file(&text).expect("Rust"));
            crates.writes = crates.asyncs.writes_acting(true);
            crates.sums = crates.asyncs.operates_acting();
            let new = rewrite(&text, &crates).expect("Rust").expect("Rust still");
            new.text.contains("made = json!")
        };
        // None of these types lets a value do something.
        for types in [
            "",
            "struct Has(Loud);",
            "#[derive(Debug, Clone, Deserialize)] struct Has(Loud, Arc<u8>);",
            "#[derive(Serialize)] struct Row { at: DateTime<Utc>, n: Option<Kind> } \
             #[derive(Debug, serde::Serialize)] enum Kind { A, B(String) }",
            "#[derive(Serialize)] struct Page<T> { #[serde(rename = \"with\")] all: Vec<T> }",
            "#[derive(Serialize)] struct Row { #[serde(skip_serializing_if = \"none\")] a: Url }",
            "#[derive(Serialize)] struct Row { #[serde(skip)] a: u8, b: Url }",
            "struct Id(u8); impl Serialize for Id { }",
            "struct Id(Uuid); impl Serialize for Id { }",
            "#[derive(Serialize)] struct Id<T> { #[serde(skip)] of: PhantomData<T>, n: u8 }",
            "#[derive(Serialize)] struct Row { #[serde(with = \"seconds\")] at: DateTime<Utc> }",
            "#[derive(Serialize)] struct Row { #[serde(skip)] a: Mutex<PhantomData<u8>> }",
            "#[derive(Serialize)] struct Row { #[sqlx(skip)] a: Handle }",
            "bitflags! { #[derive(Serialize)] struct Row: u8 { const A = 1; } }",
            "#[derive(Entity)] struct Row { a: Arc<u8> }",
        ] {
            for value in ["get(&r, \"id\")", "self.x.clone()", "make()", "Kind::A"] {
                assert!(!is_put(types, value), "{types}: {value}");
            }
            // What it leaves is of any type.
            for value in ["n().len()", "m.lock().unwrap().len()", "Loud(1).0"] {
                assert!(is_put(types, value), "{types}: {value}");
            }
        }
        for types in [
            "#[derive(Serialize)] struct Row(Loud);",
            "#[derive(Serialize)] struct Row(Vec<Mid>); struct Mid { a: Loud }",
            "#[cfg_attr(feature = \"serde\", derive(Serialize))] struct Row(Loud);",
            "#[derive(Serialize)] struct Row { #[serde(skip)] a: Loud }",
            "#[derive(Serialize)] struct Row { #[serde(skip)] a: Handle }",
            "#[derive(Serialize)] struct Page<T> { #[serde(skip)] a: T }",
            "#[derive(Serialize)] enum Row { #[serde(skip)] A(Handle), B }",
            "#[derive(Serialize)] #[serde(into = \"u8\")] struct Row(Handle);",
            "#[derive(Serialize)] struct Row { a: Box<dyn Any> }",
            "#[derive(Serialize)] struct Row { a: Shared } type Shared = Arc<u8>;",
            "impl Serialize for Loud { }",
            "#[derive(Serialize)] struct Row { #[serde(skip)] a: Url } struct Url(Loud);",
            "struct Page<T>(T); impl<T> serde::Serialize for Page<T> { }",
            "impl Serialize for dyn Shape { }",
            "#[derive(Entity)] struct Row { a: Loud }",
            "#[model] struct Row { a: Loud }",
            "macro_rules! row { ($a:ident) => { #[derive(Serialize)] struct $a(Loud); } }",
            "macro_rules! row { ($a:ident) => { impl Drop for $a { fn drop(&mut self) {} } } }",
            "macro_rules! json { ($($a:tt)*) => { 1 } }",
            "use serde::Serialize as Written;",
            "struct B(u8); type A = B; impl Drop for A { fn drop(&mut self) {} }",
        ] {
            assert!(is_put(types, "make()"), "{types}");
            assert!(is_put(types, "self.x.clone()"), "{types}");
            assert!(!is_put(types, "s.len()"), "{types}");
        }
        // Where a value may do something, these still do not.
        let types = "impl Serialize for Loud { } ";
        for value in [
            "i * 2",
            "-i",
            "a == b",
            "a && b",
            "Value::Object(self.x.clone())",
            "serde_json::Value::from(self.x.clone())",
        ] {
            assert!(!is_put(types, value), "{value}");
            let plain = "impl Add for Id { type Output = Self; } struct Id(u8);";
            assert!(!is_put(&format!("{types}{plain}"), value), "{value}");
        }
        for (more, value) in [
            ("impl Mul<u8> for Loud { type Output = Self; }", "i * 2"),
            ("impl Neg for u8 { type Output = Loud; }", "-i"),
            ("impl<T> Add for W<T> { type Output = T; }", "a + b"),
            ("#[derive(Add)] struct Two(Loud);", "a + b"),
            (
                "macro_rules! op { ($a:ty) => { impl Add for $a { } } }",
                "a + b",
            ),
            ("enum Value { Object(Loud) }", "Value::Object(a.clone())"),
            ("use rows::Row as Value;", "Value::Object(a.clone())"),
            ("trait Value { }", "Value::from(a.clone())"),
            ("", "Self::Value::from(a.clone())"),
            ("", "Value::other(a.clone())"),
        ] {
            assert!(is_put(&format!("{types}{more}"), value), "{more}");
        }
    }

    fn new(text: &str) -> String {
        let new = rewrite(text, &Crate::default());
        new.expect("Rust").expect("Rust still").text
    }
}
