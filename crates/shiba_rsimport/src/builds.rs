//! R48: an `include!` of code, from the project or written by a build script
//! that the caller allows to run, is replaced by that code.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use shiba_diag::progress;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::Expr;

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{files_of, moved, Expanded, Spans};
use crate::rules::range;
use crate::scripts::{string, walk};
use crate::{paths, tree, Finding, Kind};

/// A build script to run.
#[derive(Debug)]
pub struct BuildScript<'a> {
    /// The project's root directory.
    pub source: &'a Path,
    /// The package's workspace, its own directory and the script, relative to that.
    pub workspace: &'a Path,
    pub dir: &'a Path,
    pub script: &'a Path,
    pub name: &'a str,
    pub version: &'a str,
    pub edition: u16,
    /// The package's features that are on by default.
    pub features: BTreeSet<String>,
}

/// What a build script wrote.
#[derive(Debug, Default)]
pub struct Built {
    /// The text of each file, by its path in `OUT_DIR`.
    pub files: BTreeMap<String, String>,
    /// Those that are no text.
    pub bytes: BTreeMap<String, Vec<u8>>,
    /// Those that name the directory it ran in, or `OUT_DIR`, which are gone.
    pub gone: BTreeSet<String>,
    /// Whether the project's `.git` was not there.
    pub git: bool,
}

impl Built {
    /// What stands for an include of the file `name`: its text, or its name.
    fn code(&self, name: &str, shape: Shape) -> Option<Cow<'_, str>> {
        if matches!(shape, Shape::Bytes) {
            let is_there = self.files.contains_key(name) || self.bytes.contains_key(name);
            return is_there.then(|| Cow::Owned(format!("{WRITTEN}{name}")));
        }
        self.files
            .get(name)
            .map(|text| Cow::Borrowed(text.as_str()))
    }
}

/// Files that a build script wrote and the code includes as bytes, by the package's directory
/// and the name in `OUT_DIR`.
pub type Made = BTreeMap<(PathBuf, String), Vec<u8>>;

/// What the name of such a file starts with in an `include_bytes!`. No path of the project does.
pub const WRITTEN: &str = "OUT_DIR:/";

/// Ends the finding on each file that a script made.
pub const MAY_HOLD: &str = "it may hold values of this computer (its environment, a `.env` file, \
                            the home folder), so read it before you share the project";

/// What a script made that is in the code: the file and the line, and each literal in it.
pub type Pastes = Vec<(PathBuf, usize, Vec<String>)>;

/// The literals in `code`, or all of a text.
fn literals(code: &str, shape: Shape) -> Vec<String> {
    let mut all = Vec::new();
    match shape {
        Shape::Text => all.push(code.to_string()),
        Shape::Bytes => {}
        Shape::Items | Shape::Value => {
            walk(code.parse().unwrap_or_default(), &mut |tokens, at| {
                if let TokenTree::Literal(literal) = &tokens[at] {
                    all.push(string(&tokens[at]).unwrap_or_else(|| literal.to_string()));
                }
            });
        }
    }
    all.retain(|one| !one.is_empty());
    all
}

/// `text` without what it quotes from `literals`.
#[must_use]
pub fn unquoted(text: &str, literals: &[String]) -> String {
    let is_made = |part: &str| !part.is_empty() && literals.iter().any(|one| one.contains(part));
    let parts = text.split('`').enumerate();
    let parts = parts.map(|(nth, part)| {
        if nth % 2 == 1 && is_made(part) {
            ".."
        } else {
            part
        }
    });
    parts.collect::<Vec<_>>().join("`")
}

