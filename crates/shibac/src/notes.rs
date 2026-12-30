//! Where a difference that much of a project may have can matter: the check of the new files
//! knows the types there. A place is left out only if they, or what is written of the called
//! function, prove that it cannot matter; what is not known stays.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use shiba_ast::visit::{walk, Visitor};
use shiba_ast::{
    Arm, AssignOp, BinOp, Block, Expr, ExprKind, FnDecl, ImplDecl, Item, ItemKind, Lit, Mutability,
    Param, PatKind, Pattern, Sugar, Type, TypeKind, UnOp,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Origin {
    Own,
    Std,
    #[default]
    Other,
}

/// What the definition says that a name stands for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Named {
    origin: Origin,
    /// There, not where it is used.
    name: String,
    /// Of a bundled package, which behaves as its crate: of another one, what it is called and
    /// what it is given say nothing of what it gives.
    is_bundled: bool,
    /// Of `std::json`.
    in_json: bool,
    says: Says,
    /// What a `type` stands for.
    alias: Option<String>,
}

impl Named {
    fn is_known(&self) -> bool {
        self.origin != Origin::Other || self.is_bundled
    }
}

/// The words in a function's line, and in that of the `impl` or the trait around it. A generic
/// function can do no more to a value than these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Says(u16);

impl Says {
    /// A static or a constant.
    const HELD: Says = Says(1);
    /// It gives a `Result`.
    const FAILS: Says = Says(2);
    /// It makes a value of another.
    const CONVERTS: Says = Says(4);
    /// It puts items together.
    const COLLECTS: Says = Says(8);
    /// It goes through what it is given.
    const GOES: Says = Says(16);
    /// It writes all that is in it.
    const SHOWS: Says = Says(32);
    const READS: Says = Says(64);
    /// It is lent something to change.
    const CHANGES: Says = Says(128);
    /// It is of a list, a map or a text.
    const LISTED: Says = Says(256);
    const TEXT: Says = Says(512);
    const PARSES: Says = Says(1024);
    /// It calls what it is given; `Box::new` and `push` only keep it.
    const CALLS: Says = Says(2048);
    /// It names a type that may be the one for JSON.
    const VALUES: Says = Says(4096);

    fn with(self, more: Says) -> Says {
        Says(self.0 | more.0)
    }

    fn has(self, any: Says) -> bool {
        self.0 & any.0 != 0
    }

