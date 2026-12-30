//! Where a difference that much of a project may have can matter: the check of the new files
//! knows the types there. A place is left out only for a reason below; what is not known stays.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_ast::visit::{walk, Visitor};
use shiba_ast::{
    Arm, AssignOp, BinOp, Expr, ExprKind, FnDecl, ImplDecl, Item, ItemKind, Lit, Mutability, Param,
    PatKind, Pattern, Sugar, Type, TypeKind, UnOp,
};
use shiba_diag::ErrorSink;
use shiba_driver::Holds;
use shiba_rsimport::{Concern, Finding, Imported, Kind};
use shiba_span::{SourceMap, Span};

use crate::port::{Checked, Places};
use crate::report::Report;

/// By shiba file, what the check knows of it.
pub type Known = HashMap<PathBuf, Facts>;

type Place = (u32, u32);

/// Whose a function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Own,
    Std,
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// What the types hold, by where an expression or a variable starts and ends.
    types: HashMap<Place, Holds>,
    /// Whose what a name stands for is, by where its last part starts.
    owned: HashMap<u32, Origin>,
    /// Where the functions are named that are given on or called elsewhere.
    given: BTreeSet<u32>,
}

/// What the check behind `report` knows of the files below `dest`.
pub fn facts(dest: &Path, std: Option<&Path>, report: &Report, into: &mut Known) {
    let mut files: HashMap<u32, Option<PathBuf>> = HashMap::new();
    let mut place = |span: Span| {
        let path = || report.sources.path(span.file).strip_prefix(dest).ok();
        (files.entry(span.file.0))
            .or_insert_with(|| path().map(Path::to_path_buf))
            .clone()
    };
    let mut last: Option<(u32, PathBuf)> = None;
    for (span, _, holds) in &report.types {
        if last.as_ref().is_none_or(|(file, _)| *file != span.file.0) {
            last = place(*span).map(|path| (span.file.0, path));
        }
        let Some((_, path)) = &last else {
            continue;
        };
        if !into.contains_key(path) {
            into.insert(path.clone(), Facts::default());
        }
        let types = &mut into.get_mut(path).expect("it is there").types;
        // Programs with other features may have another type there.
        let known = types.entry((span.lo, span.hi)).or_default();
        *known = known.with(*holds);
    }
    for (span, def) in &report.names {
        let Some(path) = place(*span) else {
            continue;
        };
        let whole = report.sources.snippet(*span);
        let from = whole.split("::<").next().unwrap_or(whole);
        let from = from.rfind("::").map_or(0, |at| at + 2) as u32;
        let own = place(*def);
        let is_std = || std.is_some_and(|std| report.sources.path(def.file).starts_with(std));
        let origin = match &own {
            Some(_) => Origin::Own,
            None if is_std() => Origin::Std,
            None => Origin::Other,
        };
        let facts = into.entry(path).or_default();
        let known = facts.owned.entry(span.lo + from).or_insert(origin);
        if *known != origin {
            *known = Origin::Other;
        }
        let rest = report.sources.text(span.file)[span.hi as usize..].trim_start();
        let is_call = rest.starts_with('(') || rest.starts_with("::<");
        if let (Some(own), false) = (own, is_call || span == def) {
            into.entry(own).or_default().given.insert(def.lo);
        }
    }
}

/// Put the places that the check finds in place of those the importer guessed.
pub fn narrow(dest: &Path, imported: &mut Imported, checked: &[Checked]) {
    let mut all: HashMap<&PathBuf, Vec<&Facts>> = HashMap::new();
    for (path, facts) in checked.iter().flat_map(|checked| &checked.notes) {
        all.entry(path).or_default().push(facts);
    }
    // Where the importer's are.
    let places = Places::new(dest, imported);
    let lines: Vec<Option<(PathBuf, Option<usize>)>> = (imported.findings.iter())
        .map(|one| {
            places
                .line(one)
                .map(|(source, line)| (source.out.clone(), line))
        })
        .collect();
    drop(places);
    let mut kept = std::mem::take(&mut imported.findings);
    let mut found: BTreeMap<&PathBuf, Seen> = BTreeMap::new();
    let mut gone: BTreeSet<(Concern, &Path)> = BTreeSet::new();
    let mut made: BTreeSet<(Concern, &PathBuf, usize)> = BTreeSet::new();
    let mut new = Vec::new();
    let texts: BTreeMap<&str, Concern> = shiba_rsimport::concerns();
    for package in &imported.packages {
        let rust: BTreeSet<&Path> = (package.sources.iter())
            .map(|source| source.rust.as_path())
            .collect();
        let asked: BTreeMap<Concern, &str> = (kept.iter())
            .filter(|one| one.line > 0 && rust.contains(one.file.as_path()))
            .filter_map(|one| texts.get_key_value(one.text.as_str()))
            .map(|(text, concern)| (*concern, *text))
            .collect();
        if asked.is_empty() {
            continue;
        }
        let read = |source: &&shiba_rsimport::Source| {
            (all.get(&source.out)).is_some_and(|all| all.iter().any(|one| !one.types.is_empty()))
        };
        for source in package.sources.iter().filter(read) {
            gone.extend(asked.keys().map(|one| (*one, source.rust.as_path())));
            if source.inlined {
                continue;
            }
            let places = found.entry(&source.out).or_insert_with(|| {
                let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
                look(&text, &all[&source.out])
            });
            for (concern, line) in &places.found {
                let Some(text) = asked.get(concern) else {
                    continue;
                };
                if made.insert((*concern, &source.out, *line)) {
                    let mut one = Finding::new(Kind::Check, &source.rust, 0, (*text).to_string());
                    one.at = Some((source.out.clone(), *line));
                    new.push(one);
                }
            }
        }
    }
    let mut lines = lines.into_iter();
    kept.retain(|one| {
        let place = lines.next().flatten();
        let concern = texts.get(one.text.as_str()).filter(|_| one.line > 0);
        if !concern.is_some_and(|concern| gone.contains(&(*concern, one.file.as_path()))) {
            return true;
        }
        // What stands outside functions says nothing by itself.
        let Some((out, line)) = place.filter(|_| one.within.is_some()) else {
            return false;
        };
        (found.get(&out)).is_none_or(|Seen { unread, .. }| {
            line.map_or(!unread.is_empty(), |line| unread.contains(&line))
        })
    });
    kept.extend(new);
    imported.findings = kept;
}

