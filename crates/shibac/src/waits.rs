//! Waits for what a function of a shiba package gives. Shiba has no `async`: most such
//! functions are done when they return, and the check refuses a `.wait_task()` after them.
//! Whether no work is left behind only the caller knows, who says so with `--done`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_diag::{codes, ErrorSink};
use shiba_lexer::{tokenize, Punct, Token, TokenKind};
use shiba_rsimport::{words, Finding, Imported, Kind, There};
use shiba_span::{FileId, Span};

use crate::port::Checked;
use crate::report::Report;

const WAIT: &str = "wait_task";

/// What a check knows of the calls of shiba packages that were there before.
#[derive(Debug, Clone, Default)]
pub struct Waits {
    /// Those to drop.
    done: BTreeSet<Done>,
    /// Refused, of a package without `--done`: its crate, the function and what it gives.
    refused: BTreeSet<(String, String, String)>,
    /// Calls without a wait of a name that the Rust file awaits: file, crate and function.
    missed: BTreeSet<(PathBuf, String, String)>,
}

/// A wait that is to go.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Done {
    file: PathBuf,
    /// The bytes from the call's end to the wait's.
    from: usize,
    to: usize,
    name: String,
    gives: String,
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

/// The package whose function is at `path`. That of one it depends on counts as its own.
fn owner<'a>(
    dest: &Path,
    std: Option<&Path>,
    imported: &'a Imported,
    path: &Path,
) -> Option<&'a There> {
    let mut others = (std.into_iter()).chain(imported.bundled.iter().map(PathBuf::as_path));
    if path.starts_with(dest) || others.any(|dir| path.starts_with(dir)) {
        return None;
    }
    let there = &imported.there;
    (there.iter().filter(|one| path.starts_with(&one.dir)))
        .max_by_key(|one| one.dir.as_os_str().len())
        .or_else(|| there.iter().find(|one| !one.done))
        .or(there.first())
}

/// Note in `into` what `report` knows of the calls of shiba packages.
pub fn read(
    dest: &Path,
    std: Option<&Path>,
    imported: &Imported,
    report: &Report,
    into: &mut Waits,
) {
    if imported.there.is_empty() {
        return;
    }
    // By file and end of the name: the path as written, the name and the package.
    let mut names: HashMap<(FileId, u32), (&str, &str, &There)> = HashMap::new();
    let mut owners: HashMap<FileId, Option<&There>> = HashMap::new();
    for (span, def) in &report.names {
        let path = || report.sources.path(def.file);
        let of = (owners.entry(def.file)).or_insert_with(|| owner(dest, std, imported, path()));
        let Some(of) = *of else { continue };
        let whole = report.sources.snippet(*span);
        let name = report.sources.snippet(*def);
        // Another name for it is the last of the path.
        let short = whole.split("::<").next().unwrap_or(whole);
        let last = short.rsplit("::").next().unwrap_or(short).trim();
        let Some(at) = whole.rfind(name).map(|at| at + name.len()).or_else(|| {
            let at = whole.rfind(last)?;
            Some(at + last.len())
        }) else {
            continue;
        };
        let end = u32::try_from(span.lo as usize + at).unwrap_or(0);
        names.insert((span.file, end), (short, last, of));
    }
    let files: BTreeSet<u32> = names.keys().map(|(file, _)| file.0).collect();
    // By file and end of the call.
    let mut called: HashMap<(FileId, u32), (&str, &str, &There)> = HashMap::new();
    for file in files.into_iter().map(FileId) {
        let text = report.sources.text(file);
        let Ok(path) = report.sources.path(file).strip_prefix(dest) else {
            continue;
        };
        let awaited = imported.awaited.get(path);
        for (end, name) in calls(&tokenize(file, text, &mut ErrorSink::new())) {
            let Some(found) = names.get(&(file, name)) else {
                continue;
            };
            called.insert((file, end), *found);
            let (_, last, of) = found;
            let plain = last.trim_start_matches("r#").trim_end_matches('_');
            let rest = text[end as usize..].trim_start();
            let waits =
                (rest.strip_prefix('.')).is_some_and(|rest| rest.trim_start().starts_with(WAIT));
            if !of.done && !waits && awaited.is_some_and(|names| names.contains(plain)) {
                let one = (path.to_path_buf(), of.name.clone(), (*last).to_string());
                into.missed.insert(one);
            }
        }
    }
    let refused = (report.diagnostics.iter()).filter(|diag| diag.code == codes::E0715);
    for (span, gives) in refused.filter_map(|diag| {
        let span: Span = diag.spans.first()?.0;
        let gives = (diag.message)
            .strip_prefix("no method `wait_task` applies to `")?
            .strip_suffix('`')?;
        (report.sources.snippet(span) == WAIT).then_some((span, gives))
    }) {
        let text = report.sources.text(span.file);
        let Ok(file) = report.sources.path(span.file).strip_prefix(dest) else {
            continue;
        };
        let (lo, hi) = (span.lo as usize, span.hi as usize);
        let call = (text[..lo].trim_end().strip_suffix('.')).map(str::trim_end);
        let Some(call) = call.filter(|_| text[hi..].starts_with("()")) else {
            continue;
        };
        let end = u32::try_from(call.len()).unwrap_or(0);
        let Some((name, _, of)) = called.get(&(span.file, end)) else {
            continue;
        };
        // Work that nobody has begun.
        let is_work = (words(gives).iter())
            .any(|word| ["fn", "closure", "impl", "dyn"].contains(&word.as_str()));
        if !of.done {
            let one = (of.name.clone(), (*name).to_string(), gives.to_string());
            into.refused.insert(one);
        } else if !is_work {
            into.done.insert(Done {
                file: file.to_path_buf(),
                from: call.len(),
                to: hi + 2,
                name: (*name).to_string(),
                gives: gives.to_string(),
            });
        }
    }
}

