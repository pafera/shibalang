//! R30: where Rust drops what a value leaves, such as a lock, before the statement ends, and
//! shiba does not: the value of a `let .. else`, with what does not match, before the `else`;
//! what each side of `&&` and `||` leaves; what the arguments of `format!` and the values of an object in `json!` leave; and
//! what making `e` in `let a = &e;` leaves, which shiba keeps as long as `a`.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Pat, Stmt};

use crate::behaviour::{bare, guards};
use crate::edits::Edits;
use crate::futures::{is_made, is_pure, root};
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R30 what is dropped early";

/// Functions and methods whose value drops nothing but memory.
const QUIET: [&str; 69] = [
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

/// What a `let .. else` holds through its `else`, and Rust does not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    /// What its value leaves.
    Rest,
    /// The value too, as it is not what the pattern asks for.
    Value,
    /// What its value is a part of.
    Part,
}

/// What the `else` of `local` could see held.
pub fn held(local: &syn::Local, crates: &Crate) -> Option<Held> {
    let init = local.init.as_ref()?;
    let (_, other) = init.diverge.as_ref()?;
    let (pat, typed) = match &local.pat {
        Pat::Type(typed) => (&*typed.pat, true),
        pat => (pat, false),
    };
    let leaves = only_leaves(other);
    let value = bare(&init.expr);
    if matches!(
        value,
        Expr::Reference(_) | Expr::Field(_) | Expr::Index(_) | Expr::Unary(_)
    ) {
        return (!leaves && keeps(value, crates)).then_some(Held::Part);
    }
    if matches!(value, Expr::Path(_)) {
        return None;
    }
    let keeps = !leaves && keeps(value, crates);
    // A `match` can say the type, and copy out of what is let go.
    let matches = typed
        || !leaves && !is_some(pat) && acts(value, crates)
        || keeps && (names(pat).is_empty() || derefs(pat));
    match (matches, keeps) {
        (true, _) if refers(pat) => Some(Held::Part),
        (true, _) => Some(Held::Value),
        (false, true) => Some(Held::Rest),
        (false, false) => None,
    }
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
fn acts(value: &Expr, crates: &Crate) -> bool {
    let is_empty = |name: &syn::Ident, own: bool| is_plain(name, own, &EMPTY, crates);
    match bare(value) {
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
fn is_plain(name: &syn::Ident, own: bool, names: &[&str], crates: &Crate) -> bool {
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

/// Whether `call` is of a plain type of `std`: `Path::new(a)`.
fn is_std(call: &syn::ExprCall) -> bool {
    const PLAIN: [&str; 7] = [
        "Duration",
        "Instant",
        "Path",
        "PathBuf",
        "String",
        "SystemTime",
        "Vec",
    ];
    matches!(&*call.func, Expr::Path(path)
        if path.path.segments.iter().rev().nth(1)
            .is_some_and(|of| PLAIN.iter().any(|plain| of.ident == plain)))
}

/// Whether `name` in a pattern is a binding, not a constant or a variant.
fn is_name(name: &syn::Ident) -> bool {
    !name.to_string().starts_with(char::is_uppercase)
}

/// Whether `pat` binds by `ref`.
fn refers(pat: &Pat) -> bool {
    names(pat).iter().any(|name| name.by_ref.is_some())
}

/// Whether `pat` looks behind a `&`.
fn derefs(pat: &Pat) -> bool {
    struct Derefs(bool);
    impl<'ast> Visit<'ast> for Derefs {
        fn visit_pat_reference(&mut self, _: &'ast syn::PatReference) {
            self.0 = true;
        }
    }
    let mut found = Derefs(false);
    found.visit_pat(pat);
    found.0
}

/// What `pat` binds, each name once.
fn names(pat: &Pat) -> Vec<&syn::PatIdent> {
    struct Names<'ast>(Vec<&'ast syn::PatIdent>);
    impl<'ast> Visit<'ast> for Names<'ast> {
        fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
            if is_name(&name.ident) && self.0.iter().all(|other| other.ident != name.ident) {
                self.0.push(name);
            }
            visit::visit_pat_ident(self, name);
        }
    }
    let mut found = Names(Vec::new());
    found.visit_pat(pat);
    found.0
}

/// Whether the `else` runs nothing: `{ return None }`.
fn only_leaves(other: &Expr) -> bool {
    let Expr::Block(other) = other else {
        return false;
    };
    let [Stmt::Expr(leave, _)] = other.block.stmts.as_slice() else {
        return false;
    };
    match leave {
        Expr::Continue(_) => true,
        Expr::Break(leave) => leave.expr.as_deref().is_none_or(is_still),
        Expr::Return(leave) => leave.expr.as_deref().is_none_or(is_still),
        _ => false,
    }
}

/// Whether `value` only makes something: `Err(format!("{a}").into())`, `Vec::new()`.
fn is_still(value: &Expr) -> bool {
    let any = |names: &[&str], name: &syn::Ident| names.iter().any(|one| name == one);
    match bare(value) {
        Expr::Call(call) => {
            let Expr::Path(path) = &*call.func else {
                return false;
            };
            let parts: Vec<&syn::Ident> =
                path.path.segments.iter().map(|part| &part.ident).collect();
            call.args.iter().all(is_still)
                && match parts.as_slice() {
                    [name] => any(&["Some", "Ok", "Err", "format"], name),
                    [of, name] => {
                        any(&["Vec", "String", "HashMap", "BTreeMap"], of)
                            && any(&["new", "from"], name)
                    }
                    _ => false,
                }
        }
        Expr::MethodCall(call) => {
            call.args.is_empty()
                && any(&["into", "to_string", "to_owned"], &call.method)
                && is_still(&call.receiver)
        }
        Expr::Macro(call) => {
            call.mac.path.is_ident("format") && arguments(&call.mac).iter().all(is_still)
        }
        value => is_pure(value),
    }
}

/// Whether making `value` leaves a temporary whose drop may do something.
fn keeps(value: &Expr, crates: &Crate) -> bool {
    struct Keeps<'a>(bool, &'a Crate);
    impl<'ast> Visit<'ast> for Keeps<'_> {
        fn visit_expr(&mut self, value: &'ast Expr) {
            let on = match value {
                Expr::MethodCall(call) => Some(&*call.receiver),
                Expr::Reference(value) => Some(&*value.expr),
                Expr::Field(_) | Expr::Index(_) | Expr::Unary(_) => Some(value),
                Expr::Match(choice) => Some(&*choice.expr),
                Expr::Let(test) => Some(&*test.expr),
                Expr::Closure(_) | Expr::Async(_) => return,
                // They let go of theirs.
                Expr::Binary(both) if is_lazy(&both.op) => return,
                value if formatted(value).is_some() || json(value).is_some() => return,
                _ => None,
            };
            self.0 |= on.is_some_and(|on| leaves(on, self.1));
            visit::visit_expr(self, value);
        }

        fn visit_macro(&mut self, call: &'ast syn::Macro) {
            let given = arguments(call);
            // `matches!` is a `match`.
            self.0 |= (call.path.segments.last()).is_some_and(|last| last.ident == "matches")
                && given.first().is_some_and(|on| leaves(on, self.1));
            for given in &given {
                self.visit_expr(given);
            }
        }
    }
    let mut found = Keeps(false, crates);
    found.visit_expr(value);
    found.0
}

