//! R30: Rust drops the value of a `let .. else`, and what it leaves, before the `else` runs. In
//! shiba the statement is a `match`, which keeps them until the end.

use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt};

use crate::behaviour::bare;
use crate::edits::Edits;
use crate::futures::{is_made, is_pure, root};
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R30 let else";

/// Methods whose value drops nothing but memory, and borrows what it is called on.
const QUIET: [&str; 38] = [
    "as_bytes",
    "as_deref",
    "as_mut",
    "as_path",
    "as_ref",
    "as_slice",
    "as_str",
    "bytes",
    "char_indices",
    "chars",
    "chunks",
    "enumerate",
    "file_name",
    "into_iter",
    "iter",
    "iter_mut",
    "keys",
    "len",
    "lines",
    "peekable",
    "rev",
    "rsplit",
    "skip",
    "split",
    "split_ascii_whitespace",
    "split_whitespace",
    "splitn",
    "to_lowercase",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "trim",
    "trim_end",
    "trim_matches",
    "trim_start",
    "values",
    "windows",
];

/// Functions and methods whose value, if another than the pattern asks for, holds nothing.
const EMPTY: [&str; 44] = [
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
    "borrow",
    "borrow_mut",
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
    "last",
    "lock",
    "lock_result",
    "metadata",
    "parse",
    "read",
    "read_result",
    "read_to_string",
    "split_once",
    "strip_prefix",
    "strip_suffix",
    "to_str",
    "to_string",
    "to_value",
    "try_from",
    "try_into",
    "var",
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
pub fn held(local: &syn::Local) -> Option<Held> {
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
        return (!leaves && keeps(value)).then_some(Held::Part);
    }
    if matches!(value, Expr::Path(_)) {
        return None;
    }
    // A `match` can say the type.
    if typed || !leaves && !is_some(pat) && acts(value) {
        return Some(if refers(pat) { Held::Part } else { Held::Value });
    }
    (!leaves && keeps(value)).then_some(Held::Rest)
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
fn acts(value: &Expr) -> bool {
    let is_empty = |name: &syn::Ident| EMPTY.iter().any(|empty| name == empty);
    match bare(value) {
        Expr::MethodCall(call) => !is_empty(&call.method),
        Expr::Call(call) => !matches!(&*call.func, Expr::Path(path)
            if path.path.segments.last().is_some_and(|last| is_empty(&last.ident))),
        Expr::Await(value) => acts(&value.base),
        Expr::Tuple(parts) => parts.elems.iter().any(acts),
        Expr::Array(parts) => parts.elems.iter().any(acts),
        Expr::Lit(_) | Expr::Reference(_) | Expr::Closure(_) => false,
        value => !is_quiet(value),
    }
}

/// Whether `name` in a pattern is a binding, not a constant or a variant.
fn is_name(name: &syn::Ident) -> bool {
    !name.to_string().starts_with(char::is_uppercase)
}

/// Whether `pat` binds by `ref`.
fn refers(pat: &Pat) -> bool {
    names(pat).iter().any(|name| name.by_ref.is_some())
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
fn keeps(value: &Expr) -> bool {
    struct Keeps(bool);
    impl<'ast> Visit<'ast> for Keeps {
        fn visit_expr(&mut self, value: &'ast Expr) {
            let on = match value {
                Expr::MethodCall(call) => Some(&*call.receiver),
                Expr::Reference(value) => Some(&*value.expr),
                Expr::Field(_) | Expr::Index(_) | Expr::Unary(_) => Some(value),
                Expr::Closure(_) | Expr::Async(_) => return,
                _ => None,
            };
            self.0 |= on.map(root).is_some_and(|on| is_made(on) && !is_quiet(on));
            visit::visit_expr(self, value);
        }
    }
    let mut found = Keeps(false);
    found.visit_expr(value);
    found.0
}

fn is_quiet(value: &Expr) -> bool {
    match value {
        Expr::MethodCall(call) => QUIET.iter().any(|name| call.method == name),
        Expr::Macro(call) => ["format", "vec"]
            .iter()
            .any(|name| call.mac.path.is_ident(name)),
        Expr::Array(_) | Expr::Binary(_) | Expr::Cast(_) | Expr::Range(_) | Expr::Unary(_) => true,
        _ => false,
    }
}

struct Elses<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    times: usize,
}

impl Elses<'_> {
    /// `let P(a) = e else` as `let Some(a) = { let made = e; match made { P(a) => Some(a), .. } } else`.
    fn value(&mut self, local: &syn::Local, init: &syn::LocalInit) {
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
        let mut inner = Edits::default();
        for name in &names {
            if let Some(word) = &name.mutability {
                let word = range(word).start..range(&name.ident).start;
                inner.replace(word.start - place.start..word.end - place.start, "");
            }
        }
        let Some(inner) = inner.apply(&self.text[place.clone()]) else {
            return;
        };
        let ty = ty.map_or(String::new(), |ty| format!(": {}", &self.text[range(ty)]));
        self.edits.replace(range(&local.pat), list(true));
        let value = range(&init.expr);
        self.edits
            .before(value.start, format!("({{ let made{ty} = "));
        let given = list(false);
        self.edits.after(
            value.end,
            format!("; match made {{ {inner} => {given}, _ => None }} }})"),
        );
        self.times += 1;
    }
}

impl<'ast> Visit<'ast> for Elses<'_> {
    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            match held(local) {
                Some(Held::Rest) => {
                    let place = range(&init.expr);
                    self.edits.before(place.start, "({ let made = ");
                    self.edits.after(place.end, "; made })");
                    self.times += 1;
                }
                Some(Held::Value) => self.value(local, init),
                Some(Held::Part) | None => {}
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for given in arguments(call) {
            let mut inner = Elses {
                text: self.text,
                edits: self.edits,
                times: 0,
            };
            inner.visit_expr(&given);
            self.times += inner.times;
        }
    }
}

pub fn rewrite(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let mut elses = Elses {
        text,
        edits,
        times: 0,
    };
    elses.visit_file(file);
    let times = elses.times;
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
                "let Some(mut x) = ({ let made = go()?; match made { Ok(x) => Some(x), _ => None } }) else {",
            ),
            (
                "let (Some(a), E::B { b, .. }, NONE) = (p, q(), r) else {",
                "let Some((a, b)) = ({ let made = (p, q(), r); match made { (Some(a), E::B { b, .. }, NONE) => Some((a, b)), _ => None } }) else {",
            ),
            (
                "let Ok(()) = go() else {",
                "let Some(()) = ({ let made = go(); match made { Ok(()) => Some(()), _ => None } }) else {",
            ),
            (
                "let Ok(a): Result<u8, _> = s.parse() else {",
                "let Some(a) = ({ let made: Result<u8, _> = s.parse(); match made { Ok(a) => Some(a), _ => None } }) else {",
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
}
