//! Integers that nothing gives a type: `i32` in Rust, `i64` in shiba. The check says which ones
//! they are. This follows each through its function: where the type can show, `i32` is written;
//! where only the value counts, and it fits, there is nothing to say. That needs a reason, one of
//! those below: any other use gets the type or stays reported.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_ast::visit::Visitor;
use shiba_ast::{
    Arm, AssignOp, BinOp, Block, ByRef, CondPart, Expr, ExprKind, Item, ItemKind, Lit, Mutability,
    Param, PatKind, Pattern, Stmt, StmtKind, Sugar, Type, TypeKind, UnOp,
};
use shiba_diag::ErrorSink;
use shiba_driver::Shape;
use shiba_span::SourceMap;

use crate::follow::Edit;
use crate::port::Checked;
use crate::report::Report;

/// Whose a called function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Own,
    Std,
    /// A package in which only the value of an integer counts.
    Plain,
    /// A package whose functions fill in a template as those of `std` do.
    Text,
    /// Another package: Rust's may give the integer a type.
    Other,
}

/// Bundled packages that write an integer they are given in digits, or count with it.
const PLAIN: [&str; 3] = ["rs_redis", "rs_rusqlite", "rs_rust_decimal"];

const TEXT: [&str; 2] = ["log", "rs_anyhow"];

/// By shiba file, what the check knows of its integers.
pub type Known = HashMap<PathBuf, Facts>;

#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Where the literals start that became `i64` for want of a type.
    literals: BTreeSet<usize>,
    /// Whose what a name stands for is, by where its last part starts.
    names: HashMap<usize, Origin>,
    /// What the types are made of, by where an expression or a variable starts and ends.
    types: HashMap<(usize, usize), Shape>,
}

impl Facts {
    fn add_type(&mut self, at: (usize, usize), shape: Shape) {
        let known = self.types.entry(at).or_insert(shape);
        *known = shape.max(*known);
    }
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
            let is_of =
                |names: &[&str]| (path.iter()).any(|part| names.iter().any(|name| part == *name));
            if path.starts_with(dest) {
                Origin::Own
            } else if std.is_some_and(|std| path.starts_with(std)) {
                Origin::Std
            } else if is_of(&PLAIN) {
                Origin::Plain
            } else if is_of(&TEXT) {
                Origin::Text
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
    for (span, shape, _) in &report.types {
        if files.contains(&span.file.0) {
            if let Some(facts) = place(span.file).and_then(|path| into.get_mut(path)) {
                facts.add_type((span.lo as usize, span.hi as usize), *shape);
            }
        }
    }
}

/// By shiba file, the ends of the literals to write `i32` after, and the lines of those for which
/// it is not known whether to.
#[derive(Debug, Default)]
struct Verdict {
    writes: BTreeMap<PathBuf, BTreeSet<usize>>,
    unsure: BTreeSet<(PathBuf, usize)>,
}

/// Judge every integer of `checked` in the files below `dest`.
fn judge(dest: &Path, checked: &[Checked]) -> Verdict {
    let mut all: BTreeMap<&PathBuf, Facts> = BTreeMap::new();
    for (path, facts) in checked.iter().flat_map(|checked| &checked.integers) {
        let known = all.entry(path).or_default();
        known.literals.extend(&facts.literals);
        known.names.extend(&facts.names);
        for (at, shape) in &facts.types {
            known.add_type(*at, *shape);
        }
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
            verdict.writes.insert(path.clone(), writes);
        }
    }
    verdict
}

/// The types to write in the files below `dest`.
pub fn edits(dest: &Path, checked: &[Checked]) -> Vec<Edit> {
    let writes = judge(dest, checked).writes.into_iter();
    writes
        .flat_map(|(file, ends)| {
            ends.into_iter().map(move |end| Edit {
                file: file.clone(),
                from: end,
                to: end,
                text: "i32".to_string(),
                trial: true,
            })
        })
        .collect()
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
        breaks: 0,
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
    /// It is compared with a value of a type of `std`.
    beside: bool,
}

/// The least and the largest value.
type Bounds = (i128, i128);

const WHOLE: Bounds = (i32::MIN as i128, i32::MAX as i128);

