//! R46: code that reads the project's own files, whose names the import changes.
//!
//! A string is changed only where it is followed from a directory of the project to a call that
//! reads it. Any other that names a converted file may be data, so it is left and reported.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, ExprMethodCall, Lit, Member, Pat, Stmt};

use crate::edits::{Edits, Taken};
use crate::paths;
use crate::rules::arguments;

pub const RULE: &str = "R46 names of source files";
pub const ENDS: &str = "R46 tests for `rs` files";

const READS: &str =
    "reads a converted file by its new name now: compare what the code then does with the name";
const LEFT: &str = "a string names a Rust file, and was left: source files are `.shiba` files \
                    now, but it may be data, or below a directory the importer does not know";
const MANIFEST: &str = "reads `shiba.toml` now, where `Cargo.toml` was: its keys differ, and `-` \
                        in the package's name is `_`";
const NO_MANIFEST: &str = "reads the workspace's `Cargo.toml`, which has no counterpart";
const LOCK: &str = "names `Cargo.lock`, which has no counterpart: `shiba.lock` has another form";
const LEFT_END: &str = "looks for files that end in `rs`, and was left: if they are the project's \
                        own, they end in `shiba` now";
const GONE: &str = "names a directory with Rust files that are elsewhere now";
const SPLIT: &str = "walks a directory that does not have the same files now, so their number may \
                     differ: some went to another package, or tests came to it";
const TOO_MANY: &str =
    "has more strings and names than the importer follows: compare the names of \
                        Rust files in it with what the code reads";
const SEARCH: &str = "searches a source file for Rust syntax: it is shiba now, so compare the text";

/// What a path of the source is in the output.
pub enum Target {
    /// A converted file.
    File(PathBuf),
    /// A package's manifest.
    Manifest(PathBuf),
    /// A manifest with no counterpart.
    NoManifest,
    /// A directory with converted files in it.
    Directory,
}

/// Where the code that is read belongs.
pub struct Home<'a> {
    /// Its package's directory, where the tests run.
    pub dir: Dir,
    pub find: &'a dyn Fn(&Path) -> Option<Target>,
    /// How many converted files are still below a directory in the output, and whether some went
    /// or others came.
    pub kept: &'a dyn Fn(&Dir) -> (usize, bool),
    /// Its file in the source.
    pub rust: &'a Path,
    /// The whole file is test code.
    pub test: bool,
}

/// A directory in the source and in the output, relative to each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dir {
    pub old: PathBuf,
    pub new: PathBuf,
}

impl Dir {
    fn join(&self, text: &str) -> Option<Dir> {
        let text = text.trim_start_matches('/');
        Some(Dir {
            old: paths::normalize(&self.old.join(text))?,
            new: paths::normalize(&self.new.join(text))?,
        })
    }

    fn parent(&self) -> Option<Dir> {
        Some(Dir {
            old: self.old.parent()?.to_path_buf(),
            new: self.new.parent()?.to_path_buf(),
        })
    }
}

/// What a parameter of a function is read as.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Read {
    index: usize,
    /// The directory it is joined to, if any.
    from: Option<Dir>,
    walks: bool,
    unsure: bool,
    /// Where it may be this one or another, by one call: where that is.
    chosen: Option<usize>,
}

/// The functions of the project that read what they are given, by [`Function::key`].
#[derive(Debug, Default)]
pub struct Readers {
    reads: HashMap<String, Vec<Read>>,
    /// The files that define a function of that key.
    defined: HashMap<String, BTreeSet<PathBuf>>,
    /// The files that have a word in them, for those that are a function's name.
    words: HashMap<String, BTreeSet<PathBuf>>,
    /// The files by their names, and whether a program here may read them: it knows where they
    /// are.
    files: HashMap<OsString, BTreeSet<PathBuf>>,
    own: bool,
    /// The files of the libraries, by the name that code calls them.
    libraries: HashMap<String, PathBuf>,
    /// The words in the functions of a name, and the type that a call has to name too.
    uses: HashMap<Moving, BTreeSet<String>>,
    /// Other names for what has a name: `use a::B as C;` and `type C = B;`.
    aliases: BTreeMap<String, BTreeSet<String>>,
    /// Those of them that go to another directory, where a relative path may start.
    moving: BTreeSet<Moving>,
    /// The files that a file has as modules, and whether that is for tests only.
    modules: Vec<(PathBuf, PathBuf, bool)>,
    /// The files that are test code because of the module they are.
    testing: BTreeSet<PathBuf>,
}

impl Readers {
    /// Note the functions of a file. Twice over all files follows one call between two.
    pub fn add(&mut self, text: &str, file: &syn::File, home: &Home<'_>) {
        let mut code = Code::of(text, file, home, self);
        for word in code.words.keys() {
            let files = self.words.entry(word.clone()).or_default();
            files.insert(home.rust.to_path_buf());
        }
        for one in &code.functions {
            let files = self.defined.entry(one.key.clone()).or_default();
            files.insert(home.rust.to_path_buf());
        }
        for (function, words) in &code.uses {
            let all = self.uses.entry(function.clone()).or_default();
            all.extend(words.iter().cloned());
        }
        for (name, other) in code.aliases.drain(..) {
            self.aliases.entry(name).or_default().insert(other);
        }
        self.modules.append(&mut code.apart);
        if let Some(name) = home.rust.file_name() {
            let files = self.files.entry(name.to_os_string()).or_default();
            files.insert(home.rust.to_path_buf());
        }
        self.own |= code.own;
        code.stays = !self.moves(&code);
        let own = code.readers(home, self);
        for one in &code.functions {
            self.reads.remove(&one.key);
        }
        self.reads.extend(own);
    }

    /// `name` and all that may stand for it.
    fn called<'n>(&'n self, name: &'n String) -> BTreeSet<&'n String> {
        let mut all = BTreeSet::from([name]);
        let mut next = vec![name];
        while let Some(name) = next.pop() {
            for other in self.aliases.get(name).into_iter().flatten() {
                if all.insert(other) {
                    next.push(other);
                }
            }
        }
        all
    }

    pub fn library(&mut self, name: String, file: PathBuf) {
        self.libraries.insert(name, file);
    }

    /// Once all files are there: find what goes on from one to another.
    pub fn settle(&mut self) {
        let mut users: HashMap<&str, Vec<&Moving>> = HashMap::new();
        for (function, words) in &self.uses {
            for word in words {
                users.entry(word).or_default().push(function);
            }
        }
        let start = ("set_current_dir".to_string(), None);
        let mut next = vec![&start];
        let mut moving = BTreeSet::new();
        while let Some((name, owner)) = next.pop() {
            let owners = owner.as_ref().map(|owner| self.called(owner));
            for name in self.called(name) {
                for &user in users.get(&**name).into_iter().flatten() {
                    let words = &self.uses[user];
                    let names = |all: &BTreeSet<_>| all.iter().any(|one| words.contains(*one));
                    if owners.as_ref().is_none_or(names) && moving.insert(user.clone()) {
                        next.push(user);
                    }
                }
            }
        }
        self.moving.append(&mut moving);
        // A file is one more only for tests if nothing else has it.
        let mut by: BTreeMap<&PathBuf, Vec<(&PathBuf, bool)>> = BTreeMap::new();
        for (parent, file, test) in &self.modules {
            by.entry(file).or_default().push((parent, *test));
        }
        loop {
            let before = self.testing.len();
            for (file, parents) in &by {
                let mut parents = parents.iter();
                if parents.all(|(parent, test)| *test || self.testing.contains(*parent)) {
                    self.testing.insert((*file).clone());
                }
            }
            if self.testing.len() == before {
                break;
            }
        }
        self.modules.clear();
        self.uses.clear();
    }

    /// Whether the code may go to another directory, itself or by a function of the project.
    fn moves(&self, code: &Code<'_>) -> bool {
        code.words.contains_key("set_current_dir")
            || (self.moving.iter()).any(|(name, owner)| {
                let named = |name: &String| {
                    code.words.contains_key(name)
                        || (self.called(name).into_iter()).any(|one| code.words.contains_key(one))
                };
                named(name) && owner.as_ref().is_none_or(named)
            })
    }

    pub fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    /// What the function of a call reads that is in another file.
    fn of(&self, call: &Call) -> &[Read] {
        // Which of two it is, is not known here.
        let Some(files) = self.defined.get(&call.key).filter(|files| files.len() == 1) else {
            return &[];
        };
        // `common::read` is in `common.rs` or `common/mod.rs`.
        let known = call.module.as_ref().is_none_or(|module| {
            matches!(&**module, "crate" | "super" | "self")
                || files.first().is_some_and(|file| {
                    if let Some(library) = self.libraries.get(module) {
                        return library == file;
                    }
                    let stem = file.file_stem().filter(|stem| *stem != "mod");
                    let stem = stem.or_else(|| file.parent().and_then(Path::file_name));
                    stem == Some(OsStr::new(module))
                })
        });
        let reads = self.reads.get(&call.key).filter(|_| known);
        reads.map_or(&[], Vec::as_slice)
    }

    /// Whether a word of `value` is, or ends the path of, a converted file. One with a hole may
    /// be.
    fn ends(&self, value: &str) -> bool {
        let apart = |ch: char| ch.is_whitespace() || ",;:|\"'`()[]<>=".contains(ch);
        (value.split(apart).filter(|word| names_rust(word))).any(|word| {
            let name = word.rsplit(['/', '\\']).next().unwrap_or("");
            if name.contains(['{', '}', '*']) || name == ".rs" {
                return true;
            }
            let parts = word.split(['/', '\\']);
            let parts: PathBuf = parts
                .filter(|part| !matches!(*part, "" | "." | ".."))
                .collect();
            let files = parts.file_name().and_then(|name| self.files.get(name));
            files.is_some_and(|files| files.iter().any(|file| file.ends_with(&parts)))
        })
    }

    /// Whether another file may call `function`: it has the name, and can see it.
    fn elsewhere(&self, function: &Function, code: &Code<'_>) -> bool {
        (function.seen || code.parent)
            && (self.words.get(&function.name)).is_some_and(|files| files.len() > 1)
    }
}

