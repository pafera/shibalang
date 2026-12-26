//! R45: a `#[global_allocator]` that hands every call to `System` and counts the bytes, as
//! the counters of `std::alloc::heap`.
//!
//! Each method is run on symbols: a counter is live bytes if `alloc`, `dealloc` and `realloc`
//! change it by the size, and the peak if it keeps the largest live. Anything else stays.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{BinOp, Block, Expr, Item, Pat, Stmt};

use crate::edits::Edits;
use crate::locals;
use crate::rules::{arguments, count, range, whole_line, Rewritten};

const RULE: &str = "R45 heap counters";

/// A sum of symbols: `size` and `new` of the call, and what a counter held before it.
type Sum = BTreeMap<String, i64>;

#[derive(Clone, PartialEq, Debug)]
enum Value {
    Sum(Sum),
    /// The larger of what this peak held and the sum.
    Max(String, Sum),
    /// The `Cell` of a thread's counter.
    Cell(String),
    Layout,
    /// What `System` gave, or the block it is to free.
    Block,
    Other,
}

/// What a method has done to the counters.
#[derive(Clone, PartialEq, Default, Debug)]
struct State {
    names: BTreeMap<String, Value>,
    live: BTreeMap<String, Sum>,
    /// Each peak, with the live counter it follows.
    peak: BTreeMap<String, Sum>,
    forwards: usize,
}

#[derive(Default)]
struct Counters {
    /// Atomics, by the type `load` gives.
    atomics: BTreeMap<String, String>,
    cells: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

fn sum(parts: &[(&str, i64)]) -> Sum {
    (parts.iter())
        .map(|(name, by)| ((*name).to_string(), *by))
        .collect()
}

fn add(a: &Sum, b: &Sum, sign: i64) -> Sum {
    let mut out = a.clone();
    for (name, by) in b {
        *out.entry(name.clone()).or_default() += sign * by;
    }
    out.retain(|_, by| *by != 0);
    out
}

/// The name a plain path is.
fn name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
        Expr::Paren(inner) => name(&inner.expr),
        _ => None,
    }
}

fn last(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(path) => Some(path.path.segments.last()?.ident.to_string()),
        _ => None,
    }
}

/// The body of `|x| ..`, and `x`.
fn closure(expr: &Expr) -> Option<(String, &Expr)> {
    let Expr::Closure(closure) = expr else {
        return None;
    };
    match closure.inputs.first()? {
        Pat::Ident(name) if closure.inputs.len() == 1 => {
            Some((name.ident.to_string(), &closure.body))
        }
        _ => None,
    }
}

struct Run<'a> {
    counters: &'a Counters,
    state: State,
    /// The flag that peaks wait for, for each change of one.
    gates: BTreeSet<Option<String>>,
    gate: Option<String>,
}