/// Runs a build script.
pub type Builder = fn(&BuildScript<'_>) -> Result<Built, String>;

/// How deep includes in includes go.
const DEPTH: usize = 16;
/// How many includes one file has pasted, and how many bytes.
const MOST: (usize, usize) = (1000, 8 << 20);
const AGAIN: &str = "what this includes is a file that this is in";
const TOO_MUCH: &str = "too much code is included here, or too deep; include less, or write it as \
                        modules";

/// Where a file was pasted, and the file.
type Pasted = (Range<usize>, PathBuf);

pub fn run(
    source: &Path,
    packages: &[CargoPackage],
    builder: Option<Builder>,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
    pastes: &mut Pastes,
) -> Made {
    let mut all = Made::new();
    for package in packages {
        let mut made: Option<Result<Built, String>> = None;
        for file in files_of(source, &package.dir) {
            if package.script.as_ref() == Some(&file) {
                continue;
            }
            let whole = source.join(&file);
            let (mut text, mut lines) = match files.get(&whole) {
                Some(known) => (known.text.clone(), known.lines.clone()),
                None => match tree::read(source, &file) {
                    Ok(text) => {
                        let lines = (1..=text.matches('\n').count() + 1).collect();
                        (text, lines)
                    }
                    Err(_) => continue,
                },
            };
            if !text.contains("include!") && !text.contains("OUT_DIR") {
                continue;
            }
            let dir = file.parent().unwrap_or(Path::new("")).to_path_buf();
            let mut told = BTreeSet::new();
            let mut changed = false;
            // Where each file was pasted.
            let mut open = vec![(0..usize::MAX, paths::known(&file).unwrap_or(file.clone()))];
            let (mut count, mut bytes) = (0, 0);
            // What is pasted may include more, and itself.
            for round in 0..=DEPTH {
                let Ok(parsed) = tree::parse(&text, syn::parse_file) else {
                    break;
                };
                let mut includes = Includes {
                    text: &text,
                    inner: 0,
                    all: Vec::new(),
                };
                includes.visit_file(&parsed);
                let mut spans: Spans = Vec::new();
                let mut named = Vec::new();
                for include in includes.all {
                    let line = lines[include.line - 1];
                    let mut tell = |kind, text: String| {
                        if told.insert((line, text.clone())) {
                            findings.push(Finding::new(kind, &file, line, text));
                        }
                    };
                    let (code, from, name) = match &include.from {
                        From::Project(path) => {
                            let known = paths::known(&dir.join(path));
                            let Some(known) = known.filter(|path| paths::inside(source, path))
                            else {
                                continue;
                            };
                            let Ok(code) = tree::read(source, &known) else {
                                continue;
                            };
                            let above = path.rsplit_once('/').map_or("", |(above, _)| above);
                            (code, Some(above), known)
                        }
                        From::Script(name) => {
                            let Some(script) = &package.script else {
                                continue;
                            };
                            let Some(builder) = builder else {
                                tell(
                                    Kind::NotConverted,
                                    format!(
                                        "`{name}` is written by `{}`: `shibac import --run-macros` \
                                         runs it, and puts what it writes here",
                                        script.display()
                                    ),
                                );
                                continue;
                            };
                            let made = made.get_or_insert_with(|| {
                                let _item = progress::item(script.display(), 1);
                                builder(&BuildScript {
                                    source,
                                    workspace: &package.workspace,
                                    dir: &package.dir,
                                    script,
                                    name: &package.name,
                                    version: &package.version,
                                    edition: package.edition,
                                    features: package.defaults_on().0,
                                })
                            });
                            let script_name = script.display();
                            // The file goes beside the code, and this names it.
                            if matches!(include.shape, Shape::Bytes) {
                                let bytes = made.as_ref().ok().and_then(|made| {
                                    let text = made.files.get(name).map(String::as_bytes);
                                    text.or(made.bytes.get(name).map(Vec::as_slice))
                                        .filter(|_| !made.gone.contains(name))
                                });
                                if let Some(bytes) = bytes {
                                    let key = (package.dir.clone(), name.clone());
                                    all.insert(key, bytes.to_vec());
                                }
                            }
                            match made
                                .as_ref()
                                .map(|made| (made, made.code(name, include.shape)))
                            {
                                Ok((made, Some(_))) if made.gone.contains(name) => {
                                    tell(
                                        Kind::NotConverted,
                                        format!(
                                            "`{script_name}` writes in `{name}` the path of a directory that \
                                             was there for the import only, as `OUT_DIR` is"
                                        ),
                                    );
                                    continue;
                                }
                                Ok((made, Some(code))) => {
                                    let git = if made.git { "`.git`, " } else { "" };
                                    tell(
                                        Kind::Check,
                                        format!(
                                            "this is what `{script_name}` wrote during the import, \
                                             in a copy of the project without {git}`target`, \
                                             `node_modules` and what is outside the project: if it \
                                             reads those, or its input changes, write this anew; \
                                             a value computed from its path, such as a length or a \
                                             hash, is that of the copy"
                                        ),
                                    );
                                    // No path of the project starts so.
                                    let name = Path::new("OUT_DIR:").join(name);
                                    (code.into_owned(), None, name)
                                }
                                other => {
                                    let why = match other {
                                        Err(why) => why.clone(),
                                        Ok(_) if matches!(include.shape, Shape::Bytes) => {
                                            format!("it wrote no file `{name}`")
                                        }
                                        Ok(_) => format!("it wrote no text file `{name}`"),
                                    };
                                    tell(
                                        Kind::NotConverted,
                                        format!("`{}` was run in vain: {why}", script.display()),
                                    );
                                    continue;
                                }
                            }
                        }
                    };
                    let at = include.place.start;
                    if open
                        .iter()
                        .any(|(held, file)| held.contains(&at) && *file == name)
                    {
                        tell(Kind::NotConverted, AGAIN.to_string());
                        continue;
                    }
                    let (more, longer) = (count + 1, bytes + code.len());
                    if round == DEPTH || more > MOST.0 || longer > MOST.1 {
                        tell(Kind::NotConverted, TOO_MUCH.to_string());
                        continue;
                    }
                    (count, bytes) = (more, longer);
                    let on_disk = from.map(|from| source.join(&dir).join(from));
                    let own = literals(&code, include.shape);
                    match include.fit(&code, from.zip(on_disk.as_deref())) {
                        Ok(code) => {
                            // The file of an `include_bytes!` is told of where it is written.
                            let made = name
                                .strip_prefix("OUT_DIR:")
                                .ok()
                                .zip(package.script.as_ref());
                            if let Some((made, script)) =
                                made.filter(|_| !matches!(include.shape, Shape::Bytes))
                            {
                                tell(
                                    Kind::Check,
                                    format!(
                                        "`{}` made `{}` on this computer during the import, and its \
                                         text is in this file: {MAY_HOLD}",
                                        paths::slashed(script),
                                        paths::slashed(made)
                                    ),
                                );
                                pastes.push((file.clone(), line, own));
                            }
                            named.push((include.place.clone(), code.len(), name));
                            spans.push((include.place, code));
                        }
                        Err(why) => tell(Kind::NotConverted, why.to_string()),
                    }
                }
                let mut edits = Edits::default();
                for (at, new) in &spans {
                    edits.replace(at.clone(), new.clone());
                }
                let Some(new) = edits.apply(&text).filter(|_| !spans.is_empty()) else {
                    break;
                };
                open = pasted(open, named);
                lines = moved(&text, &lines, &spans);
                text = new;
                changed = true;
            }
            if changed {
                let expanded = Expanded {
                    text,
                    lines,
                    html: 0,
                };
                files.insert(whole, Arc::new(expanded));
            }
        }
    }
    all
}

/// `open` after each of `new` is in its place, with a length and a file, and those too.
fn pasted(open: Vec<Pasted>, new: Vec<(Range<usize>, usize, PathBuf)>) -> Vec<Pasted> {
    let after = |at: usize| {
        let before = new.iter().filter(|(place, ..)| place.end <= at);
        let (gone, come) = before.fold((0, 0), |(gone, come), (place, length, _)| {
            (gone + place.len(), come + length)
        });
        (at - gone).saturating_add(come)
    };
    let moved = open
        .into_iter()
        .map(|(held, file)| (after(held.start)..after(held.end), file));
    let own = new.iter().map(|(place, length, file)| {
        let start = after(place.start);
        (start..start + length, file.clone())
    });
    moved.chain(own).collect()
}

enum From {
    /// A file, from the directory of the one that includes it.
    Project(String),
    /// A file in `OUT_DIR`.
    Script(String),
}

/// What an `include` stands for.
#[derive(Clone, Copy)]
enum Shape {
    Items,
    Value,
    Text,
    Bytes,
}

struct Include {
    place: Range<usize>,
    line: usize,
    from: From,
    shape: Shape,
    /// The attributes of an item.
    attributes: String,
    /// Whether a `cfg_attr` among them has a `cfg`.
    maybe: bool,
    /// Whether it is in a `mod name { .. }`.
    inner: bool,
}

const NO_CODE: &str = "what this includes is no code that can stand here";
const FAR: &str =
    "what this includes names a file beside itself, which cannot be found from here: \
                   write its path from here";
const BELOW: &str = "what this includes has a module whose own modules are in files, which are \
                     looked for in another directory from here: declare that module here, with its \
                     path";
const MAYBE: &str = "a `cfg_attr` may leave out what this includes: write it as a `cfg`";

impl Include {
    /// `code` as it can stand here. `from` is the directory it was in, as this file names it
    /// and as it is on the disk; a build script's is gone.
    fn fit(&self, code: &str, from: Option<(&str, &Path)>) -> Result<String, &'static str> {
        match self.shape {
            Shape::Items => {
                let file = tree::parse(code, syn::parse_file).map_err(|_| NO_CODE)?;
                // `#![..]` may not stand among items.
                if !file.attrs.is_empty() || file.shebang.is_some() {
                    return Err(NO_CODE);
                }
                if self.maybe {
                    return Err(MAYBE);
                }
                let mut edits = Edits::default();
                let mut modules = Vec::new();
                for item in &file.items {
                    if !self.attributes.is_empty() {
                        let start = range(item).start;
                        edits.before(start, format!("{}\n", self.attributes));
                    }
                    if let syn::Item::Mod(module) = item {
                        if module.content.is_none() {
                            let from = from.filter(|_| !self.inner).ok_or(FAR)?;
                            modules.extend(module_file(module, from, &mut edits)?);
                        }
                    }
                }
                let mut deep = Deep(false);
                deep.visit_file(&file);
                if deep.0 {
                    return Err(FAR);
                }
                moved_names(code, from, &mut edits)?;
                // Last: another text that is parsed ends the places in this one.
                if modules.iter().any(|file| has_below(file)) {
                    return Err(BELOW);
                }
                let code = edits.apply(code).ok_or(NO_CODE)?;
                Ok(format!("{}\n", code.trim_end()))
            }
            Shape::Value => {
                tree::parse(code, syn::parse_str::<Expr>).map_err(|_| NO_CODE)?;
                let mut edits = Edits::default();
                moved_names(code, from, &mut edits)?;
                let code = edits.apply(code).unwrap_or_else(|| code.to_string());
                // A comment may be last.
                Ok(format!("({}\n)", code.trim()))
            }
            Shape::Text => Ok(format!("{code:?}")),
            // It is the name.
            Shape::Bytes => Ok(format!("include_bytes!({code:?})")),
        }
    }
}