/// What was done and what is left, by line.
#[derive(Debug, Default)]
pub struct Found {
    pub names: usize,
    pub ends: usize,
    pub check: Vec<(usize, &'static str)>,
    pub searches: Vec<(usize, &'static str)>,
}

/// Rename in `text` what it reads of the project. `reads` if it includes a converted file.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    home: &Home<'_>,
    readers: &Readers,
    reads: bool,
    edits: &mut Edits,
) -> Found {
    let mut code = Code::of(text, file, home, readers);
    code.stays = !readers.moves(&code);
    let mut found = Found::default();
    // The functions that read a converted file by its new name.
    let mut reading = BTreeSet::new();
    let own = code.readers(home, readers);
    // By the literal's place. `None` where two reads want it to be different.
    let mut new: BTreeMap<usize, (Literal, Option<String>)> = BTreeMap::new();
    let mut unsure = Vec::new();
    code.spare.set(SPARE);
    code.cut.set(false);
    let mut places = Vec::new();
    // The strings that a call may join to something else than a file of the project.
    let mut lost = BTreeSet::new();
    for sink in code.sinks(&own, readers) {
        for value in code.values(&sink.expr, sink.at, home, 0) {
            let key = |literal: &Literal| (sink.at, sink.index, sink.chosen, literal.range.start);
            let text = match &value {
                Value::Lost(literal) => {
                    lost.insert(key(literal));
                    continue;
                }
                Value::Text(literal) => Some(key(literal)),
                _ => None,
            };
            let Some(place) = code.based(value, sink.from.as_ref(), home) else {
                lost.extend(text.filter(|_| sink.chosen.is_some()));
                continue;
            };
            let Some((literal, from)) = place.last else {
                continue;
            };
            let key = key(&literal);
            match (home.find)(&place.at.old) {
                Some(target) => {
                    let maybe = sink.unsure || place.unsure;
                    places.push((key, maybe, literal, place.at, from, target));
                }
                // The other branch's directory has none, or gets one when the program runs.
                None if place.chosen || sink.chosen.is_some() => {
                    lost.insert(key);
                }
                None => {}
            }
        }
    }
    if code.cut.get() {
        found.check.push((1, TOO_MANY));
    }
    for (key, maybe, literal, at, from, target) in places {
        let line = literal.line;
        let to = match target {
            Target::File(_) | Target::Manifest(_) if maybe || lost.contains(&key) => {
                unsure.push((literal.range, line));
                continue;
            }
            _ if maybe => continue,
            Target::File(to) => to,
            Target::Manifest(to) => {
                found.check.push((line, MANIFEST));
                to
            }
            Target::NoManifest => {
                found.check.push((line, NO_MANIFEST));
                continue;
            }
            Target::Directory if (home.kept)(&at).0 == 0 => {
                found.check.push((line, GONE));
                continue;
            }
            Target::Directory => continue,
        };
        let path = paths::relative(&from.new, &to);
        // The way up leads through a directory that may not be there.
        let up = path.starts_with("..")
            && !home.dir.new.starts_with(&from.new)
            && (home.kept)(&from).0 == 0;
        let lead = if literal.value.starts_with('/') {
            "/"
        } else {
            ""
        };
        let path = (!up).then(|| format!("{}{lead}{path}", literal.lead));
        new.entry(literal.range.start)
            .and_modify(|(_, old)| {
                if *old != path {
                    *old = None;
                }
            })
            .or_insert((literal, path));
        reading.extend(code.around(key.0));
    }
    let mut taken = edits.taken();
    let mut done = Taken::default();
    for (literal, path) in new.into_values() {
        let Some(path) = path else {
            found.check.push((literal.line, LEFT));
            continue;
        };
        if !taken.is_free(&literal.range) {
            continue;
        }
        done.add(&literal.range);
        taken.add(&literal.range);
        edits.replace(literal.range, format!("{path:?}"));
        found.names += 1;
        if !path.ends_with(shiba_pkg::MANIFEST) {
            found.check.push((literal.line, READS));
        }
    }
    // Another call may have been sure of it.
    let left = unsure.iter().filter(|(range, _)| done.is_free(range));
    (found.check).extend(left.map(|(_, line)| (*line, LEFT)));
    let known = code.known();
    let mut walks = code.walks(&own, readers, home);
    walks.above = known.above(walks.by.keys().copied());
    for walk in &walks.all {
        if walk.split {
            let line = text[..walk.at].matches('\n').count() + 1;
            found.check.push((line, SPLIT));
        }
    }
    let mut judged = HashMap::new();
    for end in &code.ends {
        let by = code.around(end.span.start);
        // A program may ask it of what its user gives, too.
        let sure = code.is_test(end.span.start)
            && by.is_some_and(|by| code.sure(by, &walks, &known, readers, &mut judged));
        if let Some(change) = end.change.as_ref().filter(|_| sure) {
            if change.fits(&taken) {
                change.make(edits);
                let replaced = change.replace.as_ref().map(|(range, _)| range);
                let span = replaced.unwrap_or(&end.span);
                done.add(span);
                taken.add(span);
                found.ends += 1;
                reading.extend(by);
                continue;
            }
        }
        if let Some((range, new)) = &end.plain {
            if taken.is_free(range) {
                taken.add(range);
                edits.replace(range.clone(), new.clone());
            }
        }
        found.check.push((end.line, LEFT_END));
    }
    let named = |value: &str| {
        let value = value.trim_start_matches('/');
        Path::new(value).extension() == Some(OsStr::new("rs"))
            && [home.dir.old.as_path(), Path::new("")]
                .into_iter()
                .filter_map(|dir| paths::normalize(&dir.join(value)))
                .any(|path| matches!((home.find)(&path), Some(Target::File(_))))
    };
    let mut literals = Vec::new();
    strings(text.parse().unwrap_or_default(), &mut literals);
    for (value, range, line) in literals {
        if !done.is_free(&range) {
            continue;
        }
        // Any program may have these for its own work, but a test is about its project.
        let test = code.is_test(range.start);
        let last = value.rsplit(['/', '\\']).next().unwrap_or("");
        let shown = code.shown.contains(&range.start);
        let told = |end: &End| end.span.contains(&range.start);
        if value.contains("://") || is_end(&value) && code.ends.iter().any(told) {
            continue;
        }
        if test && last == "Cargo.lock" {
            found.check.push((line, LOCK));
        } else if (test || readers.own && !shown) && is_end(&value) {
            found.check.push((line, LEFT_END));
        } else if named(&value)
            || test && (last == "Cargo.toml" || names_rust(&value))
            || readers.own && !shown && readers.ends(&value)
        {
            found.check.push((line, LEFT));
        }
    }
    let reading = known.above(reading.into_iter());
    for &(at, line) in &code.searches {
        if reads && code.is_test(at) || code.sees(at, &known, &reading) {
            found.searches.push((line, SEARCH));
        }
    }
    // R9 lists these lines.
    let listed: BTreeSet<usize> = (text.lines().zip(1..))
        .filter(|(line, _)| line.contains("env!(\"CARGO_MANIFEST_DIR\")"))
        .map(|(_, line)| line)
        .collect();
    (found.check).retain(|(line, what)| !listed.contains(line) || !matches!(*what, READS | LEFT));
    found.check.sort_unstable();
    found.check.dedup();
    found.searches.sort_unstable();
    found.searches.dedup();
    found
}

/// Every string of `tokens` but those of attributes and `include_str!`.
fn strings(tokens: TokenStream, found: &mut Vec<(String, Range<usize>, usize)>) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                let before = |back: usize| at.checked_sub(back).map(|at| &tokens[at]);
                let mark = |back: usize, wanted: char| matches!(before(back), Some(TokenTree::Punct(mark)) if mark.as_char() == wanted);
                let attribute = mark(1, '#') || mark(1, '!') && mark(2, '#');
                let include = mark(1, '!')
                    && matches!(before(2), Some(TokenTree::Ident(word))
                        if word.to_string().starts_with("include"));
                if !attribute && !include {
                    strings(group.stream(), found);
                }
            }
            TokenTree::Literal(literal) => {
                let text = match syn::parse_str::<Lit>(&literal.to_string()) {
                    Ok(Lit::Str(text)) => text.value(),
                    Ok(Lit::ByteStr(text)) => String::from_utf8_lossy(&text.value()).into_owned(),
                    _ => continue,
                };
                let span = literal.span();
                found.push((text, span.byte_range(), span.start().line));
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) => {}
        }
    }
}

/// Whether a word of `text` ends in `.rs`.
fn names_rust(text: &str) -> bool {
    text.match_indices(".rs").any(|(at, end)| {
        let rest = text[at + end.len()..].chars().next();
        !rest.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') && !text[..at].ends_with("docs")
    })
}

fn is_end(text: &str) -> bool {
    matches!(text, "rs" | ".rs" | "*.rs")
}

/// How often each identifier is in `tokens`.
fn words(tokens: TokenStream, found: &mut HashMap<String, usize>) {
    for token in tokens {
        match token {
            TokenTree::Ident(word) => *found.entry(word.to_string()).or_default() += 1,
            TokenTree::Group(group) => words(group.stream(), found),
            TokenTree::Literal(_) | TokenTree::Punct(_) => {}
        }
    }
}

#[derive(Debug, Clone)]
struct Literal {
    /// The path in it.
    value: String,
    /// What is before that: `{}/`.
    lead: String,
    range: Range<usize>,
    line: usize,
    /// It is in an expression that is not followed, so the value may be another: good for a
    /// finding, not for a change.
    unsure: bool,
    /// It is what one of several branches gives.
    chosen: bool,
}

/// A path of the project, and the string that ends it with the directory that is joined to.
#[derive(Debug, Clone)]
struct Place {
    at: Dir,
    last: Option<(Literal, Dir)>,
    /// As in [`Literal`], of any part.
    unsure: bool,
    chosen: bool,
}

/// What an expression may be.
#[derive(Debug, Clone)]
enum Value {
    Place(Place),
    /// A string on its own.
    Text(Literal),
    /// A parameter of the function by that number, joined to the directory. `unsure` and
    /// `chosen` are those of the directory.
    Param {
        function: usize,
        index: usize,
        dir: Option<Dir>,
        unsure: bool,
        chosen: bool,
    },
    /// A string or a parameter below a directory that is not known.
    Lost(Literal),
    LostParam(usize, usize),
    Unknown,
}

/// How a name gets its value.
#[derive(Clone)]
enum Source {
    Is(Expr),
    /// One of its elements, and which part of that.
    Each(Expr, Option<usize>),
    Param(usize, usize),
    /// Something in it.
    Loose(Expr),
    Unknown,
}

struct Name {
    scope: Range<usize>,
    source: Source,
    /// Where the list of a [`Source::Each`] is, and its elements if they are written out. Kept:
    /// each row of a long table asks for them.
    list: OnceCell<(usize, Option<Rc<[Expr]>>)>,
}

struct Function {
    name: String,
    /// `name`, `Type::name` or, with a receiver, `Type.name`.
    key: String,
    /// Code that is not here may call it by another way than its name.
    public: bool,
    /// It is `pub` to some degree.
    seen: bool,
    /// The innermost one around it.
    outer: Option<usize>,
    body: Range<usize>,
    /// What it gives, if it takes nothing.
    gives: Option<Expr>,
}

/// A call of what may be a function of the project.
struct Call {
    key: String,
    /// The module of another file it is in, as far as the path says: the last name before.
    module: Option<String>,
    given: Vec<Expr>,
    at: usize,
    /// Something nearer may have the name.
    unsure: bool,
}

/// A call by a path, as it is written.
struct Called {
    parts: Vec<String>,
    /// The type of the `impl` around it.
    owner: Option<String>,
    /// How many modules with a body here are around it.
    depth: usize,
    given: Vec<Expr>,
    at: usize,
}

/// What a name in the file is.
enum Binding<'a> {
    Import(&'a Vec<String>),
    /// A function or closure of the file.
    Here,
    Variable,
}

/// Which functions of the file call which.
struct Known {
    calls: HashMap<usize, BTreeSet<usize>>,
    callers: HashMap<usize, BTreeSet<Option<usize>>>,
    /// Those whose name is used for more than to call them.
    values: BTreeSet<usize>,
}

impl Known {
    /// `to` and all that lead there by calls.
    fn above(&self, to: impl Iterator<Item = usize>) -> BTreeSet<usize> {
        let mut next: Vec<usize> = to.collect();
        let mut all: BTreeSet<usize> = next.iter().copied().collect();
        while let Some(one) = next.pop() {
            let callers = self.callers.get(&one).into_iter().flatten().flatten();
            next.extend(callers.filter(|&&one| all.insert(one)));
        }
        all
    }

    /// `from` and all that it calls.
    fn below(&self, from: usize) -> BTreeSet<usize> {
        let mut all = BTreeSet::from([from]);
        let mut next = vec![from];
        while let Some(one) = next.pop() {
            let called = self.calls.get(&one).into_iter().flatten();
            next.extend(called.filter(|&&one| all.insert(one)));
        }
        all
    }
}