impl Run<'_> {
    fn held(&self, name: &str) -> Sum {
        (self.state.live.get(name).cloned()).unwrap_or_else(|| sum(&[(name, 1)]))
    }

    fn block(&mut self, block: &Block) -> Option<Value> {
        let mut value = Value::Other;
        for stmt in &block.stmts {
            value = match stmt {
                Stmt::Local(local) => {
                    let init = local.init.as_ref().filter(|init| init.diverge.is_none())?;
                    let value = self.expr(&init.expr)?;
                    match &local.pat {
                        Pat::Wild(_) => {}
                        Pat::Ident(name) if name.mutability.is_none() => {
                            self.state.names.insert(name.ident.to_string(), value);
                        }
                        _ => return None,
                    }
                    Value::Other
                }
                Stmt::Expr(expr, end) => {
                    let value = self.expr(expr)?;
                    if end.is_some() {
                        Value::Other
                    } else {
                        value
                    }
                }
                _ => return None,
            };
        }
        Some(value)
    }

    fn number(&mut self, expr: &Expr) -> Option<Sum> {
        match self.expr(expr)? {
            Value::Sum(sum) => Some(sum),
            _ => None,
        }
    }

    fn expr(&mut self, expr: &Expr) -> Option<Value> {
        match expr {
            Expr::Paren(inner) => self.expr(&inner.expr),
            Expr::Unsafe(inner) => self.block(&inner.block),
            Expr::Block(inner) if inner.label.is_none() => self.block(&inner.block),
            Expr::Cast(cast) => {
                let to = cast.ty.to_token_stream().to_string();
                let value = self.number(&cast.expr)?;
                matches!(to.as_str(), "usize" | "isize" | "u64" | "i64")
                    .then_some(Value::Sum(value))
            }
            Expr::Path(_) => self.state.names.get(&name(expr)?).cloned(),
            Expr::Binary(binary) => {
                let sign = match binary.op {
                    BinOp::Add(_) => 1,
                    BinOp::Sub(_) => -1,
                    _ => return None,
                };
                let (left, right) = (self.number(&binary.left)?, self.number(&binary.right)?);
                Some(Value::Sum(add(&left, &right, sign)))
            }
            Expr::If(branch) => self.branch(branch),
            Expr::MethodCall(call) => self.method(call),
            _ => None,
        }
    }

    fn branch(&mut self, branch: &syn::ExprIf) -> Option<Value> {
        let other = branch.else_branch.as_ref().map(|(_, other)| &**other);
        match &*branch.cond {
            // `if !p.is_null()`: a failed call counts nothing.
            Expr::Unary(not) if matches!(not.op, syn::UnOp::Not(_)) && other.is_none() => {
                let Expr::MethodCall(call) = &*not.expr else {
                    return None;
                };
                if call.method != "is_null" || self.expr(&call.receiver)? != Value::Block {
                    return None;
                }
                self.block(&branch.then_branch)?;
                Some(Value::Other)
            }
            // `if FLAG.load(..)`: only a peak may wait for it.
            Expr::MethodCall(call) if call.method == "load" && other.is_none() => {
                let flag =
                    name(&call.receiver).filter(|name| self.counters.flags.contains(name))?;
                if self.gate.is_some() {
                    return None;
                }
                let before = self.state.clone();
                self.gate = Some(flag);
                self.block(&branch.then_branch)?;
                self.gate = None;
                let same = before.live == self.state.live && before.forwards == self.state.forwards;
                self.state.names = before.names;
                same.then_some(Value::Other)
            }
            // `if new > old { .. } else { .. }`: the same either way.
            Expr::Binary(test)
                if matches!(
                    test.op,
                    BinOp::Gt(_) | BinOp::Ge(_) | BinOp::Lt(_) | BinOp::Le(_)
                ) =>
            {
                self.number(&test.left)?;
                self.number(&test.right)?;
                let before = self.state.clone();
                let one = self.block(&branch.then_branch)?;
                let after = std::mem::replace(&mut self.state, before.clone());
                let two = self.expr(other?)?;
                let same = one == two
                    && after.live == self.state.live
                    && after.peak == self.state.peak
                    && after.forwards == self.state.forwards;
                self.state.names = before.names;
                same.then_some(one)
            }
            _ => None,
        }
    }

    fn method(&mut self, call: &syn::ExprMethodCall) -> Option<Value> {
        let args: Vec<&Expr> = call.args.iter().collect();
        let method = call.method.to_string();
        if last(&call.receiver).as_deref() == Some("System") {
            // Each method passes on what it was given: `check` looks.
            self.state.forwards += 1;
            return Some(match method.as_str() {
                "dealloc" => Value::Other,
                _ => Value::Block,
            });
        }
        if let Some(counter) = name(&call.receiver) {
            if self.counters.atomics.contains_key(&counter) {
                return self.atomic(&counter, &method, &args);
            }
            if self.counters.cells.contains_key(&counter) {
                let [body] = args.as_slice() else {
                    return None;
                };
                let (cell, body) =
                    closure(body).filter(|_| method == "try_with" || method == "with")?;
                let hidden = self.state.names.insert(cell.clone(), Value::Cell(counter));
                self.expr(body)?;
                self.state.names.remove(&cell);
                self.state.names.extend(hidden.map(|value| (cell, value)));
                return Some(Value::Other);
            }
        }
        let on = self.expr(&call.receiver)?;
        match (on, method.as_str(), args.as_slice()) {
            (Value::Layout, "size", []) => Some(Value::Sum(sum(&[("size", 1)]))),
            (Value::Cell(cell), "get", []) => Some(Value::Sum(self.held(&cell))),
            (Value::Cell(cell), "set", [to]) => {
                match self.expr(to)? {
                    Value::Max(peak, live) if peak == cell => self.peak(cell, live)?,
                    Value::Sum(to) => {
                        self.state.live.insert(cell, to);
                    }
                    _ => return None,
                }
                Some(Value::Other)
            }
            (Value::Sum(on), "wrapping_add" | "saturating_add", [by]) => {
                Some(Value::Sum(add(&on, &self.number(by)?, 1)))
            }
            (Value::Sum(on), "wrapping_sub" | "saturating_sub", [by]) => {
                Some(Value::Sum(add(&on, &self.number(by)?, -1)))
            }
            (Value::Sum(on), "max", [other]) => {
                let other = self.number(other)?;
                let peak = |sum: &Sum| {
                    let (name, by) = sum.first_key_value()?;
                    let counter = self.counters.cells.contains_key(name);
                    (sum.len() == 1 && *by == 1 && counter).then(|| name.clone())
                };
                // A peak alone on one side; the live bytes have moved by now.
                match (peak(&on), peak(&other)) {
                    (Some(peak), None) => Some(Value::Max(peak, other)),
                    (None, Some(peak)) => Some(Value::Max(peak, on)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn atomic(&mut self, counter: &str, method: &str, args: &[&Expr]) -> Option<Value> {
        match (method, args) {
            ("load", [_]) => Some(Value::Sum(self.held(counter))),
            ("fetch_add" | "fetch_sub", [by, _]) => {
                let by = self.number(by)?;
                let before = self.held(counter);
                let sign = if method == "fetch_add" { 1 } else { -1 };
                (self.state.live).insert(counter.to_string(), add(&before, &by, sign));
                Some(Value::Sum(before))
            }
            ("fetch_max", [live, _]) => {
                let live = self.number(live)?;
                self.peak(counter.to_string(), live)?;
                Some(Value::Other)
            }
            _ => None,
        }
    }

    fn peak(&mut self, peak: String, live: Sum) -> Option<()> {
        self.gates.insert(self.gate.clone());
        self.state.peak.insert(peak, live).is_none().then_some(())
    }
}

/// What the counters are.
struct Roles {
    live: String,
    peak: Option<String>,
    flag: Option<String>,
}

/// The roles of `counters` in the allocator `made`, if it does nothing else.
fn roles(made: &syn::ItemImpl, counters: &Counters) -> Option<Roles> {
    let (mut live, mut peak) = (BTreeSet::new(), BTreeSet::new());
    let mut gates = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for item in &made.items {
        let syn::ImplItem::Fn(item) = item else {
            return None;
        };
        let method = item.sig.ident.to_string();
        let given: Vec<String> = (item.sig.inputs.iter().skip(1))
            .map(|input| match input {
                syn::FnArg::Typed(input) => match &*input.pat {
                    Pat::Ident(name) => Some(name.ident.to_string()),
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect::<Option<_>>()?;
        let size = sum(&[("size", 1)]);
        let new = sum(&[("new", 1)]);
        let (values, change): (Vec<Value>, Sum) = match method.as_str() {
            "alloc" | "alloc_zeroed" => (vec![Value::Layout], size),
            "dealloc" => (
                vec![Value::Block, Value::Layout],
                add(&Sum::new(), &size, -1),
            ),
            "realloc" => {
                let change = add(&new, &size, -1);
                (vec![Value::Block, Value::Layout, Value::Sum(new)], change)
            }
            _ => return None,
        };
        if values.len() != given.len() || !passes_on(&item.block, &method, &given) {
            return None;
        }
        let mut run = Run {
            counters,
            state: State::default(),
            gates: BTreeSet::new(),
            gate: None,
        };
        run.state.names = given.into_iter().zip(values).collect();
        let result = run.block(&item.block)?;
        if run.state.forwards != 1 || (method != "dealloc" && result != Value::Block) {
            return None;
        }
        // Another number than the live bytes, or one more peak.
        if method == "dealloc" && !run.state.peak.is_empty() {
            return None;
        }
        let mut now = Sum::new();
        for (name, to) in &run.state.live {
            now = add(&sum(&[(name, 1)]), &change, 1);
            if *to != now {
                return None;
            }
            live.insert(name.clone());
        }
        if run.state.live.len() != 1 || run.state.peak.values().any(|of| *of != now) {
            return None;
        }
        // A peak that some way to allocate leaves out is another number.
        if method != "dealloc" {
            peak.insert(run.state.peak.keys().cloned().collect::<Vec<_>>());
            gates.extend(run.gates);
        }
        seen.insert(method);
    }
    let same = live.len() == 1 && peak.len() == 1 && gates.len() <= 1;
    let mut peak = peak.pop_first()?;
    (same && peak.len() <= 1 && seen.contains("alloc") && seen.contains("dealloc")).then_some(())?;
    let live = live.pop_first()?;
    let peak = peak.pop();
    let flag = gates.pop_first().flatten();
    // Both of the process or both of the thread, and a flag is the process's.
    let atomic = counters.atomics.contains_key(&live);
    let kinds = peak
        .as_ref()
        .is_none_or(|peak| *peak != live && counters.atomics.contains_key(peak) == atomic);
    (kinds && (flag.is_none() || atomic)).then_some(Roles { live, peak, flag })
}

/// Whether the one call of `System` in `block` is of `method`, with the arguments it `given`.
fn passes_on(block: &Block, method: &str, given: &[String]) -> bool {
    struct Calls<'a>(&'a str, &'a [String], usize, bool);
    impl<'ast> Visit<'ast> for Calls<'_> {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            if last(&call.receiver).as_deref() == Some("System") {
                self.2 += 1;
                let args: Vec<_> = call.args.iter().filter_map(name).collect();
                self.3 &= call.method == self.0 && args == self.1 && call.args.len() == args.len();
            }
            visit::visit_expr_method_call(self, call);
        }
    }
    let mut calls = Calls(method, given, 0, true);
    calls.visit_block(block);
    calls.2 == 1 && calls.3
}

pub fn rewrite(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let global = |item: &&syn::ItemStatic| {
        (item.attrs.iter()).any(|attribute| attribute.path().is_ident("global_allocator"))
    };
    let statics = file.items.iter().filter_map(|item| match item {
        Item::Static(item) => Some(item),
        _ => None,
    });
    let Some(global) = statics.clone().find(global) else {
        return;
    };
    let ty = global.ty.to_token_stream().to_string();
    // Without an impl here it is a crate's, which R7 knows.
    let Some(made) = file.items.iter().find_map(|item| match item {
        Item::Impl(item) if item.self_ty.to_token_stream().to_string() == ty => {
            let of = &item.trait_.as_ref()?.0.segments.last()?.ident;
            (of == "GlobalAlloc").then_some(item)
        }
        _ => None,
    }) else {
        return;
    };
    let line = global.static_token.span.start().line;
    match rewritten(text, file, global, made) {
        Some(Changed { all, peak, threads }) => {
            for (place, new) in all {
                edits.replace(place, new);
            }
            count(&mut out.counts, RULE, 1);
            let grown = if peak {
                ", and one that grows is not counted twice while it moves"
            } else {
                ""
            };
            let below = if threads {
                "; a thread that frees more than it allocated has a count below 0, whatever the \
                 allocator made of that, and an unsigned one wraps around"
            } else {
                ""
            };
            out.differ.push((
                line,
                format!(
                    "the bytes come from `std::alloc::heap` in place of the `#[global_allocator]`: \
                     a container takes other sizes than in Rust, up to twice what was asked{grown}; \
                     a local variable too large for the stack counts, and some code of `std` that \
                     allocates nothing in Rust, such as `filter`, allocates a little; what Rust's \
                     `std` holds for itself, as from the start or for `stdout`, is not there{below}"
                ),
            ));
        }
        None => out.findings.push((
            line,
            "shiba has no `#[global_allocator]`; one that only counts bytes can use \
             `std::alloc::heap`, which has `live`, `peak` and `set_peak`, and the same by thread"
                .to_string(),
        )),
    }
}

type Changes = Vec<(Range<usize>, String)>;

struct Changed {
    all: Changes,
    /// Whether there is a peak.
    peak: bool,
    /// Whether they are a thread's.
    threads: bool,
}

/// Whether a `cfg` is anywhere in `tokens`.
fn has_cfg(tokens: TokenStream) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(name) => name == "cfg" || name == "cfg_attr",
        TokenTree::Group(group) => has_cfg(group.stream()),
        _ => false,
    })
}

fn rewritten(
    text: &str,
    file: &syn::File,
    global: &syn::ItemStatic,
    made: &syn::ItemImpl,
) -> Option<Changed> {
    let ty = made.self_ty.to_token_stream().to_string();
    let mut counters = Counters::default();
    let mut places: BTreeMap<String, Range<usize>> = BTreeMap::new();
    let mut together: Vec<(Range<usize>, Vec<String>)> = Vec::new();
    let zero = |expr: &Expr| {
        let text = expr.to_token_stream().to_string().replace(' ', "");
        text.ends_with("::new(0)") || text == "const{Cell::new(0)}"
    };
    let mut unit = None;
    if has_cfg(global.to_token_stream()) || has_cfg(made.to_token_stream()) {
        return None;
    }
    // One with a `cfg` is no counter, so an allocator that uses it stays.
    for item in (file.items.iter()).filter(|item| !has_cfg(item.to_token_stream())) {
        match item {
            Item::Struct(item) if item.ident == ty && item.fields.is_empty() => {
                unit = Some(range(item));
            }
            Item::Static(item) if matches!(item.vis, syn::Visibility::Inherited) => {
                let syn::Type::Path(of) = &*item.ty else {
                    continue;
                };
                let of = of.path.segments.last()?.ident.to_string();
                let name = item.ident.to_string();
                let start = item.expr.to_token_stream().to_string().replace(' ', "");
                match of.as_str() {
                    "AtomicBool" if start.ends_with("::new(false)") => {
                        counters.flags.insert(name.clone());
                    }
                    "AtomicUsize" | "AtomicIsize" | "AtomicU64" | "AtomicI64"
                        if zero(&item.expr) =>
                    {
                        let of = of.trim_start_matches("Atomic").to_lowercase();
                        counters.atomics.insert(name.clone(), of);
                    }
                    _ => continue,
                }
                places.insert(name, range(item));
            }
            Item::Macro(item) => {
                let Some(all) = locals::of(&item.mac) else {
                    continue;
                };
                let mut names = Vec::new();
                for local in &all {
                    let of = local.ty.to_token_stream().to_string().replace(' ', "");
                    let of = of.trim_start_matches("std::cell::");
                    let of = of.strip_prefix("Cell<").and_then(|of| of.strip_suffix('>'));
                    let of = of.filter(|_| local.is_private());
                    if let Some(of) =
                        of.filter(|of| matches!(*of, "usize" | "isize" | "u64" | "i64"))
                    {
                        if local.starts_at_zero() {
                            (counters.cells).insert(local.name.to_string(), of.to_string());
                        }
                    }
                    names.push(local.name.to_string());
                }
                together.push((range(item), names));
            }
            _ => {}
        }
    }
    let roles = roles(made, &counters)?;
    let ours: BTreeSet<&String> = [Some(&roles.live), roles.peak.as_ref(), roles.flag.as_ref()]
        .into_iter()
        .flatten()
        .collect();
    let mut gone = vec![unit?, range(global), range(made)];
    for name in &ours {
        if let Some(place) = places.get(*name) {
            gone.push(place.clone());
            continue;
        }
        // The macro goes as a whole.
        let (place, names) = together.iter().find(|(_, names)| names.contains(name))?;
        if !names.iter().all(|name| ours.contains(name)) {
            return None;
        }
        if !gone.contains(place) {
            gone.push(place.clone());
        }
    }
    let mut found = Reads {
        roles: &roles,
        counters: &counters,
        gone: &gone,
        changes: Vec::new(),
        known: BTreeSet::new(),
        measured: false,
        reset: false,
        wrong: false,
    };
    found.visit_file(file);
    // Each mention is one that was changed, and what goes is named nowhere else.
    let mut names: BTreeSet<String> = ours.iter().map(|name| (*name).clone()).collect();
    names.extend([ty, global.ident.to_string()]);
    let mut all = BTreeSet::new();
    mentions(file.to_token_stream(), &names, &mut all);
    all.retain(|at| !gone.iter().any(|gone| gone.contains(at)));
    if found.wrong || all != found.known {
        return None;
    }
    if other_globs(&file.items, &names, &gone) {
        return None;
    }
    let mut changes = found.changes;
    changes.extend(
        gone.into_iter()
            .map(|place| (whole_line(text, place), String::new())),
    );
    Some(Changed {
        all: changes,
        peak: roles.peak.is_some(),
        threads: counters.cells.contains_key(&roles.live),
    })
}

/// Whether an item that names one of `names` has a `use other::*`, whose names go first.
fn other_globs(items: &[Item], names: &BTreeSet<String>, gone: &[Range<usize>]) -> bool {
    struct Globs(bool);
    impl<'ast> Visit<'ast> for Globs {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            let tree = item.tree.to_token_stream().to_string().replace(' ', "");
            self.0 |= tree.contains('*') && tree != "super::*";
        }
    }
    (items.iter())
        .filter(|item| !matches!(item, Item::Use(_)) && !gone.contains(&range(*item)))
        .any(|item| {
            let (mut globs, mut all) = (Globs(false), BTreeSet::new());
            globs.visit_item(item);
            mentions(item.to_token_stream(), names, &mut all);
            globs.0 && !all.is_empty()
        })
}

