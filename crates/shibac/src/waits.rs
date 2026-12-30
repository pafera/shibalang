//! Waits for what a function of a shiba package gives. Shiba has no `async`: most such
//! functions are done when they return, and the check refuses a `.wait_task()` after them.
//! Whether no work is left behind only the caller knows, who says so with `--done`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_ast::Symbol;
use shiba_diag::{codes, ErrorSink};
use shiba_lexer::{tokenize, Punct, Token};
use shiba_pkg::Package;
use shiba_rsimport::{
    is_run, is_wait, shown, words, Argument, Finding, Imported, Kind, Source, There,
};
use shiba_span::{FileId, Span};

use crate::follow::Edit;
use crate::port::{self, Checked};
use crate::report::Report;
use crate::settle;

pub const WAIT: &str = "wait_task";

/// Functions of the package for `tokio` that call each argument at once, or wait for it.
const WAITERS: [&str; 7] = [
    "join2",
    "join3",
    "join4",
    "join5",
    "join6",
    "timeout",
    "timeout_at",
];

/// What the checks say of each `wait_task` that they reach, by file and where the word ends.
pub type Waits = BTreeMap<(PathBuf, usize), BTreeSet<Wait>>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    /// It is right, or an error of the code itself.
    Stays,
    /// Refused after a call of a shiba package that was there before: the crate, if it is known
    /// which one the project reaches the function by.
    Refused(Option<String>),
    /// The call, which ends there, is known to be done.
    Goes(usize),
    /// It is, as `--done` says: also the function and what it gives.
    Done(usize, String, String),
}

/// The lines, by file, where a function of such a package gives what may be work, and nothing
/// waits for it there.
pub type Left = BTreeSet<(PathBuf, u32)>;

/// The type parameters that `tokens` declares.
fn params<'a>(tokens: &[Token], text: &'a str) -> BTreeSet<&'a str> {
    let word = |token: &Token| &text[token.span.lo as usize..token.span.hi as usize];
    let mut found = BTreeSet::new();
    for (at, token) in tokens.iter().enumerate() {
        let named = at > 1 && word(&tokens[at - 2]) == "fn";
        if word(token) != "<" || at == 0 || !named && word(&tokens[at - 1]) != "impl" {
            continue;
        }
        let mut depth = 0;
        for pair in tokens[at..].windows(2) {
            match word(&pair[0]) {
                "<" => depth += 1,
                ">" => depth -= 1,
                ">>" => depth -= 2,
                _ => {}
            }
            if depth <= 0 {
                break;
            }
            if depth == 1 && ["<", ","].contains(&word(&pair[0])) {
                found.insert(word(&pair[1]));
            }
        }
    }
    found
}

/// Whether `gives` may be work, or a handle of it: a closure, a task, or a type that is not
/// known here.
fn may_be_work(gives: &str, params: &BTreeSet<&str>) -> bool {
    let is = |word: &String| {
        ["fn", "closure", "impl", "dyn", "as"].contains(&word.as_str())
            || params.contains(word.as_str())
    };
    gives.contains("JoinHandle") || words(gives).iter().any(is)
}

/// By where a `)` ends, where its `(` starts.
fn parens(tokens: &[Token]) -> HashMap<u32, u32> {
    let mut open = Vec::new();
    let mut found = HashMap::new();
    for token in tokens {
        if token.kind.is_punct(Punct::LParen) {
            open.push(token.span.lo);
        } else if token.kind.is_punct(Punct::RParen) {
            found.extend(open.pop().map(|start| (token.span.hi, start)));
        }
    }
    found
}

/// The packages by which the project reaches what is at `path`.
fn owners<'a>(there: &'a [There], packages: &[Package], path: &Path) -> Vec<&'a There> {
    let root = |at: &usize| packages[*at].root.as_path();
    let Some(own) = (0..packages.len())
        .filter(|at| path.starts_with(root(at)))
        .max_by_key(|at| root(at).as_os_str().len())
    else {
        return Vec::new();
    };
    let reaches = |one: &&There| {
        let mut left: Vec<usize> = (0..packages.len())
            .filter(|at| root(at) == one.dir)
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(at) = left.pop() {
            if seen.insert(at) {
                left.extend(&packages[at].deps);
            }
        }
        seen.contains(&own)
    };
    let direct: Vec<&There> = (there.iter()).filter(|one| one.dir == root(&own)).collect();
    if direct.is_empty() {
        return there.iter().filter(reaches).collect();
    }
    direct
}

