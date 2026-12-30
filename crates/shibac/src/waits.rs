//! Waits for what a shiba package's function gives. Shiba has no `async`, so where that is a
//! plain value there is nothing to wait for, and the check refuses the `.wait_task()`. It is
//! dropped only where every type in the value is known to hold no work.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_ast::{
    FnDecl, GenericParam, Item, ItemKind, StructKind, Type, TypeKind, UseDecl, VariantKind,
};
use shiba_diag::{codes, ErrorSink};
use shiba_lexer::{tokenize, Punct, Token, TokenKind};
use shiba_parser::parse_file;
use shiba_rsimport::{Finding, Imported, Kind};
use shiba_span::{FileId, SourceMap, Span};

use crate::port::Checked;
use crate::report::Report;

const WAIT: &str = "wait_task";

/// Types of `std` that are values, or hold only what is named with them.
const VALUES: &[&str] = &[
    "bool",
    "char",
    "str",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "f32",
    "f64",
    "String",
    "Vec",
    "VecDeque",
    "Option",
    "Result",
    "Box",
    "Rc",
    "Arc",
    "Cow",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "PathBuf",
    "Path",
    "OsString",
    "OsStr",
    "Value",
    "Duration",
    "Instant",
    "SystemTime",
    "Ordering",
    "PhantomData",
];

/// A wait that may go.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Done {
    file: PathBuf,
    /// The bytes from the call's end to the wait's.
    from: usize,
    to: usize,
    line: usize,
    name: String,
    gives: String,
}

/// What the packages that were there before say of their types and functions.
#[derive(Default)]
struct Known {
    /// By name, the types that each type of that name holds.
    types: HashMap<String, Vec<Holds>>,
    /// Functions that are not the same in every build.
    varied: BTreeSet<String>,
    /// Names of a `use` that are not.
    brought: BTreeSet<String>,
}

struct Holds {
    parameters: BTreeSet<String>,
    types: Vec<Type>,
}

fn parse(text: &str) -> Option<shiba_ast::File> {
    let mut sources = SourceMap::new();
    let id = sources.add_file("", text);
    let mut sink = ErrorSink::new();
    let tokens = tokenize(id, text, &mut sink);
    let file = parse_file(id, text, &tokens, &mut sink);
    (!sink.has_errors()).then_some(file)
}

fn varies(item: &Item) -> bool {
    item.attrs
        .iter()
        .any(|attr| attr.name.name.as_str() == "cfg")
}

impl Known {
    fn add(&mut self, items: &[Item], within: bool) {
        for item in items {
            let varied = within || varies(item);
            let mut function = |one: &FnDecl| {
                if varied {
                    self.varied.insert(one.name.name.as_str().to_string());
                }
            };
            let (name, generics, types) = match &item.kind {
                ItemKind::Fn(one) => {
                    function(one);
                    continue;
                }
                ItemKind::Impl(one) => {
                    self.add(&one.members, varied);
                    continue;
                }
                ItemKind::Trait(one) => {
                    self.add(&one.members, varied);
                    continue;
                }
                ItemKind::Mod(one) => {
                    self.add(&one.items, varied);
                    continue;
                }
                ItemKind::Struct(one) => {
                    let types = match &one.kind {
                        StructKind::Named(fields) | StructKind::Tuple(fields) => {
                            fields.iter().map(|field| field.ty.clone()).collect()
                        }
                        StructKind::Unit => Vec::new(),
                    };
                    (&one.name, &one.generics, types)
                }
                ItemKind::Enum(one) => {
                    let types = one.variants.iter().flat_map(|variant| match &variant.kind {
                        VariantKind::Unit => Vec::new(),
                        VariantKind::Tuple(types) => types.clone(),
                        VariantKind::Struct(fields) => {
                            fields.iter().map(|field| field.ty.clone()).collect()
                        }
                    });
                    (&one.name, &one.generics, types.collect())
                }
                ItemKind::TypeAlias(one) => {
                    (&one.name, &one.generics, one.ty.iter().cloned().collect())
                }
                _ => continue,
            };
            let holds = Holds {
                parameters: parameters(generics),
                types,
            };
            let name = name.name.as_str().to_string();
            self.types.entry(name).or_default().push(holds);
        }
    }

    /// Whether a value of `ty` holds no work, as far as names tell. What is not known may.
    fn is_plain(&self, ty: &Type, own: &BTreeSet<String>, seen: &mut BTreeSet<String>) -> bool {
        match &ty.kind {
            TypeKind::Never => true,
            TypeKind::Ref(_, _, of) | TypeKind::Array(of, _) => self.is_plain(of, own, seen),
            TypeKind::ArrayInfer(of) | TypeKind::Slice(of) => self.is_plain(of, own, seen),
            TypeKind::Tuple(all) => all.iter().all(|one| self.is_plain(one, own, seen)),
            TypeKind::Dyn(bounds, _) => {
                let names = bounds.iter().filter_map(|bound| bound.path.segments.last());
                let names: Vec<&str> = names.map(|name| name.name.as_str()).collect();
                names.contains(&"Error")
                    && (names.iter()).all(|name| ["Error", "Send", "Sync"].contains(name))
            }
            TypeKind::Path(path, given) => {
                if !given.iter().all(|one| self.is_plain(one, own, seen)) {
                    return false;
                }
                let names: Vec<&str> = (path.segments.iter())
                    .map(|part| part.name.as_str())
                    .collect();
                let [head, .., name] = names.as_slice() else {
                    let [name] = names.as_slice() else {
                        return false;
                    };
                    return own.contains(*name) || self.is_known(name, true, seen);
                };
                self.is_known(name, *head == "std", seen)
            }
            _ => false,
        }
    }