/// An argument that is read as a path.
#[derive(Clone)]
struct Sink {
    expr: Expr,
    at: usize,
    /// Which argument of the call at that place it is.
    index: usize,
    from: Option<Dir>,
    walks: bool,
    /// It may be given to something else of that name: good for a finding, not for a change.
    unsure: bool,
    /// As in [`Read`].
    chosen: Option<usize>,
    /// The function of the file it is given to, where that reads it.
    through: Option<String>,
}

/// A directory that is walked.
struct Walk {
    /// The function that does it, and the one it gives the directory to.
    by: Option<usize>,
    through: Option<String>,
    from: Vec<Origin>,
    at: usize,
    /// Some of its files are in another package now.
    split: bool,
}

/// Those of a file, by the function that does it and by the one it is given to.
#[derive(Default)]
struct Walks {
    all: Vec<Walk>,
    by: HashMap<usize, Vec<usize>>,
    through: HashMap<String, Vec<usize>>,
    /// The functions that walk, and those that lead to one by calls.
    above: BTreeSet<usize>,
}

/// Where a walk's directory comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Project,
    /// The caller of the function by that number.
    Caller(usize),
    Elsewhere,
}

/// A test for what a file's name ends in. No edits if the rule has none for it.
struct End {
    span: Range<usize>,
    line: usize,
    change: Option<Change>,
    /// How shiba writes it where it is left.
    plain: Option<(Range<usize>, String)>,
}

/// An edit that leaves the operands as they are for others to change.
#[derive(Default)]
struct Change {
    before: Option<(usize, String)>,
    after: Option<(usize, String)>,
    replace: Option<(Range<usize>, String)>,
    /// What `after` has a copy of.
    copied: Option<Range<usize>>,
}

impl Change {
    fn fits(&self, taken: &Taken) -> bool {
        let replaced = self.replace.iter().map(|(range, _)| range);
        (replaced.chain(&self.copied)).all(|range| taken.is_free(range))
    }

    fn make(&self, edits: &mut Edits) {
        if let Some((at, text)) = &self.before {
            edits.before(*at, text.clone());
        }
        if let Some((range, text)) = &self.replace {
            edits.replace(range.clone(), text.clone());
        }
        if let Some((at, text)) = &self.after {
            edits.after(*at, text.clone());
        }
    }
}

/// A function by its name and the type it belongs to.
type Moving = (String, Option<String>);

/// The path a `use` gives a name, and the block where it does.
type Import = (Vec<String>, Range<usize>);

/// What one file does with paths.
#[derive(Default)]
struct Code<'a> {
    text: &'a str,
    names: HashMap<String, Vec<Name>>,
    /// What a name is given later, and where.
    given: HashMap<String, Vec<(usize, Expr)>>,
    /// The steps taken for the value that is followed now.
    steps: Cell<usize>,
    /// How much of the code [`Code::loose`] may still look at.
    spare: Cell<usize>,
    /// Which parts of the tuples in which lists, by where they are, the value is made of.
    parts: RefCell<BTreeSet<(usize, usize)>>,
    /// The elements of each list, by where it opens: many loops may go over one table.
    lists: RefCell<HashMap<usize, Rc<[Expr]>>>,
    /// The only element that counts now in the list at a place.
    row: Cell<Option<(usize, usize)>>,
    /// That list has no such element.
    past: Cell<bool>,
    /// There was more than that, or than [`STEPS`].
    cut: Cell<bool>,
    functions: Vec<Function>,
    reads: Vec<Sink>,
    /// The project's functions it may call, with the arguments.
    calls: Vec<Call>,
    paths: Vec<Called>,
    /// What `use` gives a name to, by that name: the path, and where it holds.
    imports: HashMap<String, Vec<Import>>,
    /// Where a name is that of a function or closure here.
    bound: HashMap<String, Vec<Range<usize>>>,
    /// The modules with a body here, and where a `use super::*` holds.
    bodies: Vec<Range<usize>>,
    outward: Vec<Range<usize>>,
    /// Where any other `*` that is not std's holds.
    globs: Vec<Range<usize>>,
    /// As [`Readers::aliases`]: a name and another for it.
    aliases: Vec<(String, String)>,
    ends: Vec<End>,
    /// The lines that look for Rust syntax.
    searches: Vec<(usize, usize)>,
    /// The innermost block.
    scope: Range<usize>,
    /// The type of the `impl` around, and whether that is of a trait.
    owner: Option<(String, bool)>,
    /// The type of the `impl` whose function is around.
    inside: Option<(String, bool)>,
    /// Test code.
    tests: Vec<Range<usize>>,
    /// A relative path starts in the package's directory in tests.
    stays: bool,
    /// Another file sees what is private here: it is a module of this one, or included.
    parent: bool,
    /// The modules with a body here, and the innermost of them.
    modules: BTreeSet<String>,
    depth: usize,
    /// As [`Readers::modules`] and [`Readers::uses`].
    apart: Vec<(PathBuf, PathBuf, bool)>,
    uses: Vec<(Moving, BTreeSet<String>)>,
    rust: PathBuf,
    /// How often each identifier is there.
    words: HashMap<String, usize>,
    /// A program here asks where its source is, or names a directory of it.
    own: bool,
    /// The strings that are only printed.
    shown: BTreeSet<usize>,
}

/// How far a value is followed.
const DEEP: usize = 13;
/// How many values one expression may have.
const MANY: usize = 512;
/// How many expressions are followed for one value. With more, or more than [`MANY`] branches,
/// its strings are only found.
const STEPS: usize = 20_000;
/// How many strings and names are looked at in the code that is not followed.
const SPARE: usize = 200_000;
/// Macros that end the program or the branch.
const ENDING: [&str; 4] = ["panic", "todo", "unimplemented", "unreachable"];

/// Methods that give the path or the list they are called on.
const SAME: [&str; 24] = [
    "as_os_str",
    "as_path",
    "as_ref",
    "as_str",
    "borrow",
    "canonicalize",
    "clone",
    "cloned",
    "copied",
    "display",
    "expect",
    "into",
    "into_iter",
    "into_owned",
    "iter",
    "to_owned",
    "to_path_buf",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_vec",
    "unwrap",
    "unwrap_or_default",
    "as_slice",
];
/// Macros that write their arguments for a reader.
const PRINTS: [&str; 13] = [
    "debug",
    "eprint",
    "eprintln",
    "error",
    "info",
    "panic",
    "print",
    "println",
    "todo",
    "trace",
    "unimplemented",
    "unreachable",
    "warn",
];
/// Methods that read the file or directory a path names.
const READING: [&str; 7] = [
    "exists",
    "is_dir",
    "is_file",
    "metadata",
    "read_dir",
    "symlink_metadata",
    "try_exists",
];
/// Methods that give each element to a closure.
const EACH: [&str; 9] = [
    "all",
    "any",
    "filter",
    "filter_map",
    "find",
    "flat_map",
    "for_each",
    "map",
    "position",
];

