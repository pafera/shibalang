//! Integers that nothing gives a type: `i32` in Rust, `i64` in shiba. The check says which ones
//! they are. This follows each through its function: where the type can show, `i32` is written;
//! where only the value counts, and it fits, there is nothing to say.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_ast::visit::Visitor;
use shiba_ast::{
    AssignOp, BinOp, Block, ByRef, CondPart, Expr, ExprKind, Item, ItemKind, Lit, Mutability,
    Param, PatKind, Pattern, Stmt, StmtKind, UnOp,
};
use shiba_diag::ErrorSink;
use shiba_rsimport::Imported;
use shiba_span::SourceMap;

use crate::port::Checked;
use crate::report::Report;

/// Whose a called function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Own,
    Std,
    /// A package in which only the value of an integer counts.
    Plain,
    /// Another package: Rust's may give the integer a type.
    Other,
}

/// Bundled packages that write an integer they are given in digits, or count with it.
const PLAIN: [&str; 3] = ["rs_redis", "rs_rusqlite", "rs_rust_decimal"];

/// By shiba file, what the check knows of its integers.
pub type Known = HashMap<PathBuf, Facts>;

#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Where the literals start that became `i64` for want of a type.
    literals: BTreeSet<usize>,
    /// Whose what a name stands for is, by where its last part starts.
    names: HashMap<usize, Origin>,
}

/// What the check behind `report` knows of the files below `dest`.
pub fn facts(dest: &Path, std: Option<&Path>, report: &Report, into: &mut Known) {
    let place = |file| report.sources.path(file).strip_prefix(dest).ok();
    let mut files = BTreeSet::new();
    for span in &report.defaulted {
        if let Some(path) = place(span.file) {
            files.insert(span.file.0);
            let facts = into.entry(path.to_path_buf()).or_default();
            facts.literals.insert(span.lo as usize);
        }
    }
    let mut origins: HashMap<u32, Origin> = HashMap::new();
    for (span, def) in &report.names {
        if !files.contains(&span.file.0) {
            continue;
        }
        let origin = *origins.entry(def.file.0).or_insert_with(|| {
            let path = report.sources.path(def.file);
            if path.starts_with(dest) {
                Origin::Own
            } else if std.is_some_and(|std| path.starts_with(std)) {
                Origin::Std
            } else if path
                .iter()
                .any(|part| PLAIN.iter().any(|name| part == *name))
            {
                Origin::Plain
            } else {
                Origin::Other
            }
        });
        let whole = report.sources.snippet(*span);
        let head = whole.split("::<").next().unwrap_or(whole);
        let last = head.rfind("::").map_or(0, |at| at + 2);
        let Some(facts) = place(span.file).and_then(|path| into.get_mut(path)) else {
            continue;
        };
        facts.names.insert(span.lo as usize + last, origin);
    }
}

/// By shiba file, the ends of the literals to write `i32` after, and the lines of those for which
/// it is not known whether to.
#[derive(Debug, Default)]
pub struct Verdict {
    writes: BTreeMap<PathBuf, (String, BTreeSet<usize>)>,
    unsure: BTreeSet<(PathBuf, usize)>,
}

/// Judge every integer of `checked` in the files below `dest`.
pub fn judge(dest: &Path, checked: &[Checked]) -> Verdict {
    let mut all: BTreeMap<&PathBuf, Facts> = BTreeMap::new();
    for (path, facts) in checked.iter().flat_map(|checked| &checked.integers) {
        let known = all.entry(path).or_default();
        known.literals.extend(&facts.literals);
        known.names.extend(&facts.names);
    }
    let mut verdict = Verdict::default();
    for (path, facts) in all {
        let Ok(text) = std::fs::read_to_string(dest.join(path)) else {
            continue;
        };
        let (writes, mut unsure) = judge_file(&text, &facts);
        // Still here after they were to be written.
        unsure.extend(&writes);
        verdict.unsure.extend(unsure.iter().map(|at| {
            let before = text.as_bytes().get(..*at).unwrap_or_default();
            (path.clone(), before.split(|byte| *byte == b'\n').count())
        }));
        if !writes.is_empty() {
            verdict.writes.insert(path.clone(), (text, writes));
        }
    }
    verdict
}

/// The places `ends` of `old` in `new`, which has some `_result` more.
fn moved(old: &str, new: &str, ends: &BTreeSet<usize>) -> Option<BTreeSet<usize>> {
    const MORE: &str = "_result";
    let mut from = 0;
    let mut places = BTreeSet::new();
    for (at, byte) in old.bytes().enumerate() {
        if new.as_bytes().get(at + from) != Some(&byte) {
            from += new
                .get(at + from..)?
                .starts_with(MORE)
                .then_some(MORE.len())?;
        }
        if ends.contains(&at) {
            places.insert(at + from);
        }
    }
    (places.len() == ends.len()).then_some(places)
}

/// Write the types; what the files were before.
pub fn write(dest: &Path, verdict: &Verdict) -> BTreeMap<PathBuf, String> {
    let mut before = BTreeMap::new();
    for (path, (old, ends)) in &verdict.writes {
        let at = dest.join(path);
        let Ok(text) = std::fs::read_to_string(&at) else {
            continue;
        };
        let Some(ends) = moved(old, &text, ends) else {
            continue;
        };
        if std::fs::write(&at, typed(&text, &ends)).is_ok() {
            before.insert(path.clone(), text);
        }
    }
    before
}

/// Take the types back in the packages that have more errors with them. Whether there are any.
pub fn revert(
    dest: &Path,
    imported: &Imported,
    typed: &BTreeMap<PathBuf, String>,
    before: &[Checked],
    after: &[Checked],
) -> bool {
    let count = |checked: &Checked| (checked.failed.is_some(), checked.errors.len());
    let worse = |(_, (before, after)): &(_, (&Checked, &Checked))| count(after) > count(before);
    let packages = (imported.packages.iter()).zip(before.iter().zip(after));
    let mut any = false;
    for (package, _) in packages.filter(worse) {
        for source in &package.sources {
            if let Some(text) = typed.get(&source.out) {
                any |= std::fs::write(dest.join(&source.out), text).is_ok();
            }
        }
    }
    any
}