    fn is_known(&self, name: &str, of_std: bool, seen: &mut BTreeSet<String>) -> bool {
        let Some(all) = self.types.get(name) else {
            return of_std && VALUES.contains(&name);
        };
        // One that holds itself is what the rest of it is.
        !seen.insert(name.to_string())
            || (all.iter())
                .all(|one| (one.types.iter()).all(|ty| self.is_plain(ty, &one.parameters, seen)))
    }
}

fn parameters(generics: &shiba_ast::Generics) -> BTreeSet<String> {
    let mut all: BTreeSet<String> = (generics.params.iter())
        .filter_map(|one| match one {
            GenericParam::Type(name) => Some(name.name.as_str().to_string()),
            _ => None,
        })
        .collect();
    all.insert("Self".to_string());
    all
}

/// The names that a `use` under a `cfg` brings in.
fn varied_names(items: &[Item], within: bool, into: &mut BTreeSet<String>) {
    for item in items {
        let varied = within || varies(item);
        match &item.kind {
            ItemKind::Use(UseDecl {
                path, list, alias, ..
            }) if varied => {
                let names: Vec<&shiba_ast::Ident> = match (list, alias) {
                    (Some(list), _) => list.iter().collect(),
                    (None, Some(alias)) => vec![alias],
                    (None, None) => path.segments.last().into_iter().collect(),
                };
                into.extend(names.iter().map(|name| name.name.as_str().to_string()));
            }
            ItemKind::Mod(one) => varied_names(&one.items, within, into),
            _ => {}
        }
    }
}

/// By where a call ends, where the name of what it calls ends.
fn calls(tokens: &[Token]) -> HashMap<u32, u32> {
    let is = |token: &Token, punct| token.kind.is_punct(punct);
    let tokens: Vec<&Token> = (tokens.iter())
        .filter(|token| !token.kind.is_comment() && token.kind != TokenKind::Newline)
        .collect();
    let (mut open, mut found) = (Vec::new(), HashMap::new());
    for (at, token) in tokens.iter().enumerate() {
        if is(token, Punct::LParen) {
            open.push(at);
        } else if is(token, Punct::RParen) {
            let Some(mut name) = open.pop().and_then(|at| at.checked_sub(1)) else {
                continue;
            };
            // Back over `::<..>`.
            if is(tokens[name], Punct::Gt) || is(tokens[name], Punct::Shr) {
                let mut depth = 0;
                loop {
                    match tokens[name].kind {
                        TokenKind::Punct(Punct::Gt) => depth += 1,
                        TokenKind::Punct(Punct::Shr) => depth += 2,
                        TokenKind::Punct(Punct::Lt) => depth -= 1,
                        _ => {}
                    }
                    if depth <= 0 || name == 0 {
                        break;
                    }
                    name -= 1;
                }
                if name < 2 || !is(tokens[name - 1], Punct::ColonColon) {
                    continue;
                }
                name -= 2;
            }
            found.insert(token.span.hi, tokens[name].span.hi);
        }
    }
    found
}