/// Note in `left` what `report` knows of such functions, whatever the importer made of them.
fn leave(
    dest: &Path,
    std: Option<&Path>,
    imported: &Imported,
    packages: &[Package],
    report: &Report,
    left: &mut Left,
) {
    let mut there: HashMap<FileId, bool> = HashMap::new();
    let mut is_there = |of: &Span| {
        *there.entry(of.file).or_insert_with(|| {
            let path = report.sources.path(of.file);
            !(path.starts_with(dest)
                || std.is_some_and(|std| path.starts_with(std))
                || imported.bundled.iter().any(|dir| path.starts_with(dir))
                || owners(&imported.there, packages, path).is_empty())
        })
    };
    let is_waiter = |(name, def): &(Symbol, Span)| {
        let path = report.sources.path(def.file);
        WAITERS.contains(&name.as_str()) && imported.bundled.iter().any(|dir| path.starts_with(dir))
    };
    for made in &report.made {
        let Ok(file) = report.sources.path(made.span.file).strip_prefix(dest) else {
            continue;
        };
        let is_waited = made.then.is_some_and(|then| then.as_str() == WAIT)
            || made.taken.as_ref().is_some_and(is_waiter);
        if made.works && !is_waited && made.of.iter().any(&mut is_there) {
            left.insert((file.to_path_buf(), report.sources.lookup(made.span).line));
        }
    }
}