impl<'a> Code<'a> {
    fn of(text: &'a str, file: &syn::File, home: &Home<'_>, others: &Readers) -> Code<'a> {
        let mut code = Code {
            text,
            scope: 0..text.len(),
            rust: home.rust.to_path_buf(),
            ..Code::default()
        };
        if home.test || others.testing.contains(home.rust) {
            code.tests.push(0..text.len());
        }
        words(text.parse().unwrap_or_default(), &mut code.words);
        code.parent = code.words.contains_key("include");
        code.visit_file(file);
        let mut literals = Vec::new();
        strings(text.parse().unwrap_or_default(), &mut literals);
        // It may read what is in a directory of the project in a way that is not followed.
        let directory = |value: &str| {
            // `src/{name}.rs` names one too.
            let (value, hole) = value.split_once('{').map_or((value, ""), |(dir, hole)| {
                (dir.rsplit_once('/').map_or("", |(dir, _)| dir), hole)
            });
            let value = value.trim_matches('/');
            ((hole.is_empty() || names_rust(hole))
                && !value.is_empty()
                && !value.contains(char::is_whitespace))
                && [home.dir.old.as_path(), Path::new("")]
                    .into_iter()
                    .filter_map(|dir| paths::normalize(&dir.join(value)))
                    .filter(|dir| dir != &home.dir.old && !dir.as_os_str().is_empty())
                    .any(|dir| matches!((home.find)(&dir), Some(Target::Directory)))
        };
        code.own |= literals.iter().any(|(value, place, _)| {
            (value == "CARGO_MANIFEST_DIR" || directory(value)) && !code.is_test(place.start)
        });
        for call in std::mem::take(&mut code.paths) {
            let call = code.call(call);
            code.calls.extend(call);
        }
        code
    }

    /// The function that `call` is of, once every `use` is known.
    fn call(&self, call: Called) -> Option<Call> {
        let mut parts = call.parts;
        let (binding, hidden) = self.binding(parts.first()?, call.at, parts.len() == 1);
        // What a variable holds is not known, but it may well be the function of its name.
        let unsure = hidden || matches!(binding, Some(Binding::Variable));
        if let Some(Binding::Import(path)) = binding {
            parts.splice(..1, path.iter().cloned());
        }
        let name = parts.pop()?;
        let typed = |name: &String| name.starts_with(|ch: char| ch.is_ascii_uppercase());
        let key = match parts.pop_if(|part| typed(part)) {
            Some(owner) if owner == "Self" => format!("{}::{name}", call.owner?),
            Some(owner) => format!("{owner}::{name}"),
            None => name,
        };
        // A module with a body here is no other file's.
        let above = parts.iter().all(|one| one == "super") && parts.len() <= call.depth;
        let root = parts == ["crate"]
            && (self.rust.file_name()).is_some_and(|name| name == "lib.rs" || name == "main.rs");
        let here =
            |module: &String| above || root || module == "self" || self.modules.contains(module);
        Some(Call {
            key,
            module: parts.pop().filter(|module| !here(module)),
            given: call.given,
            at: call.at,
            unsure,
        })
    }

    /// What the name that a path starts with is at `at`. `alone` if it is the whole path:
    /// only then it may be a function or a variable. And whether a `*` further in may give the
    /// name too, and would hide it.
    fn binding(&self, name: &str, at: usize, alone: bool) -> (Option<Binding<'_>>, bool) {
        let around = |scope: &&Range<usize>| scope.contains(&at);
        let mut bodies: Vec<_> = self.bodies.iter().filter(around).collect();
        bodies.sort_by_key(|body| std::cmp::Reverse(body.start));
        let mut starts = bodies.iter().map(|body| body.start).chain([0]);
        // A module does not see what the one around it has, but by `use super::*`.
        let mut end = usize::MAX;
        loop {
            let Some(start) = starts.next() else {
                return (None, false);
            };
            let near =
                |scope: &Range<usize>| scope.contains(&at) && (start..end).contains(&scope.start);
            let imports = self.imports.get(name).into_iter().flatten();
            let imports = (imports.filter(|(_, scope)| near(scope)))
                .map(|(path, scope)| (scope.start, Binding::Import(path)));
            let bound = self.bound.get(name).filter(|_| alone).into_iter().flatten();
            let bound = (bound.filter(|scope| near(scope))).map(|one| (one.start, Binding::Here));
            let names = self.names.get(name).filter(|_| alone).into_iter().flatten();
            let names = (names.filter(|one| near(&one.scope)))
                .map(|one| (one.scope.start, Binding::Variable));
            let inner = imports.chain(bound).chain(names);
            if let Some((start, found)) = inner.max_by_key(|(start, _)| *start) {
                let hidden = |scope: &Range<usize>| scope.contains(&at) && scope.start > start;
                return (Some(found), self.globs.iter().any(hidden));
            }
            if !self.outward.iter().any(near) {
                return (None, false);
            }
            end = start;
        }
    }

    fn is_test(&self, at: usize) -> bool {
        self.tests.iter().any(|test| test.contains(&at))
    }

    /// The name `name` at `at`: the innermost, and the last before it.
    fn meant(&self, name: &str, at: usize) -> Option<&Name> {
        (self.names.get(name)?.iter())
            .filter(|one| one.scope.contains(&at))
            .max_by_key(|one| one.scope.start)
    }

    /// What the file's own functions read of what they are given.
    fn readers(&self, home: &Home<'_>, others: &Readers) -> HashMap<String, Vec<Read>> {
        let mut own: HashMap<String, Vec<Read>> = HashMap::new();
        // A name of two functions is not one to go by.
        let mut twice = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for function in &self.functions {
            if !seen.insert(&function.key) {
                twice.insert(&function.key);
            }
        }
        // Each round follows one more call.
        self.spare.set(SPARE);
        for _ in 0..4 {
            let mut more = false;
            for sink in self.sinks(&own, others) {
                let values = self.values(&sink.expr, sink.at, home, 0);
                let lost: BTreeSet<(usize, usize)> = (values.iter())
                    .filter_map(|value| match value {
                        Value::LostParam(function, index) => Some((*function, *index)),
                        _ => None,
                    })
                    .collect();
                for value in values {
                    let Value::Param {
                        function,
                        index,
                        dir,
                        unsure,
                        chosen,
                    } = value
                    else {
                        continue;
                    };
                    let name = &self.functions[function].key;
                    let from = match (&sink.from, dir) {
                        (Some(_), Some(_)) => continue,
                        (from, dir) => dir.or_else(|| from.clone()),
                    };
                    let read = Read {
                        index,
                        from,
                        walks: sink.walks,
                        unsure: sink.unsure || unsure || lost.contains(&(function, index)),
                        chosen: sink.chosen.or(chosen.then_some(sink.at)),
                    };
                    let known = own.entry(name.clone()).or_default();
                    if !twice.contains(name) && !known.contains(&read) {
                        known.push(read);
                        more = true;
                    }
                }
            }
            if !more {
                break;
            }
        }
        own
    }

    /// Every argument that is read, by std or by a function that reads what it is given.
    fn sinks(&self, own: &HashMap<String, Vec<Read>>, others: &Readers) -> Vec<Sink> {
        let mut all = self.reads.clone();
        let keys: HashMap<&str, Vec<&Function>> =
            (self.functions.iter()).fold(HashMap::new(), |mut keys, one| {
                keys.entry(&*one.key).or_default().push(one);
                keys
            });
        for call in &self.calls {
            let Call {
                key: name,
                given,
                at,
                ..
            } = call;
            let same = keys.get(&**name).filter(|_| call.module.is_none());
            let here = same.is_some();
            let reads = if here {
                own.get(name).map_or(&[][..], Vec::as_slice)
            } else {
                others.of(call)
            };
            // A function that calls itself goes on from what it was first given.
            let within = same.is_some_and(|all| all.iter().any(|one| one.body.contains(at)));
            for read in reads.iter().filter(|_| !within) {
                if let Some(expr) = given.get(read.index) {
                    all.push(Sink {
                        expr: expr.clone(),
                        at: *at,
                        index: read.index,
                        from: read.from.clone(),
                        walks: read.walks,
                        unsure: call.unsure || read.unsure,
                        chosen: read.chosen,
                        through: here.then(|| name.clone()),
                    });
                }
            }
        }
        all
    }

    /// The innermost function around `at`.
    fn around(&self, at: usize) -> Option<usize> {
        // They are in the order they start in, and one is in another or beside it.
        let after = self.functions.partition_point(|one| one.body.start <= at);
        let mut around = after.checked_sub(1);
        while let Some(one) = around.filter(|&one| !self.functions[one].body.contains(&at)) {
            around = self.functions[one].outer;
        }
        around
    }

    fn walks(&self, own: &HashMap<String, Vec<Read>>, others: &Readers, home: &Home<'_>) -> Walks {
        let sinks = (self.sinks(own, others).into_iter()).filter(|sink| sink.walks);
        let walk = |sink: Sink| {
            let mut split = false;
            let values = self.values(&sink.expr, sink.at, home, 0).into_iter();
            let from = values.map(|value| match value {
                Value::Param { function, .. } => Origin::Caller(function),
                value => match self.based(value, sink.from.as_ref(), home) {
                    Some(place) if !place.unsure => {
                        let (kept, other) = (home.kept)(&place.at);
                        split |= other;
                        if kept > 0 {
                            Origin::Project
                        } else {
                            Origin::Elsewhere
                        }
                    }
                    _ => Origin::Elsewhere,
                },
            });
            let mut from: Vec<Origin> = from.collect();
            if sink.unsure {
                from.push(Origin::Elsewhere);
            }
            Walk {
                from,
                by: self.around(sink.at),
                through: sink.through,
                at: sink.at,
                split,
            }
        };
        let mut walks = Walks::default();
        for (number, one) in sinks.map(walk).enumerate() {
            if let Some(by) = one.by {
                walks.by.entry(by).or_default().push(number);
            }
            if let Some(through) = &one.through {
                (walks.through.entry(through.clone()).or_default()).push(number);
            }
            walks.all.push(one);
        }
        walks
    }

    fn known(&self) -> Known {
        let mut keys: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut used: HashMap<&str, usize> = HashMap::new();
        for (number, one) in self.functions.iter().enumerate() {
            keys.entry(&one.key).or_default().push(number);
            *used.entry(&one.name).or_default() += 1;
        }
        let mut known = Known {
            calls: HashMap::new(),
            callers: HashMap::new(),
            values: BTreeSet::new(),
        };
        for call in &self.calls {
            // One that is maybe here counts as a use of the name, for more than to call it.
            let Some(all) = keys.get(&*call.key).filter(|_| call.module.is_none()) else {
                continue;
            };
            let by = self.around(call.at);
            for &one in all {
                known.callers.entry(one).or_default().insert(by);
                if let Some(by) = by {
                    known.calls.entry(by).or_default().insert(one);
                }
            }
            if let Some(used) = used.get_mut(&*self.functions[all[0]].name) {
                *used += 1;
            }
        }
        for (number, one) in self.functions.iter().enumerate() {
            if self.words.get(&one.name) > used.get(&*one.name) {
                known.values.insert(number);
            }
        }
        known
    }

    /// Whether each directory walked for a test in the function `by` is the project's: those
    /// that the function and those it calls walk, also where a caller gives the directory. If
    /// there is none, that must hold for each of its callers.
    fn sure(
        &self,
        by: usize,
        walks: &Walks,
        known: &Known,
        others: &Readers,
        judged: &mut HashMap<usize, bool>,
    ) -> bool {
        if let Some(sure) = judged.get(&by) {
            return *sure;
        }
        // For one that calls itself.
        judged.insert(by, false);
        let all_known = |function: usize| {
            let one = &self.functions[function];
            !(one.public || known.values.contains(&function) || others.elsewhere(one, self))
        };
        let inside = if walks.above.contains(&by) {
            known.below(by)
        } else {
            BTreeSet::new()
        };
        let mut chosen: BTreeSet<usize> = (inside.iter())
            .flat_map(|by| walks.by.get(by).into_iter().flatten().copied())
            .collect();
        let sure = if chosen.is_empty() {
            let callers = known.callers.get(&by);
            all_known(by)
                && callers.is_some_and(|callers| {
                    (callers.iter()).all(|caller| {
                        caller.is_some_and(|one| {
                            one == by || self.sure(one, walks, known, others, judged)
                        })
                    })
                })
        } else {
            let mut next: Vec<usize> = chosen.iter().copied().collect();
            let mut sure = true;
            while let Some(one) = next.pop() {
                for from in &walks.all[one].from {
                    let function = match from {
                        Origin::Project => continue,
                        Origin::Elsewhere => {
                            sure = false;
                            continue;
                        }
                        Origin::Caller(function) => *function,
                    };
                    let key = &self.functions[function].key;
                    let callers = walks.through.get(key).map_or(&[][..], Vec::as_slice);
                    sure &= all_known(function) && !callers.is_empty();
                    next.extend(callers.iter().filter(|&&one| chosen.insert(one)));
                }
            }
            sure
        };
        judged.insert(by, sure);
        sure
    }

    /// Whether the code at `at` may have the text that is read: its function or a caller is in
    /// `reading`, those that lead to a read.
    fn sees(&self, at: usize, known: &Known, reading: &BTreeSet<usize>) -> bool {
        let Some(by) = self.around(at) else {
            return false;
        };
        let callers = known.callers.get(&by).into_iter().flatten().flatten();
        (std::iter::once(&by).chain(callers)).any(|one| reading.contains(one))
    }

    /// The path `value` is where the program reads it, `from` a directory or its own.
    fn based(&self, value: Value, from: Option<&Dir>, home: &Home<'_>) -> Option<Place> {
        match value {
            Value::Place(place) => from.is_none().then_some(place),
            Value::Text(literal) => {
                let top = Dir {
                    old: PathBuf::new(),
                    new: PathBuf::new(),
                };
                let dirs = match from {
                    Some(from) => vec![from.clone()],
                    None if literal.value.starts_with('/') => return None,
                    // Tests run in the package's directory, a program anywhere.
                    None if !self.stays || !self.is_test(literal.range.start) => return None,
                    None => vec![home.dir.clone(), top],
                };
                dirs.into_iter().find_map(|from| {
                    let at = from.join(&literal.value)?;
                    (home.find)(&at.old)?;
                    Some(Place {
                        at,
                        unsure: literal.unsure,
                        chosen: literal.chosen,
                        last: Some((literal.clone(), from)),
                    })
                })
            }
            Value::Param { .. } | Value::Lost(_) | Value::LostParam(..) | Value::Unknown => None,
        }
    }

    /// The directory that `value` is, also one that is not there where the tests run.
    fn directory(&self, value: Value, home: &Home<'_>) -> Option<Place> {
        let Value::Text(literal) = &value else {
            return self.based(value, None, home);
        };
        let literal = literal.clone();
        self.based(value, None, home).or_else(|| {
            let known = self.stays
                && self.is_test(literal.range.start)
                && !literal.unsure
                && !Path::new(&literal.value).has_root();
            Some(Place {
                at: home.dir.join(&literal.value).filter(|_| known)?,
                unsure: false,
                chosen: literal.chosen,
                last: Some((literal, home.dir.clone())),
            })
        })
    }

    fn joined(&self, left: Vec<Value>, right: &[Value], home: &Home<'_>) -> Vec<Value> {
        let before = left.len();
        let left = left.into_iter();
        let places: Vec<Place> = left.filter_map(|left| self.directory(left, home)).collect();
        let mut all = Vec::new();
        if places.len() < before {
            // The same name below another directory is another file.
            all.extend(right.iter().map(|right| match right {
                Value::Text(literal) | Value::Lost(literal) => Value::Lost(literal.clone()),
                Value::Param {
                    function, index, ..
                }
                | Value::LostParam(function, index) => Value::LostParam(*function, *index),
                Value::Place(_) | Value::Unknown => Value::Unknown,
            }));
        }
        // Each string that is only found, too.
        let most = all.len() + MANY.max(right.len());
        for left in places {
            for right in right {
                if all.len() < most {
                    all.push(join(left.clone(), right.clone()));
                }
            }
        }
        all
    }

    fn values(&self, expr: &Expr, at: usize, home: &Home<'_>, deep: usize) -> Vec<Value> {
        let unknown = vec![Value::Unknown];
        let loose = || self.loose(quote::ToTokens::to_token_stream(expr), at);
        if deep == 0 {
            self.steps.set(0);
            let all = self.by_row(expr, at, home);
            if self.steps.get() > STEPS {
                self.cut.set(true);
                return loose();
            }
            return all;
        }
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() > STEPS {
            return unknown;
        }
        if deep > DEEP {
            return loose();
        }
        let inner = |expr: &Expr| self.values(expr, at, home, deep + 1);
        match expr {
            Expr::Lit(lit) => match &lit.lit {
                Lit::Str(text) => vec![Value::Text(literal(text))],
                _ => unknown,
            },
            Expr::Reference(one) => inner(&one.expr),
            Expr::Paren(one) => inner(&one.expr),
            Expr::Group(one) => inner(&one.expr),
            Expr::Try(one) => inner(&one.expr),
            Expr::Unary(one) if matches!(one.op, syn::UnOp::Deref(_)) => inner(&one.expr),
            Expr::Array(list) => {
                let mut all: Vec<Value> = list.elems.iter().flat_map(inner).collect();
                all.truncate(MANY);
                all
            }
            Expr::Path(path) => match path.path.get_ident() {
                Some(name) => self.named(&name.to_string(), at, home, deep),
                // `Self::ROOT` and `crate::ROOT` are not followed.
                None => loose(),
            },
            Expr::Call(call) => {
                let name = called(&call.func);
                let name: Vec<&str> = name.iter().map(String::as_str).collect();
                match (&name[..], call.args.first()) {
                    (
                        [.., "Path", "new"]
                        | [.., "PathBuf" | "String" | "OsStr" | "OsString", "from" | "new"]
                        | ["Some" | "Ok"]
                        | [.., "canonicalize"],
                        Some(given),
                    ) => inner(given),
                    ([name], None) => {
                        let mut same = self.functions.iter().filter(|one| one.key == *name);
                        match (same.next(), same.next()) {
                            (
                                Some(Function {
                                    gives: Some(gives),
                                    body,
                                    ..
                                }),
                                None,
                            ) => self.values(gives, body.end.saturating_sub(1), home, deep + 1),
                            _ => unknown,
                        }
                    }
                    _ => loose(),
                }
            }
            Expr::MethodCall(call) => {
                let name = call.method.to_string();
                match name.as_str() {
                    "join" if call.args.len() == 1 => {
                        let left = inner(&call.receiver);
                        let before = self.steps.get();
                        let mut right = inner(&call.args[0]);
                        // The directory is known, whatever the name is. It costs a part, so
                        // this does not go on for ever.
                        if before <= STEPS && self.steps.get() > STEPS {
                            self.steps.set(before + STEPS / 8);
                            right = self.loose(quote::ToTokens::to_token_stream(&call.args[0]), at);
                        }
                        self.joined(left, &right, home)
                    }
                    "parent" => (inner(&call.receiver).into_iter())
                        .map(|value| match self.based(value, None, home) {
                            Some(place) => place.at.parent().map_or(Value::Unknown, |at| {
                                Value::Place(Place {
                                    at,
                                    last: None,
                                    unsure: place.unsure,
                                    chosen: place.chosen,
                                })
                            }),
                            None => Value::Unknown,
                        })
                        .collect(),
                    name if SAME.contains(&name) => inner(&call.receiver),
                    _ => loose(),
                }
            }
            Expr::Macro(call) => self.pasted_or_loose(&call.mac, at, home, deep),
            Expr::If(first) => {
                let mut all = Vec::new();
                let mut next = Some(first);
                while let Some(one) = next.take() {
                    if all.len() > MANY {
                        self.steps.set(STEPS + 1);
                        return unknown;
                    }
                    all.extend(self.ending(&one.then_branch, home, deep + 1));
                    match one.else_branch.as_ref().map(|(_, other)| &**other) {
                        // However many there are, none is deeper than the first.
                        Some(Expr::If(other)) => next = Some(other),
                        Some(other) => all.extend(inner(other)),
                        None => all.push(Value::Unknown),
                    }
                }
                chosen(all)
            }
            Expr::Match(one) => {
                let mut all = Vec::new();
                for arm in &one.arms {
                    if all.len() > MANY {
                        self.steps.set(STEPS + 1);
                        return unknown;
                    }
                    // The names of its pattern hold there.
                    let at = arm.body.span().byte_range().start;
                    all.extend(self.values(&arm.body, at, home, deep + 1));
                }
                chosen(all)
            }
            Expr::Return(_) | Expr::Break(_) | Expr::Continue(_) => Vec::new(),
            Expr::Block(one) if one.label.is_none() => self.ending(&one.block, home, deep + 1),
            Expr::Unsafe(one) => self.ending(&one.block, home, deep + 1),
            _ => loose(),
        }
    }

    /// What `expr` may be. Of `for (dir, name) in [(a, b), (c, d)]`, `dir` and `name` are never
    /// `a` and `d`.
    fn by_row(&self, expr: &Expr, at: usize, home: &Home<'_>) -> Vec<Value> {
        self.parts.borrow_mut().clear();
        let all = self.values(expr, at, home, 1);
        let parts: Vec<(usize, usize)> = self.parts.borrow().iter().copied().collect();
        let Some(list) = (parts.windows(2))
            .find(|pair| pair[0].0 == pair[1].0)
            .map(|pair| pair[0].0)
        else {
            return all;
        };
        let mut rows = Vec::new();
        self.past.set(false);
        // Each row takes a step at least. With too many, the caller does not use what is found.
        for row in 0.. {
            self.row.set(Some((list, row)));
            let more = self.values(expr, at, home, 1);
            if self.past.get() || self.steps.get() > STEPS {
                break;
            }
            rows.extend(more);
        }
        self.row.set(None);
        rows
    }

    /// What `block` gives at its end.
    fn ending(&self, block: &syn::Block, home: &Home<'_>, deep: usize) -> Vec<Value> {
        let Some(last) = block.stmts.last() else {
            return vec![Value::Unknown];
        };
        // What it declares is known there.
        let at = last.span().byte_range().start;
        match last {
            Stmt::Expr(Expr::Return(_) | Expr::Break(_) | Expr::Continue(_), _) => Vec::new(),
            Stmt::Macro(one) if ENDING.iter().any(|name| one.mac.path.is_ident(name)) => Vec::new(),
            Stmt::Expr(expr, None) => self.values(expr, at, home, deep),
            Stmt::Macro(one) if one.semi_token.is_none() => {
                self.pasted_or_loose(&one.mac, at, home, deep)
            }
            _ => vec![Value::Unknown],
        }
    }

    /// The strings in code that is not followed, and in what its names are given: it may give
    /// one of them.
    fn loose(&self, tokens: TokenStream, at: usize) -> Vec<Value> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        let mut next = vec![(tokens, at)];
        while let Some((tokens, at)) = next.pop() {
            let before = found.len();
            strings(tokens.clone(), &mut found);
            let mut inside = HashMap::new();
            words(tokens, &mut inside);
            let looked = found.len() - before + inside.len();
            self.spare.set(self.spare.get().saturating_sub(looked));
            if self.spare.get() == 0 {
                self.cut.set(true);
                return vec![Value::Unknown];
            }
            for name in inside.keys() {
                // An associated one may be that of any type.
                let owned = self.names.get(&format!("::{name}"));
                for known in (self.meant(name, at).into_iter()).chain(owned.into_iter().flatten()) {
                    let start = known.scope.start;
                    let part = match &known.source {
                        Source::Is(one) | Source::Each(one, _) | Source::Loose(one) => Some(one),
                        Source::Param(..) | Source::Unknown => None,
                    };
                    let place = part.map(|one| one.span().byte_range().start);
                    if !seen.insert((name.clone(), start, place)) {
                        continue;
                    }
                    let before = start.saturating_sub(1);
                    next.extend(part.map(|one| (quote::ToTokens::to_token_stream(one), before)));
                    let later = self.given.get(name).into_iter().flatten();
                    let later = later.filter(|(at, _)| known.scope.contains(at));
                    let later = later.map(|(at, one)| (quote::ToTokens::to_token_stream(one), *at));
                    next.extend(later);
                }
            }
        }
        // In the order of the text, whatever that of the names was.
        found.sort_by_key(|(_, range, _)| range.start);
        found.dedup_by_key(|(_, range, _)| range.start);
        let found = found.into_iter().map(|(value, range, line)| {
            Value::Text(Literal {
                value,
                lead: String::new(),
                range,
                line,
                unsure: true,
                chosen: false,
            })
        });
        std::iter::once(Value::Unknown).chain(found).collect()
    }

    fn loose_name(&self, name: &str, at: usize) -> Vec<Value> {
        name.parse()
            .map_or_else(|_| vec![Value::Unknown], |name| self.loose(name, at))
    }

    fn pasted_or_loose(
        &self,
        call: &syn::Macro,
        at: usize,
        home: &Home<'_>,
        deep: usize,
    ) -> Vec<Value> {
        if ENDING.iter().any(|name| call.path.is_ident(name)) {
            return Vec::new();
        }
        let all = self.pasted(call, at, home, deep);
        if matches!(all[..], [Value::Unknown]) {
            return self.loose(quote::ToTokens::to_token_stream(call), at);
        }
        all
    }

    /// `env!("CARGO_MANIFEST_DIR")`, and it with a path after it in `concat!` or `format!`.
    fn pasted(&self, call: &syn::Macro, at: usize, home: &Home<'_>, deep: usize) -> Vec<Value> {
        let unknown = vec![Value::Unknown];
        let Some(name) = call.path.segments.last().map(|last| last.ident.to_string()) else {
            return unknown;
        };
        let given = if name == "concat" || name == "vec" {
            use syn::punctuated::Punctuated;
            let list = Punctuated::<Expr, syn::Token![,]>::parse_terminated;
            let list = call.parse_body_with(list);
            list.map(|list| list.into_iter().collect())
                .unwrap_or_default()
        } else {
            arguments(call)
        };
        let inner = |expr: &Expr| self.values(expr, at, home, deep + 1);
        match (name.as_str(), &given[..]) {
            ("vec", _) => given.iter().flat_map(inner).take(MANY).collect(),
            ("env", [name, ..]) => match string(name) {
                Some(name) if name.value() == "CARGO_MANIFEST_DIR" => {
                    vec![Value::Place(Place {
                        at: home.dir.clone(),
                        last: None,
                        unsure: false,
                        chosen: false,
                    })]
                }
                _ => unknown,
            },
            ("concat", [first, rest]) => match string(rest) {
                Some(text) if text.value().starts_with('/') => {
                    self.joined(inner(first), &[Value::Text(literal(text))], home)
                }
                _ => unknown,
            },
            ("format", [form, rest @ ..]) => {
                let Some(text) = string(form) else {
                    return unknown;
                };
                let whole = text.value();
                let Some((hole, after)) =
                    (whole.strip_prefix('{')).and_then(|text| text.split_once("}/"))
                else {
                    return unknown;
                };
                let mut rest = rest.iter();
                let mut held = |hole: &str| -> Vec<Value> {
                    if hole.is_empty() {
                        rest.next().map_or_else(|| unknown.clone(), inner)
                    } else {
                        self.named(hole, at, home, deep)
                    }
                };
                let head = held(hole);
                if let Some(hole) = after
                    .strip_prefix('{')
                    .and_then(|text| text.strip_suffix('}'))
                {
                    let tail = held(hole);
                    return self.joined(head, &tail, home);
                }
                if after.contains(['{', '}']) {
                    return unknown;
                }
                let mut text = literal(text);
                text.lead = whole[..whole.len() - after.len()].to_string();
                text.value = after.to_string();
                self.joined(head, &[Value::Text(text)], home)
            }
            _ => unknown,
        }
    }

    /// What the name is at `at`: the last one that came before and is still known.
    fn named(&self, name: &str, at: usize, home: &Home<'_>, deep: usize) -> Vec<Value> {
        let Some(Name {
            source,
            scope,
            list: kept,
        }) = self.meant(name, at)
        else {
            return vec![Value::Unknown];
        };
        match source {
            Source::Is(expr) => self.values(expr, scope.start.saturating_sub(1), home, deep + 1),
            Source::Each(list, None) => {
                self.values(list, scope.start.saturating_sub(1), home, deep + 1)
            }
            Source::Each(list, Some(part)) => {
                let (place, list) = kept.get_or_init(|| {
                    let all = self.elements(list, scope.start.saturating_sub(1), 0);
                    (list.span().byte_range().start, all)
                });
                let Some(mut list) = list.as_deref() else {
                    return vec![Value::Unknown];
                };
                self.parts.borrow_mut().insert((*place, *part));
                if let Some((_, row)) = self.row.get().filter(|(at, _)| at == place) {
                    let Some(one) = list.get(row) else {
                        self.past.set(true);
                        return Vec::new();
                    };
                    list = std::slice::from_ref(one);
                }
                let parts = list.iter().map(|one| match bare(one) {
                    Expr::Tuple(tuple) => tuple.elems.iter().nth(*part),
                    _ => None,
                });
                parts
                    .flat_map(|part| match part {
                        Some(part) => {
                            self.values(part, scope.start.saturating_sub(1), home, deep + 1)
                        }
                        None => vec![Value::Unknown],
                    })
                    .take(MANY)
                    .collect()
            }
            Source::Param(function, index) => vec![Value::Param {
                function: *function,
                index: *index,
                dir: None,
                unsure: false,
                chosen: false,
            }],
            Source::Loose(_) | Source::Unknown => self.loose_name(name, at),
        }
    }

    /// The elements of a list that is written out.
    fn elements(&self, list: &Expr, at: usize, deep: usize) -> Option<Rc<[Expr]>> {
        if deep > DEEP {
            return None;
        }
        let kept = |open: proc_macro2::Span, all: &dyn Fn() -> Rc<[Expr]>| {
            let mut lists = self.lists.borrow_mut();
            Some(
                (lists.entry(open.byte_range().start))
                    .or_insert_with(all)
                    .clone(),
            )
        };
        match bare(list) {
            Expr::Array(list) => kept(list.bracket_token.span.open(), &|| {
                list.elems.iter().cloned().collect()
            }),
            Expr::MethodCall(call) if SAME.contains(&call.method.to_string().as_str()) => {
                self.elements(&call.receiver, at, deep + 1)
            }
            Expr::Macro(call) if call.mac.path.is_ident("vec") => {
                kept(call.mac.delimiter.span().open(), &|| {
                    arguments(&call.mac).into()
                })
            }
            Expr::Path(path) => {
                let name = path.path.get_ident()?.to_string();
                let known = self.meant(&name, at)?;
                match &known.source {
                    Source::Is(expr) => {
                        self.elements(expr, known.scope.start.saturating_sub(1), deep + 1)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn name(&mut self, name: String, start: usize, source: Source) {
        let scope = start..self.scope.end.max(start);
        (self.names.entry(name).or_default()).push(Name {
            scope,
            source,
            list: OnceCell::new(),
        });
    }

    /// The names of `pattern`, known from `start` on.
    fn pattern(&mut self, pattern: &Pat, start: usize, source: &Source) {
        match pattern {
            Pat::Ident(one) => {
                // One that changes later is not what it was first given.
                let source = match source {
                    source if one.subpat.is_none() && one.mutability.is_none() => source.clone(),
                    Source::Is(expr) | Source::Loose(expr) => Source::Loose(expr.clone()),
                    _ => Source::Unknown,
                };
                self.name(one.ident.to_string(), start, source);
            }
            Pat::Type(one) => self.pattern(&one.pat, start, source),
            Pat::Reference(one) => self.pattern(&one.pat, start, source),
            Pat::Paren(one) => self.pattern(&one.pat, start, source),
            Pat::Tuple(tuple) => {
                for (part, one) in tuple.elems.iter().enumerate() {
                    let source = match source {
                        Source::Each(list, None) if numbered(list).is_some() => {
                            match numbered(list).filter(|_| part == 1) {
                                Some(list) => Source::Each(list.clone(), None),
                                None => Source::Unknown,
                            }
                        }
                        Source::Each(list, None) => Source::Each(list.clone(), Some(part)),
                        Source::Is(whole) | Source::Loose(whole) => Source::Loose(whole.clone()),
                        _ => Source::Unknown,
                    };
                    self.pattern(one, start, &source);
                }
            }
            other => {
                struct Idents(Vec<String>);
                impl<'ast> Visit<'ast> for Idents {
                    fn visit_pat_ident(&mut self, one: &'ast syn::PatIdent) {
                        self.0.push(one.ident.to_string());
                        visit::visit_pat_ident(self, one);
                    }
                }
                let mut idents = Idents(Vec::new());
                idents.visit_pat(other);
                for name in idents.0 {
                    self.name(name, start, Source::Unknown);
                }
            }
        }
    }

    /// `name` may stand for each name in `whole`.
    fn alias(&mut self, name: &syn::Ident, whole: &syn::Type) {
        let mut inside = HashMap::new();
        words(quote::ToTokens::to_token_stream(whole), &mut inside);
        let name = name.to_string();
        let others = inside.into_keys().filter(|one| *one != name);
        (self.aliases).extend(others.map(|one| (one, name.clone())));
    }

    fn within(&mut self, scope: Range<usize>, visit: impl FnOnce(&mut Self)) {
        let old = std::mem::replace(&mut self.scope, scope);
        visit(self);
        self.scope = old;
    }

    fn function(&mut self, public: bool, signature: &syn::Signature, block: &syn::Block) {
        let body = block.span().byte_range();
        let number = self.functions.len();
        let given = (signature.inputs.iter()).filter_map(|one| match one {
            syn::FnArg::Typed(one) => Some(&*one.pat),
            syn::FnArg::Receiver(_) => None,
        });
        let given: Vec<&Pat> = given.collect();
        let mut inside = HashMap::new();
        words(quote::ToTokens::to_token_stream(block), &mut inside);
        // Of several ends, the system picks one.
        let several = inside.contains_key("cfg")
            && (quote::ToTokens::to_token_stream(block).to_string()).contains("# [cfg");
        let gives = match block.stmts.last() {
            // It may give another before its end.
            _ if inside.contains_key("return") || several => None,
            Some(Stmt::Expr(expr, None)) if signature.inputs.is_empty() => Some(expr.clone()),
            _ => None,
        };
        let name = signature.ident.to_string();
        let owner = self.owner.take();
        let outer = owner.clone().map(|owner| self.inside.replace(owner));
        let key = match (&owner, signature.receiver()) {
            (Some((owner, _)), Some(_)) => format!("{owner}.{name}"),
            (Some((owner, _)), None) => format!("{owner}::{name}"),
            (None, _) => name.clone(),
        };
        // `Guard::new` is called by both names, a method or a trait's function by one.
        let typed = (owner.as_ref())
            .filter(|(_, of_trait)| signature.receiver().is_none() && !of_trait)
            .map(|(owner, _)| owner.clone());
        let mut inside: BTreeSet<String> = inside.into_keys().collect();
        inside.extend(owner.iter().map(|(owner, _)| owner.clone()));
        self.uses.push(((name.clone(), typed), inside));
        let of_trait = owner.as_ref().is_some_and(|(_, of_trait)| *of_trait);
        let seen = public;
        let public = public && !self.is_test(body.start) || of_trait;
        let above = self.around(body.start);
        self.functions.push(Function {
            outer: above,
            name,
            key,
            public,
            seen,
            body: body.clone(),
            gives,
        });
        self.within(body.clone(), |code| {
            for (index, one) in given.into_iter().enumerate() {
                code.pattern(one, body.start, &Source::Param(number, index));
            }
            code.visit_block(block);
        });
        self.owner = owner;
        if let Some(outer) = outer {
            self.inside = outer;
        }
    }

    fn read(&mut self, expr: &Expr, walks: bool) {
        self.reads.push(Sink {
            at: expr.span().byte_range().start,
            index: 0,
            expr: expr.clone(),
            from: None,
            walks,
            unsure: false,
            chosen: None,
            through: None,
        });
    }

    fn slice(&self, expr: &Expr) -> &'a str {
        self.text.get(expr.span().byte_range()).unwrap_or("")
    }

    /// `x == "rs"` and `path.extension() == Some("rs")`.
    fn compared(&mut self, one: &syn::ExprBinary) {
        let equal = match one.op {
            syn::BinOp::Eq(_) => true,
            syn::BinOp::Ne(_) => false,
            _ => return,
        };
        let (other, end, some) = match (extension(&one.left), extension(&one.right)) {
            (None, Some(some)) => (&*one.left, &*one.right, some),
            (Some(some), None) => (&*one.right, &*one.left, some),
            _ => return,
        };
        let text = self.slice(other);
        let span = one.span().byte_range();
        let place = other.span().byte_range();
        let first = place.start == span.start;
        let not = if equal { "" } else { "!" };
        let (by, and) = if equal { ("==", "||") } else { ("!=", "&&") };
        let test = ".is_some_and(|end| end == \"rs\" || end == \"shiba\")";
        let change = match some {
            // What is in a variable is maybe needed later.
            1 if matches!(other, Expr::Path(_)) && !self.borrowed(other) => {
                let end = self.slice(end);
                let shiba = end.replace("\"rs\"", "\"shiba\"");
                (!end.contains("OsStr")).then(|| Change {
                    before: Some((span.start, "(".to_string())),
                    after: Some((span.end, format!(" {and} {text} {by} {shiba})"))),
                    copied: Some(place),
                    ..Change::default()
                })
            }
            1 if matches!(other, Expr::MethodCall(_) | Expr::Path(_)) => Some(if first {
                Change {
                    before: (!equal).then(|| (span.start, not.to_string())),
                    replace: Some((place.end..span.end, test.to_string())),
                    ..Change::default()
                }
            } else {
                Change {
                    replace: Some((span.start..place.start, not.to_string())),
                    after: Some((span.end, test.to_string())),
                    ..Change::default()
                }
            }),
            0 if quiet(other) => Some(Change {
                before: Some((span.start, "(".to_string())),
                after: Some((span.end, format!(" {and} {text} {by} \"shiba\")"))),
                copied: Some(place),
                ..Change::default()
            }),
            _ => None,
        };
        // Any other text `rs` is no file's end, unless the name says so.
        let tells =
            some > 0 || text.contains("ext") || text.contains("suffix") || self.ended(other);
        if tells {
            // `Some(OsStr::new("rs"))`: an extension is text in shiba.
            let wrapped = some == 1
                && self.slice(end) != "Some(\"rs\")"
                && text.trim_end_matches(')').ends_with(".extension(");
            self.ends.push(End {
                span,
                line: one.span().start().line,
                change,
                plain: wrapped.then(|| (end.span().byte_range(), "Some(\"rs\")".to_string())),
            });
        }
    }

    /// Whether `expr` is a variable with what `extension()` gave, which can be used again.
    fn borrowed(&self, expr: &Expr) -> bool {
        let Expr::Path(path) = expr else { return false };
        let name = path.path.get_ident().map(ToString::to_string);
        let known = name.and_then(|name| self.meant(&name, expr.span().byte_range().start));
        let Some(Source::Is(value)) = known.map(|one| &one.source) else {
            return false;
        };
        let value = self.slice(value);
        let owned = [
            "string", "owned", "into", "lossy", "case", "format", "String",
        ];
        value.contains(".extension()") && !owned.iter().any(|one| value.contains(one))
    }

    /// Whether `expr` is the name a closure gives to a path's extension.
    fn ended(&self, expr: &Expr) -> bool {
        let Expr::Path(path) = bare(expr) else {
            return false;
        };
        let Some(name) = path.path.get_ident() else {
            return false;
        };
        let at = path.span().byte_range().start;
        let known = self.meant(&name.to_string(), at);
        matches!(known.map(|one| &one.source), Some(Source::Is(expr) | Source::Each(expr, _))
            if self.slice(expr).contains(".extension()"))
    }

    fn method(&mut self, call: &ExprMethodCall) {
        let name = call.method.to_string();
        if READING.contains(&name.as_str()) && call.args.is_empty() {
            self.read(&call.receiver, name == "read_dir");
        }
        let first = call.args.first().and_then(string).map(syn::LitStr::value);
        if first.as_deref() == Some(".rs") {
            let text = self.slice(&call.receiver);
            let span = call.span().byte_range();
            if name == "ends_with" || name.starts_with("strip_") || name.starts_with("trim_") {
                let change = (name == "ends_with" && quiet(&call.receiver)).then(|| Change {
                    before: Some((span.start, "(".to_string())),
                    after: Some((span.end, format!(" || {text}.ends_with(\".shiba\"))"))),
                    copied: Some(call.receiver.span().byte_range()),
                    ..Change::default()
                });
                self.ends.push(End {
                    span,
                    line: call.method.span().start().line,
                    change,
                    plain: None,
                });
            }
        } else if SEARCHES.contains(&name.as_str())
            && (first.is_some_and(|text| is_rust(&text))
                || call.args.first().is_some_and(is_semicolon))
        {
            let method = call.method.span();
            (self.searches).push((method.byte_range().start, method.start().line));
        }
        // Only `self`'s type is known here.
        let own = matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident("self"));
        if let Some((owner, _)) = self.inside.as_ref().filter(|_| own) {
            self.calls.push(Call {
                key: format!("{owner}.{name}"),
                module: None,
                given: call.args.iter().cloned().collect(),
                at: call.span().byte_range().start,
                unsure: false,
            });
        }
    }

    /// Note the strings that `expr` gives as they are.
    fn show(&mut self, expr: &Expr) {
        let mut next = vec![expr];
        let end = |block: &'_ syn::Block| match block.stmts.last() {
            Some(Stmt::Expr(expr, None)) => Some(expr.clone()),
            _ => None,
        };
        let mut ends = Vec::new();
        while let Some(one) = next.pop() {
            match bare(one) {
                Expr::Lit(one) => {
                    self.shown.insert(one.span().byte_range().start);
                }
                Expr::If(one) => {
                    ends.extend(end(&one.then_branch));
                    next.extend(one.else_branch.as_ref().map(|(_, other)| &**other));
                }
                Expr::Block(one) => ends.extend(end(&one.block)),
                Expr::Match(one) => next.extend(one.arms.iter().map(|arm| &*arm.body)),
                _ => {}
            }
        }
        for one in &ends {
            self.show(one);
        }
    }

    /// A pattern `"rs"` at `range`.
    fn end_pattern(&mut self, range: Range<usize>, line: usize) {
        self.ends.push(End {
            span: range.clone(),
            line,
            change: Some(Change {
                replace: Some((range, "\"rs\" | \"shiba\"".to_string())),
                ..Change::default()
            }),
            plain: None,
        });
    }

    /// `Some("rs")` as a pattern, in tokens too: `matches!(end, Some("rs"))`.
    fn alternative(&mut self, tokens: TokenStream) {
        // The patterns are after the value.
        let comma =
            |token: &TokenTree| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ',');
        let tokens = tokens.into_iter().skip_while(|one| !comma(one));
        // A guard is code, too.
        let guard = |token: &TokenTree| matches!(token, TokenTree::Ident(word) if word == "if");
        let tokens: Vec<TokenTree> = tokens.take_while(|one| !guard(one)).collect();
        for pair in tokens.windows(2) {
            if let [TokenTree::Ident(word), TokenTree::Group(group)] = pair {
                if word == "Some" {
                    if let Some((text, range)) = crate::tree::one_literal(&group.stream()) {
                        if text == "rs" {
                            self.end_pattern(range, word.span().start().line);
                        }
                    }
                }
            }
        }
    }
}