/// What the check says of a file.
struct Seen {
    /// The lines where each may matter.
    found: BTreeSet<(Concern, usize)>,
    /// The lines of which it knows nothing, such as those for another system.
    unread: BTreeSet<usize>,
}

fn look(text: &str, facts: &[&Facts]) -> Seen {
    let mut sources = SourceMap::new();
    let id = sources.add_file("import.shiba", text.to_string());
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, text, &mut sink);
    let file = shiba_parser::parse_file(id, text, &tokens, &mut sink);
    let mut look = Look {
        facts,
        names: HashMap::new(),
        quiet: BTreeSet::new(),
        places: BTreeSet::new(),
        settled: BTreeSet::new(),
        unread: BTreeSet::new(),
        whole: None,
        found: BTreeSet::new(),
        is_const: false,
        is_trait: false,
    };
    // A name in the text of a `format`.
    let mut names = Names(HashMap::new());
    names.walk_file(&file);
    for (name, places) in names.0 {
        let all = places.into_iter().filter_map(|at| look.known(at));
        if let Some(all) = all.reduce(Holds::with) {
            look.names.insert(name, all);
        }
    }
    for item in &file.items {
        look.walk_item(item);
    }
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(at, _)| at as u32 + 1));
    let line = |at: u32| starts.partition_point(|start| *start <= at);
    Seen {
        found: (look.found.into_iter())
            .map(|(concern, at)| (concern, line(at)))
            .collect(),
        unread: (look.unread.into_iter())
            .flat_map(|(from, to)| line(from)..=line(to))
            .collect(),
    }
}

/// By name, where each variable is used.
struct Names(HashMap<String, Vec<Place>>);

impl<'ast> Visitor<'ast> for Names {
    fn walk_expr(&mut self, expr: &'ast Expr) {
        if let ExprKind::Path(path, _) = &expr.kind {
            if let [name] = &path.segments[..] {
                let name = name.name.as_str().to_string();
                self.0.entry(name).or_default().push(place(expr.span));
            }
        }
        walk::expr(self, expr);
    }

    fn walk_pattern(&mut self, pat: &'ast Pattern) {
        if let PatKind::Bind(_, _, name, _) = &pat.kind {
            let name = name.name.as_str().to_string();
            self.0.entry(name).or_default().push(place(pat.span));
        }
        match &pat.kind {
            PatKind::Bind(.., Some(inner)) | PatKind::Ref(_, inner) => self.walk_pattern(inner),
            PatKind::TupleStruct(_, all)
            | PatKind::Tuple(all)
            | PatKind::Slice(all)
            | PatKind::Or(all) => all.iter().for_each(|one| self.walk_pattern(one)),
            PatKind::Struct(_, all, _) => all.iter().for_each(|(_, one)| self.walk_pattern(one)),
            _ => {}
        }
    }
}

fn place(span: Span) -> Place {
    (span.lo, span.hi)
}

struct Look<'a> {
    facts: &'a [&'a Facts],
    names: HashMap<String, Holds>,
    /// Values whose error nobody reads.
    quiet: BTreeSet<Place>,
    /// Ranges that only tell a place.
    places: BTreeSet<Place>,
    /// Functions given to a call that settles what they are called with.
    settled: BTreeSet<Place>,
    /// The places of which nothing is known.
    unread: BTreeSet<Place>,
    /// The outermost JSON value around.
    whole: Option<Span>,
    found: BTreeSet<(Concern, u32)>,
    /// The compiler works it out in both languages.
    is_const: bool,
    /// In the `impl` of a trait.
    is_trait: bool,
}