/// Whether `on`, borrowed or looked at, is a temporary whose drop may do something.
fn leaves(on: &Expr, crates: &Crate) -> bool {
    let on = root(on);
    is_made(on) && !is_quiet(on, crates)
}

/// Whether an `else` after `test` could see something held.
pub fn passes(test: &syn::ExprLet, crates: &Crate) -> bool {
    keeps(&test.expr, crates)
        || leaves(&test.expr, crates) && !is_some(&test.pat) && acts(&test.expr, crates)
}

/// Whether dropping `value`, which is new, only frees memory, as far as names tell.
fn is_quiet(value: &Expr, crates: &Crate) -> bool {
    let by_name = |name: &syn::Ident, own: bool| {
        is_plain(name, own, &QUIET, crates) || is_plain(name, own, &EMPTY, crates)
    };
    match value {
        Expr::MethodCall(call) if SAME.iter().any(|same| call.method == same) => {
            let on = root(&call.receiver);
            is_made(on) && is_quiet(on, crates)
        }
        // `pool.get()`, not `map.get(k)`.
        Expr::MethodCall(call) if call.method == "get" && call.args.is_empty() => {
            is_plain(&call.method, on_self(call), &[], crates)
        }
        Expr::MethodCall(call) => by_name(&call.method, on_self(call)),
        // `Some(a)`, `Path::new(a)`.
        Expr::Call(call) if called(call).is_some_and(|name| !is_name(name)) || is_std(call) => {
            !call.args.iter().any(|given| leaves(given, crates))
        }
        Expr::Call(call) => called(call).is_some_and(|name| by_name(name, true)),
        Expr::Await(value) => is_quiet(bare(&value.base), crates),
        Expr::Try(value) => is_quiet(bare(&value.expr), crates),
        Expr::Macro(call) if call.mac.path.is_ident("vec") => {
            !(arguments(&call.mac).iter()).any(|given| leaves(given, crates))
        }
        Expr::Macro(_) => formatted(value).is_some() || json(value).is_some(),
        Expr::Array(parts) => !parts.elems.iter().any(|given| leaves(given, crates)),
        Expr::Binary(_) | Expr::Cast(_) | Expr::Range(_) | Expr::Unary(_) => true,
        _ => false,
    }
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

/// `value` without the `?` and `unwrap` that hand it on.
fn given(value: &Expr) -> &Expr {
    match value {
        Expr::Try(value) => given(bare(&value.expr)),
        Expr::MethodCall(call) if call.method == "unwrap" || call.method == "expect" => {
            given(bare(&call.receiver))
        }
        value => value,
    }
}

/// The fields or elements that `value` is written with.
fn parts(value: &Expr) -> Box<dyn Iterator<Item = &Expr> + '_> {
    match value {
        Expr::Struct(value) => Box::new(value.fields.iter().map(|field| &field.expr)),
        Expr::Tuple(value) => Box::new(value.elems.iter()),
        Expr::Array(value) => Box::new(value.elems.iter()),
        _ => Box::new(std::iter::empty()),
    }
}