/// The list that `enumerate` numbers in `expr`.
fn numbered(expr: &Expr) -> Option<&Expr> {
    match bare(expr) {
        Expr::MethodCall(call) if call.method == "enumerate" => Some(&call.receiver),
        _ => None,
    }
}

/// `values` as those of several branches, if there is more than one.
fn chosen(mut values: Vec<Value>) -> Vec<Value> {
    if values.len() > 1 {
        for value in &mut values {
            match value {
                Value::Place(Place { chosen, .. })
                | Value::Text(Literal { chosen, .. })
                | Value::Param { chosen, .. } => *chosen = true,
                Value::Lost(_) | Value::LostParam(..) | Value::Unknown => {}
            }
        }
    }
    values
}

fn join(left: Place, right: Value) -> Value {
    match right {
        Value::Text(literal) => match left.at.join(&literal.value) {
            Some(at) => Value::Place(Place {
                at,
                unsure: left.unsure || literal.unsure,
                chosen: left.chosen || literal.chosen,
                last: Some((literal, left.at)),
            }),
            None => Value::Unknown,
        },
        Value::Param {
            function,
            index,
            dir: None,
            ..
        } => Value::Param {
            function,
            index,
            dir: Some(left.at),
            unsure: left.unsure,
            chosen: left.chosen,
        },
        lost @ (Value::Lost(_) | Value::LostParam(..)) => lost,
        _ => Value::Unknown,
    }
}