fn mentions(tokens: TokenStream, names: &BTreeSet<String>, all: &mut BTreeSet<usize>) {
    for token in tokens {
        match token {
            TokenTree::Ident(name) if names.contains(&name.to_string()) => {
                all.insert(name.span().byte_range().start);
            }
            TokenTree::Group(group) => mentions(group.stream(), names, all),
            _ => {}
        }
    }
}

/// The uses of the counters outside the allocator.
struct Reads<'a> {
    roles: &'a Roles,
    counters: &'a Counters,
    gone: &'a [Range<usize>],
    changes: Changes,
    /// Where a mention that was understood is.
    known: BTreeSet<usize>,
    /// Whether the flag was turned on earlier in the block, or in one around it.
    measured: bool,
    /// Whether the next change of the peak is one right before the flag is turned on.
    reset: bool,
    wrong: bool,
}

impl Reads<'_> {
    /// The counter's type, and whether it is a thread's.
    fn of(&self, name: &str) -> Option<(&str, bool)> {
        let counters = self.counters;
        (counters.atomics.get(name).map(|of| (of.as_str(), false)))
            .or_else(|| counters.cells.get(name).map(|of| (of.as_str(), true)))
    }

    /// `X.store(e, ..)`, `X.set(e)` or `X.with(|x| x.set(e))`: the counter and `e`.
    fn written<'e>(&self, call: &'e syn::ExprMethodCall) -> Option<(String, &'e Expr)> {
        let counter = name(&call.receiver)?;
        let (_, thread) = self.of(&counter)?;
        let first = call.args.first()?;
        let to = match call.method.to_string().as_str() {
            "store" if !thread => first,
            "set" if thread => first,
            "with" if thread => {
                let (cell, body) = closure(first)?;
                let Expr::MethodCall(set) = body else {
                    return None;
                };
                let ours = set.method == "set" && name(&set.receiver).as_ref() == Some(&cell);
                let to = set.args.first().filter(|_| ours)?;
                // `m.set(m.get() / 2)` needs the cell.
                let mut own = BTreeSet::new();
                mentions(to.to_token_stream(), &BTreeSet::from([cell]), &mut own);
                own.is_empty().then_some(to)?
            }
            _ => return None,
        };
        Some((counter, to))
    }

    /// `X.load(..)`, `X.get()`, `X.with(Cell::get)` or `X.with(|x| x.get())`.
    fn read(&self, call: &syn::ExprMethodCall) -> Option<String> {
        let counter = name(&call.receiver)?;
        let (_, thread) = self.of(&counter)?;
        let read = match call.method.to_string().as_str() {
            "load" => !thread,
            "get" => thread && call.args.is_empty(),
            "with" if thread => {
                let first = call.args.first()?;
                let path = first.to_token_stream().to_string().replace(' ', "");
                path == "Cell::get"
                    || path == "std::cell::Cell::get"
                    || closure(first).is_some_and(|(cell, body)| {
                        let Expr::MethodCall(get) = body else {
                            return false;
                        };
                        get.method == "get" && name(&get.receiver) == Some(cell)
                    })
            }
            _ => false,
        };
        read.then_some(counter)
    }

    /// `FLAG.store(on, ..);`, without a `cfg`.
    fn switch<'e>(&self, stmt: Option<&'e Stmt>) -> Option<(bool, &'e syn::ExprMethodCall)> {
        let Some(Stmt::Expr(Expr::MethodCall(call), Some(_))) = stmt else {
            return None;
        };
        let ours = call.method == "store" && name(&call.receiver) == self.roles.flag;
        let on = call
            .args
            .first()
            .filter(|_| ours)?
            .to_token_stream()
            .to_string();
        let known = matches!(on.as_str(), "true" | "false") && call.attrs.is_empty();
        known.then_some((on == "true", call))
    }

    fn resets(&self, stmt: Option<&Stmt>) -> bool {
        let Some(Stmt::Expr(Expr::MethodCall(call), Some(_))) = stmt else {
            return false;
        };
        call.attrs.is_empty()
            && (self.written(call)).is_some_and(|(counter, _)| Some(counter) == self.roles.peak)
    }
}