/// Keep of the integers of `checked` those that may matter.
pub fn settle(dest: &Path, checked: &mut [Checked]) {
    let unsure = judge(dest, checked).unsure;
    for checked in checked {
        let own = unsure
            .iter()
            .filter(|(path, _)| checked.integers.contains_key(path));
        checked.defaulted = own.cloned().collect();
    }
}

/// Write `i32` at `ends` of `text`.
fn typed(text: &str, ends: &BTreeSet<usize>) -> String {
    let mut out = String::with_capacity(text.len() + 3 * ends.len());
    let mut from = 0;
    for &end in ends {
        out.push_str(&text[from..end]);
        out.push_str("i32");
        from = end;
    }
    out.push_str(&text[from..]);
    out
}

/// The ends of the literals to give a type, and the starts of those that are not decided.
fn judge_file(text: &str, facts: &Facts) -> (BTreeSet<usize>, Vec<usize>) {
    let mut sources = SourceMap::new();
    let id = sources.add_file("import.shiba", text.to_string());
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, text, &mut sink);
    let file = shiba_parser::parse_file(id, text, &tokens, &mut sink);
    let mut flow = Flow {
        text,
        facts,
        classes: vec![Class::default(); facts.literals.len()],
        index: (facts.literals.iter().enumerate())
            .map(|(at, lo)| (*lo, at))
            .collect(),
        ends: vec![None; facts.literals.len()],
        vars: Vec::new(),
        changed: BTreeSet::new(),
    };
    for item in &file.items {
        flow.item(item);
    }
    let mut writes = BTreeSet::new();
    let mut unsure = Vec::new();
    let mut done = BTreeSet::new();
    for (at, lo) in facts.literals.iter().enumerate() {
        let root = flow.root(at);
        let class = &flow.classes[root];
        let lost = class.unsure || class.matters && class.beside;
        match (flow.ends[at], lost, class.matters) {
            (None, ..) | (_, true, _) => unsure.push(*lo),
            // One gives the others its type.
            (Some(end), false, true) if done.insert(root) => {
                writes.insert(end);
            }
            _ => {}
        }
    }
    (writes, unsure)
}

/// The integers that have one type.
#[derive(Debug, Clone, Default)]
struct Class {
    /// Another one that it is part of.
    parent: Option<usize>,
    /// The type can show.
    matters: bool,
    /// It goes where this does not follow, or Rust may have another type for it.
    unsure: bool,
    /// It is compared with a value of a type this does not know.
    beside: bool,
}

/// The least and the largest value.
type Bounds = (i128, i128);

const WHOLE: Bounds = (i32::MIN as i128, i32::MAX as i128);

/// What is known of a value.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// Nothing, and it holds none of the integers.
    Other,
    /// The code does not get here.
    Never,
    /// An integer of the class.
    Int(usize, Bounds),
    /// A list, a range, an iterator, an `Option` or a `Result` of these.
    Of(Box<Value>),
    Tuple(Vec<Value>),
}

impl Value {
    fn of(self) -> Value {
        match self {
            Value::Other | Value::Never => Value::Other,
            value => Value::Of(Box::new(value)),
        }
    }

    /// What is in it.
    fn inner(self) -> Value {
        match self {
            Value::Of(value) => *value,
            _ => Value::Other,
        }
    }

    /// The same, of a name that is given other values later.
    fn wide(self) -> Value {
        match self {
            Value::Int(class, _) => Value::Int(class, WHOLE),
            Value::Of(value) => value.wide().of(),
            Value::Tuple(all) => Value::Tuple(all.into_iter().map(Value::wide).collect()),
            value => value,
        }
    }

    fn classes(&self, into: &mut Vec<usize>) {
        match self {
            Value::Int(class, _) => into.push(*class),
            Value::Of(value) => value.classes(into),
            Value::Tuple(all) => all.iter().for_each(|value| value.classes(into)),
            Value::Other | Value::Never => {}
        }
    }
}

struct Flow<'a> {
    text: &'a str,
    facts: &'a Facts,
    classes: Vec<Class>,
    /// The number of each literal, by its place.
    index: HashMap<usize, usize>,
    /// Where each one ends, once it was met.
    ends: Vec<Option<usize>>,
    vars: Vec<(&'static str, Value)>,
    /// The names of the function that are given a value more than once.
    changed: BTreeSet<&'static str>,
}

/// The names that a body assigns to or lends to be changed.
struct Changed<'a>(&'a mut BTreeSet<&'static str>);

impl<'ast> Visitor<'ast> for Changed<'_> {
    fn walk_expr(&mut self, expr: &'ast Expr) {
        if let ExprKind::Assign(_, place, _) | ExprKind::Ref(Mutability::Mut, place) = &expr.kind {
            let mut names = Vec::new();
            roots(place, &mut names);
            self.0.extend(names);
        }
        shiba_ast::visit::walk::expr(self, expr);
    }
}

/// The names that the place `expr` starts with.
fn roots(expr: &Expr, names: &mut Vec<&'static str>) {
    match &expr.kind {
        ExprKind::Path(path, _) if path.segments.len() == 1 => {
            names.push(path.segments[0].name.as_str());
        }
        ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Index(inner, _)
        | ExprKind::Deref(inner) => roots(inner, names),
        ExprKind::Tuple(all) | ExprKind::Array(all) => {
            for one in all {
                roots(one, names);
            }
        }
        _ => {}
    }
}

/// The names in the holes of the template `text`, and whether each is written in digits of
/// base 2, 8 or 16; a hole without a name has an empty one.
fn holes(text: &str) -> Vec<(&str, bool)> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('{') {
            rest = after;
            continue;
        }
        let Some(end) = rest.find('}') else {
            break;
        };
        let (name, how) = rest[..end].split_once(':').unwrap_or((&rest[..end], ""));
        let how = how.trim_end_matches('?');
        found.push((name.trim(), how.ends_with(['x', 'X', 'b', 'o'])));
        rest = &rest[end + 1..];
    }
    found
}