/// Methods that look for text.
const SEARCHES: [&str; 16] = [
    "contains",
    "ends_with",
    "find",
    "match_indices",
    "matches",
    "replace",
    "rfind",
    "rsplit",
    "rsplit_once",
    "split",
    "split_once",
    "splitn",
    "starts_with",
    "strip_prefix",
    "strip_suffix",
    "trim_start_matches",
];

/// Whether `text` looks like a piece of Rust.
fn is_rust(text: &str) -> bool {
    const SIGNS: [&str; 10] = [
        "::", ";", "|", "!(", "#[", "=>", "->", ".await", "&mut", "r#",
    ];
    const WORDS: [&str; 16] = [
        "async",
        "const",
        "enum",
        "extern",
        "fn",
        "impl",
        "let",
        "loop",
        "macro_rules",
        "match",
        "mod",
        "pub",
        "static",
        "struct",
        "unsafe",
        "use",
    ];
    let mut words = text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
    // `println!`
    let call = (text.split('!').rev().skip(1)).any(|before| {
        before.ends_with(|ch: char| ch.is_ascii_lowercase()) && !before.contains(' ')
    });
    call || SIGNS.iter().any(|sign| text.contains(sign))
        || text.contains(' ') && words.any(|word| WORDS.contains(&word))
}