/// `path` of a file in the directory `from`.
fn below(from: &str, path: &str) -> String {
    if from.is_empty() || Path::new(path).is_absolute() {
        path.to_string()
    } else {
        format!("{from}/{path}")
    }
}

/// `mod name;` has its file where the code that is pasted was. Gives a file whose own modules
/// may be elsewhere.
fn module_file(
    module: &syn::ItemMod,
    (from, on_disk): (&str, &Path),
    edits: &mut Edits,
) -> Result<Option<PathBuf>, &'static str> {
    if tree::conditional_path(&module.attrs) {
        return Err(FAR);
    }
    for attribute in &module.attrs {
        if attribute.path().is_ident("path") {
            let path = tree::path_attribute(std::slice::from_ref(attribute)).ok_or(FAR)?;
            let new = format!("#[path = {:?}]", below(from, &path));
            edits.replace(range(attribute), new);
            return Ok(None);
        }
    }
    let name = module.ident.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name);
    let files = [format!("{name}.rs"), format!("{name}/mod.rs")];
    let file = (files.iter())
        .find(|file| on_disk.join(file).is_file())
        .ok_or(FAR)?;
    let new = format!("#[path = {:?}]\n", below(from, file));
    edits.before(range(module).start, new);
    // `gen/x/mod.rs` has its modules beside it.
    Ok((*file == files[0]).then(|| on_disk.join(file)))
}