/// Whether making `value` calls anything.
fn runs(value: &Expr) -> bool {
    struct Runs(bool);
    impl<'ast> Visit<'ast> for Runs {
        fn visit_expr(&mut self, value: &'ast Expr) {
            match value {
                Expr::Call(_) | Expr::MethodCall(_) | Expr::Macro(_) | Expr::Await(_) => {
                    self.0 = true;
                }
                Expr::Closure(_) => {}
                _ => visit::visit_expr(self, value),
            }
        }
    }
    let mut found = Runs(false);
    found.visit_expr(value);
    found.0
}

/// The sides of the `&&` and `||` in `value`, in order.
pub fn sides<'a>(value: &'a Expr, found: &mut Vec<&'a Expr>) {
    match value {
        Expr::Binary(both) if is_lazy(&both.op) => {
            sides(&both.left, found);
            sides(&both.right, found);
        }
        _ => found.push(value),
    }
}

struct Early<'a> {
    text: &'a str,
    crates: &'a Crate,
    edits: &'a mut Edits,
    times: usize,
    /// Where the values start and end whose temporaries shiba drops right after them.
    ends: BTreeSet<(usize, usize)>,
    /// The values that a `let` borrows and that leave something.
    borrowed: BTreeSet<(usize, usize)>,
}