fn is_semicolon(expr: &Expr) -> bool {
    matches!(bare(expr), Expr::Lit(syn::ExprLit { lit: Lit::Char(one), .. }) if one.value() == ';')
}

fn literal(text: &syn::LitStr) -> Literal {
    Literal {
        value: text.value(),
        lead: String::new(),
        range: text.span().byte_range(),
        line: text.span().start().line,
        unsure: false,
        chosen: false,
    }
}

fn string(expr: &Expr) -> Option<&syn::LitStr> {
    match bare(expr) {
        Expr::Lit(syn::ExprLit {
            lit: Lit::Str(text),
            ..
        }) => Some(text),
        _ => None,
    }
}

/// `expr` without `&` and brackets.
fn bare(expr: &Expr) -> &Expr {
    match expr {
        Expr::Reference(one) => bare(&one.expr),
        Expr::Paren(one) => bare(&one.expr),
        Expr::Group(one) => bare(&one.expr),
        _ => expr,
    }
}

/// In how many `Some`s `expr` has the text `rs`, if it is that.
fn extension(expr: &Expr) -> Option<usize> {
    if let Some(text) = string(expr) {
        return (text.value() == "rs").then_some(0);
    }
    if let Expr::MethodCall(call) = bare(expr) {
        let same = ["as_ref", "into", "to_owned", "to_string"];
        let same = call.args.is_empty() && same.iter().any(|one| call.method == one);
        return extension(&call.receiver).filter(|_| same);
    }
    let Expr::Call(call) = bare(expr) else {
        return None;
    };
    let name = called(&call.func);
    let name: Vec<&str> = name.iter().map(String::as_str).collect();
    let inner = call.args.first().filter(|_| call.args.len() == 1)?;
    match name[..] {
        [.., "Some"] => extension(inner).map(|some| some + 1),
        [.., "OsStr" | "OsString" | "String" | "Cow", "new" | "from"] => extension(inner),
        _ => None,
    }
}

