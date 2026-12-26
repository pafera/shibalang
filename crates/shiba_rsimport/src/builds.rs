//! R48: an `include!` of code, from the project or written by a build script
//! that the caller allows to run, is replaced by that code.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
            let (text, lines) = match files.get(&whole) {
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
            let Ok(parsed) = tree::parse(&text, syn::parse_file) else {
                continue;
            };
            let mut includes = Includes(Vec::new());
            includes.visit_file(&parsed);
            let mut spans: Spans = Vec::new();
            for include in includes.0 {
                let mut tell = |kind, text: String| {
                    findings.push(Finding::new(kind, &file, lines[include.line - 1], text));
                };
                let code = match &include.from {
                    From::Project(path) => {
                        let path = file.parent().unwrap_or(Path::new("")).join(path);
                        let path = paths::normalize(&path);
                        let Some(path) = path.filter(|path| paths::inside(source, path)) else {
                            continue;
                        };
                        match tree::read(source, &path) {
                            Ok(code) => code,
                            Err(_) => continue,
                        }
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
                                code.clone()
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
                match include.shape.fit(&code) {
                    Some(code) => spans.push((include.place, code)),
                    None => tell(
                        Kind::NotConverted,
                        "what this includes is no code that can stand here".to_string(),
                    ),
                }
            }
            let mut edits = Edits::default();
            for (at, new) in &spans {
                edits.replace(at.clone(), new.clone());
            }
            if let Some(new) = edits.apply(&text).filter(|_| !spans.is_empty()) {
                let lines = moved(&text, &lines, &spans);
                let expanded = Expanded {
                    text: new,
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

impl Shape {
    fn fit(self, code: &str) -> Option<String> {
        match self {
            Shape::Items => {
                let file = tree::parse(code, syn::parse_file).ok()?;
                // `#![..]` may not stand among items.
                (file.attrs.is_empty() && file.shebang.is_none())
                    .then(|| format!("{}\n", code.trim_end()))
            }
            Shape::Value => {
                tree::parse(code, syn::parse_str::<Expr>).ok()?;
                // A comment may be last.
                Some(format!("({}\n)", code.trim()))
            }
            Shape::Text => Some(format!("{code:?}")),
        }
    }
}

struct Include {
    place: std::ops::Range<usize>,
    line: usize,
    from: From,
    shape: Shape,
}

struct Includes(Vec<Include>);

impl Includes {
    fn add(&mut self, call: &syn::Macro, place: std::ops::Range<usize>, items: bool) {
        let shape = if call.path.is_ident("include") {
            if items {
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
        self.0.push(Include {
            place,
            line: call.span().start().line,
            from,
            shape,
        });
    }
}

impl<'ast> Visit<'ast> for Includes {
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        let from = range(&item.mac).start;
        self.add(&item.mac, from..range(item).end, true);
    }

    fn visit_expr_macro(&mut self, call: &'ast syn::ExprMacro) {
        self.add(&call.mac, range(&call.mac), false);
        for argument in &crate::rules::arguments(&call.mac) {
            self.visit_expr(argument);
        }
        visit::visit_expr_macro(self, call);
    }
}