/// Note in `checked` what `report` says of the waits.
pub fn read(
    dest: &Path,
    std: Option<&Path>,
    imported: &Imported,
    packages: &[Package],
    report: &Report,
    checked: &mut Checked,
) {
    for made in report.made.iter().filter(|made| made.idle) {
        let of = made.of.first().map(|def| report.sources.path(def.file));
        if is_run(made.name.as_str())
            && of.is_some_and(|path| imported.bundled.iter().any(|dir| path.starts_with(dir)))
        {
            if let Ok(file) = report.sources.path(made.span.file).strip_prefix(dest) {
                let line = report.sources.lookup(made.span).line;
                checked.idle.insert((file.to_path_buf(), line));
            }
        }
    }
    if imported.there.is_empty() {
        return;
    }
    let (into, left) = (&mut checked.waits, &mut checked.left);
    leave(dest, std, imported, packages, report, left);
    let mut note = |span: &Span, wait: Wait| {
        if let Ok(path) = report.sources.path(span.file).strip_prefix(dest) {
            let place = (path.to_path_buf(), span.hi as usize);
            into.entry(place).or_default().insert(wait);
        }
    };
    let mut refused: BTreeMap<u32, Vec<(Span, &str)>> = BTreeMap::new();
    for diag in (report.diagnostics.iter()).filter(|diag| diag.code == codes::E0715) {
        let gives = (diag.message)
            .strip_prefix("no method `wait_task` applies to `")
            .and_then(|rest| rest.strip_suffix('`'));
        match (gives, diag.spans.first()) {
            (Some(gives), Some((span, _))) => {
                refused.entry(span.file.0).or_default().push((*span, gives));
            }
            // Its type is not known until another wait went.
            (None, Some((span, _))) if report.sources.snippet(*span) == WAIT => {
                note(span, Wait::Stays);
            }
            _ => {}
        }
    }
    // By file and end of the name: the path as written, and where it is defined.
    let mut names: BTreeMap<(u32, u32), (&str, Span)> = BTreeMap::new();
    for (span, def) in &report.names {
        let whole = report.sources.snippet(*span);
        if whole == WAIT {
            note(span, Wait::Stays);
        }
        if !refused.contains_key(&span.file.0) {
            continue;
        }
        let name = report.sources.snippet(*def);
        // Another name for it is the last of the path.
        let short = whole.split("::<").next().unwrap_or(whole);
        let last = short.rsplit("::").next().unwrap_or(short).trim();
        let ends = |name: &str| whole.rfind(name).map(|at| at + name.len());
        // The span of a pattern's name may be that of the value.
        let is_path = |at: &usize| whole[*at..].is_empty() || whole[*at..].starts_with("::<");
        if let Some(at) = ends(name).or_else(|| ends(last)).filter(is_path) {
            let end = u32::try_from(span.lo as usize + at).unwrap_or(0);
            names.insert((span.file.0, end), (short, *def));
        }
    }
    for (id, refused) in refused {
        let text = report.sources.text(FileId(id));
        let tokens = tokenize(FileId(id), text, &mut ErrorSink::new());
        let (parens, params) = (parens(&tokens), params(&tokens, text));
        // What the call that ends at `end` calls. Nothing is between the name and the `(`, or
        // `::<..>` is.
        let called = |mut end: usize| loop {
            let open = *parens.get(&u32::try_from(end).ok()?)?;
            let near = (names.range((id, 0)..=(id, open)).rev())
                .map(|((_, end), found)| (text[*end as usize..open as usize].trim(), found))
                .take_while(|(types, _)| types.len() < 1000);
            for (types, found) in near {
                let is_types = types.starts_with("::<") && types.ends_with('>');
                if types.is_empty() || is_types && !types.contains(").") {
                    return Some(*found);
                }
            }
            // `(f(x))`
            let before = text[..open as usize].trim_end();
            if before.ends_with(|ch: char| ch.is_alphanumeric() || "_)]>?".contains(ch)) {
                return None;
            }
            end = text[..end - 1].trim_end().len();
        };
        for (span, gives) in refused {
            let before = text[..span.lo as usize].trim_end().strip_suffix('.');
            let from = before.map_or(0, |call| call.trim_end().len());
            let Some((name, def)) = called(from) else {
                note(&span, Wait::Stays);
                continue;
            };
            let path = report.sources.path(def.file);
            let own = report.sources.snippet(def);
            let of_std = std.is_some_and(|std| path.starts_with(std));
            let is_known = if let Ok(file) = path.strip_prefix(dest) {
                let in_file = |names: &BTreeMap<PathBuf, BTreeSet<String>>| {
                    names.get(file).is_some_and(|names| settle::has(names, own))
                };
                Some(in_file(&imported.asyncs) && !in_file(&imported.plain))
            } else if of_std || imported.bundled.iter().any(|dir| path.starts_with(dir)) {
                Some(is_wait(own, of_std))
            } else {
                None
            };
            let owners = owners(&imported.there, packages, path);
            let done = !owners.is_empty() && owners.iter().all(|one| one.done);
            let wait = match is_known {
                Some(true) => Wait::Goes(from),
                Some(false) => Wait::Stays,
                None if done && !may_be_work(gives, &params) => {
                    Wait::Done(from, name.to_string(), gives.to_string())
                }
                None => {
                    let crates: BTreeSet<&String> = owners.iter().map(|one| &one.name).collect();
                    let only = (crates.len() == 1).then(|| owners[0].name.clone());
                    Wait::Refused(only)
                }
            };
            note(&span, wait);
        }
    }
}

/// Whether `text` has code that only a test build, or none, has beside its test modules: a name
/// may be of another function there.
pub fn differs(text: &str) -> bool {
    let mut attributes = text.split("cfg").skip(1);
    attributes.any(|rest| {
        let end = rest.find(']').unwrap_or(rest.len());
        let is_mod = rest[end..].trim_start_matches(']').trim_start();
        let is_mod = ["mod ", "pub mod "].iter().any(|it| is_mod.starts_with(it));
        let has = |word: &str| words(&rest[..end]).iter().any(|own| own == word);
        has("test") && (!is_mod || has("not"))
    })
}

/// Whether a `cfg` in `text` turns on more than whether it is a test.
fn is_conditional(text: &str) -> bool {
    text.split("cfg").skip(1).any(|rest| {
        let end = rest.find(']').unwrap_or(rest.len());
        let known = ["test", "not", "any", "all"];
        // `cfg!(..)` leaves out nothing.
        rest.starts_with(['(', '_'])
            && (words(&rest[..end]).iter()).any(|word| !known.contains(&word.as_str()))
    })
}

fn read_new(dest: &Path, source: &Source) -> String {
    std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default()
}

