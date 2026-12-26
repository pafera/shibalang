//! R48: an `include!` of code, from the project or written by a build script
//! that the caller allows to run, is replaced by that code.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::Expr;

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{files_of, moved, Expanded, Spans};
use crate::rules::range;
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

/// Runs a build script: the text of each file it writes, by its path in `OUT_DIR`.
pub type Builder = fn(&BuildScript<'_>) -> Result<BTreeMap<String, String>, String>;

/// How deep includes in includes go.
const DEPTH: usize = 16;

pub fn run(
    source: &Path,
    packages: &[CargoPackage],
    builder: Option<Builder>,
    files: &mut HashMap<PathBuf, Rc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    for package in packages {
        let mut made: Option<Result<BTreeMap<String, String>, String>> = None;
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
            // What is pasted may include more, and itself.
            for _ in 0..DEPTH {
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
                for include in includes.all {
                    let line = lines[include.line - 1];
                    let mut tell = |kind, text: String| {
                        if told.insert((line, text.clone())) {
                            findings.push(Finding::new(kind, &file, line, text));
                        }
                    };
                    let (code, from) = match &include.from {
                        From::Project(path) => {
                            let known = paths::known(&dir.join(path));
                            let known = known.filter(|path| paths::inside(source, path));
                            let Some(Ok(code)) = known.map(|path| tree::read(source, &path)) else {
                                continue;
                            };
                            let above = path.rsplit_once('/').map_or("", |(above, _)| above);
                            (code, Some(above))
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
                                builder(&BuildScript {
                                    source,
                                    workspace: &package.workspace,
                                    dir: &package.dir,
                                    script,
                                    name: &package.name,
                                    version: &package.version,
                                    edition: package.edition,
                                    features: on(package),
                                })
                            });
                            let made = made.as_ref().map(|made| made.get(name));
                            match made {
                                Ok(Some(code)) => {
                                    tell(
                                        Kind::Check,
                                        format!(
                                            "this is what `{}` wrote during the import: when its \
                                             input changes, write this anew",
                                            script.display()
                                        ),
                                    );
                                    (code.clone(), None)
                                }
                                other => {
                                    let why = match other {
                                        Err(why) => why.clone(),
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
                    let on_disk = from.map(|from| source.join(&dir).join(from));
                    match include.fit(&code, from.zip(on_disk.as_deref())) {
                        Ok(code) => spans.push((include.place, code)),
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
                files.insert(whole, Rc::new(expanded));
            }
        }
    }
}

/// The features that `default` turns on in the package itself.
fn on(package: &CargoPackage) -> BTreeSet<String> {
    let mut on = BTreeSet::new();
    let mut queue = vec!["default".to_string()];
    while let Some(name) = queue.pop() {
        if let Some(more) = package.features.get(&name) {
            if on.insert(name) {
                queue.extend(more.iter().cloned());
            }
        }
    }
    on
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
}

struct Include {
    place: std::ops::Range<usize>,
    line: usize,
    from: From,
    shape: Shape,
    /// The attributes of an item.
    attributes: String,
    /// Whether it is in a `mod name { .. }`.
    inner: bool,
}

const NO_CODE: &str = "what this includes is no code that can stand here";
const FAR: &str =
    "what this includes names a file beside itself, which cannot be found from here: \
                   write its path from here";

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
                let mut edits = Edits::default();
                for item in &file.items {
                    if !self.attributes.is_empty() {
                        let start = range(item).start;
                        edits.before(start, format!("{}\n", self.attributes));
                    }
                    if let syn::Item::Mod(module) = item {
                        if module.content.is_none() {
                            let from = from.filter(|_| !self.inner).ok_or(FAR)?;
                            module_file(module, from, &mut edits)?;
                        }
                    }
                }
                let mut deep = Deep(false);
                deep.visit_file(&file);
                if deep.0 {
                    return Err(FAR);
                }
                moved_names(code, from, &mut edits)?;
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

/// `mod name;` has its file where the code that is pasted was.
fn module_file(
    module: &syn::ItemMod,
    (from, on_disk): (&str, &Path),
    edits: &mut Edits,
) -> Result<(), &'static str> {
    if tree::conditional_path(&module.attrs) {
        return Err(FAR);
    }
    for attribute in &module.attrs {
        if attribute.path().is_ident("path") {
            let path = tree::path_attribute(std::slice::from_ref(attribute)).ok_or(FAR)?;
            let new = format!("#[path = {:?}]", below(from, &path));
            edits.replace(range(attribute), new);
            return Ok(());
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
    Ok(())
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

struct Includes<'a> {
    text: &'a str,
    /// How many `mod name { .. }` are around.
    inner: usize,
    all: Vec<Include>,
}

impl Includes<'_> {
    fn add(
        &mut self,
        call: &syn::Macro,
        place: std::ops::Range<usize>,
        item: Option<&[syn::Attribute]>,
    ) {
        let shape = if call.path.is_ident("include") {
            if item.is_some() {
                Shape::Items
            } else {
                Shape::Value
            }
        } else if call.path.is_ident("include_str") {
            Shape::Text
        } else {
            return;
        };
        let from = match (tree::below("OUT_DIR", &call.tokens), shape) {
            (Some((name, _)), _) => From::Script(name),
            // The file of an `include_str!` is copied.
            (None, Shape::Text) => return,
            (None, _) => match tree::one_literal(&call.tokens) {
                Some((path, _)) => From::Project(path),
                None => return,
            },
        };
        let attributes = item.unwrap_or_default().iter();
        let attributes: Vec<&str> = attributes.map(|one| &self.text[range(one)]).collect();
        self.all.push(Include {
            place,
            line: call.span().start().line,
            from,
            shape,
            attributes: attributes.join("\n"),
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