/// Whether `file` has modules in files that a `#[path]` to it would lead away from:
/// those of `gen/x.rs` would be looked for in `gen`, not `gen/x`.
fn has_below(file: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(file) else {
        return true;
    };
    let Ok(file) = tree::parse(&text, syn::parse_file) else {
        return true;
    };
    let mut deep = Deep(false);
    deep.visit_file(&file);
    deep.0
        || file.items.iter().any(|item| {
            matches!(item, syn::Item::Mod(module) if module.content.is_none()
                && tree::path_attribute(&module.attrs).is_none())
        })
}

/// Whether a `mod name;` is in a module or a function.
struct Deep(bool);

impl<'ast> Visit<'ast> for Deep {
    fn visit_file(&mut self, file: &'ast syn::File) {
        for item in &file.items {
            if !matches!(item, syn::Item::Mod(module) if module.content.is_none()) {
                self.visit_item(item);
            }
        }
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        self.0 |= module.content.is_none();
        visit::visit_item_mod(self, module);
    }
}

/// The files that `code` includes by a path from its own directory, and its `line!()`.
fn moved_names(
    code: &str,
    from: Option<(&str, &Path)>,
    edits: &mut Edits,
) -> Result<(), &'static str> {
    let names = tree::names(code).ok_or(NO_CODE)?;
    for include in names.includes {
        let Some((path, place)) = include.literal.filter(|_| !include.below_package) else {
            continue;
        };
        match from {
            Some((from, _)) => edits.replace(place, format!("{:?}", below(from, &path))),
            None if Path::new(&path).is_absolute() => {}
            None => return Err(FAR),
        }
    }
    let tokens = tree::parse(code, str::parse::<TokenStream>).map_err(|_| NO_CODE)?;
    line_numbers(tokens, edits);
    Ok(())
}