/// Whether there is code that the last check did not read, or not to its end.
fn is_partial(dest: &Path, imported: &Imported, checked: &[Checked]) -> bool {
    let files: BTreeSet<&PathBuf> = checked
        .iter()
        .flat_map(|checked| checked.read.keys())
        .collect();
    let is_clean = |one: &Checked| one.in_tests.is_some() && one.errors.is_empty();
    // A build script is checked by itself, and calls no such package.
    let mut sources = (imported.packages.iter()).flat_map(|package| {
        let all = package.sources.iter();
        all.filter(|source| !port::is_script(package, source))
    });
    checked.is_empty()
        || !checked.iter().all(is_clean)
        || sources
            .any(|source| !files.contains(&source.out) || is_conditional(&read_new(dest, source)))
}

/// Whether `text` gives a function that runs futures one that is no literal closure: `s.then(k)`.
fn gives_name(text: &str) -> bool {
    let tokens = tokenize(FileId(0), text, &mut ErrorSink::new());
    let word = |at: usize| {
        let token = tokens.get(at);
        token.map_or("", |token| {
            &text[token.span.lo as usize..token.span.hi as usize]
        })
    };
    (0..tokens.len()).any(|at| {
        if !is_run(word(at)) || word(at + 1) != "(" {
            return false;
        }
        // Where the last argument starts.
        let (mut depth, mut last, mut next) = (0, at + 2, at + 2);
        while next < tokens.len() {
            match word(next) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" if depth == 0 => break,
                ")" | "]" | "}" => depth -= 1,
                "," if depth == 0 && word(next + 1) != ")" => last = next + 1,
                _ => {}
            }
            next += 1;
        }
        last < next && !["fn", "move", "|", "||"].contains(&word(last))
    })
}

/// The file and the text of the finding on each wait that `--done` let go.
pub type Gone = BTreeSet<(PathBuf, String)>;

/// The edits that drop the waits which every check that reaches them says are to go. Those of a
/// crate that is done are told of in `gone`: without names if code was `made` by a build script.
pub fn edits(dest: &Path, checked: &[Checked], made: bool, gone: &mut Gone) -> Vec<Edit> {
    let mut all = Waits::new();
    for (place, waits) in checked.iter().flat_map(|checked| &checked.waits) {
        (all.entry(place.clone()).or_default()).extend(waits.iter().cloned());
    }
    let mut texts: HashMap<PathBuf, String> = HashMap::new();
    let mut edits = Vec::new();
    for ((file, end), waits) in all {
        let from = |wait: &Wait| match wait {
            Wait::Goes(from) | Wait::Done(from, ..) => Some(*from),
            _ => None,
        };
        let Some(places) = waits.iter().map(from).collect::<Option<BTreeSet<_>>>() else {
            continue;
        };
        let text = (texts.entry(file.clone()))
            .or_insert_with(|| std::fs::read_to_string(dest.join(&file)).unwrap_or_default());
        let to = end + 2;
        let mut dropped = BTreeSet::new();
        for from in places {
            let old = text.get(from..to).unwrap_or_default();
            // A comment between is not to be lost.
            if old.ends_with("wait_task()") && !old.contains("//") && !old.contains("/*") {
                dropped.insert(from);
                edits.push(Edit {
                    file: file.clone(),
                    from,
                    to,
                    text: String::new(),
                    trial: false,
                });
            }
        }
        gone.extend(waits.into_iter().filter_map(|wait| match wait {
            Wait::Done(from, name, gives) if dropped.contains(&from) => {
                let what = if made {
                    "a function of a shiba package gives no task".to_string()
                } else {
                    format!("`{}` gives `{}`", shown(&name), shown(&gives))
                };
                Some((
                    file.clone(),
                    format!(
                        "{what}; the `.await` after it was dropped, as `--done` says that it is \
                         done when it returns: a `select!`, `timeout` or `abort` around the call \
                         cannot stop it"
                    ),
                ))
            }
            _ => None,
        }));
    }
    edits
}