impl Early<'_> {
    fn ends(&mut self, value: &Expr) {
        let place = range(bare(value));
        self.ends.insert((place.start, place.end));
    }

    fn is_end(&self, value: &Expr) -> bool {
        let place = range(value);
        self.ends.contains(&(place.start, place.end))
    }

    /// `value` between these.
    fn put(&mut self, value: &Expr, before: String, after: String) {
        let place = range(value);
        self.edits.before(place.start, before);
        self.visit_expr(value);
        self.edits.after(place.end, after);
        self.times += 1;
    }

    /// Note what `value`, that of a `let`, borrows: only that lives as long as the name, and in
    /// shiba also what making it leaves.
    fn extended(&mut self, value: &Expr) {
        match bare(value) {
            Expr::Reference(borrow) => {
                self.indexes(&borrow.expr);
                self.lent(root(&borrow.expr));
            }
            Expr::Cast(value) => self.extended(&value.expr),
            // `Some(&e)`
            Expr::Call(call) if called(call).is_some_and(|name| !is_name(name)) => {
                call.args.iter().for_each(|given| self.extended(given));
            }
            value => parts(value).for_each(|part| self.extended(part)),
        }
    }

    /// Note the indexes in `place`, which is borrowed.
    fn indexes(&mut self, place: &Expr) {
        match bare(place) {
            Expr::Field(part) => self.indexes(&part.base),
            Expr::Unary(part) => self.indexes(&part.expr),
            Expr::Index(part) => {
                self.indexes(&part.expr);
                if keeps(&part.index, self.crates) {
                    let place = range(&*part.index);
                    self.borrowed.insert((place.start, place.end));
                }
            }
            _ => {}
        }
    }

    /// Note `value`, which is borrowed, or its parts.
    fn lent(&mut self, value: &Expr) {
        match bare(value) {
            value @ (Expr::Reference(_) | Expr::Path(_) | Expr::Lit(_)) => self.extended(value),
            value @ (Expr::Struct(_) | Expr::Tuple(_) | Expr::Array(_)) => {
                parts(value).for_each(|part| self.lent(part));
            }
            // They let go of theirs.
            Expr::Block(_) | Expr::Unsafe(_) | Expr::If(_) | Expr::Closure(_) => {}
            value if keeps(given(value), self.crates) => {
                let place = range(value);
                self.borrowed.insert((place.start, place.end));
            }
            _ => {}
        }
    }

    /// `value` in a block, which drops what it leaves.
    fn block(&mut self, value: &Expr) {
        self.ends(value);
        self.put(value, "({ let made = ".into(), "; made })".into());
    }

    /// `let P(a) = e else` as `let Some(a) = { let made = match e { P(a) => Some(a), .. }; made } else`.
    fn value(&mut self, local: &syn::Local, value: &Expr) {
        let (pat, ty) = match &local.pat {
            Pat::Type(typed) => (&*typed.pat, Some(&*typed.ty)),
            pat => (pat, None),
        };
        let names = names(pat);
        let list = |mutable: bool| {
            let names: Vec<String> = (names.iter())
                .map(|name| match name.mutability {
                    Some(_) if mutable => format!("mut {}", name.ident),
                    _ => name.ident.to_string(),
                })
                .collect();
            match names.as_slice() {
                [name] => format!("Some({name})"),
                names => format!("Some(({}))", names.join(", ")),
            }
        };
        let place = range(pat);
        let mut plain = Plain(Edits::default(), place.start);
        plain.visit_pat(pat);
        let Some(inner) = plain.0.apply(&self.text[place]) else {
            return;
        };
        self.edits.replace(range(&local.pat), list(true));
        let arms = format!("{{ {inner} => {}, _ => None }}", list(false));
        let (before, after) = if let Some(ty) = ty {
            let ty = &self.text[range(ty)];
            (
                format!("({{ let made: {ty} = "),
                format!("; match made {arms} }})"),
            )
        } else if self.text[range(value)].contains('{') {
            // Braces cannot stand in a `match` before its own.
            (
                "({ let made = match (".to_string(),
                format!(") {arms}; made }})"),
            )
        } else {
            (
                "({ let made = match ".to_string(),
                format!(" {arms}; made }})"),
            )
        };
        self.put(value, before, after);
    }
}