/// The waits that the check behind `report` refuses and that may go: for a plain value of a
/// function of a package that was there before, which is the same function in every build.
pub fn done(
    dest: &Path,
    std: Option<&Path>,
    imported: &Imported,
    report: &Report,
    into: &mut BTreeSet<Done>,
) {
    let there = &imported.there;
    if there.is_empty() {
        return;
    }
    let refused: Vec<(Span, &str)> = (report.diagnostics.iter())
        .filter(|diag| diag.code == codes::E0715)
        .filter_map(|diag| {
            let span = diag.spans.first()?.0;
            let gives = (diag.message)
                .strip_prefix("no method `wait_task` applies to `")?
                .strip_suffix('`')?;
            (report.sources.snippet(span) == WAIT).then_some((span, gives))
        })
        .collect();
    if refused.is_empty() {
        return;
    }
    // The new project may lie in the package's directory.
    let is_there =
        |path: &Path| !path.starts_with(dest) && there.iter().any(|dir| path.starts_with(dir));
    let (mut known, mut varied) = (Known::default(), BTreeSet::new());
    for file in report.sources.files() {
        let ours = file.path.starts_with(dest);
        // A handle of a bundled package or of `std` may be no more than a number.
        let mut others = std
            .into_iter()
            .chain(imported.bundled.iter().map(PathBuf::as_path));
        if !ours && others.any(|dir| file.path.starts_with(dir)) {
            continue;
        }
        let Some(parsed) = parse(&file.text) else {
            return;
        };
        if ours {
            varied_names(&parsed.items, false, &mut varied);
            continue;
        }
        let before = known.varied.clone();
        known.add(&parsed.items, false);
        if is_there(&file.path) {
            varied_names(&parsed.items, false, &mut known.brought);
        } else {
            known.varied = before;
        }
    }
    // By file and end of the name: what it is, as written.
    let mut names: HashMap<(FileId, u32), &str> = HashMap::new();
    for (span, def) in &report.names {
        if is_there(report.sources.path(def.file)) {
            let whole = report.sources.snippet(*span);
            let name = report.sources.snippet(*def);
            if let Some(at) = whole.rfind(name) {
                let end = span.lo as usize + at + name.len();
                names.insert((span.file, u32::try_from(end).unwrap_or(0)), whole);
            }
        }
    }
    let mut called: BTreeMap<u32, HashMap<u32, u32>> = BTreeMap::new();
    for (span, gives) in refused {
        let text = report.sources.text(span.file);
        let Ok(file) = report.sources.path(span.file).strip_prefix(dest) else {
            continue;
        };
        let (lo, hi) = (span.lo as usize, span.hi as usize);
        let call = (text[..lo].trim_end().strip_suffix('.')).map(str::trim_end);
        let Some(call) = call.filter(|_| text[hi..].starts_with("()")) else {
            continue;
        };
        let there = called
            .entry(span.file.0)
            .or_insert_with(|| calls(&tokenize(span.file, text, &mut ErrorSink::new())));
        let end = u32::try_from(call.len()).unwrap_or(0);
        let whole = (there.get(&end)).and_then(|name| names.get(&(span.file, *name)));
        let Some(whole) = whole else { continue };
        let name = whole.split("::<").next().unwrap_or(whole);
        // Only the first of a path is a name of the file it is in.
        let mut parts = whole
            .split("::")
            .map(|part| part.trim().trim_end_matches('<'));
        let same = parts.next().is_some_and(|head| !varied.contains(head))
            && !(whole.split("::")).any(|part| known.brought.contains(part.trim()))
            && !known
                .varied
                .contains(name.rsplit("::").next().unwrap_or(name).trim());
        let ty = parse(&format!("type Given = {gives}\n"));
        let ty = ty
            .as_ref()
            .and_then(|file| match &file.items.first()?.kind {
                ItemKind::TypeAlias(alias) => alias.ty.as_ref(),
                _ => None,
            });
        let is_plain =
            ty.is_some_and(|ty| known.is_plain(ty, &BTreeSet::new(), &mut BTreeSet::new()));
        if same && is_plain {
            into.insert(Done {
                file: file.to_path_buf(),
                from: call.len(),
                to: hi + 2,
                line: report.sources.lookup(span).line as usize,
                name: name.to_string(),
                gives: gives.to_string(),
            });
        }
    }
}

/// Drop the waits that `done` found, and keep each with its line. Whether a file changed.
pub fn drop_waits(dest: &Path, checked: &[Checked], gone: &mut Vec<Done>) -> bool {
    let all: BTreeSet<&Done> = checked.iter().flat_map(|checked| &checked.done).collect();
    let before = gone.len();
    // From the end, so that the places stay right.
    for one in all.into_iter().rev() {
        let path = dest.join(&one.file);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let wait = text.get(one.from..one.to).unwrap_or_default();
        let is_it = wait.trim_start().starts_with('.') && wait.ends_with("wait_task()");
        // A comment between is not to be lost.
        let is_it = is_it && !wait.contains("//") && !wait.contains("/*");
        let new = || [&text[..one.from], &text[one.to..]].concat();
        if !is_it || std::fs::write(&path, new()).is_err() {
            continue;
        }
        let lines = wait.matches('\n').count();
        for other in gone.iter_mut() {
            if other.file == one.file && other.line >= one.line {
                other.line -= lines;
            }
        }
        let mut one = one.clone();
        one.line -= lines;
        gone.push(one);
    }
    gone.len() > before
}

/// A finding for each function whose waits are `gone`, with the lines.
pub fn tell(imported: &mut Imported, gone: &[Done]) {
    let mut all: BTreeMap<(&Path, &str, &str), BTreeSet<usize>> = BTreeMap::new();
    for one in gone {
        let key = (one.file.as_path(), one.name.as_str(), one.gives.as_str());
        all.entry(key).or_default().insert(one.line);
    }
    let mut findings = Vec::new();
    for ((file, name, gives), lines) in all {
        let mut sources = (imported.packages.iter()).flat_map(|package| &package.sources);
        let rust = sources.find(|source| source.out == file);
        let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
        let text = format!(
            "`{name}` of a shiba package gives `{gives}` when it returns, so the `.await` after it was \
             dropped (new file, line {}): a `select!`, `timeout` or `abort` around the call cannot \
             stop it",
            lines.join(", ")
        );
        findings.push(Finding {
            kind: Kind::Check,
            file: rust.map_or_else(|| file.to_path_buf(), |source| source.rust.clone()),
            line: 0,
            text,
            within: None,
        });
    }
    imported.findings.extend(findings);
}