impl<'ast> Visit<'ast> for Reads<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        if !self.gone.contains(&range(item)) {
            // Its functions may run at another time than the block it is in.
            let around = std::mem::replace(&mut self.measured, false);
            visit::visit_item(self, item);
            self.measured = around;
        }
    }

    fn visit_block(&mut self, block: &'ast Block) {
        let around = self.measured;
        for (index, stmt) in block.stmts.iter().enumerate() {
            let before = index.checked_sub(1).and_then(|at| block.stmts.get(at));
            if let Some((on, call)) = self.switch(Some(stmt)) {
                // Before that the peak has what it had in Rust only once it is set.
                self.wrong |= on && !self.resets(before);
                self.measured |= on;
                self.known.insert(range(&call.receiver).start);
                let new = format!("std::alloc::heap::watch_peak({on})");
                self.changes.push((range(call), new));
                continue;
            }
            // A peak that is set while the flag is off would count from there.
            if self.roles.flag.is_some() && self.resets(Some(stmt)) {
                let next = self.switch(block.stmts.get(index + 1));
                if next.is_some_and(|(on, _)| on) {
                    self.reset = true;
                }
            }
            self.visit_stmt(stmt);
        }
        self.measured = around;
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        let around = std::mem::replace(&mut self.measured, false);
        visit::visit_expr_closure(self, closure);
        self.measured = around;
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let at = range(&call.receiver).start;
        if let Some(counter) = self.read(call) {
            let (of, thread) = self.of(&counter).unwrap_or_default();
            let peak = Some(&counter) == self.roles.peak.as_ref();
            if peak || counter == self.roles.live {
                let what = match (thread, peak) {
                    (false, false) => "live",
                    (false, true) => "peak",
                    (true, false) => "thread_live",
                    (true, true) => "thread_peak",
                };
                let new = match of {
                    "isize" => format!("std::alloc::heap::{what}()"),
                    _ => format!("(std::alloc::heap::{what}() as {of})"),
                };
                self.known.insert(at);
                // One that no measurement came before is 0 in Rust.
                self.wrong |= peak && self.roles.flag.is_some() && !self.measured;
                self.changes.push((range(call), new));
                return;
            }
        }
        if let Some((counter, to)) = self.written(call) {
            if Some(&counter) == self.roles.peak.as_ref() {
                let (of, thread) = self.of(&counter).unwrap_or_default();
                let what = if thread {
                    "set_thread_peak"
                } else {
                    "set_peak"
                };
                let (whole, to_place) = (range(call), range(to));
                let (open, close) = match of {
                    "isize" => ("(", ")"),
                    _ => ("((", ") as isize)"),
                };
                self.known.insert(at);
                let expected = std::mem::take(&mut self.reset);
                self.wrong |= self.roles.flag.is_some() && !expected;
                self.changes.push((
                    whole.start..to_place.start,
                    format!("std::alloc::heap::{what}{open}"),
                ));
                self.changes
                    .push((to_place.end..whole.end, close.to_string()));
                self.visit_expr(to);
                return;
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in arguments(call) {
            self.visit_expr(&argument);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn made(text: &str) -> crate::rules::Rewritten {
        crate::rules::rewrite(text, &Crate::default())
            .unwrap()
            .unwrap()
    }

    const THREAD: &str = r"use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
/// Per thread.
struct Peak;
thread_local! {
    static CUR: Cell<usize> = const { Cell::new(0) };
    static MAX: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        let _ = CUR.try_with(|c| {
            c.set(c.get() + l.size());
            let _ = MAX.try_with(|m| m.set(m.get().max(c.get())));
        });
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _ = CUR.try_with(|c| c.set(c.get().saturating_sub(l.size())));
        System.dealloc(p, l)
    }
}
#[global_allocator]
static A: Peak = Peak;
fn peak<F: FnOnce() -> bool>(f: F) -> (bool, usize) {
    let base = CUR.with(Cell::get);
    MAX.with(|m| m.set(base));
    let r = f();
    (r, MAX.with(Cell::get) - base)
}
";

    const FLAG: &str = r"use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed).wrapping_add(layout.size());
            if ON.load(Ordering::Relaxed) {
                PEAK.fetch_max(live, Ordering::Relaxed);
            }
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new);
        if !p.is_null() {
            let live = if new > layout.size() {
                LIVE.fetch_add(new - layout.size(), Ordering::Relaxed).wrapping_add(new - layout.size())
            } else {
                LIVE.fetch_sub(layout.size() - new, Ordering::Relaxed).wrapping_sub(layout.size() - new)
            };
            if ON.load(Ordering::Relaxed) {
                PEAK.fetch_max(live, Ordering::Relaxed);
            }
        }
        p
    }
}
#[global_allocator]
static ALLOC: Counting = Counting;
fn measure(work: fn()) -> usize {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    ON.store(true, Ordering::Relaxed);
    work();
    ON.store(false, Ordering::Relaxed);
    let peak = PEAK.load(Ordering::Relaxed);
    peak.saturating_sub(base)
}
";

    const SIGNED: &str = r#"use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
