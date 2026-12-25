//! R30: a value in a block of its own: that of an object in `json!`, where Rust drops what it
//! leaves, such as a lock, and shiba does not; and that of a `let P: T = e else`, whose type
//! shiba does not read. Also what an `if let` may hold, for `PORT.md`.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Pat};

use crate::behaviour::{bare, guards};
use crate::edits::Edits;
use crate::futures::{is_made, root};
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R30 values in their own block";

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
            if keeps(given, self.crates) || guards(given) {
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

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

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

    fn new(text: &str) -> String {
        let new = rewrite(text, &Crate::default());
        new.expect("Rust").expect("Rust still").text
    }
}