/// The names of the path a call is of.
fn called(function: &Expr) -> Vec<String> {
    match function {
        Expr::Path(path) => (path.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether `expr` may be written twice: it changes and moves nothing.
fn quiet(expr: &Expr) -> bool {
    const QUIET: [&str; 9] = [
        "as_ref",
        "as_str",
        "display",
        "file_name",
        "path",
        "to_lowercase",
        "to_str",
        "to_string",
        "to_string_lossy",
    ];
    match expr {
        Expr::Path(_) => true,
        Expr::Field(one) => matches!(one.member, Member::Named(_)) && quiet(&one.base),
        Expr::Unary(one) => matches!(one.op, syn::UnOp::Deref(_)) && quiet(&one.expr),
        Expr::Paren(one) => quiet(&one.expr),
        Expr::MethodCall(call) if call.args.is_empty() => {
            let name = call.method.to_string();
            // What `as_ref` or `to_str` gives is borrowed.
            let borrowed = matches!(&*call.receiver, Expr::MethodCall(inner)
                if inner.method == "as_ref" || inner.method == "to_str");
            (QUIET.contains(&name.as_str()) || name == "unwrap" && borrowed)
                && quiet(&call.receiver)
        }
        _ => false,
    }
}

/// Whether an attribute makes what it is on test code.
fn tests(attribute: &syn::Attribute) -> bool {
    let name = attribute.path().segments.last();
    let name = name.map_or(String::new(), |last| last.ident.to_string());
    if name != "cfg" {
        return name.contains("test");
    }
    let mut found = HashMap::new();
    words(
        quote::ToTokens::to_token_stream(&attribute.meta),
        &mut found,
    );
    found.contains_key("test") && !found.contains_key("not") && !found.contains_key("any")
}

impl<'ast> Visit<'ast> for Code<'_> {
    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let public = !matches!(item.vis, syn::Visibility::Inherited);
        if item.attrs.iter().any(tests) {
            self.tests.push(item.span().byte_range());
        }
        let bound = self.bound.entry(item.sig.ident.to_string());
        bound.or_default().push(self.scope.clone());
        self.function(public, &item.sig, &item.block);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let public = !matches!(item.vis, syn::Visibility::Inherited);
        if item.attrs.iter().any(tests) {
            self.tests.push(item.span().byte_range());
        }
        self.function(public, &item.sig, &item.block);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        let start = self.scope.start;
        self.name(
            item.ident.to_string(),
            start,
            Source::Is((*item.expr).clone()),
        );
        visit::visit_item_const(self, item);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        // Not a name on its own.
        let name = format!("::{}", item.ident);
        self.name(name, self.scope.start, Source::Loose(item.expr.clone()));
        visit::visit_impl_item_const(self, item);
    }

    fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
        if let Some((_, expr)) = &item.default {
            let name = format!("::{}", item.ident);
            self.name(name, self.scope.start, Source::Loose(expr.clone()));
        }
        visit::visit_trait_item_const(self, item);
    }

    fn visit_expr_assign(&mut self, one: &'ast syn::ExprAssign) {
        let at = one.span().byte_range().start;
        let mut next = vec![(&*one.left, &*one.right)];
        while let Some((left, right)) = next.pop() {
            match (left, bare(right)) {
                (Expr::Path(path), _) => {
                    if let Some(name) = path.path.get_ident() {
                        let given = self.given.entry(name.to_string()).or_default();
                        given.push((at, right.clone()));
                    }
                }
                (Expr::Tuple(left), Expr::Tuple(right))
                    if left.elems.len() == right.elems.len() =>
                {
                    next.extend(left.elems.iter().zip(&right.elems));
                }
                (Expr::Tuple(left), _) => next.extend(left.elems.iter().map(|one| (one, right))),
                (Expr::Array(left), _) => next.extend(left.elems.iter().map(|one| (one, right))),
                _ => {}
            }
        }
        visit::visit_expr_assign(self, one);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        let start = self.scope.start;
        self.name(
            item.ident.to_string(),
            start,
            Source::Is((*item.expr).clone()),
        );
        visit::visit_item_static(self, item);
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let whole = item.span().byte_range();
        if item.attrs.iter().any(tests) {
            self.tests.push(whole.clone());
        }
        if item.content.is_none() {
            self.parent = true;
            let dir = self.rust.parent().unwrap_or(Path::new(""));
            let stem = self.rust.file_stem().unwrap_or_default();
            let flat = stem == "mod" || stem == "lib" || stem == "main" || dir.ends_with("tests");
            let below = if flat {
                dir.to_path_buf()
            } else {
                dir.join(stem)
            };
            let path = item.attrs.iter().find(|one| one.path().is_ident("path"));
            let name = item.ident.to_string();
            let files = match path.and_then(|path| path.meta.require_name_value().ok()) {
                Some(path) => vec![string(&path.value).map(|text| dir.join(text.value()))],
                None => vec![
                    Some(below.join(format!("{name}.rs"))),
                    Some(below.join(&name).join("mod.rs")),
                ],
            };
            let test = self.is_test(whole.start);
            for file in files
                .into_iter()
                .flatten()
                .filter_map(|file| paths::normalize(&file))
            {
                self.apart.push((self.rust.clone(), file, test));
            }
            return;
        }
        self.modules.insert(item.ident.to_string());
        self.bodies.push(whole.clone());
        self.depth += 1;
        self.within(whole, |code| visit::visit_item_mod(code, item));
        self.depth -= 1;
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let owner = match &*item.self_ty {
            syn::Type::Path(path) => path.path.segments.last().map(|last| last.ident.to_string()),
            _ => None,
        };
        let owner = (
            owner.unwrap_or_else(|| "_".to_string()),
            item.trait_.is_some(),
        );
        let outer = self.owner.replace(owner);
        visit::visit_item_impl(self, item);
        self.owner = outer;
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(block.span().byte_range(), |code| {
            visit::visit_block(code, block);
        });
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let end = local.span().byte_range().end;
        let init = local.init.as_ref().map(|init| &*init.expr);
        if let (Some(Expr::Closure(closure)), Pat::Ident(name)) = (init, &local.pat) {
            let number = self.functions.len();
            let body = closure.body.span().byte_range();
            let outer = self.around(body.start);
            self.functions.push(Function {
                outer,
                name: name.ident.to_string(),
                key: name.ident.to_string(),
                public: false,
                seen: false,
                body: body.clone(),
                gives: None,
            });
            let bound = self.bound.entry(name.ident.to_string());
            (bound.or_default()).push(end..self.scope.end.max(end));
            self.within(body.clone(), |code| {
                for (index, one) in closure.inputs.iter().enumerate() {
                    code.pattern(one, body.start, &Source::Param(number, index));
                }
                code.visit_expr(&closure.body);
            });
            return;
        }
        visit::visit_local(self, local);
        let source = init.map_or(Source::Unknown, |init| Source::Is(init.clone()));
        self.pattern(&local.pat, end, &source);
    }

    fn visit_expr_for_loop(&mut self, one: &'ast syn::ExprForLoop) {
        self.visit_expr(&one.expr);
        let body = one.body.span().byte_range();
        self.within(body.clone(), |code| {
            let source = Source::Each((*one.expr).clone(), None);
            code.pattern(&one.pat, body.start, &source);
            code.visit_block(&one.body);
        });
    }

    fn visit_expr_closure(&mut self, one: &'ast syn::ExprClosure) {
        let body = one.body.span().byte_range();
        self.within(body.clone(), |code| {
            for given in &one.inputs {
                code.pattern(given, body.start, &Source::Unknown);
            }
            code.visit_expr(&one.body);
        });
    }

    fn visit_expr_if(&mut self, one: &'ast syn::ExprIf) {
        self.within(
            one.cond.span().byte_range().start..one.then_branch.span().byte_range().end,
            |code| {
                code.visit_expr(&one.cond);
                code.visit_block(&one.then_branch);
            },
        );
        if let Some((_, other)) = &one.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, one: &'ast syn::ExprWhile) {
        self.within(
            one.cond.span().byte_range().start..one.body.span().byte_range().end,
            |code| {
                code.visit_expr(&one.cond);
                code.visit_block(&one.body);
            },
        );
    }

    fn visit_expr_let(&mut self, one: &'ast syn::ExprLet) {
        visit::visit_expr_let(self, one);
        let start = one.span().byte_range().end;
        match &*one.pat {
            // `if let Some(end) = path.extension()`
            Pat::TupleStruct(some)
                if some.path.is_ident("Some")
                    && some.elems.len() == 1
                    && self.slice(&one.expr).contains(".extension()") =>
            {
                let source = Source::Each((*one.expr).clone(), None);
                self.pattern(&some.elems[0], start, &source);
            }
            pattern => self.pattern(pattern, start, &Source::Unknown),
        }
    }

    fn visit_expr_match(&mut self, one: &'ast syn::ExprMatch) {
        if self.slice(&one.expr).contains(".extension()") || self.ended(&one.expr) {
            for arm in &one.arms {
                let cases: Vec<&Pat> = match &arm.pat {
                    Pat::Or(all) => all.cases.iter().collect(),
                    one => vec![one],
                };
                for case in cases {
                    if let Pat::Lit(syn::ExprLit {
                        lit: Lit::Str(text),
                        ..
                    }) = case
                    {
                        if text.value() == "rs" {
                            self.end_pattern(text.span().byte_range(), text.span().start().line);
                        }
                    }
                }
            }
        }
        visit::visit_expr_match(self, one);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let whole = arm.span().byte_range();
        self.within(whole.clone(), |code| {
            code.pattern(&arm.pat, whole.start, &Source::Unknown);
            visit::visit_arm(code, arm);
        });
    }

    fn visit_pat_tuple_struct(&mut self, one: &'ast syn::PatTupleStruct) {
        if let (true, Some(Pat::Lit(lit)), 1) = (
            one.path.is_ident("Some"),
            one.elems.first(),
            one.elems.len(),
        ) {
            if let Lit::Str(text) = &lit.lit {
                if text.value() == "rs" {
                    self.end_pattern(text.span().byte_range(), text.span().start().line);
                }
            }
        }
        visit::visit_pat_tuple_struct(self, one);
    }

    fn visit_expr_binary(&mut self, one: &'ast syn::ExprBinary) {
        self.compared(one);
        visit::visit_expr_binary(self, one);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        self.method(call);
        let name = call.method.to_string();
        self.visit_expr(&call.receiver);
        // `path.extension().is_some_and(|end| end == "rs")`
        let each = EACH.contains(&name.as_str()) || name.starts_with("is_some") || name == "map_or";
        for one in &call.args {
            let Expr::Closure(closure) = one else {
                self.visit_expr(one);
                continue;
            };
            let body = closure.body.span().byte_range();
            self.within(body.clone(), |code| {
                let source = if each {
                    Source::Each((*call.receiver).clone(), None)
                } else {
                    Source::Unknown
                };
                for given in &closure.inputs {
                    code.pattern(given, body.start, &source);
                }
                code.visit_expr(&closure.body);
            });
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        let name = called(&call.func);
        let parts: Vec<&str> = name.iter().map(String::as_str).collect();
        if let Some(first) = call.args.first() {
            match parts[..] {
                [.., "read_dir"] | [.., "WalkDir", "new"] => self.read(first, true),
                [.., "fs", "read" | "read_to_string" | "metadata" | "symlink_metadata" | "exists" | "copy"
                | "canonicalize"]
                | ["read_to_string"]
                | [.., "File", "open"] => self.read(first, false),
                _ => {}
            }
        }
        self.paths.push(Called {
            parts: name,
            owner: self.inside.as_ref().map(|(owner, _)| owner.clone()),
            depth: self.depth,
            given: call.args.iter().cloned().collect(),
            at: call.span().byte_range().start,
        });
        visit::visit_expr_call(self, call);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut pending = vec![(Vec::new(), &item.tree)];
        while let Some((mut path, tree)) = pending.pop() {
            let (last, name) = match tree {
                syn::UseTree::Path(one) => {
                    path.push(one.ident.to_string());
                    pending.push((path, &one.tree));
                    continue;
                }
                syn::UseTree::Group(all) => {
                    pending.extend(all.items.iter().map(|one| (path.clone(), one)));
                    continue;
                }
                syn::UseTree::Glob(_) => {
                    if path == ["super"] {
                        self.outward.push(self.scope.clone());
                    } else if path.first().is_none_or(|first| first != "std") {
                        self.globs.push(self.scope.clone());
                    }
                    continue;
                }
                syn::UseTree::Name(one) => (one.ident.to_string(), one.ident.to_string()),
                syn::UseTree::Rename(one) => (one.ident.to_string(), one.rename.to_string()),
            };
            // `use a::b::{self}` is `b`.
            if last != "self" {
                path.push(last);
            }
            let name = if name == "self" {
                path.last().cloned()
            } else {
                Some(name)
            };
            if let (Some(name), Some(last)) = (&name, path.last()) {
                if name != last && name != "_" {
                    self.aliases.push((last.clone(), name.clone()));
                }
            }
            if let Some(name) = name.filter(|_| path.len() > 1) {
                let all = self.imports.entry(name).or_default();
                all.push((path, self.scope.clone()));
            }
        }
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.alias(&item.ident, &item.ty);
    }

    fn visit_impl_item_type(&mut self, item: &'ast syn::ImplItemType) {
        self.alias(&item.ident, &item.ty);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if let Some(name) = &item.ident {
            let mut inside = HashMap::new();
            words(item.mac.tokens.clone(), &mut inside);
            (self.uses).push(((name.to_string(), None), inside.into_keys().collect()));
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.own |= call.path.is_ident("file") && !self.is_test(call.span().byte_range().start);
        let last = call.path.segments.last();
        let prints = last.is_some_and(|last| PRINTS.iter().any(|name| last.ident == name));
        for one in arguments(call) {
            if prints {
                self.show(&one);
            }
            // What is parsed here lives as long as this call only.
            Code::visit_expr(self, &one);
        }
        if last.is_some_and(|last| last.ident == "matches" || last.ident == "assert_matches") {
            self.alternative(call.tokens.clone());
        }
    }
}