/// `line!()` is the line in the file that the code was in.
fn line_numbers(tokens: TokenStream, edits: &mut Edits) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in tokens.iter().enumerate() {
        if let TokenTree::Group(group) = token {
            line_numbers(group.stream(), edits);
        }
        if let [TokenTree::Ident(name), TokenTree::Punct(mark), TokenTree::Group(none), ..] =
            &tokens[at..]
        {
            if name == "line" && mark.as_char() == '!' && none.stream().is_empty() {
                let place = name.span().byte_range().start..none.span().byte_range().end;
                edits.replace(place, name.span().start().line.to_string());
            }
        }
    }
}

/// Whether `cfg(..)` follows the condition.
fn has_cfg(tokens: TokenStream) -> bool {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    tokens.windows(2).any(|two| {
        matches!(two, [TokenTree::Punct(mark), TokenTree::Ident(word)]
            if mark.as_char() == ',' && word == "cfg")
    })
}

struct Includes<'a> {
    text: &'a str,
    /// How many `mod name { .. }` are around.
    inner: usize,
    all: Vec<Include>,
}

impl Includes<'_> {
    fn add(&mut self, call: &syn::Macro, place: Range<usize>, item: Option<&[syn::Attribute]>) {
        let shape = if call.path.is_ident("include") {
            if item.is_some() {
                Shape::Items
            } else {
                Shape::Value
            }
        } else if call.path.is_ident("include_str") {
            Shape::Text
        } else if call.path.is_ident("include_bytes") {
            Shape::Bytes
        } else {
            return;
        };
        let from = match (tree::below("OUT_DIR", &call.tokens), shape) {
            (Some((name, _)), _) => From::Script(name),
            // The file of an `include_str!` is copied.
            (None, Shape::Text | Shape::Bytes) => return,
            (None, _) => match tree::one_literal(&call.tokens) {
                Some((path, _)) => From::Project(path),
                None => return,
            },
        };
        let maybe = item.unwrap_or_default().iter().any(|one| {
            one.path().is_ident("cfg_attr")
                && matches!(&one.meta, syn::Meta::List(list) if has_cfg(list.tokens.clone()))
        });
        let attributes = item.unwrap_or_default().iter();
        let attributes: Vec<&str> = attributes.map(|one| &self.text[range(one)]).collect();
        self.all.push(Include {
            place,
            line: call.span().start().line,
            from,
            shape,
            attributes: attributes.join("\n"),
            maybe,
            inner: self.inner > 0,
        });
    }
}

impl<'ast> Visit<'ast> for Includes<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        self.inner += 1;
        visit::visit_item_mod(self, module);
        self.inner -= 1;
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.add(&item.mac, range(item), Some(&item.attrs));
    }

    fn visit_stmt_macro(&mut self, call: &'ast syn::StmtMacro) {
        for argument in &crate::rules::arguments(&call.mac) {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_macro(&mut self, call: &'ast syn::ExprMacro) {
        self.add(&call.mac, range(&call.mac), None);
        for argument in &crate::rules::arguments(&call.mac) {
            self.visit_expr(argument);
        }
        visit::visit_expr_macro(self, call);
    }
}