/// Functions of `std` that ask whether values are equal, but for those of maps.
const EQUAL: [&str; 13] = [
    "contains",
    "dedup",
    "dedup_by_key",
    "ends_with",
    "eq",
    "hash",
    "hash_one",
    "ne",
    "next_if_eq",
    "position",
    "starts_with",
    "strip_prefix",
    "strip_suffix",
];

/// The same of a map: they compare its keys.
const KEYED: [&str; 8] = [
    "contains_key",
    "entry",
    "get",
    "get_mut",
    "insert",
    "remove",
    "remove_entry",
    "replace",
];

/// What makes a JSON value of another.
const CONVERT: [&str; 9] = [
    "collect",
    "extend",
    "from",
    "from_iter",
    "into",
    "to_json",
    "to_value",
    "try_from",
    "try_into",
];

/// What makes an empty value.
const EMPTY: [&str; 4] = ["default", "new", "unwrap_or_default", "with_capacity"];

/// Functions of packages that give on what they are given.
const PASSES: [&str; 23] = [
    "bind",
    "blocking_lock",
    "blocking_read",
    "blocking_write",
    "clone",
    "fallback",
    "into_inner",
    "layer",
    "lock",
    "merge",
    "nest",
    "once",
    "push_bind",
    "query_as",
    "read",
    "route",
    "send",
    "service",
    "spawn",
    "timeout",
    "wait_task",
    "with_state",
    "write",
];

/// Methods and functions that make a route.
const ROUTES: &[&str] = &["nest", "post", "put", "route", "with_state"];
const VERBS: &[&str] = &["any", "delete", "get", "patch", "post", "put"];

/// What goes through a map in its order.
const ITERATES: [&str; 16] = [
    "difference",
    "drain",
    "extend",
    "extract_if",
    "intersection",
    "into_iter",
    "into_keys",
    "into_values",
    "iter",
    "iter_mut",
    "keys",
    "retain",
    "symmetric_difference",
    "union",
    "values",
    "values_mut",
];

/// What puts a key into a JSON object.
const KEYS: [&str; 6] = [
    "append",
    "entry",
    "extend",
    "insert",
    "merge",
    "shift_insert",
];

/// What does nothing that the order of a map shows in, or gives the map on.
const UNORDERED: [&str; 85] = [
    "and_modify",
    "as_deref",
    "as_deref_mut",
    "as_mut",
    "as_ref",
    "borrow",
    "borrow_mut",
    "capacity",
    "clear",
    "clone",
    "cloned",
    "collect",
    "contains",
    "contains_key",
    "default",
    "downgrade",
    "drop",
    "entry",
    "eq",
    "err",
    "expect",
    "fetch",
    "fetch_all",
    "fetch_one",
    "fetch_optional",
    "first",
    "from",
    "from_reader",
    "from_slice",
    "from_str",
    "from_value",
    "get",
    "get_key_value",
    "get_mut",
    "get_or_init",
    "get_or_insert_with",
    "insert",
    "into",
    "is_disjoint",
    "is_empty",
    "is_err",
    "is_none",
    "is_ok",
    "is_some",
    "is_subset",
    "is_superset",
    "last",
    "len",
    "load",
    "lock",
    "lock_ignore_poison",
    "lock_result",
    "ne",
    "new",
    "next",
    "ok",
    "ok_or",
    "ok_or_else",
    "or_default",
    "or_insert",
    "or_insert_with",
    "pop",
    "ptr_eq",
    "push",
    "push_back",
    "read",
    "read_ignore_poison",
    "read_result",
    "remove",
    "remove_entry",
    "replace",
    "reserve",
    "set",
    "strong_count",
    "swap",
    "take",
    "then_some",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "upgrade",
    "wait_task",
    "write",
    "write_ignore_poison",
    "write_result",
];

/// The same with a closure, whose code is looked at by itself.
const CLOSURES: [&str; 14] = [
    "all",
    "and_then",
    "any",
    "filter",
    "filter_map",
    "find",
    "flat_map",
    "for_each",
    "is_some_and",
    "map",
    "map_err",
    "or_else",
    "position",
    "unwrap_or_else",
];

/// What passes over the error it is called on.
const DROPS: [&str; 5] = ["is_err", "is_ok", "ok", "unwrap_or", "unwrap_or_default"];

/// What reads JSON.
const READS: [&str; 6] = [
    "from_reader",
    "from_slice",
    "from_str",
    "from_value",
    "json",
    "parse",
];

/// A call, or a method's.
struct Call<'a> {
    name: &'a str,
    /// The names before it, for a function.
    before: Vec<&'a str>,
    /// What it is called with, `self` first.
    given: Vec<&'a Expr>,
    own: Option<Origin>,
}