/// Whether the callee is one that fills in a template.
fn fills(name: &str) -> bool {
    [
        "print",
        "println",
        "eprint",
        "eprintln",
        "format",
        "panic",
        "todo",
        "unreachable",
        "unimplemented",
        "write",
        "writeln",
        "assert",
        "assert_eq",
        "assert_ne",
        "trace",
        "debug",
        "info",
        "warn",
        "error",
        "bail",
        "anyhow",
        "format_args",
    ]
    .contains(&name)
}

/// The number that `value` is, for any of its values.
fn hull(values: impl IntoIterator<Item = i128>) -> Bounds {
    (values.into_iter()).fold((i128::MAX, i128::MIN), |(low, high), value| {
        (low.min(value), high.max(value))
    })
}

/// What `op` makes of `a` and `b`, whatever the type.
fn result(op: BinOp, a: Bounds, b: Bounds) -> Bounds {
    let each = |work: fn(i128, i128) -> i128| {
        hull([
            work(a.0, b.0),
            work(a.0, b.1),
            work(a.1, b.0),
            work(a.1, b.1),
        ])
    };
    match op {
        BinOp::Add => (a.0 + b.0, a.1 + b.1),
        BinOp::Sub => (a.0 - b.1, a.1 - b.0),
        BinOp::Mul => each(|a, b| a * b),
        BinOp::Div => {
            // The least divisors count too, but no 0.
            let by = [b.0, b.1, -1, 1];
            let by = (by.into_iter()).filter(|by| *by != 0 && (b.0..=b.1).contains(by));
            let all = by.flat_map(|by| [a.0 / by, a.1 / by]).chain([0]);
            hull(all)
        }
        BinOp::Rem => {
            let most = (b.0.abs().max(b.1.abs()) - 1).max(0);
            let low = if a.0 < 0 { -most } else { 0 };
            (low.max(a.0.min(0)), most.min(a.1.max(0)))
        }
        BinOp::BitAnd if a.0 >= 0 || b.0 >= 0 => {
            let high = [a, b].into_iter().filter(|one| one.0 >= 0);
            (0, high.map(|one| one.1).min().unwrap_or(WHOLE.1))
        }
        BinOp::BitOr | BinOp::BitXor if a.0 >= 0 && b.0 >= 0 => {
            let bits = 128 - a.1.max(b.1).leading_zeros();
            (0, (1i128 << bits) - 1)
        }
        _ => WHOLE,
    }
}

/// Methods that only the type of an integer decides.
fn shows_type(name: &str) -> bool {
    let starts = [
        "wrapping_",
        "checked_",
        "saturating_",
        "overflowing_",
        "leading_",
        "trailing_",
        "to_be",
        "to_le",
        "to_ne",
        "rotate_",
        "swap_",
        "reverse_",
        "count_",
        "unsigned_",
        "pow",
        "hash",
    ];
    starts.iter().any(|start| name.starts_with(start))
}