/// What is known of a value.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// Nothing.
    Other,
    /// `None` or an empty list.
    Empty,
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
            Value::Other | Value::Empty | Value::Never => {}
        }
    }

    /// Whether it has a negative integer.
    fn is_below_zero(&self) -> bool {
        match self {
            Value::Int(_, (low, _)) => *low < 0,
            Value::Of(value) => value.is_below_zero(),
            Value::Tuple(all) => all.iter().any(Value::is_below_zero),
            Value::Other | Value::Empty | Value::Never => false,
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
    /// How many `break`s with a value were met.
    breaks: usize,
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

/// Whether `pattern` binds a name.
fn binds(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatKind::Bind(..) => true,
        PatKind::Wild | PatKind::Rest | PatKind::Path(_) | PatKind::Lit(_) | PatKind::Range(..) => {
            false
        }
        PatKind::Ref(_, one) => binds(one),
        PatKind::Or(all)
        | PatKind::Tuple(all)
        | PatKind::Slice(all)
        | PatKind::TupleStruct(_, all) => all.iter().any(binds),
        PatKind::Struct(_, all, _) => all.iter().any(|(_, one)| binds(one)),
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

/// What a hole of a template is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hole<'a> {
    Next,
    At(usize),
    Name(&'a str),
}

/// The holes of the template `text`, and whether each is written in digits of base 2, 8 or 16.
/// `None` if they cannot be read.
fn holes(text: &str) -> Option<Vec<(Hole<'_>, bool)>> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        let doubled = rest.as_bytes().get(at) == rest.as_bytes().get(at + 1);
        if doubled {
            rest = &rest[at + 2..];
            continue;
        }
        rest = rest[at..].strip_prefix('{')?;
        let name = &rest[..rest.find([':', '}'])?];
        rest = &rest[name.len()..];
        let mut how = "";
        if let Some(after) = rest.strip_prefix(':') {
            let end = shiba_ast::hole_end(rest)? - 1;
            how = after[..end].trim_end();
            rest = &after[end..];
        }
        rest = &rest[1..];
        if how.contains(".*") {
            // How many digits, before the number itself.
            found.push((Hole::Next, false));
        }
        let name = name.trim();
        let hole = match name.parse() {
            Ok(at) => Hole::At(at),
            Err(_) if name.is_empty() => Hole::Next,
            Err(_) => Hole::Name(name),
        };
        let how = how.trim_end_matches('?');
        found.push((hole, how.ends_with(['x', 'X', 'b', 'o'])));
    }
    Some(found)
}

/// Where the template is among the arguments of the function `name`, if it fills in one.
fn template_at(name: &str) -> Option<usize> {
    match name {
        "print" | "println" | "eprint" | "eprintln" | "format" | "format_args" | "panic"
        | "todo" | "unreachable" | "unimplemented" | "trace" | "debug" | "info" | "warn"
        | "error" | "bail" | "anyhow" => Some(0),
        "write" | "writeln" | "assert" => Some(1),
        "assert_eq" | "assert_ne" => Some(2),
        _ => None,
    }
}

/// What the reference `expr` is to, or `expr`.
fn lent(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Ref(_, inner) => inner,
        _ => expr,
    }
}

/// Whether a cast to `ty` makes a number of a number.
fn is_number(ty: &Type) -> bool {
    let TypeKind::Path(path, _) = &ty.kind else {
        return false;
    };
    let [name] = path.segments.as_slice() else {
        return false;
    };
    [
        "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
        "f32", "f64", "char",
    ]
    .contains(&name.name.as_str())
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
        // It has no result.
        BinOp::Rem if a.0 <= WHOLE.0 && b.0 <= -1 && b.1 >= -1 => (0, WHOLE.1 + 1),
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

    fn all_matter(&mut self, value: &Value) {
        let mut all = Vec::new();
        value.classes(&mut all);
        for class in all {
            self.matters(class);
        }
    }

    /// What the type of `expr` is made of.
    fn shape(&self, expr: &Expr) -> Option<Shape> {
        let at = (expr.span.lo as usize, expr.span.hi as usize);
        self.facts.types.get(&at).copied()
    }

    /// Whether the `name` at `at` is one of `std`, or of a call that the parser made for a macro.
    fn is_std(&self, at: usize, name: &str) -> bool {
        let written = self.text.get(at..).unwrap_or("");
        self.facts.names.get(&at) == Some(&Origin::Std)
            || !written.trim_start_matches("r#").starts_with(name)
    }

    /// What is in the list or the `Option` `value`.
    fn inner(&mut self, value: Value) -> Value {
        match value {
            Value::Of(value) => *value,
            value => {
                self.unsure(&value);
                Value::Other
            }
        }
    }

    /// `value` is given to the function named at `at`, which may do anything with it.
    fn given(&mut self, value: &Value, at: usize) {
        match self.facts.names.get(&at) {
            Some(Origin::Plain) => {}
            // It is generic there, or this would have a type. Rust reads the same code.
            Some(Origin::Own | Origin::Std) => self.all_matter(value),
            Some(Origin::Text | Origin::Other) | None => self.unsure(value),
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
            (Value::Of(a), Value::Empty) | (Value::Empty, Value::Of(a)) => Value::Of(a),
            (Value::Tuple(a), Value::Tuple(b)) if a.len() == b.len() => {
                let pairs = a.into_iter().zip(b);
                Value::Tuple(pairs.map(|(a, b)| self.either(a, b)).collect())
            }
            (Value::Empty, Value::Empty) => Value::Empty,
            (a, b) => {
                self.unsure(&a);
                self.unsure(&b);
                Value::Other
            }
        }
    }

    /// Two values are compared, whose types are made of `shapes`.
    fn same(&mut self, a: &Value, b: &Value, shapes: (Option<Shape>, Option<Shape>)) {
        match (a, b) {
            (Value::Int(a, _), Value::Int(b, _)) => {
                self.join(*a, *b);
            }
            (Value::Of(a), Value::Of(b)) => self.same(a, b, shapes),
            (Value::Tuple(a), Value::Tuple(b)) if a.len() == b.len() => {
                a.iter().zip(b).for_each(|(a, b)| self.same(a, b, shapes));
            }
            (_, Value::Empty | Value::Never) | (Value::Empty | Value::Never, _) => {}
            (one, Value::Other) => self.beside(one, shapes.1),
            (Value::Other, one) => self.beside(one, shapes.0),
            (a, b) => {
                self.unsure(a);
                self.unsure(b);
            }
        }
    }

    /// `value` is compared with one whose type is made of `other`.
    fn beside(&mut self, value: &Value, other: Option<Shape>) {
        if other != Some(Shape::Std) {
            // An `i64` there may be one for want of a type too, and a type of a package may
            // compare with integers of each type in another way.
            return self.unsure(value);
        }
        let mut all = Vec::new();
        value.classes(&mut all);
        for class in all {
            let root = self.root(class);
            self.classes[root].beside = true;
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
                let at = (pattern.span.lo as usize, pattern.span.hi as usize);
                if self.facts.types.get(&at) == Some(&Shape::Other) {
                    // `let a: &dyn Show = &5;`
                    self.all_matter(&value);
                }
                let value = if value == Value::Empty {
                    Value::Other
                } else if self.changed.contains(name) {
                    value.wide()
                } else {
                    value
                };
                self.vars.push((name, value));
            }
            PatKind::Lit(lit) => {
                let one = self.literal(lit, pattern.span.lo as usize, pattern.span.hi as usize);
                self.same(&one, &value, (None, None));
            }
            PatKind::Range(low, high, _) => {
                self.bind(low, value.clone());
                self.bind(high, value);
            }
            PatKind::Ref(_, inner) => self.bind(inner, value),
            PatKind::Or(all) => {
                if all.iter().any(binds) {
                    // Which of the alternatives gives a name its value is not followed.
                    self.apart(all, &value);
                } else {
                    for one in all {
                        self.bind(one, value.clone());
                    }
                }
            }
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
                let one = self.inner(value);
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

    /// The holes of the template `text`, in which the parser left no name that is an argument.
    fn template(&mut self, text: &str, given: &[Value]) {
        let found = holes(text);
        let mut used = vec![false; given.len()];
        let mut next = 0;
        for (hole, digits) in found.unwrap_or_default() {
            let at = match hole {
                Hole::Next => {
                    next += 1;
                    next - 1
                }
                Hole::At(at) => at,
                Hole::Name(name) => {
                    let mut vars = self.vars.iter().rev();
                    let value = vars.find(|(known, _)| *known == name);
                    if let (Some((_, value)), true) = (value.cloned(), digits) {
                        self.digits(&value);
                    }
                    continue;
                }
            };
            if let Some(value) = given.get(at) {
                used[at] = true;
                if digits {
                    self.digits(value);
                }
            }
        }
        for (value, used) in given.iter().zip(used) {
            // `{:>1$}` names it otherwise.
            if !used || text.contains('$') {
                self.unsure(value);
            }
        }
    }

    /// `value` is written in digits of base 2, 8 or 16: a negative one has those of its type.
    fn digits(&mut self, value: &Value) {
        if value.is_below_zero() {
            self.all_matter(value);
        }
    }

    fn expr(&mut self, expr: &Expr) -> Value {
        let value = self.open(expr);
        if self.shape(expr) == Some(Shape::Other) {
            self.all_matter(&value);
        }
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
                    let at = name.span.lo as usize;
                    let name = name.name.as_str();
                    let mut vars = self.vars.iter().rev();
                    match vars.find(|(known, _)| *known == name) {
                        Some((_, value)) => value.clone(),
                        None if name == "None" && self.is_std(at, name) => Value::Empty,
                        None => Value::Other,
                    }
                }
                _ => Value::Other,
            },
            ExprKind::Unary(op, inner) => {
                // `-2147483648` is one number.
                let value = if matches!(inner.kind, ExprKind::Lit(_)) {
                    self.open(inner)
                } else {
                    self.expr(inner)
                };
                match (op, value) {
                    (UnOp::Neg, Value::Int(class, (low, high))) => Value::Int(class, (-high, -low)),
                    (UnOp::Not, Value::Int(class, (low, high))) => Value::Int(class, (!high, !low)),
                    (_, value) => {
                        self.unsure(&value);
                        Value::Other
                    }
                }
            }
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b),
            ExprKind::Assign(op, place, value) => {
                let shape = self.shape(place);
                let place = self.expr(place);
                let value = self.expr(value);
                self.assign(*op, &place, &value, shape);
                Value::Other
            }
            ExprKind::Call(callee, args) => self.call(callee, args),
            ExprKind::MethodCall(receiver, name, _, args) => {
                let at = name.span.lo as usize;
                self.method(receiver, name.name.as_str(), at, args, self.shape(expr))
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
                self.inner(base)
            }
            ExprKind::Try(inner) => {
                let value = self.expr(inner);
                self.inner(value)
            }
            ExprKind::Cast(inner, ty) if !is_number(ty) => {
                // `5 as Box<dyn Any>`
                let value = self.expr(inner);
                self.all_matter(&value);
                Value::Other
            }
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
            ExprKind::Array(all) if all.is_empty() => Value::Empty,
            ExprKind::Array(all) => self.list(all).of(),
            ExprKind::ArrayRepeat(one, count) => {
                let one = self.expr(one);
                let count = self.expr(count);
                self.unsure(&count);
                one.of()
            }
            ExprKind::StructLit(_, _, fields, rest) => {
                for (_, value) in fields {
                    let value = self.expr(value);
                    self.unsure(&value);
                }
                if let Some(rest) = rest {
                    let rest = self.expr(rest);
                    self.unsure(&rest);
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
                let pair = match &value.kind {
                    // The parser gives all it made of an `assert_eq` one place.
                    ExprKind::Tuple(pair)
                        if matches!(
                            arms[..],
                            [Arm {
                                sugar: Sugar::Assert { .. },
                                ..
                            }]
                        ) =>
                    {
                        pair
                    }
                    _ => &vec![],
                };
                let value = if let [a, b] = pair.as_slice() {
                    let (a, b) = (lent(a), lent(b));
                    let (left, right) = (self.expr(a), self.expr(b));
                    self.same(&left, &right, (self.shape(a), self.shape(b)));
                    Value::Other
                } else {
                    self.expr(value)
                };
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
                let before = self.breaks;
                self.block(body);
                if self.breaks > before {
                    Value::Other
                } else {
                    Value::Never
                }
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
                let one = self.inner(list);
                self.within(|flow| {
                    flow.bind(pattern, one);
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
                    self.breaks += 1;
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
            (Some(Value::Int(a, x)), None) => {
                // Its type says where it ends.
                self.matters(a);
                Value::Int(a, (x.0, WHOLE.1)).of()
            }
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

    fn binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Value {
        let (a, b) = (self.expr(left), self.expr(right));
        match op {
            BinOp::And | BinOp::Or => Value::Other,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.same(&a, &b, (self.shape(left), self.shape(right)));
                Value::Other
            }
            BinOp::Shl | BinOp::Shr => self.shift(op, &a, &b, self.shape(left)),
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

    /// How far an integer, whose type is made of `shape`, is shifted has a type of its own, which
    /// does not show.
    fn shift(&mut self, op: BinOp, value: &Value, by: &Value, shape: Option<Shape>) -> Value {
        let Value::Int(class, (low, high)) = *value else {
            if !matches!(shape, Some(Shape::Std | Shape::Integer)) {
                self.unsure(by);
            }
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

    fn assign(&mut self, op: AssignOp, place: &Value, value: &Value, shape: Option<Shape>) {
        let op = match op {
            AssignOp::Assign => {
                self.same(place, value, (None, None));
                return;
            }
            AssignOp::ShlAssign | AssignOp::ShrAssign => {
                let op = if op == AssignOp::ShlAssign {
                    BinOp::Shl
                } else {
                    BinOp::Shr
                };
                if let Value::Int(class, made) = self.shift(op, place, value, shape) {
                    self.fits(class, made);
                }
                return;
            }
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
        self.fits(class, result(op, *one, *two));
    }

    fn fits(&mut self, class: usize, made: Bounds) {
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
        let values: Vec<Value> = args.iter().map(|arg| self.expr(arg)).collect();
        let is_std = self.is_std(at, name);
        // What the language itself has is defined nowhere.
        let fills = is_std || matches!(self.facts.names.get(&at), None | Some(Origin::Text));
        if let Some(first) = template_at(name).filter(|_| fills) {
            let first = first.min(args.len());
            match (name, &values[..first]) {
                ("assert_eq" | "assert_ne", [a, b]) => {
                    self.same(a, b, (self.shape(&args[0]), self.shape(&args[1])));
                }
                (_, before) => before.iter().for_each(|one| self.given(one, at)),
            }
            // The parser has made an argument of each name in it.
            match args.get(first).map(|arg| &arg.kind) {
                Some(ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text))) => {
                    self.template(text, &values[first + 1..]);
                }
                _ => values[first..].iter().for_each(|one| self.unsure(one)),
            }
            let ends = ["panic", "todo", "unreachable", "unimplemented"].contains(&name);
            return if ends { Value::Never } else { Value::Other };
        }
        match (of, name, values.as_slice()) {
            ("", "Some" | "Ok", [one]) if is_std => one.clone().of(),
            ("", "Err", [one]) => {
                self.unsure(one);
                Value::Other
            }
            ("Box" | "Arc" | "Rc", "new", [one]) if is_std => one.clone(),
            ("Vec", "from", [one]) if is_std => one.clone(),
            ("Vec", "from_elem", [one, _]) if is_std => one.clone().of(),
            ("Vec", "new", []) if is_std => Value::Empty,
            // The value counts, and it fits.
            (
                "Value" | "Decimal" | "Number" | "f64" | "f32" | "i64" | "i128",
                "from",
                [Value::Int(..)],
            ) if is_std => Value::Other,
            ("process", "exit", []) if is_std => Value::Never,
            ("process", "exit", [Value::Other]) if is_std => Value::Never,
            _ => {
                for value in &values {
                    self.given(value, at);
                }
                Value::Other
            }
        }
    }

    /// `made`: what the type of the result is made of.
    fn method(
        &mut self,
        receiver: &Expr,
        name: &str,
        at: usize,
        args: &[Expr],
        made: Option<Shape>,
    ) -> Value {
        let value = self.expr(receiver);
        let is_std = self.is_std(at, name);
        match &value {
            Value::Int(class, bounds) if is_std => {
                let (class, bounds) = (*class, *bounds);
                self.of_number(class, bounds, name, args, made)
            }
            Value::Of(inner) if is_std => {
                let inner = (**inner).clone();
                self.of_list(inner, name, at, args)
            }
            _ if name == "clone" && args.is_empty() && is_std => value,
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
                        "map" | "then" | "then_some" if is_std => made = one.of(),
                        "and_then" | "filter_map" if is_std => made = one,
                        // What it gives, not the closure, is given on.
                        _ => self.given(&one, at),
                    }
                }
                made
            }
        }
    }

    /// A method of an integer, with a result of `made`.
    fn of_number(
        &mut self,
        class: usize,
        bounds: Bounds,
        name: &str,
        args: &[Expr],
        made: Option<Shape>,
    ) -> Value {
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
            _ if !whole && !shows_type(name) => {
                self.unsure(&Value::Int(class, bounds));
                for value in &values {
                    self.unsure(value);
                }
                Value::Other
            }
            ("clone" | "to_owned", []) => Value::Int(class, bounds),
            ("max", [(_, by)]) => Value::Int(class, (bounds.0.max(by.0), bounds.1.max(by.1))),
            ("min", [(_, by)]) => Value::Int(class, (bounds.0.min(by.0), bounds.1.min(by.1))),
            ("clamp", [(_, low), (_, high)]) => Value::Int(class, (low.0, high.1.max(low.0))),
            ("to_string" | "to_json", []) => Value::Other,
            ("cmp" | "partial_cmp" | "eq" | "ne", [_]) => Value::Other,
            // A type of `std` that holds no `i64` has the same value from both.
            ("into", []) if made == Some(Shape::Std) => Value::Other,
            ("into", []) if made.is_some() => {
                self.matters(class);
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
                let one = self.expr(one);
                self.unsure(&one);
                match name {
                    "expect" => inner,
                    "chunks" | "windows" => inner.of().of(),
                    _ => inner.of(),
                }
            }
            ("unwrap", []) => inner,
            ("unwrap_or_default", []) => match inner {
                Value::Int(class, (low, high)) => Value::Int(class, (low.min(0), high.max(0))),
                inner => {
                    self.unsure(&inner);
                    Value::Other
                }
            },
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
                let shape = self.shape(one);
                let one = self.expr(one);
                // The list itself has integers, of whichever type.
                self.same(&inner, &one, (None, shape));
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
                let other = self.expr(other);
                let other = self.inner(other);
                Value::Tuple(vec![inner, other]).of()
            }
            ("chain", [other]) => {
                let other = self.expr(other);
                let other = self.inner(other);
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
    use super::{holes, judge_file, BTreeSet, Facts, Hole, Origin, Shape};

    /// `text` after the pass, each `@` before a literal that has no type and each `#`, `~` or
    /// `$` before a name that is the project's, a plain package's or another's, the others being
    /// of `std`; a type between `«` and `»` is of `std`, and between `‹` and `›` of a package. And
    /// the lines that stay unsure.
    fn after(marked: &str) -> (String, Vec<usize>) {
        let mut text = String::new();
        let mut facts = Facts::default();
        let mut open = Vec::new();
        let mut in_name = false;
        for ch in marked.chars() {
            let origin = match ch {
                '@' => {
                    facts.literals.insert(text.len());
                    continue;
                }
                '«' | '‹' => {
                    open.push(text.len());
                    continue;
                }
                '»' | '›' => {
                    let shape = if ch == '»' { Shape::Std } else { Shape::Other };
                    let from = open.pop().expect("an open one");
                    facts.types.insert((from, text.len()), shape);
                    continue;
                }
                '#' => Origin::Own,
                '~' => Origin::Plain,
                '$' => Origin::Other,
                _ => {
                    let part = ch.is_alphanumeric() || ch == '_';
                    if part && !in_name {
                        facts.names.entry(text.len()).or_insert(Origin::Std);
                    }
                    in_name = part;
                    text.push(ch);
                    continue;
                }
            };
            facts.names.insert(text.len(), origin);
        }
        let (writes, unsure) = judge_file(&text, &facts);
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
        let wanted: String = marked
            .chars()
            .filter(|ch| !"@#~$«»‹›".contains(*ch))
            .collect();
        changes(marked, &wanted);
    }

    #[track_caller]
    fn unsure(marked: &str) {
        let (text, unsure) = after(&format!("fn f() {{\n    {marked}\n}}\n"));
        assert!(!unsure.is_empty(), "{text}");
        assert!(!text.contains("i32"), "{text}");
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
        changes(
            "println(\"{1:x} {0}\", -@1, -@2)",
            "println(\"{1:x} {0}\", -1, -2i32)",
        );
        // Each with its own argument, whatever is before it.
        for text in [
            "println(\"{v} {:x}\", -@1)",
            "println(\"{v} {:x?}\", [-@1, @2])",
            "println(\"{x:x}\", x = -@1)",
            "println(\"{:.*} {:x}\", 2, 1.5, -@4)",
            "println(\"{:x>5} {:}<5} {:x}\", v, v, -@4)",
        ] {
            let wanted = text.replacen("-@1", "-1i32", 1).replacen("-@4", "-4i32", 1);
            changes(text, &wanted.replace('@', ""));
        }
    }

    #[test]
    fn the_holes_of_a_template() {
        assert_eq!(
            holes("{{{a:>5}{:{<3x}{:?} {1:#X} {:.*}}}"),
            Some(vec![
                (Hole::Name("a"), false),
                (Hole::Next, true),
                (Hole::Next, false),
                (Hole::At(1), true),
                (Hole::Next, false),
                (Hole::Next, false),
            ])
        );
        assert_eq!(holes("{a"), None);
        assert_eq!(holes("a}"), None);
    }

    #[test]
    fn a_type_of_another_kind_may_show_the_integers() {
        changes("let t: T = ‹@5.into()›", "let t: T = 5i32.into()");
        changes("let b = @5 as Box<dyn Any>", "let b = 5i32 as Box<dyn Any>");
        changes("let ‹b›: &dyn Show = &@5", "let b: &dyn Show = &5i32");
        changes(
            "println(\"{}\", ‹(@0..@5).collect::<Set>()›)",
            "println(\"{}\", (0i32..5).collect::<Set>())",
        );
        changes(
            "let mut n = @1\n    n <<= @31",
            "let mut n = 1i32\n    n <<= 31",
        );
        changes(
            "for (a, b) in (@0..).zip(l) {\n    }",
            "for (a, b) in (0i32..).zip(l) {\n    }",
        );
        changes(
            "for i in @0..=@65536 {\n        g(-(i * @32768))\n    }",
            "for i in 0i32..=65536 {\n        g(-(i * 32768))\n    }",
        );
        changes("let a = -@2147483648 % -@1", "let a = -2147483648i32 % -1");
        for text in [
            "match (-@2, @3) {\n        (x, @3) | (@3, x) => println(\"{:x}\", x),\n        _ => {}\n    }",
            "let a = @5.into()",
            "let a = ‹v› == @5",
            "let a = @5 < ‹v›",
            "let a = v == @5",
            "let a = ‹v› + @5",
            "‹v› += @1",
            "let a = ‹v› << @1",
            "assert_eq(‹v›, @1)",
            "let n = loop {\n        break $make()\n    }\n    let a = n == @5",
            "let a = if b { Some(@1) } else { $make() }",
            "let a = (@512..=@600).contains(&n)",
            "#error(\"{}\", @5)".replace('#', "$").as_str(),
        ] {
            unsure(text);
        }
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
            "let a = «x» << @8\n    let b = «y» >> @3",
            "for _ in @0..@8 {\n        g()\n    }",
            "for i in @0..@600 {\n        println(\"{i} {}\", i + @1)\n    }",
            "let a = json!({\"a\": @1, \"b\": [@2, -@3]})",
            "let a = Value::from(@0)",
            "assert_eq(«a[\"n\"]», @3, \"n is {}\", @4)",
            "let a = if b { vec![@1] } else { vec![] }",
            "let v: Value = «@5.into()»",
            "let n = @3\n    match n {\n        @1 | @2 => g(),\n        _ => return,\n    }",
            "let a = Some(@5) == None",
            "let a = (@0..@1536).map(fn(i) { ((i * @7 % @13) as f32 - 6.0) / 40.0 }).collect()",
            "let rows = [(\"a\", @100), (\"b\", @200)]\n    for (k, n) in rows {\n        \
             println(\"{k} {n}\")\n    }",
            "let n = if a { @1 } else { @2 }\n    match n {\n        @1 => g(),\n        \
             _ => return,\n    }",
            "let a = @0xFFFF_FFFF as u32",
            "let a = (@1 << @20) as u64",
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
            "let a = @3_000_000_000",
        ] {
            unsure(text);
        }
        // An unread part of the file says nothing.
        let (_, unsure) = after("struct S { a: [u8; @4] }\n");
        assert_eq!(unsure, [1]);
    }
}