/// A pattern without its `mut`s, from an offset on.
struct Plain(Edits, usize);

impl<'ast> Visit<'ast> for Plain {
    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        if let Some(word) = &name.mutability {
            let word = range(word).start..range(&name.ident).start;
            self.0.replace(word.start - self.1..word.end - self.1, "");
        }
        visit::visit_pat_ident(self, name);
    }
}

impl<'ast> Visit<'ast> for Early<'_> {
    fn visit_local(&mut self, local: &'ast syn::Local) {
        let Some(init) = &local.init else {
            return;
        };
        match held(local, self.crates) {
            Some(Held::Rest) => self.block(&init.expr),
            Some(Held::Value) => self.value(local, &init.expr),
            Some(Held::Part) | None => {
                if init.diverge.is_none() {
                    self.ends(&init.expr);
                    self.extended(&init.expr);
                }
                self.visit_expr(&init.expr);
            }
        }
        if let Some((_, other)) = &init.diverge {
            self.visit_expr(other);
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        for stmt in &block.stmts {
            if let Stmt::Expr(value, _) = stmt {
                self.ends(value);
            }
        }
        visit::visit_block(self, block);
    }

    fn visit_expr_return(&mut self, leave: &'ast syn::ExprReturn) {
        if let Some(value) = &leave.expr {
            self.ends(value);
        }
        visit::visit_expr_return(self, leave);
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.ends(&closure.body);
        visit::visit_expr_closure(self, closure);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.ends(&branch.cond);
        visit::visit_expr_if(self, branch);
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.ends(&each.cond);
        visit::visit_expr_while(self, each);
    }

    fn visit_pat_guard(&mut self, pat: &'ast syn::PatGuard) {
        self.ends(&pat.guard);
        visit::visit_pat_guard(self, pat);
    }

    fn visit_expr(&mut self, value: &'ast Expr) {
        let place = range(value);
        if self.borrowed.remove(&(place.start, place.end)) {
            return self.block(value);
        }
        let ends = self.is_end(value);
        if matches!(value, Expr::Binary(both) if is_lazy(&both.op)) {
            let mut all = Vec::new();
            sides(value, &mut all);
            for (at, side) in all.iter().enumerate() {
                let seen = !ends || all[at + 1..].iter().any(|later| runs(later));
                if seen && !matches!(side, Expr::Let(_)) && keeps(side, self.crates) {
                    self.block(side);
                } else {
                    self.visit_expr(side);
                }
            }
            return;
        }
        let given = formatted(value).filter(|_| !ends).unwrap_or_default();
        if let Some(given) = json(value) {
            // Each value of an object is a statement of its own, which borrows it.
            let seen = !ends || given.len() > 1;
            let name = match value {
                Expr::Macro(call) => &self.text[range(&call.mac.path)],
                _ => return,
            };
            for given in &given {
                if seen && (keeps(given, self.crates) || guards(given)) {
                    self.put(
                        given,
                        format!("({{ let made = {name}!("),
                        "); made })".into(),
                    );
                } else {
                    self.visit_expr(given);
                }
            }
            return;
        }
        if (given.iter()).any(|given| keeps(given, self.crates) || guards(given)) {
            self.block(value);
        } else {
            visit::visit_expr(self, value);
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
        ends: BTreeSet::new(),
        borrowed: BTreeSet::new(),
    };
    early.visit_file(file);
    let times = early.times;
    count(&mut out.counts, RULE, times);
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn new(value: &str, other: &str) -> String {
        let text = format!(
            "fn f() -> R {{\n    let Some(x) = {value} else {{\n        {other}\n    }};\n    x\n}}\n"
        );
        let new = rewrite(&text, &Crate::default())
            .expect("Rust")
            .expect("Rust still");
        let line = new.text.lines().nth(1).expect("a line").trim();
        let line = line.strip_prefix("let Some(x) = ").expect("the start");
        line.strip_suffix(" else {").expect("the end").to_string()
    }

    #[test]
    fn what_an_else_could_see_held_is_dropped_first() {
        for value in [
            "m.lock().unwrap().get(k).copied()",
            "(m.lock().unwrap().pop(), 1)",
            "read(&state(), k)",
            "a?.b(1)",
            "pool.get().find(k)",
        ] {
            let wanted = format!("({{ let made = {value}; made }})");
            assert_eq!(new(value, "return g();"), wanted);
            for quiet in [
                "return None",
                "return Err(format!(\"{a}\", b).into())",
                "break Vec::new()",
            ] {
                assert_eq!(new(value, quiet), value);
            }
            assert_ne!(new(value, "return Err(format!(\"{}\", g()))"), value);
            assert_eq!(new(value, "continue"), value);
        }
        for value in [
            "map.get(k)",
            "s.trim().split(':').next()",
            "format!(\"{a}\").parse::<u8>()",
            "(0..9).find(is)",
            "*m.lock().unwrap()",
            "&m.lock().unwrap().x",
            "go(|| m.lock().unwrap().x())",
        ] {
            assert_eq!(new(value, "return g();"), value);
        }
    }

    #[test]
    fn a_value_that_does_not_match_is_dropped_first() {
        for (old, wanted) in [
            (
                "let Ok(mut x) = go()? else {",
                "let Some(mut x) = ({ let made = match go()? { Ok(x) => Some(x), _ => None }; made }) else {",
            ),
            (
                "let (Some(a), E::B { b, .. }, NONE) = (p, q(), r) else {",
                "let Some((a, b)) = ({ let made = match (p, q(), r) { (Some(a), E::B { b, .. }, NONE) => Some((a, b)), _ => None }; made }) else {",
            ),
            (
                "let Ok(()) = go() else {",
                "let Some(()) = ({ let made = match go() { Ok(()) => Some(()), _ => None }; made }) else {",
            ),
            (
                "let Ok(a): Result<u8, _> = s.parse() else {",
                "let Some(a) = ({ let made: Result<u8, _> = s.parse(); match made { Ok(a) => Some(a), _ => None } }) else {",
            ),
            (
                "let (A(mut a) | B(mut a)) = go(S {}) else {",
                "let Some(mut a) = ({ let made = match (go(S {})) { (A(a) | B(a)) => Some(a), _ => None }; made }) else {",
            ),
            (
                "let Some(&a) = m.lock().unwrap().get(b) else {",
                "let Some(a) = ({ let made = match m.lock().unwrap().get(b) { Some(&a) => Some(a), _ => None }; made }) else {",
            ),
            ("let Ok(a) = s.parse() else {", "let Ok(a) = s.parse() else {"),
            ("let Some((a, _)) = go() else {", "let Some((a, _)) = go() else {"),
            ("let Ok(a) = old else {", "let Ok(a) = old else {"),
        ] {
            for (start, end) in [("", ""), ("assert!({ ", " true });")] {
                let text = |line: &str| format!("fn f() {{\n    {start}{line} g(); return; }};{end}\n}}\n");
                let new = rewrite(&text(old), &Crate::default());
                let new = new.expect("Rust").expect("Rust still").text;
                assert_eq!(new, text(wanted).replace("assert!", "assert"));
            }
        }
    }

    #[test]
    fn each_side_and_each_text_lets_go_of_its_own() {
        const M: &str = "m.lock().unwrap().is_empty()";
        for (old, wanted) in [
            ("g(json!([n().len()]), b);".into(), String::new()),
            (
                "let a = &m.lock().unwrap().b.clone();".into(),
                "let a = &({ let made = m.lock().unwrap().b.clone(); made });".into(),
            ),
            (
                "let a = S { b: &n().c() };".into(),
                "let a = S { b: &({ let made = n().c(); made }) };".into(),
            ),
            ("let a = &m.lock().unwrap().b;".into(), String::new()),
            (
                "let a = &m.lock().unwrap().b.clone()?;".into(),
                "let a = &({ let made = m.lock().unwrap().b.clone()?; made });".into(),
            ),
            (
                "let a = &m.lock().unwrap().clone().b[..1];".into(),
                "let a = &({ let made = m.lock().unwrap().clone(); made }).b[..1];".into(),
            ),
            (
                "let a = &S { b: n().len() };".into(),
                "let a = &S { b: ({ let made = n().len(); made }) };".into(),
            ),
            (
                "let a = Some(&n().c());".into(),
                "let a = Some(&({ let made = n().c(); made }));".into(),
            ),
            (
                "let a = &(n().len() + 1);".into(),
                "let a = &(({ let made = n().len() + 1; made }));".into(),
            ),
            ("let a = &name().trim().to_string();".into(), String::new()),
            (
                "let a = &v[*m.lock().unwrap()].b;".into(),
                "let a = &v[({ let made = *m.lock().unwrap(); made })].b;".into(),
            ),
            ("let a = &v[i + 1];".into(), String::new()),
            ("let a = json!({ \"n\": n().len() });".into(), String::new()),
            (
                "let a = json!({ \"n\": n().len(), A::B: 1 });".into(),
                "let a = json!({ \"n\": ({ let made = json!(n().len()); made }), A::B: 1 });"
                    .into(),
            ),
            (
                format!("let a = !{M} || g();"),
                format!("let a = ({{ let made = !{M}; made }}) || g();"),
            ),
            (format!("let a = b && !{M};"), String::new()),
            (format!("let a = {M} && b;"), String::new()),
            (format!("if a || {M} {{}}"), String::new()),
            (
                format!("g(a || {M}, b);"),
                format!("g(a || ({{ let made = {M}; made }}), b);"),
            ),
            (
                "if v.is_empty() || v.iter().any(b) {}".into(),
                String::new(),
            ),
            ("let a = name().len() > 1 && g();".into(), String::new()),
            (
                "let a = slot().is_some() && g();".into(),
                "let a = ({ let made = slot().is_some(); made }) && g();".into(),
            ),
            (
                "let a = v.name().len() > 1 && g();".into(),
                "let a = ({ let made = v.name().len() > 1; made }) && g();".into(),
            ),
            (
                "let a = o.unwrap().len() > 1 && g();".into(),
                "let a = ({ let made = o.unwrap().len() > 1; made }) && g();".into(),
            ),
            (
                "let a = matches!(n(), Ok(_)) && g();".into(),
                "let a = ({ let made = matches!(n(), Ok(_)); made }) && g();".into(),
            ),
            (
                "g(json!({ \"n\": [n().len()] }), b);".into(),
                "g(json!({ \"n\": ({ let made = json!([n().len()]); made }) }), b);".into(),
            ),
            (
                "g(json!({ \"n\": s.trim().len() }), b);".into(),
                String::new(),
            ),
            (
                format!("g(format(\"{{}}\", {M}));"),
                format!("g(({{ let made = format(\"{{}}\", {M}); made }}));"),
            ),
            (format!("let a = format(\"{{}}\", {M});"), String::new()),
            ("g(format(\"{a}{}\", name().len()));".into(), String::new()),
        ] {
            let text = |line: &str| {
                format!("type Slot = Option<Permit>;\nfn slot() -> Slot {{\n    n()\n}}\nfn name() -> String {{\n    n()\n}}\nfn f() {{\n    {line}\n}}\n")
            };
            let file = syn::parse_file(&text(&old)).expect("Rust");
            let mut crates = Crate::default();
            crates.asyncs.add(&file);
            let new = rewrite(&text(&old), &crates)
                .expect("Rust")
                .expect("Rust still")
                .text;
            let wanted = if wanted.is_empty() { &old } else { &wanted };
            assert_eq!(new, text(wanted));
        }
    }
}