impl Look<'_> {
    fn known(&self, at: Place) -> Option<Holds> {
        let all = self.facts.iter().filter_map(|one| one.types.get(&at));
        all.copied().reduce(Holds::with)
    }

    /// Whether what `expr` gives may have one of `any`.
    fn has(&self, expr: &Expr, any: Holds) -> bool {
        match &expr.kind {
            ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_) | Lit::Bool(_) | Lit::Char(_)) => false,
            ExprKind::Ref(_, inner) => self.has(inner, any),
            _ => self.known(place(expr.span)).is_none_or(|all| all.has(any)),
        }
    }

    fn any(&self, given: &[&Expr], any: Holds) -> bool {
        given.iter().any(|one| self.has(one, any))
    }

    /// Whether it is known to have one of `any`.
    fn surely(&self, expr: &Expr, any: Holds) -> bool {
        let all = self.known(place(expr.span));
        all.is_some_and(|all| all.has(any) && !all.has(Holds::UNSURE))
    }

    /// Whether the check knows none of `all`, so that the importer's guess has to do.
    fn is_unread(&mut self, all: &[&Expr]) -> bool {
        let mut all = all
            .iter()
            .filter(|one| !matches!(one.kind, ExprKind::Lit(_)))
            .peekable();
        let is_unread =
            all.peek().is_some() && all.clone().all(|one| self.known(place(one.span)).is_none());
        if is_unread {
            self.unread.extend(all.map(|one| place(one.span)));
        }
        is_unread
    }

    fn say(&mut self, concern: Concern, at: Span) {
        self.found.insert((concern, at.lo));
    }

    fn own(&self, at: u32) -> Option<Origin> {
        let all = self.facts.iter().filter_map(|one| one.owned.get(&at));
        let one = |one, other| if one == other { one } else { Origin::Other };
        all.copied().reduce(one)
    }

    fn call<'e>(&self, expr: &'e Expr) -> Option<Call<'e>> {
        match &expr.kind {
            ExprKind::MethodCall(on, name, _, given) => Some(Call {
                name: name.name.as_str(),
                before: Vec::new(),
                given: std::iter::once(&**on).chain(given).collect(),
                own: self.own(name.span.lo),
            }),
            ExprKind::Call(called, given) => {
                let ExprKind::Path(path, _) = &called.kind else {
                    return Some(Call {
                        name: "",
                        before: Vec::new(),
                        given: given.iter().collect(),
                        own: None,
                    });
                };
                let (last, before) = path.segments.split_last()?;
                Some(Call {
                    name: last.name.as_str(),
                    before: before.iter().map(|one| one.name.as_str()).collect(),
                    given: given.iter().collect(),
                    own: self.own(last.span.lo),
                })
            }
            _ => None,
        }
    }

    /// Whether there is surely no number in the JSON value `expr`, nor one that it is.
    fn has_no_number(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Ref(_, inner) => self.has_no_number(inner),
            ExprKind::Array(all) | ExprKind::Tuple(all) => {
                all.iter().all(|one| self.has_no_number(one))
            }
            ExprKind::MethodCall(on, name, _, _) if name.name.as_str() == "to_json" => {
                self.has_no_number(on)
            }
            ExprKind::Call(..) if is_json(expr) => {
                let given = self.call(expr).map(|call| call.given).unwrap_or_default();
                given.into_iter().all(|one| self.has_no_number(one))
            }
            ExprKind::Path(path, _) if ends(&names(path), &["Value", "Null"]) => true,
            _ => !self.has(expr, Holds::JSON.with(Holds::INT).with(Holds::FLOAT)),
        }
    }

    /// Two values are compared.
    fn compared(&mut self, left: &Expr, right: &Expr, at: Span) {
        if self.is_unread(&[left, right]) {
            return;
        }
        let may = self.has(left, Holds::JSON) || self.has(right, Holds::JSON);
        if may && !self.has_no_number(left) && !self.has_no_number(right) {
            self.say(Concern::Equal, at);
        }
    }

    /// Whether `expr` is a float that may be no finite one, or has one.
    fn is_open(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Lit(_) => false,
            // A value in a `json!`, which is told of by itself.
            ExprKind::MethodCall(_, name, _, _) if name.name.as_str() == "to_json" => false,
            ExprKind::Ref(_, inner) => self.is_open(inner),
            ExprKind::Unary(UnOp::Neg, inner) => self.is_open(inner),
            ExprKind::Cast(inner, _) => self.has(inner, Holds::FLOAT),
            ExprKind::Array(all) | ExprKind::Tuple(all) => all.iter().any(|one| self.is_open(one)),
            _ => self.has(expr, Holds::FLOAT.with(Holds::HIDDEN)),
        }
    }

    /// The largest value of a sum of lengths and small numbers, which is a `usize`.
    fn most(&self, expr: &Expr) -> Option<(u128, bool)> {
        match &expr.kind {
            ExprKind::Lit(Lit::Int { value, .. }) => Some((*value, false)),
            ExprKind::MethodCall(_, name, _, given)
                if given.is_empty()
                    && name.name.as_str() == "len"
                    && self.own(name.span.lo) == Some(Origin::Std)
                    && self.surely(expr, Holds::IS_INT) =>
            {
                Some((i64::MAX as u128, true))
            }
            ExprKind::Binary(op @ (BinOp::Add | BinOp::Mul), left, right) => {
                let (left, right) = (self.most(left)?, self.most(right)?);
                let sum = if *op == BinOp::Add {
                    left.0.checked_add(right.0)
                } else {
                    left.0.checked_mul(right.0)
                };
                Some((sum?, left.1 || right.1))
            }
            _ => None,
        }
    }

    /// A sum of `given`, at `at`.
    fn sum(&mut self, given: &[&Expr], at: Span) {
        if self.is_unread(given) {
            return;
        }
        let is_int = given.iter().all(|one| self.has(one, Holds::IS_INT));
        if is_int && !self.is_const {
            self.say(Concern::Overflow, at);
        }
    }

    /// Whether what `function` is given may come from outside the project: the parameters that
    /// it takes by value and that hold JSON are told of.
    fn params(&mut self, function: &FnDecl) {
        let lo = function.name.span.lo;
        if !self.is_trait && !self.facts.iter().any(|one| one.given.contains(&lo)) {
            return;
        }
        let mut names = Names(HashMap::new());
        if let Some(body) = &function.body {
            names.walk_block(body);
        }
        for param in &function.params {
            let Param::Named(param) = param else {
                continue;
            };
            if names_json(&param.ty) {
                self.say(Concern::Faults, param.span);
            }
            let used = names.0.get(param.name.name.as_str()).into_iter().flatten();
            let holds = |at: &Place| self.known(*at).is_none_or(|all| all.has(Holds::JSON));
            if !matches!(param.ty.kind, TypeKind::Ref(..))
                && !self.is_made(&param.ty)
                && used.into_iter().any(holds)
            {
                self.say(Concern::Order, param.span);
            }
        }
    }

    /// Whether the project itself made what a parameter of `ty` is given: what it put into a
    /// server or a window, or a type that says how it is read from a request.
    fn is_made(&self, ty: &Type) -> bool {
        let TypeKind::Path(path, given) = &ty.kind else {
            return false;
        };
        let last = path.segments.last();
        let is_own = last.is_some_and(|last| self.own(last.span.lo) == Some(Origin::Own));
        matches!(
            names(path).last(),
            Some(&("AppHandle" | "Extension" | "State"))
        ) || is_own && given.is_empty() && !self.is_trait
    }

    fn called(&mut self, expr: &Expr, call: &Call<'_>) {
        if is_json(expr) && sorted(expr, call).is_none()
            || self.is_unread(&[&[expr], &call.given[..]].concat())
        {
            return;
        }
        let at = match &expr.kind {
            ExprKind::MethodCall(_, name, _, _) => name.span,
            _ => expr.span,
        };
        let is_own = call.own == Some(Origin::Own);
        let is_method = matches!(expr.kind, ExprKind::MethodCall(..));
        let (name, given) = (call.name, &call.given[..]);
        // A route has the type of the server's state and holds functions.
        let is_route = call.own == Some(Origin::Other)
            && if is_method { ROUTES } else { VERBS }.contains(&name);
        // `Some(a)`, `Json(a)`: it only holds what it is given.
        let is_maker = name.starts_with(char::is_uppercase);

        // Sums by name.
        let sums = [
            "abs",
            "next_multiple_of",
            "next_power_of_two",
            "pow",
            "product",
            "sum",
        ];
        let ops = [
            "add",
            "add_assign",
            "mul",
            "mul_assign",
            "neg",
            "sub",
            "sub_assign",
        ];
        let is_float = call
            .before
            .last()
            .is_some_and(|ty| *ty == "f32" || *ty == "f64");
        if !is_own && !self.is_const && !is_float {
            let first = given.first();
            if sums.contains(&name) && self.has(expr, Holds::IS_INT)
                || ops.contains(&name) && first.is_some_and(|one| self.has(one, Holds::IS_INT))
            {
                self.say(Concern::Overflow, at);
            }
        }
        if is_own {
            return;
        }

        // Equal values.
        if EQUAL.contains(&name) {
            let hidden = Holds::JSON.with(Holds::HIDDEN);
            let may = given.first().is_none_or(|one| self.has(one, hidden));
            let rest = given.get(1..).unwrap_or_default();
            if may && (rest.is_empty() || !rest.iter().all(|one| self.has_no_number(one))) {
                self.say(Concern::Equal, at);
            }
        }
        let is_equal = matches!(name, "assert_eq" | "assert_ne");
        if let (true, [left, right, ..]) = (is_equal && !is_method, given) {
            self.compared(left, right, at);
        }
        let is_check = !is_equal && name != "assert" && name.contains("assert")
            || name.contains("Json") && call.before.last() == Some(&"Matcher");
        let is_keyed = given.first().is_some_and(|one| {
            self.surely(one, Holds::KEYED) || self.has(one, Holds::KEYED) && KEYED.contains(&name)
        });
        if is_keyed
            || is_check
                && (given[usize::from(is_method)..].iter())
                    .any(|one| self.has(one, Holds::JSON) && !self.has_no_number(one))
        {
            self.say(Concern::Equal, at);
        }

        // Floats that become JSON.
        let result = Holds::JSON;
        let makes =
            CONVERT.contains(&name) && self.has(expr, result) || name.starts_with("serialize");
        let on = given.first().filter(|_| is_method);
        let settles = |any: Holds| {
            on.is_some_and(|on| !self.has(on, any.with(Holds::HIDDEN).with(Holds::UNSURE)))
        };
        let is_path = |one: &&&Expr| matches!(one.kind, ExprKind::Path(..));
        if settles(
            Holds::FLOAT
                .with(Holds::OWN)
                .with(Holds::MAP)
                .with(Holds::JSON),
        ) {
            let functions = given.iter().skip(1).filter(is_path);
            self.settled.extend(functions.map(|one| place(one.span)));
        }
        if makes && sorted(expr, call).is_none() && given.iter().any(|one| self.is_open(one)) {
            self.say(Concern::Float, at);
        }

        // Objects that are made here.
        let mixed = Holds::OWN
            .with(Holds::MAP)
            .with(Holds::HIDDEN)
            .with(Holds::UNSURE);
        if let Some(sorted) = sorted(expr, call) {
            if !sorted {
                self.say(Concern::Order, self.whole.unwrap_or(expr.span));
            }
        } else if CONVERT.contains(&name) {
            if self.has(expr, result) && self.any(given, mixed) {
                self.say(Concern::Order, at);
            }
        } else if !is_maker && !is_route && !EMPTY.contains(&name) && self.has(expr, Holds::NEAR) {
            // What a package gives may be read, though its type is that of what it is given.
            let is_passed = given.iter().any(|one| self.surely(one, Holds::NEAR));
            let passes = if call.own == Some(Origin::Std) {
                is_passed
            } else {
                PASSES.contains(&name)
            };
            if !passes {
                self.say(Concern::Order, at);
            }
        }
        if let (true, Some(on)) = (is_method, given.first()) {
            let is_it = self.has(on, Holds::IS_JSON)
                || self.has(on, Holds::OWN) && self.has(on, Holds::JSON);
            let is_key = KEYS.contains(&name)
                || matches!(on.kind, ExprKind::Index(..))
                    && (name.ends_with("_mut") || name == "take");
            if is_it && is_key {
                self.say(Concern::Order, at);
            }
        }

        // Maps whose order shows.
        let is_format =
            !is_method && ["format", "print", "println", "eprint", "eprintln"].contains(&name);
        if is_format {
            if let Some(ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text))) =
                given.first().map(|one| &one.kind)
            {
                let is_debug = text.contains("?}");
                let named = text.split('{').skip(1).any(|hole| {
                    let (name, rest) = hole.split_once(':').unwrap_or((hole, ""));
                    let is_debug = rest
                        .split('}')
                        .next()
                        .is_some_and(|spec| spec.ends_with('?'));
                    is_debug
                        && name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
                        && (self.names.get(name)).is_none_or(|all| all.has(Holds::MAP))
                });
                if named || is_debug && given[1..].iter().any(|one| self.has(one, Holds::MAP)) {
                    self.say(Concern::Hashed, at);
                }
            } else {
                self.say(Concern::Hashed, at);
            }
        } else if is_method && ITERATES.contains(&name) {
            let is_map = self.has(given[0], Holds::IS_MAP);
            if is_map || self.any(&given[1..], Holds::MAP) {
                self.say(Concern::Hashed, at);
            }
        } else if !is_maker
            && !is_route
            && call.own != Some(Origin::Own)
            && !UNORDERED.contains(&name)
        {
            let is_closure = |one: &&Expr| matches!(one.kind, ExprKind::Closure(..));
            let is_passed = is_method
                && (call.own == Some(Origin::Other) && PASSES.contains(&name)
                    || CLOSURES.contains(&name) && given[1..].iter().all(is_closure));
            if self.any(&given[usize::from(is_passed)..], Holds::MAP) {
                self.say(Concern::Hashed, at);
            }
        }

        // Errors that someone may read.
        let is_new = self.has(expr, Holds::FAULT) && !self.any(given, Holds::FAULT);
        let hides = Holds::OWN.with(Holds::HIDDEN).with(Holds::UNSURE);
        let reads =
            (name == "json" && given.len() == 1 || name == "from_bytes") && self.has(expr, hides);
        if (is_new || reads) && !is_maker && !self.quiet.contains(&place(expr.span)) {
            self.say(Concern::Faults, at);
        }
    }

    /// The error of `value` goes nowhere.
    fn hush(&mut self, value: &Expr) {
        self.quiet.insert(place(value.span));
        // `f().wait_task()` gives that of `f()`.
        if let ExprKind::MethodCall(on, name, _, _) = &value.kind {
            if name.name.as_str() == "wait_task" {
                self.hush(on);
            }
        }
    }
}