struct Count;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize;
        PEAK.fetch_max(n, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let d = n as isize - l.size() as isize;
        let v = LIVE.fetch_add(d, Relaxed) + d;
        PEAK.fetch_max(v, Relaxed);
        System.realloc(p, l, n)
    }
}
#[global_allocator]
static A: Count = Count;
fn show(work: fn()) {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    work();
    println!("{} {}", LIVE.load(Relaxed) - before, PEAK.load(Relaxed));
}
"#;

    #[test]
    fn an_allocator_that_counts_is_std_s_counter() {
        for (old, wanted) in [
            (
                THREAD,
                &[
                    "let base = (std::alloc::heap::thread_live() as usize)",
                    "std::alloc::heap::set_thread_peak((base) as isize)",
                    "(r, (std::alloc::heap::thread_peak() as usize) - base)",
                ][..],
            ),
            (
                FLAG,
                &[
                    "let base = (std::alloc::heap::live() as usize)",
                    "std::alloc::heap::set_peak((base) as isize);\n    std::alloc::heap::watch_peak(true)",
                    "std::alloc::heap::watch_peak(false);\n    let peak = (std::alloc::heap::peak() as usize)",
                ],
            ),
            (
                SIGNED,
                &[
                    "let before = std::alloc::heap::live()",
                    "std::alloc::heap::set_peak(before)",
                    "std::alloc::heap::live() - before, std::alloc::heap::peak()",
                ],
            ),
        ] {
            let new = made(old);
            for part in wanted {
                assert!(new.text.contains(part), "{part}\n{}", new.text);
            }
            for part in ["GlobalAlloc", "global_allocator", "System", "ON.", "Per thread"] {
                assert!(!new.text.contains(part), "{part}\n{}", new.text);
            }
            assert_eq!(new.differ.len(), 1);
            assert!(new.findings.is_empty());
        }
    }

    #[test]
    fn any_other_allocator_stays() {
        for (from, old, new) in [
            // Counts calls.
            (
                SIGNED,
                "fetch_add(l.size() as isize, Relaxed)",
                "fetch_add(1, Relaxed)",
            ),
            // Counts what is freed twice.
            (
                SIGNED,
                "fetch_sub(l.size() as isize",
                "fetch_sub(l.size() as isize + l.size() as isize",
            ),
            // Gives another block than was asked for.
            (
                SIGNED,
                "System.realloc(p, l, n)",
                "System.realloc(p, l, l.size())",
            ),
            (SIGNED, "System.dealloc(p, l)", "()"),
            (SIGNED, "unsafe { System.alloc(l) }", "std::ptr::null_mut()"),
            // The peak of what was before.
            (
                SIGNED,
                "PEAK.fetch_max(v, Relaxed)",
                "PEAK.fetch_max(v - d, Relaxed)",
            ),
            (SIGNED, "        PEAK.fetch_max(v, Relaxed);\n", ""),
            // The counters are used another way.
            (
                SIGNED,
                "let before = LIVE.load(Relaxed)",
                "let before = LIVE.swap(0, Relaxed)",
            ),
            (
                SIGNED,
                "let before = LIVE.load(Relaxed)",
                "let before = other(&LIVE)",
            ),
            (
                SIGNED,
                "    work();\n",
                "    work(); LIVE.store(0, Relaxed);\n",
            ),
            (SIGNED, "static LIVE", "pub static LIVE"),
            (
                SIGNED,
                "static LIVE: AtomicIsize = AtomicIsize::new(0)",
                "static LIVE: AtomicIsize = AtomicIsize::new(9)",
            ),
            (SIGNED, "struct Count;", "struct Count(u8);"),
            (THREAD, "c.get() + l.size()", "c.get() + l.align()"),
            (THREAD, "m.get().max(c.get())", "c.get()"),
            (
                THREAD,
                "    static MAX",
                "    static OWN: Cell<u8> = Cell::new(1);\n    static MAX",
            ),
            // The peak is read where no measurement came before.
            (FLAG, "    ON.store(true, Ordering::Relaxed);\n", ""),
            (FLAG, "    PEAK.store(base, Ordering::Relaxed);\n", ""),
            (FLAG, "    ON.store(true", "    if base > 0 { return 0; }\n    ON.store(true"),
            (FLAG, "    PEAK.store(base, Ordering::Relaxed);\n    ON.store(true, Ordering::Relaxed);\n", "    if base > 0 {\n        PEAK.store(base, Ordering::Relaxed);\n        ON.store(true, Ordering::Relaxed);\n    }\n"),
            (FLAG, "    ON.store(true", "    #[cfg(windows)]\n    ON.store(true"),
            (FLAG, "    work();\n", "    work();\n    PEAK.store(0, Ordering::Relaxed);\n"),
            (FLAG, "AtomicBool::new(false)", "AtomicBool::new(true)"),
            // It can be called before the measurement.
            (FLAG, "    let peak = PEAK.load(Ordering::Relaxed);\n", "    struct S;\n    impl S {\n        fn peek(&self) -> usize { PEAK.load(Ordering::Relaxed) }\n    }\n    let peak = S.peek();\n"),
            (FLAG, "    let peak = PEAK.load(Ordering::Relaxed);\n", "    trait T {\n        fn peek(&self) -> usize { PEAK.load(Ordering::Relaxed) }\n    }\n    impl T for u8 {}\n    let peak = 1u8.peek();\n"),
            // On some targets only.
            (SIGNED, "#[global_allocator]", "#[cfg(windows)]\n#[global_allocator]"),
            (SIGNED, "static LIVE", "#[cfg(windows)]\nstatic LIVE"),
            (SIGNED, "        LIVE.fetch_sub", "        #[cfg(windows)]\n        LIVE.fetch_sub"),
            // A peak of another kind, one that falls, and one that is the live bytes.
            (THREAD, "    static MAX: Cell<usize> = const { Cell::new(0) };\n}", "}\nstatic MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);"),
            (SIGNED, "        System.dealloc(p, l)", "        PEAK.fetch_max(LIVE.load(Relaxed), Relaxed);\n        System.dealloc(p, l)"),
            (SIGNED, "PEAK.fetch_max(n, Relaxed)", "LIVE.fetch_max(n, Relaxed)"),
            // Another module's names, and the cell in what it is set to.
            (SIGNED, "fn show(", "mod user {\n    use crate::other::*;\n    fn f() -> isize { LIVE.load(Relaxed) }\n}\nfn show("),
            (THREAD, "m.set(base)", "m.set(m.get() / 2)"),
            (THREAD, "    static MAX", "    pub static MAX"),
        ] {
            assert!(from.contains(old), "{old}");
            let new = made(&from.replacen(old, new, 1));
            assert!(new.text.contains("global_allocator"), "{old}\n{}", new.text);
            assert_eq!(new.findings.len(), 1, "{old}");
        }
    }
}