    fn of(text: &str) -> Says {
        let words = text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
        let all = words.fold(0, |all, word| {
            all | match word {
                "From" | "Into" | "IntoValue" | "TryFrom" | "TryInto" => Says::CONVERTS.0,
                "Serialize" => Says::CONVERTS.0 | Says::SHOWS.0,
                "Extend" | "FromIterator" => Says::COLLECTS.0,
                "IntoIterator" => Says::GOES.0,
                "const" | "static" => Says::HELD.0,
                "Result" => Says::FAILS.0,
                "Debug" => Says::SHOWS.0,
                "Deserialize" | "DeserializeOwned" => Says::READS.0,
                "FromStr" => Says::PARSES.0,
                "JsonValue" | "Object" | "Value" => Says::VALUES.0,
                "Fn" | "FnMut" | "FnOnce" | "Pattern" => Says::CALLS.0,
                "BTreeMap" | "BTreeSet" | "Map" | "Set" | "Vec" | "VecDeque" => Says::LISTED.0,
                "String" | "str" => Says::TEXT.0,
                _ => 0,
            }
        });
        let is_slice = text.contains(" [T] ") || text.contains("&[T]");
        let changes = text.contains("&mut ") || text.contains("&'a mut ");
        Says(
            all | if is_slice { Says::LISTED.0 } else { 0 }
                | if changes { Says::CHANGES.0 } else { 0 },
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// What the types hold, by where an expression or a variable starts and ends.
    types: HashMap<Place, Holds>,
    /// What a name stands for, by where its last part starts.
    named: HashMap<u32, Arc<Named>>,
    /// Where the functions are named that are given on, but to `std`, which calls them with what
    /// the project gave it.
    given: BTreeSet<u32>,
}

/// What the check behind `report` knows of the files below `dest`.
pub fn facts(
    dest: &Path,
    std: Option<&Path>,
    bundled: &[PathBuf],
    report: &Report,
    into: &mut Known,
) {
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
    let mut known: HashMap<Span, Arc<Named>> = HashMap::new();
    let mut given = Vec::new();
    for (span, def) in &report.names {
        let Some(path) = place(*span) else {
            continue;
        };
        let whole = report.sources.snippet(*span);
        let from = whole.split("::<").next().unwrap_or(whole);
        let from = from.rfind("::").map_or(0, |at| at + 2) as u32;
        let own = place(*def);
        let named = known.entry(*def).or_insert_with(|| {
            let is_std = || std.is_some_and(|std| report.sources.path(def.file).starts_with(std));
            let origin = match &own {
                Some(_) => Origin::Own,
                None if is_std() => Origin::Std,
                None => Origin::Other,
            };
            let path = report.sources.path(def.file);
            Arc::new(Named {
                is_bundled: origin == Origin::Other
                    && bundled.iter().any(|dir| path.starts_with(dir)),
                ..defined(report, *def, origin)
            })
        });
        // Of a value in a `json!`, where it is not written.
        if named.name == "to_json" && !whole.ends_with("to_json") {
            continue;
        }
        let facts = into.entry(path.clone()).or_default();
        let last = facts.named.entry(span.lo + from);
        let last = last.or_insert_with(|| named.clone());
        if last != named {
            // Another one with other features.
            *last = Arc::default();
        }
        let rest = report.sources.text(span.file)[span.hi as usize..].trim_start();
        let is_call = rest.starts_with('(') || rest.starts_with("::<");
        if let (Some(own), false) = (own, is_call || span == def) {
            given.push((path, *span, own, def.lo));
        }
    }
    for (path, span, own, at) in given {
        let to = taker(report.sources.text(span.file), span.lo as usize);
        let to = to.and_then(|to| into.get(&path)?.named.get(&(to as u32)));
        if to.is_none_or(|to| to.origin != Origin::Std || !to.says.has(Says::CALLS)) {
            into.entry(own).or_default().given.insert(at);
        }
    }
}

/// Where the name starts of the function that is given what is at `at`, if that is sure.
fn taker(text: &str, at: usize) -> Option<usize> {
    let mut depth = 0;
    let before = text.get(..at)?;
    for (from, ch) in before.char_indices().rev().take(400) {
        match ch {
            '"' | '\'' | '/' | '{' | '}' | ';' => return None,
            ')' | ']' => depth += 1,
            '(' if depth == 0 => {
                let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
                let start = before[..from].trim_end_matches(is_word).len();
                return (start < from).then_some(start);
            }
            '[' if depth == 0 => return None,
            '(' | '[' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// What is written where `def` names something.
fn defined(report: &Report, def: Span, origin: Origin) -> Named {
    let text = report.sources.text(def.file);
    let (lo, hi) = (def.lo as usize, def.hi as usize);
    let start = text[..lo].rfind('\n').map_or(0, |at| at + 1);
    let line = &text[start..];
    // To the body, or to the end of a line that has none.
    let head = |text: &str| {
        let mut depth = 0;
        let end = text.char_indices().find(|(at, ch)| {
            match ch {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                '{' => return true,
                '\n' => return depth == 0 && !text[..*at].ends_with([',', '<']),
                _ => {}
            }
            false
        });
        text[..end.map_or(text.len(), |(at, _)| at)].to_string()
    };
    let mut says = head(line);
    if line.starts_with(' ') {
        let opens = |line: &str| {
            let line = line.strip_prefix("pub(package) ").unwrap_or(line);
            let line = line.strip_prefix("pub ").unwrap_or(line);
            line.starts_with("impl") || line.starts_with("trait ")
        };
        let mut end = start;
        while end > 0 {
            let from = text[..end - 1].rfind('\n').map_or(0, |at| at + 1);
            if opens(&text[from..end]) {
                says.push(' ');
                says.push_str(&head(&text[from..]));
                break;
            }
            end = from;
        }
    }
    let path = report.sources.path(def.file);
    let is_in =
        |name: &str| origin == Origin::Std && path.file_stem().is_some_and(|one| one == name);
    let first = line.trim_start().trim_start_matches("pub ");
    let alias = first.starts_with("type ") && origin != Origin::Std;
    Named {
        origin,
        is_bundled: false,
        name: text[lo..hi].to_string(),
        in_json: is_in("json"),
        says: Says::of(&says),
        alias: alias.then(|| line.lines().next().unwrap_or_default().to_string()),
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
    let ready = extractors(dest, imported);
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
                look(&text, &all[&source.out], &ready)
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
        // Where it is in the new files is not known.
        let Some((out, line)) = place else {
            return true;
        };
        (found.get(&out)).is_none_or(|Seen { unread, .. }| {
            line.map_or(!unread.is_empty(), |line| unread.contains(&line))
        })
    });
    kept.extend(new);
    imported.findings = kept;
}

/// The types of the project that say themselves how they are read from a request.
fn extractors(dest: &Path, imported: &Imported) -> BTreeSet<String> {
    let mut read = BTreeSet::new();
    let mut made: BTreeMap<String, usize> = BTreeMap::new();
    let sources = imported.packages.iter().flat_map(|one| &one.sources);
    let files: BTreeSet<&PathBuf> = sources.map(|source| &source.out).collect();
    for file in files {
        let text = std::fs::read_to_string(dest.join(file)).unwrap_or_default();
        for line in text.lines().map(str::trim_start) {
            let name = |text: &str| {
                let word = |ch: char| !(ch.is_alphanumeric() || ch == '_');
                text.split(word).next().unwrap_or_default().to_string()
            };
            if line.starts_with("impl") {
                if let Some((of, ty)) = line.split_once(" for ") {
                    if of.contains("FromRequest") || of.contains("CommandArg") {
                        read.insert(name(ty));
                    }
                }
            }
            for word in ["struct ", "enum ", "type "] {
                if let Some((_, rest)) = line.split_once(word) {
                    *made.entry(name(rest)).or_default() += 1;
                }
            }
        }
    }
    // Two of one name could be told apart by their places only.
    read.retain(|name| made.get(name) == Some(&1));
    read
}

/// What the check says of a file.
struct Seen {
    /// The lines where each may matter.
    found: BTreeSet<(Concern, usize)>,
    /// The lines of which it knows nothing, such as those for another system.
    unread: BTreeSet<usize>,
}

fn look(text: &str, facts: &[&Facts], ready: &BTreeSet<String>) -> Seen {
    let mut sources = SourceMap::new();
    let id = sources.add_file("import.shiba", text.to_string());
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, text, &mut sink);
    let file = shiba_parser::parse_file(id, text, &tokens, &mut sink);
    let mut look = Look {
        facts,
        ready,
        names: HashMap::new(),
        quiet: BTreeSet::new(),
        places: BTreeSet::new(),
        settled: BTreeSet::new(),
        seen: BTreeSet::new(),
        unread: BTreeSet::new(),
        whole: None,
        found: BTreeSet::new(),
        is_const: false,
        called_by: Origin::Own,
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
    /// Types that say themselves how they are read from a request.
    ready: &'a BTreeSet<String>,
    names: HashMap<String, Holds>,
    /// Values whose error nobody reads.
    quiet: BTreeSet<Place>,
    /// Ranges that only tell a place.
    places: BTreeSet<Place>,
    /// Functions given to a call that settles what they are called with.
    settled: BTreeSet<Place>,
    /// Closures given to `std`, which calls them with what the project gave it.
    seen: BTreeSet<Place>,
    /// The places of which nothing is known.
    unread: BTreeSet<Place>,
    /// The outermost JSON value around.
    whole: Option<Span>,
    found: BTreeSet<(Concern, u32)>,
    /// The compiler works it out in both languages.
    is_const: bool,
    /// Who calls the functions of the `impl` around: whose trait it is of.
    called_by: Origin,
}

/// Functions of `std::json` that make no object and put no key into one, but in the closure or
/// the value they are given.
const LOOKS: [&str; 37] = [
    "and_modify",
    "as_array",
    "as_array_mut",
    "as_number",
    "as_object",
    "as_object_mut",
    "at",
    "clear",
    "clone",
    "default",
    "element",
    "eq",
    "from_f32",
    "from_f64",
    "from_i64",
    "from_u64",
    "get",
    "get_array",
    "get_mut",
    "get_object",
    "into_iter",
    "iter",
    "iter_mut",
    "keys",
    "member",
    "member_opt",
    "new",
    "next",
    "or_insert",
    "or_insert_with",
    "pointer",
    "pointer_mut",
    "remove",
    "retain",
    "take",
    "values",
    "values_mut",
];

/// What makes a JSON value of another, where the check does not say what a name stands for.
const CONVERT: [&str; 6] = [
    "from", "into", "to_json", "to_value", "try_from", "try_into",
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

/// The sums of `std` that panic if they do not fit, and those of the operators.
const SUMS: [&str; 6] = [
    "abs",
    "next_multiple_of",
    "next_power_of_two",
    "pow",
    "product",
    "sum",
];
const OPERATORS: [&str; 7] = [
    "add",
    "add_assign",
    "mul",
    "mul_assign",
    "neg",
    "sub",
    "sub_assign",
];

/// Methods and functions that make a route, or keep what the project gives for its functions.
const ROUTES: &[&str] = &[
    "manage",
    "nest",
    "post",
    "put",
    "route",
    "state",
    "try_state",
    "with_state",
];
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

/// What does nothing that the order of a map shows in, or gives the map on.
const UNORDERED: [&str; 79] = [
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
    "get",
    "get_key_value",
    "get_mut",
    "get_or_init",
    "get_or_insert_with",
    "insert",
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
const CLOSURES: [&str; 13] = [
    "all",
    "and_then",
    "any",
    "filter",
    "filter_map",
    "find",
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
    /// What it is called with, `self` first.
    given: Vec<&'a Expr>,
    /// What it calls, where that is known.
    to: Option<Arc<Named>>,
}

impl Call<'_> {
    fn is_of(&self, origin: Origin) -> bool {
        self.to.as_ref().is_some_and(|to| to.origin == origin)
    }

    /// Whether what it calls says one of `any`, or is not known.
    fn may(&self, any: Says) -> bool {
        self.to.as_ref().is_none_or(|to| to.says.has(any))
    }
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

    fn named(&self, at: u32) -> Option<Arc<Named>> {
        let all = self.facts.iter().filter_map(|one| one.named.get(&at));
        let one = |one: Arc<Named>, other| if one == other { one } else { Arc::default() };
        all.cloned().reduce(one).filter(|one| !one.name.is_empty())
    }

    fn call<'e>(&self, expr: &'e Expr) -> Option<Call<'e>> {
        // `use a::b as c`
        let real = |to: &Option<Arc<Named>>, name: &'static str| {
            let to = to.as_ref().filter(|to| to.name != name);
            to.map_or(name, |to| shiba_ast::Symbol::intern(&to.name).as_str())
        };
        match &expr.kind {
            ExprKind::MethodCall(on, name, _, given) => {
                let mut to = self.named(name.span.lo);
                // In a `json!` it is not written.
                if name.name.as_str() == "to_json"
                    && to.as_ref().is_none_or(|to| to.name != "to_json")
                {
                    to = Some(Arc::new(Named {
                        origin: Origin::Std,
                        name: "to_json".to_string(),
                        in_json: true,
                        says: Says::CONVERTS.with(Says::SHOWS),
                        ..Named::default()
                    }));
                }
                Some(Call {
                    name: real(&to, name.name.as_str()),
                    given: std::iter::once(&**on).chain(given).collect(),
                    to,
                })
            }
            ExprKind::Call(called, given) => {
                let ExprKind::Path(path, _) = &called.kind else {
                    return Some(Call {
                        name: "",
                        given: given.iter().collect(),
                        to: None,
                    });
                };
                let last = path.segments.last()?;
                let to = self.named(last.span.lo);
                Some(Call {
                    name: real(&to, last.name.as_str()),
                    given: given.iter().collect(),
                    to,
                })
            }
            _ => None,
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
            // `u128::MAX as f32` is none.
            ExprKind::Cast(inner, to) if is_f64(to) => self.has(inner, Holds::FLOAT),
            ExprKind::Array(all) | ExprKind::Tuple(all) => all.iter().any(|one| self.is_open(one)),
            _ => self.has(expr, Holds::FLOAT.with(Holds::HIDDEN)),
        }
    }

    /// The largest value of a sum of lengths and small numbers, which is a `usize`.
    fn most(&self, expr: &Expr) -> Option<(u128, bool)> {
        match &expr.kind {
            ExprKind::Lit(Lit::Int { value, .. }) => Some((*value, false)),
            // `(0..n).len()` may be any, and so may that of a list of what takes no room.
            ExprKind::MethodCall(on, name, _, given)
                if given.is_empty()
                    && name.name.as_str() == "len"
                    && self.surely(expr, Holds::IS_INT)
                    && self.named(name.span.lo).is_some_and(|to| {
                        to.origin == Origin::Std
                            && (to.says.has(Says::TEXT)
                                || to.says.has(Says::LISTED) && !self.has(on, Holds::VOID))
                    }) =>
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

    /// The parameters of a function that a package may call with a value it read: those that hold
    /// JSON are told of.
    fn params(&mut self, params: &[Param], body: &Block) {
        let mut names = Names(HashMap::new());
        names.walk_block(body);
        for param in params {
            let Param::Named(param) = param else {
                continue;
            };
            if self.names_json(&param.ty) {
                self.say(Concern::Faults, param.span);
            }
            let used = names.0.get(param.name.name.as_str()).into_iter().flatten();
            let holds = |at: &Place| self.known(*at).is_none_or(|all| all.has(Holds::JSON));
            let near = |at: &Place| self.known(*at).is_none_or(|all| all.has(Holds::NEAR));
            let is_near = used.clone().any(near);
            if !self.is_made(&param.ty) && used.clone().any(holds) {
                self.say(Concern::Order, param.span);
                if is_near && !self.is_json_reader(&param.ty) {
                    self.say(Concern::Float, param.span);
                }
            }
        }
    }

    /// Whether the project itself made what a parameter of `ty` is given: what it put into a
    /// server or a window, or a type that says how it is read from a request.
    fn is_made(&self, ty: &Type) -> bool {
        let TypeKind::Path(path, _) = &ty.kind else {
            return false;
        };
        let named = path
            .segments
            .last()
            .and_then(|last| self.named(last.span.lo));
        named.is_some_and(|named| match named.origin {
            Origin::Own => named.alias.is_none() && self.ready.contains(&named.name),
            Origin::Other => {
                named.is_bundled
                    && named.alias.is_none()
                    && ["AppHandle", "Extension", "State"].contains(&&*named.name)
            }
            Origin::Std => false,
        })
    }

    /// Whether `ty` is an extractor whose text has no NaN: a query has texts only.
    fn is_json_reader(&self, ty: &Type) -> bool {
        let TypeKind::Path(path, _) = &ty.kind else {
            return false;
        };
        let named = path
            .segments
            .last()
            .and_then(|last| self.named(last.span.lo));
        named.is_some_and(|named| {
            named.is_bundled
                && named.alias.is_none()
                && ["Form", "Json", "Path", "Query"].contains(&&*named.name)
        })
    }

    /// Whether `ty` may be an extractor for JSON.
    fn names_json(&self, ty: &Type) -> bool {
        struct Paths(Vec<(&'static str, u32)>);
        impl<'ast> Visitor<'ast> for Paths {
            fn walk_path(&mut self, path: &'ast shiba_ast::Path) {
                let last = path.segments.last();
                self.0
                    .extend(last.map(|last| (last.name.as_str(), last.span.lo)));
            }
        }
        let mut paths = Paths(Vec::new());
        paths.walk_type(ty);
        paths.0.iter().any(|(name, at)| match self.named(*at) {
            Some(named) => match &named.alias {
                Some(alias) => {
                    alias.contains("Json")
                        || !alias.contains("Path<") && {
                            let (_, of) = alias.split_once('=').unwrap_or_default();
                            // Another alias may be behind it.
                            of.trim().starts_with(|ch: char| ch.is_uppercase())
                                && !["Arc<", "Box<", "HashMap<", "Option<", "State<", "Vec<"]
                                    .iter()
                                    .any(|known| of.trim().starts_with(known))
                        }
                }
                None => named.name.contains("Json"),
            },
            None => name.contains("Json"),
        })
    }

    /// Whether `call` puts items into a JSON object, or into what may be one.
    fn collects(&self, expr: &Expr, call: &Call<'_>) -> bool {
        self.has(expr, Holds::IS_JSON)
            || call.name.starts_with("extend")
                && (call.given.first()).is_some_and(|one| self.has(one, Holds::IS_JSON))
    }

    /// Whether `call` may make a JSON object, or put a key into one.
    fn makes(&self, expr: &Expr, call: &Call<'_>, is_method: bool) -> bool {
        let (name, given) = (call.name, &call.given[..]);
        let gives = self.has(expr, Holds::NEAR);
        let is_empty = EMPTY.contains(&name) && (given.is_empty() || name == "with_capacity");
        if is_empty || name.starts_with(char::is_uppercase) {
            return false;
        }
        let Some(to) = &call.to else {
            return gives;
        };
        let changes = |one: &&Expr| {
            matches!(one.kind, ExprKind::Ref(Mutability::Mut, _)) && self.has(one, Holds::NEAR)
        };
        match to.origin {
            Origin::Own => false,
            Origin::Std if to.in_json && LOOKS.contains(&name) => false,
            // Before what is asked of a key, as in `entry<K: Into<String>>`.
            Origin::Std
                if to.in_json && to.says.has(Says::CHANGES) && self.any(given, Holds::JSON) =>
            {
                true
            }
            Origin::Std if to.says.has(Says::COLLECTS) => self.collects(expr, call),
            Origin::Std if to.says.has(Says::READS.with(Says::PARSES)) => gives,
            Origin::Std if to.says.has(Says::CONVERTS) => gives && self.any(given, Holds::OBJECT),
            Origin::Std if to.in_json => gives,
            // It gives what it is given, or what a closure here makes.
            Origin::Std => {
                gives
                    && !self.any(given, Holds::NEAR)
                    && !given
                        .iter()
                        .any(|one| matches!(one.kind, ExprKind::Closure(..)))
            }
            Origin::Other => {
                let is_passed = name == "query_as"
                    || PASSES.contains(&name)
                        && given.iter().any(|one| {
                            matches!(one.kind, ExprKind::Closure(..)) || self.has(one, Holds::NEAR)
                        });
                let is_route = if is_method { ROUTES } else { VERBS }.contains(&name);
                gives && !is_passed && !is_route
                    || given.iter().any(changes)
                    || is_method && to.says.has(Says::CHANGES) && self.has(given[0], Holds::IS_JSON)
            }
        }
    }

    /// Whether `call` may read a JSON value of a text that can hold a NaN, as TOML and YAML can.
    fn reads(&self, expr: &Expr, call: &Call<'_>, is_method: bool) -> bool {
        let name = call.name;
        let Some(to) = &call.to else {
            return false;
        };
        if to.origin == Origin::Own || to.in_json || !self.has(expr, Holds::NEAR) {
            return false;
        }
        if to.says.has(Says::READS) {
            return !is_json_text(name);
        }
        let known = [
            &PASSES[..],
            &EMPTY[..],
            if is_method { ROUTES } else { VERBS },
        ];
        to.origin == Origin::Other
            && !is_json_text(name)
            && !name.starts_with(char::is_uppercase)
            && !known.iter().any(|all| all.contains(&name))
            && !self.any(&call.given, Holds::NEAR)
    }

    /// Whether a float that is given to `call` may become JSON.
    fn writes(&self, expr: &Expr, call: &Call<'_>, is_method: bool) -> bool {
        let name = call.name;
        if call.is_of(Origin::Own) {
            return false;
        }
        if self.reads(expr, call, is_method) {
            return true;
        }
        if !call.given.iter().any(|one| self.is_open(one)) {
            return false;
        }
        if name.starts_with("serialize") {
            return true;
        }
        if !self.has(expr, Holds::JSON) || name.starts_with(char::is_uppercase) {
            return false;
        }
        let Some(to) = &call.to else {
            return true;
        };
        match to.origin {
            Origin::Std if to.says.has(Says::COLLECTS) => self.collects(expr, call),
            Origin::Std if to.in_json => !LOOKS.contains(&name) || name.starts_with("from_f"),
            Origin::Std => to.says.has(Says::CONVERTS),
            _ => {
                // What a package's own type hides was given to it.
                let known = [&PASSES[..], ROUTES, VERBS];
                let (on, args) = call.given.split_at(usize::from(is_method));
                let is_quiet = is_json_text(name) || known.iter().any(|all| all.contains(&name));
                !(to.is_known() && is_quiet)
                    && (self.any(on, Holds::FLOAT) || args.iter().any(|one| self.is_open(one)))
            }
        }
    }

    /// Whether the check knows that `expr` has one of `any`, or may have.
    fn sees(&self, expr: &Expr, any: Holds) -> bool {
        match &expr.kind {
            ExprKind::Ref(_, inner) => self.sees(inner, any),
            _ => self.known(place(expr.span)).is_some_and(|all| all.has(any)),
        }
    }

    /// Whether `expr` is JSON that comes out of `from`, a value of a package that is not bundled.
    fn comes_out(&self, expr: &Expr, from: &[&Expr]) -> bool {
        self.sees(expr, Holds::NEAR)
            && !self.sees(expr, Holds::FAR)
            && from.iter().any(|one| self.sees(one, Holds::FAR))
    }

    /// Whether a package that is not bundled may give or change JSON in `call`: its own function,
    /// or one of `std` that calls what it wrote for a type.
    fn leaves(&self, expr: &Expr, call: &Call<'_>, is_method: bool) -> bool {
        let given = &call.given[..];
        if call.name.starts_with(char::is_uppercase) {
            return false;
        }
        if call.to.as_ref().is_none_or(|to| to.is_known()) {
            let is_far = |one: &&Expr| {
                self.sees(one, Holds::FAR)
                    || matches!(one.kind, ExprKind::Closure(..) | ExprKind::Path(..))
                        && self.sees(one, Holds::HIDDEN)
            };
            // `lazy.get("a")`, whose type only refers to JSON.
            let is_lent = is_method
                && call.to.as_ref().is_some_and(|to| to.in_json)
                && self.sees(given[0], Holds::FAR);
            return is_lent
                || self.comes_out(expr, given)
                || self.sees(expr, Holds::FAR) && !given.iter().any(is_far);
        }
        let (on, args) = given.split_at(usize::from(is_method));
        self.has(expr, Holds::NEAR.with(Holds::HIDDEN))
            || self.any(args, Holds::NEAR.with(Holds::DYN))
            || on.iter().any(|on| {
                self.has(on, Holds::NEAR) && (call.may(Says::CHANGES) || !self.has(on, Holds::OWN))
            })
    }

    /// The same where no call is written.
    fn leaves_unnamed(&self, expr: &Expr) -> bool {
        let may = Holds::NEAR.with(Holds::HIDDEN);
        match &expr.kind {
            ExprKind::Path(path, _) => {
                let to = path
                    .segments
                    .last()
                    .and_then(|last| self.named(last.span.lo));
                to.is_some_and(|to| !to.is_known() && to.says.has(Says::HELD))
                    && self.has(expr, may)
            }
            ExprKind::Binary(_, left, right) => {
                self.sees(expr, may) && [left, right].iter().any(|one| self.sees(one, Holds::FAR))
            }
            ExprKind::Assign(op, left, right) => {
                *op != AssignOp::Assign
                    && self.sees(left, may)
                    && [left, right].iter().any(|one| self.sees(one, Holds::FAR))
            }
            ExprKind::Unary(_, on) => self.sees(expr, may) && self.sees(on, Holds::FAR),
            ExprKind::Deref(on)
            | ExprKind::Index(on, _)
            | ExprKind::Field(on, _)
            | ExprKind::TupleField(on, _) => self.comes_out(expr, &[on]),
            ExprKind::Try(_) => self.sees(expr, Holds::CAST),
            ExprKind::For(_, _, all, _) => self.sees(all, Holds::FAR),
            _ => false,
        }
    }

    /// Whether `call` may go through a `HashMap` that it is given.
    fn goes(&self, expr: &Expr, call: &Call<'_>, is_method: bool) -> bool {
        let (name, given) = (call.name, &call.given[..]);
        if call.is_of(Origin::Own) {
            return false;
        }
        let (on, args) = given.split_at(usize::from(is_method));
        // What a text shows that is written in place.
        for text in args {
            let ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) = &text.kind else {
                continue;
            };
            let named = text.split('{').skip(1).any(|hole| {
                let (name, rest) = hole.split_once(':').unwrap_or((hole, ""));
                let is_debug = (rest.split('}').next()).is_some_and(|spec| spec.ends_with('?'));
                is_debug
                    && name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
                    && (self.names.get(name)).is_none_or(|all| all.has(Holds::MAP))
            });
            let shown = Holds::MAP.with(Holds::DYN);
            if named || text.contains("?}") && self.any(args, shown) {
                return true;
            }
        }
        if !is_method && ["format", "print", "println", "eprint", "eprintln"].contains(&name) {
            return !matches!(
                given.first().map(|one| &one.kind),
                Some(ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_))) | None
            );
        }
        let is_closure = |one: &Expr| matches!(one.kind, ExprKind::Closure(..));
        let is_quiet = UNORDERED.contains(&name)
            || CLOSURES.contains(&name) && args.iter().all(|one| is_closure(one));
        let is_maker = name.starts_with(char::is_uppercase);
        let Some(to) = &call.to else {
            return !is_maker && (self.any(given, Holds::MAP) || self.has(expr, Holds::WALKS));
        };
        if to.origin == Origin::Other {
            if !to.is_known() {
                return self.any(given, Holds::MAP);
            }
            let is_route = if is_method { ROUTES } else { VERBS }.contains(&name);
            return !is_route
                && (self.any(args, Holds::MAP)
                    || !is_quiet && !PASSES.contains(&name) && self.any(on, Holds::MAP));
        }
        if is_maker {
            return false;
        }
        // `text.into()`: a text or a number holds nothing of a map, whatever it is made of.
        let mixed = (Holds::OWN.with(Holds::HIDDEN).with(Holds::UNSURE))
            .with(Holds::MAP)
            .with(Holds::OBJECT)
            .with(Holds::JSON);
        if matches!(name, "into" | "try_into") && !self.has(expr, mixed) {
            return false;
        }
        let starts = self.surely(expr, Holds::WALKS) && !self.any(given, Holds::WALKS);
        starts
            || !is_quiet && self.any(on, Holds::IS_MAP)
            || to.says.has(Says::GOES) && self.any(args, Holds::IS_MAP)
            || !is_quiet && to.says.has(Says::SHOWS) && self.any(given, Holds::MAP.with(Holds::DYN))
    }

    /// Whether the text of a JSON error may come from `call`.
    fn fails(&self, expr: &Expr, call: &Call<'_>) -> bool {
        let is_maker = call.name.starts_with(char::is_uppercase);
        if is_maker || self.quiet.contains(&place(expr.span)) {
            return false;
        }
        let is_new = self.has(expr, Holds::FAULT) && !self.any(&call.given, Holds::FAULT);
        // An error of a package may have the text of one.
        let may = Holds::OWN.with(Holds::HIDDEN).with(Holds::UNSURE);
        // `request.json(&value)` writes.
        let is_reader = call.name == "from_bytes" || call.name == "json" && call.given.len() == 1;
        let is_read = match &call.to {
            // Its text may be in one of any type.
            Some(to) if !to.is_known() && to.says.has(Says::FAILS) => return true,
            Some(to) if to.origin == Origin::Other => to.says.has(Says::READS) || is_reader,
            Some(_) => false,
            None => is_reader,
        };
        is_new || is_read && self.has(expr, may)
    }

    fn called(&mut self, expr: &Expr, call: &Call<'_>) {
        if self.is_unread(&[&[expr], &call.given[..]].concat()) {
            return;
        }
        if let Some(sorted) = sorted(expr, call) {
            if !sorted {
                self.say(Concern::Order, self.whole.unwrap_or(expr.span));
            }
            return;
        }
        if is_json(expr) {
            return;
        }
        let at = match &expr.kind {
            ExprKind::MethodCall(_, name, _, _) => name.span,
            _ => expr.span,
        };
        let is_method = matches!(expr.kind, ExprKind::MethodCall(..));
        let (name, given) = (call.name, &call.given[..]);
        if call.is_of(Origin::Std) && call.may(Says::CALLS) {
            let closures = given
                .iter()
                .filter(|one| matches!(one.kind, ExprKind::Closure(..)));
            self.seen.extend(closures.map(|one| place(one.span)));
        }
        if call.is_of(Origin::Own) {
            // A derived one calls that of each field.
            if name.eq_ignore_ascii_case("default") && self.sees(expr, Holds::FAR) {
                self.say(Concern::Float, at);
                self.say(Concern::Order, at);
            }
            return;
        }
        let first = given.first();
        if !self.is_const
            && (SUMS.contains(&name) && self.has(expr, Holds::IS_INT)
                || OPERATORS.contains(&name)
                    && first.is_some_and(|one| self.has(one, Holds::IS_INT)))
        {
            self.say(Concern::Overflow, at);
        }

        // `ids.map(Value::from)`
        let any = (Holds::FLOAT.with(Holds::OBJECT).with(Holds::JSON))
            .with(Holds::MAP)
            .with(Holds::HIDDEN)
            .with(Holds::UNSURE);
        // An iterator is no plain list itself.
        let is_plain = |on: &&Expr| {
            is_method && call.is_of(Origin::Std) && {
                let all = self.known(place(on.span));
                all.is_some_and(|all| !all.has(any))
            }
        };
        if first.is_some_and(is_plain) {
            let functions = given.iter().skip(1);
            let functions = functions.filter(|one| matches!(one.kind, ExprKind::Path(..)));
            self.settled.extend(functions.map(|one| place(one.span)));
        }

        if self.writes(expr, call, is_method) {
            self.say(Concern::Float, at);
        }
        if self.makes(expr, call, is_method) {
            self.say(Concern::Order, at);
        }
        if let (true, Some(on)) = (is_method && call.may(Says::CHANGES), first) {
            self.key(on);
        }
        if self.goes(expr, call, is_method) {
            self.say(Concern::Hashed, at);
        }
        if self.leaves(expr, call, is_method) {
            self.say(Concern::Float, at);
            self.say(Concern::Order, at);
        }
        if self.fails(expr, call) {
            self.say(Concern::Faults, at);
        }
        if name.starts_with("from_value") && !call.is_of(Origin::Other) {
            // Of an enum that has a variant with named fields.
            if self.has(expr, Holds::NAMED) {
                self.say(Concern::Variants, at);
            }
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
    if !ends(&names(path), &["json", "Object", "from"]) {
        return None;
    }
    let ExprKind::Array(pairs) = &call.given.first()?.kind else {
        return Some(false);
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

/// Whether the function `name` of a package reads JSON, which has no NaN: of a request, a
/// column of a table, or a command of a window.
fn is_json_text(name: &str) -> bool {
    let known = [
        "arg",
        "from_row",
        "json",
        "query_as",
        "query_scalar",
        "try_get",
    ];
    known.contains(&name) || name.starts_with("fetch")
}

fn is_f64(ty: &Type) -> bool {
    matches!(&ty.kind, TypeKind::Path(path, _) if names(path) == ["f64"])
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
        let of = decl.trait_.as_ref().and_then(|of| of.path.segments.last());
        let of = of.map(|last| self.named(last.span.lo));
        let called_by = match of {
            None => Origin::Own,
            // `row.into()` of a package.
            Some(Some(of)) if of.origin == Origin::Std && of.name.contains("From") => Origin::Other,
            Some(of) => of.map_or(Origin::Other, |of| of.origin),
        };
        let before = std::mem::replace(&mut self.called_by, called_by);
        for member in &decl.members {
            self.walk_item(member);
        }
        self.called_by = before;
    }

    fn walk_fn(&mut self, decl: &'ast FnDecl) {
        let Some(body) = &decl.body else {
            return;
        };
        if !decl.params.is_empty() && !self.is_read(body) {
            self.unread.insert((decl.name.span.lo, body.span.hi));
        }
        let lo = decl.name.span.lo;
        let is_given = self.facts.iter().any(|one| one.given.contains(&lo));
        if is_given || self.called_by == Origin::Other {
            self.params(&decl.params, body);
        }
        let before = std::mem::replace(&mut self.called_by, Origin::Own);
        self.walk_block(body);
        self.called_by = before;
    }

    // `[u8; N + 1]`
    fn walk_type(&mut self, _: &'ast Type) {}

    fn walk_expr(&mut self, expr: &'ast Expr) {
        // `&some - &others`
        if let ExprKind::Binary(
            BinOp::Sub | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor,
            left,
            right,
        ) = &expr.kind
        {
            if !self.is_unread(&[left, right])
                && self.has(left, Holds::IS_MAP)
                && self.has(right, Holds::IS_MAP)
            {
                self.say(Concern::Hashed, expr.span);
            }
        }
        if self.leaves_unnamed(expr) {
            self.say(Concern::Float, expr.span);
            self.say(Concern::Order, expr.span);
        }
        match &expr.kind {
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
                self.given_on(path, &all, expr);
            }
            _ => {}
        }
        if let Some(call) = self.call(expr) {
            // `cfg(windows)`
            if call.name == "cfg" && !call.is_of(Origin::Own) {
                return;
            }
            let is_std = call.is_of(Origin::Std);
            if is_std && DROPS.contains(&call.name) {
                call.given.first().iter().for_each(|on| self.hush(on));
            }
            if let (true, "map_err" | "unwrap_or_else" | "or_else", [on, by]) =
                (is_std, call.name, &call.given[..])
            {
                if matches!(&by.kind, ExprKind::Closure(_, params, ..) if params.iter().all(is_wild))
                {
                    self.hush(on);
                }
            }
            let takes_place = [
                "copy_within",
                "drain",
                "get",
                "get_mut",
                "range",
                "replace_range",
                "splice",
            ]
            .contains(&call.name);
            if is_std && takes_place {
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
        if let ExprKind::Closure(_, params, _, body) = &expr.kind {
            if !self.seen.contains(&place(expr.span)) {
                self.params(params, body);
            }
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
    /// Whether the check knows anything of `body`, or there is nothing to know.
    fn is_read(&self, body: &Block) -> bool {
        struct Any<'a>(&'a Look<'a>, bool, bool);
        impl<'ast> Visitor<'ast> for Any<'_> {
            fn walk_expr(&mut self, expr: &'ast Expr) {
                if self.1 {
                    return;
                }
                if !matches!(expr.kind, ExprKind::Lit(_)) {
                    self.2 = true;
                    self.1 = self.0.known(place(expr.span)).is_some();
                }
                walk::expr(self, expr);
            }
        }
        let mut any = Any(self, false, false);
        any.walk_block(body);
        any.1 || !any.2
    }

    /// A function is given on as a value, so what it is called with does not show here.
    fn given_on(&mut self, path: &shiba_ast::Path, all: &[&str], expr: &Expr) {
        let Some(last) = path.segments.last() else {
            return;
        };
        let to = self.named(last.span.lo);
        let is_function = self.known(place(expr.span)).is_none_or(|all| {
            all.has(Holds::HIDDEN) && !all.has(Holds::DYN) || all.has(Holds::UNSURE)
        });
        let name = to.as_ref().map_or(last.name.as_str(), |to| &to.name);
        if !is_function || name.starts_with(char::is_uppercase) {
            return;
        }
        let of = all.len().checked_sub(2).map_or("", |at| all[at]);
        let (in_json, says) = match &to {
            Some(to) if to.origin == Origin::Own => return,
            Some(to) => (to.in_json, to.says),
            // A variable, or what the check does not name.
            None if of.is_empty() => return,
            None => (of == "json", Says::default()),
        };
        let mut found = Vec::new();
        let is_plain = ["String", "f32", "f64", "i64", "str", "u64"].contains(&of);
        let converts = says.has(Says::CONVERTS) || CONVERT.contains(&name);
        let is_settled = self.settled.contains(&place(expr.span));
        if converts && !is_plain && !is_settled {
            found.extend([Concern::Float, Concern::Order]);
        }
        let lists = [
            "BTreeMap", "BTreeSet", "HashMap", "HashSet", "String", "Vec", "VecDeque",
        ];
        let is_named = ["collect", "extend", "from_iter", "unzip"].contains(&name);
        let collects = says.has(Says::COLLECTS) || to.is_none() && is_named;
        if collects && !is_settled {
            found.push(Concern::Hashed);
            if !lists.contains(&of) {
                found.extend([Concern::Float, Concern::Order]);
            }
        }
        let is_float = of == "f64" || of == "f32";
        if (SUMS.contains(&name) || OPERATORS.contains(&name)) && !is_float {
            found.push(Concern::Overflow);
        }
        if in_json && says.has(Says::READS) || READS.contains(&name) && of == "json" {
            found.extend([Concern::Order, Concern::Faults]);
        }
        if name.starts_with("from_value")
            && !to.as_ref().is_some_and(|to| to.origin == Origin::Other)
        {
            found.push(Concern::Variants);
        }
        if in_json && says.has(Says::CHANGES) && !LOOKS.contains(&name) {
            found.push(Concern::Order);
        }
        let is_far = to.as_ref().is_some_and(|to| to.origin == Origin::Other);
        let is_open = to.as_ref().is_some_and(|to| !to.is_known());
        if is_open || is_far && says.has(Says::READS.with(Says::VALUES)) {
            found.extend([Concern::Order, Concern::Float]);
            if is_open || says.has(Says::READS) {
                found.push(Concern::Faults);
            }
        }
        let is_list = ["BTreeMap", "BTreeSet", "Option", "Vec", "VecDeque", "str"].contains(&of);
        if says.has(Says::SHOWS) || ITERATES.contains(&name) && !is_list {
            found.push(Concern::Hashed);
        }
        for concern in found {
            self.say(concern, expr.span);
        }
    }

    /// `to` is written to: a key of a JSON object that is not there is put in.
    fn key(&mut self, to: &Expr) {
        if let ExprKind::Index(on, at) = &to.kind {
            let is_it = self.has(on, Holds::IS_JSON);
            let is_number = matches!(at.kind, ExprKind::Lit(Lit::Int { .. }));
            if is_it && !is_number && !self.surely(at, Holds::IS_INT) {
                self.say(Concern::Order, to.span);
            }
        }
    }
}