fn names(path: &shiba_ast::Path) -> Vec<&'static str> {
    path.segments.iter().map(|one| one.name.as_str()).collect()
}

fn ends(path: &[&str], with: &[&str]) -> bool {
    path.ends_with(with)
}

/// Whether `expr` puts together a JSON value, or a list for one.
fn is_json(expr: &Expr) -> bool {
    let ExprKind::Call(called, _) = &expr.kind else {
        return false;
    };
    let ExprKind::Path(path, _) = &called.kind else {
        return false;
    };
    let names = names(path);
    let kinds = ["Array", "Bool", "Object", "String"];
    kinds.iter().any(|kind| ends(&names, &["Value", kind]))
        || ends(&names, &["json", "Object", "from"])
        || ends(&names, &["json", "Object", "new"])
        || names == ["Vec", "from"]
        || names == ["Vec", "new"]
}

/// Of the object of a `json!`: whether its keys are in order, or there is only one.
fn sorted(expr: &Expr, call: &Call<'_>) -> Option<bool> {
    let ExprKind::Call(called, _) = &expr.kind else {
        return None;
    };
    // The macro's has no text of its own.
    let ExprKind::Path(path, _) = &called.kind else {
        return None;
    };
    if names(path) != ["std", "json", "Object", "from"] {
        return None;
    }
    let ExprKind::Array(pairs) = &call.given.first()?.kind else {
        return None;
    };
    let keys: Option<Vec<&str>> = (pairs.iter())
        .map(|pair| match &pair.kind {
            ExprKind::Tuple(pair) => match &pair.first()?.kind {
                ExprKind::Lit(Lit::Str(key) | Lit::RawStr(key)) => Some(key.as_str()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    Some(keys.is_some_and(|keys| keys.is_sorted()))
}

/// Whether `ty` names an extractor for JSON.
fn names_json(ty: &Type) -> bool {
    struct Named(bool);
    impl<'ast> Visitor<'ast> for Named {
        fn walk_path(&mut self, path: &'ast shiba_ast::Path) {
            self.0 |= names(path).last() == Some(&"Json");
        }
    }
    let mut named = Named(false);
    named.walk_type(ty);
    named.0
}

/// Of an `assert_eq` with a message, what it compares, and the message.
fn asserted<'a>(value: &'a Expr, arms: &'a [Arm]) -> Option<[&'a Expr; 3]> {
    let [arm @ Arm {
        sugar: Sugar::Assert { .. },
        ..
    }] = arms
    else {
        return None;
    };
    let inner = |one: &'a Expr| match &one.kind {
        ExprKind::Ref(_, inner) => &**inner,
        _ => one,
    };
    let ExprKind::Tuple(pair) = &value.kind else {
        return None;
    };
    let ExprKind::Call(_, given) = &arm.body.tail.as_ref()?.kind else {
        return None;
    };
    let ExprKind::Call(_, report) = &inner(given.get(1)?).kind else {
        return None;
    };
    let [left, right] = &pair[..] else {
        return None;
    };
    Some([inner(left), inner(right), report.get(1)?])
}

/// Whether the arms name no error.
fn forgets(arms: &[Arm]) -> bool {
    arms.iter().all(|arm| match &arm.pat.kind {
        PatKind::Wild => true,
        PatKind::TupleStruct(path, inside) => match names(path).last() {
            Some(&"Ok") => true,
            Some(&"Err") => matches!(&inside[..], [one] if matches!(one.kind, PatKind::Wild)),
            _ => false,
        },
        _ => false,
    })
}

impl<'ast> Visitor<'ast> for Look<'_> {
    fn walk_item(&mut self, item: &'ast Item) {
        let before = self.is_const;
        self.is_const = matches!(item.kind, ItemKind::Const(_) | ItemKind::Static(_));
        walk::item(self, item);
        self.is_const = before;
    }

    fn walk_impl(&mut self, decl: &'ast ImplDecl) {
        let before = std::mem::replace(&mut self.is_trait, decl.trait_.is_some());
        for member in &decl.members {
            self.walk_item(member);
        }
        self.is_trait = before;
    }

    fn walk_fn(&mut self, decl: &'ast FnDecl) {
        self.params(decl);
        if let Some(body) = &decl.body {
            self.walk_block(body);
        }
    }

    // `[u8; N + 1]`
    fn walk_type(&mut self, _: &'ast Type) {}

    fn walk_expr(&mut self, expr: &'ast Expr) {
        match &expr.kind {
            ExprKind::Binary(BinOp::Eq | BinOp::Ne, left, right) => {
                self.compared(left, right, expr.span);
            }
            ExprKind::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul, left, right) => {
                let fits =
                    (self.most(expr)).is_some_and(|(most, of)| of && most <= u64::MAX.into());
                let is_literal = |one: &Expr| matches!(one.kind, ExprKind::Lit(_));
                if !(fits || is_literal(left) && is_literal(right)) {
                    self.sum(&[left, right], expr.span);
                }
            }
            ExprKind::Assign(op, left, right) => {
                if matches!(
                    op,
                    AssignOp::AddAssign | AssignOp::SubAssign | AssignOp::MulAssign
                ) {
                    self.sum(&[left, right], expr.span);
                }
                let mut to = &**left;
                while let ExprKind::Field(on, _) | ExprKind::TupleField(on, _) = &to.kind {
                    to = on;
                }
                self.key(to);
            }
            ExprKind::Ref(Mutability::Mut, inner) => self.key(inner),
            ExprKind::Unary(UnOp::Neg, inner) if !matches!(inner.kind, ExprKind::Lit(_)) => {
                self.sum(&[inner], expr.span);
            }
            ExprKind::Range(Some(from), None, _) if !self.places.contains(&place(expr.span)) => {
                self.sum(&[from], expr.span);
            }
            ExprKind::Index(_, at) => {
                self.places.insert(place(at.span));
            }
            ExprKind::For(_, _, all, _) if self.has(all, Holds::IS_MAP) => {
                self.say(Concern::Hashed, all.span);
            }
            ExprKind::Match(value, arms) => {
                if let Some([left, right, said]) = asserted(value, arms) {
                    self.compared(left, right, expr.span);
                    for one in [left, right, said] {
                        self.walk_expr(one);
                    }
                    return;
                }
                if forgets(arms) {
                    self.hush(value);
                }
            }
            ExprKind::Path(path, _) => {
                // `PartialEq::eq`, `Value::from`, given on.
                let all = names(path);
                let is_own = path
                    .segments
                    .last()
                    .is_some_and(|last| self.own(last.span.lo) == Some(Origin::Own));
                if let ([.., of, name], false) = (&all[..], is_own) {
                    if ["eq", "ne", "hash"].contains(name) {
                        self.say(Concern::Equal, expr.span);
                    }
                    let is_settled = self.settled.contains(&place(expr.span));
                    if !is_settled
                        && CONVERT.contains(name)
                        && ["Value", "Into", "From", "json"].contains(of)
                    {
                        self.say(Concern::Float, expr.span);
                        self.say(Concern::Order, expr.span);
                    }
                    let sums = ["abs", "add", "mul", "neg", "pow", "sub"];
                    if sums.contains(name) && *of != "f64" && *of != "f32" {
                        self.say(Concern::Overflow, expr.span);
                    }
                    if READS.contains(name) && *of == "json" {
                        self.say(Concern::Order, expr.span);
                        self.say(Concern::Faults, expr.span);
                    }
                }
            }
            _ => {}
        }
        if let Some(call) = self.call(expr) {
            // `cfg(windows)`
            if call.name == "cfg" && call.before.is_empty() && call.own != Some(Origin::Own) {
                return;
            }
            if DROPS.contains(&call.name) {
                call.given.first().iter().for_each(|on| self.hush(on));
            }
            if let ("map_err" | "unwrap_or_else" | "or_else", [on, by]) =
                (call.name, &call.given[..])
            {
                if matches!(&by.kind, ExprKind::Closure(_, params, ..) if params.iter().all(is_wild))
                {
                    self.hush(on);
                }
            }
            if [
                "copy_within",
                "drain",
                "get",
                "get_mut",
                "range",
                "replace_range",
                "splice",
            ]
            .contains(&call.name)
            {
                self.places
                    .extend(call.given.iter().map(|one| place(one.span)));
            }
            self.called(expr, &call);
            // A function that is called is no value.
            if let ExprKind::Call(called, given) = &expr.kind {
                if !matches!(called.kind, ExprKind::Path(..)) {
                    self.walk_expr(called);
                }
                let before = self.whole;
                if is_json(expr) {
                    self.whole = before.or(Some(expr.span));
                } else {
                    self.whole = None;
                }
                for one in given {
                    self.walk_expr(one);
                }
                self.whole = before;
                return;
            }
        }
        // A closure runs later.
        if matches!(expr.kind, ExprKind::Closure(..)) {
            let before = std::mem::replace(&mut self.is_const, false);
            walk::expr(self, expr);
            self.is_const = before;
            return;
        }
        if let ExprKind::ArrayRepeat(one, _) = &expr.kind {
            self.walk_expr(one);
            return;
        }
        walk::expr(self, expr);
    }
}

fn is_wild(param: &Param) -> bool {
    matches!(param, Param::Named(param) if param.name.name.as_str() == "_")
}

impl Look<'_> {
    /// `to` is written to: a key of a JSON object that is not there is put in.
    fn key(&mut self, to: &Expr) {
        if let ExprKind::Index(on, at) = &to.kind {
            let is_it = self.has(on, Holds::IS_JSON)
                || self.has(on, Holds::OWN) && self.has(on, Holds::JSON);
            let is_number = matches!(at.kind, ExprKind::Lit(Lit::Int { .. }));
            if is_it && !is_number && !self.surely(at, Holds::IS_INT) {
                self.say(Concern::Order, to.span);
            }
        }
    }
}