/// Drop the waits that are to go, and keep them in `gone`. Whether a file changed.
pub fn drop_waits(dest: &Path, checked: &[Checked], gone: &mut Vec<Done>) -> bool {
    let all: BTreeSet<&Done> = (checked.iter())
        .flat_map(|checked| &checked.waits.done)
        .collect();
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
        if is_it && std::fs::write(&path, new()).is_ok() {
            gone.push(one.clone());
        }
    }
    gone.len() > before
}

/// The findings: the waits that are `gone`, those refused, and calls that may lack one.
pub fn tell(imported: &mut Imported, checked: &[Checked], gone: &[Done]) {
    let mut all: BTreeMap<(&Path, String), usize> = BTreeMap::new();
    for Done {
        file, name, gives, ..
    } in gone
    {
        let text = format!(
            "`{name}` gives `{gives}`; the `.await` after it was dropped, as `--done` says that it is \
             done when it returns: a `select!`, `timeout` or `abort` around the call cannot stop it"
        );
        *all.entry((file, text)).or_default() += 1;
    }
    let waits = || checked.iter().map(|checked| &checked.waits);
    let missed: BTreeSet<_> = waits().flat_map(|waits| &waits.missed).collect();
    for (file, of, name) in missed {
        let text = format!(
            "`{name}` of the shiba package for `{of}` is called without a wait, and the Rust awaits a \
             call of that name: if it gives work that still runs, add `.wait_task()`"
        );
        all.insert((file, text), 1);
    }
    let mut by_crate: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let refused: BTreeSet<_> = waits().flat_map(|waits| &waits.refused).collect();
    for (of, name, gives) in refused {
        let one = format!("`{name}`, which gives `{gives}`");
        by_crate.entry(of).or_default().push(one);
    }
    let manifest = Path::new("Cargo.toml");
    for (of, names) in by_crate {
        let more = names.len().saturating_sub(3);
        let mut some = names[..names.len() - more].join("; ");
        if more > 0 {
            some.push_str(&format!("; {more} more"));
        }
        let text = format!(
            "the `.await` after a call of the shiba package for `{of}` is an error where its value \
             cannot be waited for: {some}. If all its functions are done when they return, import \
             with `--done {of}`"
        );
        all.insert((manifest, text), 1);
    }
    let mut findings = Vec::new();
    for ((file, mut text), count) in all {
        if count > 1 {
            text.push_str(&format!(" ({count} calls)"));
        }
        let mut sources = (imported.packages.iter()).flat_map(|package| &package.sources);
        let rust = sources.find(|source| source.out == file);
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