impl Flow<'_> {
    fn root(&self, mut class: usize) -> usize {
        while let Some(parent) = self.classes[class].parent {
            class = parent;
        }
        class
    }

    /// Make two classes one.
    fn join(&mut self, a: usize, b: usize) -> usize {
        let (a, b) = (self.root(a), self.root(b));
        // The first literal of all stays the root.
        let (a, b) = (a.min(b), a.max(b));
        if a != b {
            self.classes[b].parent = Some(a);
            self.classes[a].matters |= self.classes[b].matters;
            self.classes[a].unsure |= self.classes[b].unsure;
            self.classes[a].beside |= self.classes[b].beside;
        }
        a
    }

    fn matters(&mut self, class: usize) {
        let root = self.root(class);
        self.classes[root].matters = true;
    }

    fn unsure(&mut self, value: &Value) {
        let mut all = Vec::new();
        value.classes(&mut all);
        for class in all {
            let root = self.root(class);
            self.classes[root].unsure = true;
        }
    }

    /// `value` is given to the function named at `at`, which may do anything with it.
    fn given(&mut self, value: &Value, at: usize) {
        match self.facts.names.get(&at) {
            Some(Origin::Plain) => {}
            // It is generic there, or this would have a type. Rust reads the same code.
            Some(Origin::Own | Origin::Std) => {
                let mut all = Vec::new();
                value.classes(&mut all);
                for class in all {
                    self.matters(class);
                }
            }
            Some(Origin::Other) | None => self.unsure(value),
        }
    }

    /// What is one value or the other.
    fn either(&mut self, a: Value, b: Value) -> Value {
        match (a, b) {
            (Value::Never, value) | (value, Value::Never) => value,
            (Value::Int(a, x), Value::Int(b, y)) => {
                Value::Int(self.join(a, b), (x.0.min(y.0), x.1.max(y.1)))
            }
            (Value::Of(a), Value::Of(b)) => self.either(*a, *b).of(),
            // `None`, `vec![]`.
            (Value::Of(a), Value::Other) | (Value::Other, Value::Of(a)) => Value::Of(a),
            (Value::Tuple(a), Value::Tuple(b)) if a.len() == b.len() => {
                let pairs = a.into_iter().zip(b);
                Value::Tuple(pairs.map(|(a, b)| self.either(a, b)).collect())
            }
            (Value::Other, Value::Other) => Value::Other,
            (a, b) => {
                self.unsure(&a);
                self.unsure(&b);
                Value::Other
            }
        }
    }

    /// Two values of one type are compared.
    fn same(&mut self, a: &Value, b: &Value) {
        match (a, b) {
            (Value::Int(a, _), Value::Int(b, _)) => {
                self.join(*a, *b);
            }
            (Value::Of(a), Value::Of(b)) => self.same(a, b),
            (Value::Tuple(a), Value::Tuple(b)) => {
                a.iter().zip(b).for_each(|(a, b)| self.same(a, b));
            }
            (one, Value::Other) | (Value::Other, one) => {
                let mut all = Vec::new();
                one.classes(&mut all);
                for class in all {
                    let root = self.root(class);
                    self.classes[root].beside = true;
                }
            }
            _ => {}
        }
    }

    fn item(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Fn(decl) => {
                if let Some(body) = &decl.body {
                    self.body(|flow| {
                        Changed(&mut flow.changed).walk_block(body);
                        let made = flow.block(body);
                        flow.unsure(&made);
                    });
                }
            }
            ItemKind::Impl(decl) => decl.members.iter().for_each(|item| self.item(item)),
            ItemKind::Trait(decl) => decl.members.iter().for_each(|item| self.item(item)),
            ItemKind::Mod(decl) => decl.items.iter().for_each(|item| self.item(item)),
            ItemKind::Const(decl) => self.constant(decl.value.as_ref()),
            ItemKind::Static(decl) => self.constant(decl.value.as_ref()),
            ItemKind::Enum(decl) => {
                for variant in &decl.variants {
                    self.constant(variant.discr.as_ref());
                }
            }
            _ => {}
        }
    }

    fn constant(&mut self, value: Option<&Expr>) {
        if let Some(value) = value {
            self.body(|flow| {
                Changed(&mut flow.changed).walk_expr(value);
                let made = flow.expr(value);
                flow.unsure(&made);
            });
        }
    }

    /// `inside` has names of its own.
    fn body(&mut self, inside: impl FnOnce(&mut Self)) {
        let vars = std::mem::take(&mut self.vars);
        let changed = std::mem::take(&mut self.changed);
        inside(self);
        (self.vars, self.changed) = (vars, changed);
    }

    fn within<T>(&mut self, inside: impl FnOnce(&mut Self) -> T) -> T {
        let count = self.vars.len();
        let made = inside(self);
        self.vars.truncate(count);
        made
    }

    fn block(&mut self, block: &Block) -> Value {
        self.within(|flow| {
            let mut last = Value::Other;
            for stmt in &block.stmts {
                last = flow.stmt(stmt);
            }
            match &block.tail {
                Some(tail) => flow.expr(tail),
                None if last == Value::Never => last,
                None => Value::Other,
            }
        })
    }

    fn stmt(&mut self, stmt: &Stmt) -> Value {
        match &stmt.kind {
            StmtKind::Let(pattern, _, value) => {
                let value = value
                    .as_ref()
                    .map_or(Value::Other, |value| self.expr(value));
                self.bind(pattern, value);
                Value::Other
            }
            StmtKind::Expr(value) => self.expr(value),
            StmtKind::Item(item) => {
                self.item(item);
                Value::Other
            }
        }
    }

    /// Give the names of `pattern` what they have of `value`.
    fn bind(&mut self, pattern: &Pattern, value: Value) {
        match &pattern.kind {
            PatKind::Wild | PatKind::Rest | PatKind::Path(_) => {}
            PatKind::Bind(by, _, name, inner) => {
                if let Some(inner) = inner {
                    self.bind(inner, value.clone());
                }
                if matches!(by, ByRef::Yes(Mutability::Mut)) {
                    self.unsure(&value);
                }
                let name = name.name.as_str();
                let value = if self.changed.contains(name) {
                    value.wide()
                } else {
                    value
                };
                self.vars.push((name, value));
            }
            PatKind::Lit(lit) => {
                let one = self.literal(lit, pattern.span.lo as usize, pattern.span.hi as usize);
                self.same(&one, &value);
            }
            PatKind::Range(low, high, _) => {
                self.bind(low, value.clone());
                self.bind(high, value);
            }
            PatKind::Ref(_, inner) => self.bind(inner, value),
            PatKind::Or(all) => all.iter().for_each(|one| self.bind(one, value.clone())),
            PatKind::Tuple(all) => match value {
                Value::Tuple(values)
                    if values.len() == all.len()
                        && !all.iter().any(|one| matches!(one.kind, PatKind::Rest)) =>
                {
                    for (one, value) in all.iter().zip(values) {
                        self.bind(one, value);
                    }
                }
                value => self.apart(all, &value),
            },
            PatKind::Slice(all) => {
                let one = value.inner();
                for pattern in all {
                    self.bind(pattern, one.clone());
                }
            }
            PatKind::TupleStruct(path, all) => {
                let name = path.last().map_or("", |name| name.name.as_str());
                match (all.as_slice(), value) {
                    ([one], Value::Of(value)) if ["Some", "Ok"].contains(&name) => {
                        self.bind(one, *value);
                    }
                    // The other half of it has no such integer.
                    ([one], Value::Of(_)) if name == "Err" => self.bind(one, Value::Other),
                    (all, value) => self.apart(all, &value),
                }
            }
            PatKind::Struct(_, fields, _) => {
                self.unsure(&value);
                for (_, one) in fields {
                    self.bind(one, Value::Other);
                }
            }
        }
    }

    /// `patterns` take `value` apart in a way that is not followed.
    fn apart(&mut self, patterns: &[Pattern], value: &Value) {
        self.unsure(value);
        for one in patterns {
            self.bind(one, Value::Other);
        }
    }

    /// The literal between `from` and `to`, whose sign may be before it.
    fn literal(&mut self, lit: &Lit, from: usize, to: usize) -> Value {
        let (number, minus) = match lit {
            Lit::Int { value, .. } => (*value, false),
            Lit::NegInt { value, .. } => (*value, true),
            Lit::Str(_) | Lit::RawStr(_) => {
                self.template(&self.text[from..to], &[]);
                return Value::Other;
            }
            _ => return Value::Other,
        };
        let digits = from
            + self.text[from..to]
                .find(|ch: char| ch.is_ascii_digit())
                .unwrap_or(0);
        let Some(at) = [from, digits]
            .iter()
            .find_map(|at| self.index.get(at).copied())
        else {
            return Value::Other;
        };
        self.ends[at] = Some(to);
        let number = i128::try_from(number).unwrap_or(i128::MAX >> 1);
        let number = if minus { -number } else { number };
        Value::Int(at, (number, number))
    }

    /// The holes of the template `text`: `given` are for those without a name.
    fn template(&mut self, text: &str, given: &[Value]) {
        let mut given = given.iter();
        for (name, digits) in holes(text) {
            let value = if name.is_empty() {
                given.next().cloned()
            } else {
                let mut vars = self.vars.iter().rev();
                vars.find(|(known, _)| *known == name)
                    .map(|(_, value)| value.clone())
            };
            // A negative one has the digits of its type.
            if let Some(Value::Int(class, (low, _))) = value {
                if digits && low < 0 {
                    self.matters(class);
                }
            } else if let (Some(value), true) = (value, digits) {
                self.unsure(&value);
            }
        }
        // `{0:x}`, `{:>1$}`: which one that is, is not looked at.
        let numbered = holes(text)
            .iter()
            .any(|(name, digits)| *digits && name.starts_with(|ch: char| ch.is_ascii_digit()));
        if numbered || text.contains('$') {
            given.for_each(|value| self.unsure(value));
        }
    }

    fn expr(&mut self, expr: &Expr) -> Value {
        let value = self.open(expr);
        // An `i32` cannot hold it, so Rust's is another number.
        if let Value::Int(class, bounds) = value {
            if bounds.0 < WHOLE.0 || bounds.1 > WHOLE.1 {
                if matches!(expr.kind, ExprKind::Lit(_)) {
                    self.unsure(&value);
                } else {
                    self.matters(class);
                }
                return Value::Int(class, WHOLE);
            }
        }
        value
    }

    /// The value of `expr`, which may be too large for an `i32`.
    fn open(&mut self, expr: &Expr) -> Value {
        let (from, to) = (expr.span.lo as usize, expr.span.hi as usize);
        match &expr.kind {
            ExprKind::Lit(lit) => self.literal(lit, from, to),
            ExprKind::Path(path, _) => match path.segments.as_slice() {
                [name] => {
                    let name = name.name.as_str();
                    let mut vars = self.vars.iter().rev();
                    (vars.find(|(known, _)| *known == name))
                        .map_or(Value::Other, |(_, value)| value.clone())
                }
                _ => Value::Other,
            },
            ExprKind::Unary(op, inner) => match (op, self.open(inner)) {
                (UnOp::Neg, Value::Int(class, (low, high))) => Value::Int(class, (-high, -low)),
                (UnOp::Not, Value::Int(class, (low, high))) => Value::Int(class, (!high, !low)),
                (_, value) => {
                    self.unsure(&value);
                    Value::Other
                }
            },
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b),
            ExprKind::Assign(op, place, value) => {
                let place = self.expr(place);
                let value = self.expr(value);
                self.assign(*op, &place, &value);
                Value::Other
            }
            ExprKind::Call(callee, args) => self.call(callee, args),
            ExprKind::MethodCall(receiver, name, _, args) => {
                self.method(receiver, name.name.as_str(), name.span.lo as usize, args)
            }
            ExprKind::Field(base, _) => {
                let base = self.expr(base);
                self.unsure(&base);
                Value::Other
            }
            ExprKind::TupleField(base, at) => match self.expr(base) {
                Value::Tuple(mut all) if (*at as usize) < all.len() => {
                    all.swap_remove(*at as usize)
                }
                base => {
                    self.unsure(&base);
                    Value::Other
                }
            },
            ExprKind::Index(base, at) => {
                let base = self.expr(base);
                let at = self.expr(at);
                self.unsure(&at);
                base.inner()
            }
            ExprKind::Try(inner) => self.expr(inner).inner(),
            ExprKind::Cast(inner, _) => {
                // Rust gives a number that is cast at once the type it is cast to. Either way
                // the bits are the same.
                let mut bare = &**inner;
                while let ExprKind::Unary(_, more) = &bare.kind {
                    bare = more;
                }
                if matches!(bare.kind, ExprKind::Lit(_)) {
                    self.open(bare);
                } else {
                    let value = self.expr(inner);
                    if !matches!(value, Value::Int(..)) {
                        self.unsure(&value);
                    }
                }
                Value::Other
            }
            ExprKind::Ref(Mutability::Mut, inner) => {
                let value = self.expr(inner);
                self.unsure(&value);
                Value::Other
            }
            ExprKind::Ref(Mutability::Not, inner) | ExprKind::Deref(inner) => self.expr(inner),
            ExprKind::Tuple(all) => {
                let all: Vec<Value> = all.iter().map(|one| self.expr(one)).collect();
                if all.iter().all(|one| *one == Value::Other) {
                    return Value::Other;
                }
                Value::Tuple(all)
            }
            ExprKind::Array(all) => self.list(all).of(),
            ExprKind::ArrayRepeat(one, count) => {
                let one = self.expr(one);
                self.expr(count);
                one.of()
            }
            ExprKind::StructLit(_, _, fields, rest) => {
                for (_, value) in fields {
                    let value = self.expr(value);
                    self.unsure(&value);
                }
                if let Some(rest) = rest {
                    self.expr(rest);
                }
                Value::Other
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.block(block),
            ExprKind::If(test, then, other) => {
                self.expr(test);
                let then = self.block(then);
                self.otherwise(then, other.as_deref())
            }
            ExprKind::IfChain(parts, then, other) => {
                let then = self.within(|flow| {
                    flow.parts(parts);
                    flow.block(then)
                });
                self.otherwise(then, other.as_deref())
            }
            ExprKind::Match(value, arms) => {
                let value = self.expr(value);
                let mut made = Value::Never;
                for arm in arms {
                    let one = self.within(|flow| {
                        flow.bind(&arm.pat, value.clone());
                        if let Some(guard) = &arm.guard {
                            flow.expr(guard);
                        }
                        flow.block(&arm.body)
                    });
                    made = self.either(made, one);
                }
                made
            }
            ExprKind::Loop(_, body) => {
                self.block(body);
                Value::Never
            }
            ExprKind::While(_, test, body) => {
                self.expr(test);
                self.block(body);
                Value::Other
            }
            ExprKind::WhileChain(_, parts, body) => self.within(|flow| {
                flow.parts(parts);
                flow.block(body);
                Value::Other
            }),
            ExprKind::For(_, pattern, list, body) => {
                let list = self.expr(list);
                self.within(|flow| {
                    flow.bind(pattern, list.inner());
                    flow.block(body);
                });
                Value::Other
            }
            ExprKind::Closure(..) => {
                let made = self.closure(expr, &[]);
                self.unsure(&made);
                Value::Other
            }
            ExprKind::Return(value) | ExprKind::Break(_, value) => {
                if let Some(value) = value {
                    let value = self.expr(value);
                    self.unsure(&value);
                }
                Value::Never
            }
            ExprKind::Continue(_) => Value::Never,
            ExprKind::Range(low, high, closed) => {
                self.range(low.as_deref(), high.as_deref(), *closed)
            }
            ExprKind::Underscore => Value::Other,
        }
    }

    /// What the items of a list are.
    fn list(&mut self, items: &[Expr]) -> Value {
        let mut made = Value::Never;
        for item in items {
            let one = self.expr(item);
            made = self.either(made, one);
        }
        made
    }

    fn otherwise(&mut self, then: Value, other: Option<&Expr>) -> Value {
        let Some(other) = other else {
            return Value::Other;
        };
        let other = self.expr(other);
        self.either(then, other)
    }

    fn parts(&mut self, parts: &[CondPart]) {
        for part in parts {
            match part {
                CondPart::Expr(value) => {
                    self.expr(value);
                }
                CondPart::Let(pattern, value) => {
                    let value = self.expr(value);
                    self.bind(pattern, value);
                }
            }
        }
    }

    fn range(&mut self, low: Option<&Expr>, high: Option<&Expr>, closed: bool) -> Value {
        let low = low.map(|low| self.expr(low));
        let high = high.map(|high| self.expr(high));
        match (low, high) {
            (Some(Value::Int(a, x)), Some(Value::Int(b, y))) => {
                let most = if closed { y.1 } else { y.1 - 1 };
                Value::Int(self.join(a, b), (x.0, most.max(x.0))).of()
            }
            (Some(Value::Int(a, x)), None) => Value::Int(a, (x.0, WHOLE.1)).of(),
            (low, high) => {
                for end in [low, high].into_iter().flatten() {
                    self.unsure(&end);
                }
                Value::Other
            }
        }
    }

    /// What the closure `expr` gives for `given`; the closure itself if it is none.
    fn closure(&mut self, expr: &Expr, given: &[Value]) -> Value {
        let ExprKind::Closure(_, params, _, body) = &expr.kind else {
            let value = self.expr(expr);
            self.unsure(&value);
            // A function by name, which may be a generic one.
            for value in given {
                self.unsure(value);
            }
            return Value::Other;
        };
        self.within(|flow| {
            for (at, param) in params.iter().enumerate() {
                if let Param::Named(param) = param {
                    let name = param.name.name.as_str();
                    let value = given.get(at).cloned().unwrap_or(Value::Other);
                    let value = if flow.changed.contains(name) {
                        value.wide()
                    } else {
                        value
                    };
                    flow.vars.push((name, value));
                }
            }
            flow.block(body)
        })
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr) -> Value {
        let (a, b) = (self.expr(a), self.expr(b));
        match op {
            BinOp::And | BinOp::Or => Value::Other,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.same(&a, &b);
                Value::Other
            }
            BinOp::Shl | BinOp::Shr => self.shift(op, &a, &b),
            _ => {
                if let (Value::Int(x, one), Value::Int(y, two)) = (&a, &b) {
                    let class = self.join(*x, *y);
                    return Value::Int(class, result(op, *one, *two));
                }
                self.unsure(&a);
                self.unsure(&b);
                Value::Other
            }
        }
    }

    /// How far a value is shifted has a type of its own, which does not show.
    fn shift(&mut self, op: BinOp, value: &Value, by: &Value) -> Value {
        let Value::Int(class, (low, high)) = *value else {
            return Value::Other;
        };
        let (least, most) = match *by {
            Value::Int(_, by) if by.0 >= 0 && by.1 < 32 => by,
            _ => {
                self.matters(class);
                return Value::Int(class, WHOLE);
            }
        };
        let bounds = if op == BinOp::Shl {
            hull([low << least, low << most, high << least, high << most])
        } else {
            hull([low >> least, low >> most, high >> least, high >> most])
        };
        Value::Int(class, bounds)
    }

    fn assign(&mut self, op: AssignOp, place: &Value, value: &Value) {
        let op = match op {
            AssignOp::Assign => {
                match (place, value) {
                    (Value::Other, value) | (value, Value::Other) => self.unsure(value),
                    (place, value) => self.same(place, value),
                }
                return;
            }
            AssignOp::ShlAssign => return drop(self.shift(BinOp::Shl, place, value)),
            AssignOp::ShrAssign => return drop(self.shift(BinOp::Shr, place, value)),
            AssignOp::AddAssign => BinOp::Add,
            AssignOp::SubAssign => BinOp::Sub,
            AssignOp::MulAssign => BinOp::Mul,
            AssignOp::DivAssign => BinOp::Div,
            AssignOp::RemAssign => BinOp::Rem,
            AssignOp::BitAndAssign => BinOp::BitAnd,
            AssignOp::BitOrAssign => BinOp::BitOr,
            AssignOp::BitXorAssign => BinOp::BitXor,
        };
        let (Value::Int(a, one), Value::Int(b, two)) = (place, value) else {
            self.unsure(place);
            self.unsure(value);
            return;
        };
        let class = self.join(*a, *b);
        let made = result(op, *one, *two);
        if made.0 < WHOLE.0 || made.1 > WHOLE.1 {
            self.matters(class);
        }
    }

    fn call(&mut self, callee: &Expr, args: &[Expr]) -> Value {
        let ExprKind::Path(path, _) = &callee.kind else {
            self.expr(callee);
            for arg in args {
                let value = self.expr(arg);
                self.unsure(&value);
            }
            return Value::Other;
        };
        let parts: Vec<&str> = (path.segments.iter())
            .map(|part| part.name.as_str())
            .collect();
        let name = parts.last().copied().unwrap_or("");
        let of = parts.len().checked_sub(2).map_or("", |at| parts[at]);
        let at = path.last().map_or(0, |name| name.span.lo as usize);
        let is_std = self.facts.names.get(&at) != Some(&Origin::Own);
        if is_std && fills(name) {
            let mut values: Vec<Value> = args.iter().map(|arg| self.expr(arg)).collect();
            if let ("assert_eq" | "assert_ne", [a, b, ..]) = (name, &*values) {
                self.same(&a.clone(), &b.clone());
            }
            let is_text =
                |arg: &Expr| matches!(arg.kind, ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)));
            if let Some(template) = args.iter().position(is_text) {
                let span = args[template].span;
                let text = &self.text[span.lo as usize..span.hi as usize];
                self.template(text, &values.split_off(template + 1));
            }
            let ends = ["panic", "todo", "unreachable", "unimplemented"].contains(&name);
            return if ends { Value::Never } else { Value::Other };
        }
        let values: Vec<Value> = args.iter().map(|arg| self.expr(arg)).collect();
        match (of, name, values.as_slice()) {
            ("", "Some" | "Ok", [one]) => one.clone().of(),
            ("", "Err", [one]) => {
                self.unsure(one);
                Value::Other
            }
            ("Box" | "Arc" | "Rc", "new", [one]) if is_std => one.clone(),
            ("Vec", "from", [one]) => one.clone(),
            ("Vec", "from_elem", [one, _]) => one.clone().of(),
            // The value counts, and it fits.
            (
                "Value" | "Decimal" | "Number" | "f64" | "f32" | "i64" | "i128",
                "from",
                [Value::Int(..)],
            ) if is_std => Value::Other,
            ("process", "exit", _) => Value::Never,
            _ => {
                for value in &values {
                    self.given(value, at);
                }
                Value::Other
            }
        }
    }

    fn method(&mut self, receiver: &Expr, name: &str, at: usize, args: &[Expr]) -> Value {
        let value = self.expr(receiver);
        let own = matches!(self.facts.names.get(&at), Some(Origin::Own | Origin::Other));
        match &value {
            Value::Int(class, bounds) if !own => {
                let (class, bounds) = (*class, *bounds);
                self.of_number(class, bounds, name, args)
            }
            Value::Of(inner) if !own => {
                let inner = (**inner).clone();
                self.of_list(inner, name, at, args)
            }
            _ if name == "clone" && args.is_empty() => value,
            _ => {
                self.given(&value, at);
                let mut made = Value::Other;
                for arg in args {
                    let is_closure = matches!(arg.kind, ExprKind::Closure(..));
                    let one = if is_closure {
                        self.closure(arg, &[])
                    } else {
                        self.expr(arg)
                    };
                    match name {
                        "map" | "then" | "then_some" if !own => made = one.of(),
                        "and_then" | "filter_map" if !own => made = one,
                        // What it gives, not the closure, is given on.
                        _ => self.given(&one, at),
                    }
                }
                made
            }
        }
    }

    /// A method of an integer.
    fn of_number(&mut self, class: usize, bounds: Bounds, name: &str, args: &[Expr]) -> Value {
        let values: Vec<Value> = args.iter().map(|arg| self.expr(arg)).collect();
        let number = |value: &Value| match value {
            Value::Int(class, bounds) => Some((*class, *bounds)),
            _ => None,
        };
        let numbers: Vec<(usize, Bounds)> = values.iter().filter_map(number).collect();
        let whole = numbers.len() == values.len();
        for (other, _) in &numbers {
            self.join(class, *other);
        }
        match (name, numbers.as_slice()) {
            ("clone" | "to_owned", []) => Value::Int(class, bounds),
            ("max", [(_, by)]) => Value::Int(class, (bounds.0.max(by.0), bounds.1.max(by.1))),
            ("min", [(_, by)]) => Value::Int(class, (bounds.0.min(by.0), bounds.1.min(by.1))),
            ("clamp", [(_, low), (_, high)]) => Value::Int(class, (low.0, high.1.max(low.0))),
            ("to_string" | "to_json" | "into" | "cmp" | "partial_cmp" | "eq" | "ne", _)
                if whole =>
            {
                Value::Other
            }
            _ if shows_type(name) => {
                self.matters(class);

                let made = Value::Int(class, WHOLE);
                match name.split('_').next() {
                    Some("checked") => made.of(),
                    Some("overflowing") => Value::Tuple(vec![made, Value::Other]),
                    Some("wrapping" | "saturating" | "rotate" | "swap" | "reverse" | "pow") => made,
                    _ => Value::Other,
                }
            }
            _ => {
                self.unsure(&Value::Int(class, bounds));
                for value in &values {
                    self.unsure(value);
                }
                Value::Other
            }
        }
    }

    /// A method of a list, an iterator, a range, an `Option` or a `Result`.
    fn of_list(&mut self, inner: Value, name: &str, at: usize, args: &[Expr]) -> Value {
        let given = std::slice::from_ref(&inner);
        match (name, args) {
            (
                "rev" | "iter" | "into_iter" | "copied" | "cloned" | "collect" | "to_vec"
                | "peekable" | "next" | "last" | "first" | "pop" | "clone" | "as_ref" | "fuse"
                | "cycle" | "ok" | "as_slice",
                [],
            ) => inner.of(),
            ("max" | "min", []) => inner.of(),
            ("skip" | "take" | "step_by" | "nth" | "chunks" | "windows" | "expect", [one]) => {
                self.expr(one);
                match name {
                    "expect" => inner,
                    "chunks" | "windows" => inner.of().of(),
                    _ => inner.of(),
                }
            }
            ("unwrap" | "unwrap_or_default", []) => inner,
            ("unwrap_or", [one]) => {
                let one = self.expr(one);
                self.either(inner, one)
            }
            (
                "len" | "is_empty" | "count" | "is_some" | "is_none" | "is_ok" | "is_err"
                | "to_json",
                [],
            ) => Value::Other,
            ("contains", [one]) => {
                let one = self.expr(one);
                self.same(&inner, &one);
                Value::Other
            }
            ("map", [work]) => self.closure(work, given).of(),
            ("and_then" | "filter_map" | "flat_map", [work]) => self.closure(work, given),
            ("filter" | "inspect" | "take_while" | "skip_while" | "find", [work]) => {
                self.closure(work, given);
                inner.of()
            }
            ("for_each" | "any" | "all" | "position", [work]) => {
                let made = self.closure(work, given);
                self.unsure(&made);
                Value::Other
            }
            ("enumerate", []) => Value::Tuple(vec![Value::Other, inner]).of(),
            ("zip", [other]) => {
                let other = self.expr(other).inner();
                Value::Tuple(vec![inner, other]).of()
            }
            ("chain", [other]) => {
                let other = self.expr(other).inner();
                self.either(inner, other).of()
            }
            ("fold", [first, work]) => {
                let first = self.expr(first).wide();
                let made = self.closure(work, &[first.clone(), inner]);
                self.either(first, made).wide()
            }
            ("sum" | "product", []) => {
                if let Value::Int(class, _) = inner {
                    self.matters(class);
                }
                inner.wide()
            }
            _ => {
                self.given(&inner.of(), at);
                for arg in args {
                    let value = if matches!(arg.kind, ExprKind::Closure(..)) {
                        self.closure(arg, &[])
                    } else {
                        self.expr(arg)
                    };
                    self.given(&value, at);
                }
                Value::Other
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{judge_file, typed, BTreeSet, Facts, HashMap, Origin};

    /// `text` after the pass, each `@` before a literal that has no type and each `#`, `~` or
    /// `$` before a name that is the project's, a plain package's or another's; and the lines
    /// that stay unsure.
    fn after(marked: &str) -> (String, Vec<usize>) {
        let mut text = String::new();
        let (mut literals, mut names) = (BTreeSet::new(), HashMap::new());
        for ch in marked.chars() {
            let origin = match ch {
                '@' => {
                    literals.insert(text.len());
                    continue;
                }
                '#' => Origin::Own,
                '~' => Origin::Plain,
                '$' => Origin::Other,
                _ => {
                    text.push(ch);
                    continue;
                }
            };
            names.insert(text.len(), origin);
        }
        let (writes, unsure) = judge_file(&text, &Facts { literals, names });
        let line = |at: usize| text[..at].matches('\n').count() + 1;
        (
            typed(&text, &writes),
            unsure.into_iter().map(line).collect(),
        )
    }

    fn changes(marked: &str, wanted: &str) {
        let marked = format!("fn f() {{\n    {marked}\n}}\n");
        let wanted = format!("fn f() {{\n    {wanted}\n}}\n");
        let (text, unsure) = after(&marked);
        assert_eq!((text, &unsure), (wanted, &vec![]));
        assert!(unsure.is_empty(), "{marked}: {unsure:?}");
    }

    fn stays(marked: &str) {
        let wanted: String = marked.chars().filter(|ch| !"@#~$".contains(*ch)).collect();
        changes(marked, &wanted);
    }

    #[track_caller]
    fn unsure(marked: &str) {
        let (text, unsure) = after(&format!("fn f() {{\n    {marked}\n}}\n"));
        assert!(!unsure.is_empty(), "{text}");
        assert!(!text.contains("i32"), "{text}");
    }

    #[test]
    fn what_an_i32_cannot_hold_gets_the_type() {
        changes("println(\"{}\", @1 << @31)", "println(\"{}\", 1i32 << 31)");
        changes(
            "println(\"{}\", @65536 * @65536)",
            "println(\"{}\", 65536i32 * 65536)",
        );
        changes("println(\"{}\", @1 << by)", "println(\"{}\", 1i32 << by)");
        changes(
            "let mut n = @0\n    for x in list {\n        n += @1\n    }\n    println(\"{n}\")",
            "let mut n = 0i32\n    for x in list {\n        n += 1\n    }\n    println(\"{n}\")",
        );
        changes(
            "for i in @0..@100_000 {\n        println(\"{}\", i * i)\n    }",
            "for i in 0i32..100_000 {\n        println(\"{}\", i * i)\n    }",
        );
        changes(
            "let n: i64 = (@0..@9).map(fn(i) { i }).sum()",
            "let n: i64 = (0i32..9).map(fn(i) { i }).sum()",
        );
    }

    #[test]
    fn digits_of_a_negative_number_get_the_type() {
        changes("println(\"{:x}\", -@1)", "println(\"{:x}\", -1i32)");
        changes(
            "let n = -@2\n    println(\"{n:b} {n}\")",
            "let n = -2i32\n    println(\"{n:b} {n}\")",
        );
        stays("println(\"{:x} {}\", @255, -@1)");
        stays("let n = -@2\n    println(\"{n} {{n:x}}\")");
        unsure("println(\"{1:x} {0}\", -@1, -@2)");
    }

    #[test]
    fn a_generic_function_of_the_project_or_std_gets_the_type() {
        changes("#size(@3)", "size(3i32)");
        changes("#keep(Some(@3))", "keep(Some(3i32))");
        changes(
            "let n = @7\n    n.count_ones()",
            "let n = 7i32\n    n.count_ones()",
        );
        stays("cmd.~arg(@1)");
        unsure("cmd.$arg(@1)");
        // Another package may give it a type, whatever else is done with it.
        unsure("let mut n = @0\n    n += @1\n    $send(n)");
    }

    #[test]
    fn where_only_the_value_counts_nothing_changes() {
        for text in [
            "let a = x << @8 | y >> @3",
            "for _ in @0..@8 {\n        g()\n    }",
            "for i in @0..@600 {\n        println(\"{i} {}\", i + @1)\n    }",
            "let a = json!({\"a\": @1, \"b\": [@2, -@3]})",
            "let a = Value::from(@0)",
            "assert_eq(a[\"n\"], @3, \"n is {}\", @4)",
            "let a = (@0..@1536).map(fn(i) { ((i * @7 % @13) as f32 - 6.0) / 40.0 }).collect()",
            "let rows = [(\"a\", @100), (\"b\", @200)]\n    for (k, n) in rows {\n        \
             println(\"{k} {n}\")\n    }",
            "let n = if a { @1 } else { @2 }\n    match n {\n        @1 => g(),\n        \
             _ => return,\n    }",
            "let a = @0xFFFF_FFFF as u32",
            "let a = (@1 << @20) as u64",
            "let a = !(@512..=@1 << @20).contains(&n)",
            "let mut n = @0\n    if a {\n        n = @5\n    }\n    println(\"{n}\")",
        ] {
            stays(text);
        }
    }

    #[test]
    fn what_is_not_followed_stays_unsure() {
        for text in [
            "let a = P { n: @1 }",
            "let a = other + @1",
            "let a = Err(@1)",
            "let mut n = @1\n    $change(&mut n)",
            "let g = fn(a) { a }\n    g(@1)",
            "let a = @3_000_000_000",
        ] {
            unsure(text);
        }
        // An unread part of the file says nothing.
        let (_, unsure) = after("struct S { a: [u8; @4] }\n");
        assert_eq!(unsure, [1]);
    }
}