/// The findings: the waits that are `gone`, those refused, and that some were not settled.
pub fn tell(dest: &Path, imported: &mut Imported, checked: &[Checked], gone: &Gone) {
    let mut all = gone.clone();
    for (file, lines) in by_file(checked.iter().flat_map(|checked| &checked.idle)) {
        let text = format!(
            "a function is given that gives a future, and nothing runs that, on line(s) {lines} of \
             `{}`: call what it gives there, as in `|one| make(one)()`, or wait for it",
            shown(&crate::port::slashed(file))
        );
        all.insert((file.clone(), text));
    }
    if !imported.there.is_empty() {
        tell_there(dest, imported, checked, &mut all);
    }
    let runs = |package: &shiba_rsimport::Package| {
        let crates = ["futures", "futures-util", "tokio", "tokio-stream"];
        crates
            .iter()
            .any(|name| package.provided.contains_key(*name))
            && (package.names_future
                || (package.sources.iter()).any(|source| gives_name(&read_new(dest, source))))
    };
    let is_unread = imported.packages.iter().any(runs) && is_partial(dest, imported, checked);
    if is_unread {
        let text =
            "the check did not reach all code, as under a `cfg`, beside an error or without \
                    a check: where a stream or a cell is given a function by its name there, \
                    nothing tells if the future that it gives never runs";
        all.insert((PathBuf::from("Cargo.toml"), text.to_string()));
    }
    let sources = (imported.packages.iter()).flat_map(|package| &package.sources);
    let findings: Vec<Finding> = (all.into_iter())
        .map(|(file, text)| Finding {
            kind: Kind::Check,
            file: (sources.clone().find(|source| source.out == file))
                .map_or(file, |source| source.rust.clone()),
            line: 0,
            text,
            within: None,
            is_apart: false,
            at: None,
        })
        .collect();
    imported.findings.extend(findings);
}

/// The lines of each file, as text.
fn by_file<'a>(left: impl Iterator<Item = &'a (PathBuf, u32)>) -> BTreeMap<&'a PathBuf, String> {
    let mut files: BTreeMap<&PathBuf, BTreeSet<u32>> = BTreeMap::new();
    for (file, line) in left {
        files.entry(file).or_default().insert(*line);
    }
    let shown = |lines: BTreeSet<u32>| {
        let lines: Vec<String> = lines.iter().map(u32::to_string).collect();
        lines.join(", ")
    };
    (files.into_iter())
        .map(|(file, lines)| (file, shown(lines)))
        .collect()
}

fn tell_there(
    dest: &Path,
    imported: &Imported,
    checked: &[Checked],
    all: &mut BTreeSet<(PathBuf, String)>,
) {
    let waits = || checked.iter().flat_map(|checked| &checked.waits);
    for ((file, _), waits) in waits() {
        for of in waits.iter().filter_map(|wait| match wait {
            Wait::Refused(of) => Some(of),
            _ => None,
        }) {
            let error = "is an error where its value cannot be waited for";
            let text = match of {
                Some(of) => {
                    let drops = "drops it, if all functions of the package are done when they \
                                 return, but not of a task, a closure or a type parameter";
                    let how = Argument::new(of).map_or_else(
                        || {
                            format!(
                                "`--done` with that name {drops}; no command is shown here, as \
                                 the name is not safe in one"
                            )
                        },
                        |of| format!("`--done {of}` {drops}"),
                    );
                    format!(
                        "the `.await` after a call of the shiba package for `{}` {error}: {how}",
                        shown(of)
                    )
                }
                None => format!(
                    "the `.await` after a call of a package that a shiba package needs {error}"
                ),
            };
            all.insert((file.clone(), text));
        }
    }
    for (file, lines) in by_file(checked.iter().flat_map(|checked| &checked.left)) {
        let text = format!(
            "a function of a shiba package gives what may hold running work, and that is not \
             waited for at once, on {} line(s) of `{}`: {lines}. Rust may wait for it later, or \
             not at all",
            lines.split(',').count(),
            shown(&crate::port::slashed(file))
        );
        all.insert((file.clone(), text));
    }
    if is_partial(dest, imported, checked) {
        let text =
            "the check did not reach all code, as under a `cfg`, beside an error or without \
                    a check: there a `.wait_task()` after a call that is done when it returns is \
                    an error and is to go, and a function of a shiba package may give running \
                    work that nothing waits for";
        all.insert((PathBuf::from("Cargo.toml"), text.to_string()));
    }
}
