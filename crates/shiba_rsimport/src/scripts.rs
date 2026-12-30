//! R56: a build script becomes `build.shiba`. What it tells cargo becomes what shiba reads,
//! the C files it compiles with `cc` go to the manifest, and what only cargo or `tauri-build`
//! needs goes. The script is read, never run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Expr, Stmt};

use crate::cargo::{CargoPackage, Dep};
use crate::edits::Edits;
use crate::expand::{files_of, Expanded};
use crate::follow::{self, Found, Given, Refused};
use crate::rules::{arguments, range, whole_line};
use crate::tree::{self, Root};
use crate::{deps, features, layout, paths, shown, values, Finding, Kind};

pub const RULE: &str = "R56 build scripts";
/// What a build script is in the new package.
pub const OUT: &str = "build.shiba";

/// An entry of `[dependencies.c]`, with paths from the package's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CLib {
    pub name: String,
    pub header: String,
    pub sources: Vec<String>,
    pub include: Vec<String>,
}

/// What a build script leaves to its package.
#[derive(Debug, Default)]
pub struct Left {
    pub c: Vec<CLib>,
    /// The files that these or the script need, from the package's directory, and the line
    /// that names each.
    pub files: Vec<(usize, String)>,
}

/// A `rerun-if-changed`: its line, the path if it is a literal, the call and the literal.
type Again<'a> = (usize, Option<String>, &'a Say, Range<usize>);

/// Reads each package's build script. One that is to be `build.shiba` is a package of its own
/// at the end of `packages`, with the new text in `files`.
pub fn run(
    source: &Path,
    packages: &mut Vec<CargoPackage>,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut scripts = Vec::new();
    // Files that several packages have, each with another script or none.
    let mut owners: HashMap<PathBuf, usize> = HashMap::new();
    for package in packages.iter() {
        for file in modules_of(source, package) {
            *owners.entry(file).or_default() += 1;
        }
    }
    for package in packages.iter_mut() {
        let manifest = package.dir.join("Cargo.toml");
        let mut left_out = |dep: &Dep| {
            let text = format!("build dependency `{}` was left out", shown(&dep.key));
            let found = Finding::new(Kind::Manifest, &manifest, 0, text);
            if !findings.contains(&found) {
                findings.push(found);
            }
        };
        let read = package.script.clone().and_then(|script| {
            let text = features::read(source, &source.join(&script), files)?;
            Some((script, text))
        });
        let Some((script, text)) = read else {
            package.build.iter().for_each(left_out);
            continue;
        };
        let size = text.text.lines().count();
        let may_set = values::may_set(package, &text.text);
        let named = values::named(&text.text);
        let mut work = Work {
            source,
            package,
            script: &script,
            text: text.text,
            lines: text.lines,
            found: Vec::new(),
            follows: Found::default(),
            links: BTreeSet::new(),
            helpers: BTreeMap::new(),
            done: BTreeSet::new(),
            watched: Vec::new(),
            asked: Vec::new(),
            left: Left::default(),
        };
        let kept = work.convert();
        let Work {
            text,
            lines,
            mut found,
            mut follows,
            mut links,
            done,
            mut left,
            ..
        } = work;
        for dep in &package.build {
            if !(is_std(dep) || done.contains(&dep.package)) {
                left_out(dep);
            }
        }
        let is_kept = match kept {
            Ok(kept) => {
                links.append(&mut follows.links);
                kept
            }
            Err((line, why)) => {
                found.clear();
                follows = Found {
                    sets_more: may_set,
                    ..Found::default()
                };
                links.clear();
                left = Left::default();
                let text = format!("build script, {size} lines, not converted: {why}");
                found.push((Kind::NotConverted, line, text));
                false
            }
        };
        let mut seen = BTreeSet::new();
        for (kind, line, text) in found {
            if seen.insert((line, text.clone())) {
                findings.push(Finding::new(kind, &script, line, text));
            }
        }
        let known = values::Known {
            given: follows.given,
            named,
            has_more: follows.sets_more,
        };
        for file in modules_of(source, package) {
            if file == script {
                continue;
            }
            let is_shared = owners.get(&file).is_some_and(|count| *count > 1);
            values::put(
                source,
                &file,
                (&script, is_shared),
                &known,
                files,
                &mut findings,
            );
            if !links.is_empty() && !is_shared {
                unlink(source, &file, &links, files);
            }
        }
        package.left = left;
        if is_kept {
            let deps = package.build.iter().filter(|dep| is_std(dep)).cloned();
            scripts.push(package.for_script(deps.collect()));
            let html = 0;
            files.insert(
                source.join(&script),
                Arc::new(Expanded { text, lines, html }),
            );
        }
    }
    packages.extend(scripts);
    findings
}

/// The Rust files in the package's directory, and those elsewhere that its modules name.
fn modules_of(source: &Path, package: &CargoPackage) -> BTreeSet<PathBuf> {
    let mut all: BTreeSet<PathBuf> = files_of(source, &package.dir).into_iter().collect();
    let roots = (package.lib.iter())
        .chain(&package.bins)
        .chain(&package.tests);
    for target in roots {
        let root = Root {
            rust: target.path.clone(),
            out: PathBuf::new(),
            children: PathBuf::new(),
            whole: true,
        };
        let modules = tree::walk(source, &root, &mut Vec::new());
        all.extend(modules.into_iter().map(|module| module.rust));
    }
    all
}

/// Whether the file `path`, from the directory `dir`, is copied as it is. `Ok(false)`: there
/// is none.
fn copied(source: &Path, dir: &Path, path: &str) -> Result<bool, String> {
    let far = || Err("which is outside the project".to_string());
    let Some(file) = paths::known(&dir.join(path)) else {
        return far();
    };
    let whole = source.join(&file);
    let Ok(kind) = std::fs::symlink_metadata(&whole) else {
        return Ok(false);
    };
    if !paths::inside(source, &file) || paths::root(&file) != paths::root(dir) {
        return far();
    }
    let root = paths::root(&file);
    let parts = file.strip_prefix(&root).unwrap_or(&file).components();
    let mut parts = parts.map(|part| part.as_os_str().to_string_lossy());
    let is_left =
        parts.any(|part| part.starts_with('.') || part == "target" || part == "node_modules");
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let why = if kind.is_symlink() {
        "which is a link, so it is not copied"
    } else if !kind.is_file() {
        "which is no file"
    } else if is_left {
        "which is hidden or built, so it is not copied"
    } else if name.ends_with(".rs") || name.starts_with("Cargo.") || name.starts_with("shiba.") {
        "which is another file in the new project"
    } else if kind.len() > layout::MOST_BYTES {
        "which is too large to copy"
    } else if is_ignored(&whole) {
        "which git ignores, so it is not copied"
    } else {
        return Ok(true);
    };
    Err(why.to_string())
}

/// Whether git ignores the file, or may: it is not there, and a `.gitignore` is.
fn is_ignored(file: &Path) -> bool {
    let dir = file.parent().unwrap_or(file);
    let mut git = std::process::Command::new("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        git.env_remove(name);
    }
    // Nothing that the project's own configuration names is run.
    let done = (git.arg("-C").arg(dir))
        .args(["-c", "core.fsmonitor=false", "check-ignore", "-q", "--"])
        .arg(file)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .output();
    match done.ok().and_then(|done| done.status.code()) {
        Some(0) => true,
        Some(1) => false,
        _ => dir.ancestors().any(|dir| dir.join(".gitignore").is_file()),
    }
}

/// Whether `std` has what the crate gives, so that a script, which sees no package, may use it.
pub fn is_std(dep: &Dep) -> bool {
    dep.is_crate()
        && (deps::table().get(&dep.package))
            .and_then(|entry| entry.to.as_ref())
            .is_some_and(|to| to.starts_with("std"))
}

/// Drop the `#[link(..)]` of a library that the package links anyway, which shiba refuses.
fn unlink(
    source: &Path,
    file: &Path,
    links: &BTreeSet<String>,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
) {
    let whole = source.join(file);
    let Some(old) = features::read(source, &whole, files) else {
        return;
    };
    if !old.text.contains("link(") {
        return;
    }
    let Ok(parsed) = tree::parse(&old.text, syn::parse_file) else {
        return;
    };
    struct Found<'a>(&'a BTreeSet<String>, Vec<Range<usize>>);
    impl<'ast> Visit<'ast> for Found<'_> {
        fn visit_item_foreign_mod(&mut self, item: &'ast syn::ItemForeignMod) {
            for attribute in item.attrs.iter().filter(|one| one.path().is_ident("link")) {
                let mut name = None;
                let _ = attribute.parse_nested_meta(|meta| {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    if meta.path.is_ident("name") {
                        name = Some(value.value());
                    }
                    Ok(())
                });
                if name.is_some_and(|name| self.0.contains(&name)) {
                    self.1.push(range(attribute));
                }
            }
        }
    }
    let mut found = Found(links, Vec::new());
    found.visit_file(&parsed);
    let mut edits = Edits::default();
    for place in found.1 {
        edits.replace(line_of(&old.text, place), "");
    }
    if edits.is_empty() {
        return;
    }
    let (mut text, mut lines) = (old.text, old.lines);
    apply(&mut text, &mut lines, edits);
    let html = old.html;
    files.insert(whole, Arc::new(Expanded { text, lines, html }));
}

/// `place` with its line if nothing else is on it: with the line break before, not after, so
/// that the next line keeps its number.
pub fn line_of(text: &str, place: Range<usize>) -> Range<usize> {
    let line = whole_line(text, place);
    if line.start > 0 && text[..line.end].ends_with('\n') {
        line.start - 1..line.end - 1
    } else {
        line
    }
}

fn apply(text: &mut String, lines: &mut Vec<usize>, edits: Edits) -> bool {
    let from = edits.lines(text);
    let Some(new) = edits.apply(text) else {
        return false;
    };
    if let Some(from) = from {
        *lines = from.iter().map(|line| lines[line - 1]).collect();
    }
    *text = new;
    true
}

/// Calls `each` with every list of tokens and each place in it.
pub fn walk(tokens: TokenStream, each: &mut dyn FnMut(&[TokenTree], usize)) {
    let all: Vec<TokenTree> = tokens.into_iter().collect();
    for at in 0..all.len() {
        each(&all, at);
        if let TokenTree::Group(group) = &all[at] {
            walk(group.stream(), each);
        }
    }
}

pub fn string(token: &TokenTree) -> Option<String> {
    let TokenTree::Literal(literal) = token else {
        return None;
    };
    let text = literal.to_string();
    if !text.starts_with(['"', 'r']) {
        return None;
    }
    syn::parse_str::<syn::LitStr>(&text)
        .ok()
        .map(|text| text.value())
}

fn text_of(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(one) => match &one.lit {
            syn::Lit::Str(text) => Some(text.value()),
            _ => None,
        },
        Expr::Reference(one) => text_of(&one.expr),
        Expr::Paren(one) => text_of(&one.expr),
        Expr::Call(call) if ends(&call.func, &["Path", "new"]) => {
            call.args.first().and_then(text_of)
        }
        _ => None,
    }
}

/// The strings of a list, if it holds nothing else.
fn texts_of(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::Array(list) => list.elems.iter().map(text_of).collect(),
        Expr::Reference(one) => texts_of(&one.expr),
        Expr::Macro(call) if call.mac.path.is_ident("vec") => {
            arguments(&call.mac).iter().map(text_of).collect()
        }
        _ => None,
    }
}

/// Whether `expr` is a path that ends in `names`.
fn ends(expr: &Expr, names: &[&str]) -> bool {
    let Expr::Path(path) = expr else {
        return false;
    };
    let parts = &path.path.segments;
    parts.len() >= names.len()
        && (parts.iter().rev())
            .zip(names.iter().rev())
            .all(|(part, name)| part.ident == name)
}

/// Whether the words of `text` have one of `names`.
fn mentions(text: &str, names: &BTreeSet<String>) -> bool {
    let mut found = false;
    let tokens = text.parse::<TokenStream>().unwrap_or_default();
    walk(tokens, &mut |all, at| {
        let member =
            at > 0 && matches!(&all[at - 1], TokenTree::Punct(mark) if mark.as_char() == '.');
        if let TokenTree::Ident(word) = &all[at] {
            found |= !member && names.contains(&word.to_string());
        }
        // `"{name}"`
        if let Some(text) = string(&all[at]) {
            found |= names.iter().any(|name| {
                text.contains(&format!("{{{name}}}")) || text.contains(&format!("{{{name}:"))
            });
        }
    });
    found
}

/// The name of a crate and those that the code takes from it.
struct Heads {
    names: BTreeSet<String>,
    /// The `use` of them.
    imports: Vec<Range<usize>>,
}

/// Where a crate comes in: `head::x`, `use head`.
fn heads(text: &str, file: &syn::File, head: &str) -> Option<(Heads, usize)> {
    let mut line = None;
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        let TokenTree::Ident(word) = &all[at] else {
            return;
        };
        let mark = |at: Option<usize>| matches!(at.and_then(|at| all.get(at)), Some(TokenTree::Punct(mark)) if mark.as_char() == ':');
        let after = at.checked_sub(1).and_then(|at| all.get(at));
        let imported =
            matches!(after, Some(TokenTree::Ident(word)) if word == "use" || word == "crate");
        if word == head && !mark(at.checked_sub(1)) && (mark(Some(at + 1)) || imported) {
            line.get_or_insert(word.span().start().line);
        }
    });
    let mut found = Heads {
        names: BTreeSet::from([head.to_string()]),
        imports: Vec::new(),
    };
    for item in &file.items {
        let own = match item {
            syn::Item::Use(item) => {
                let leads = match &item.tree {
                    syn::UseTree::Path(path) => path.ident == head,
                    syn::UseTree::Name(name) => name.ident == head,
                    syn::UseTree::Rename(name) => name.ident == head,
                    _ => false,
                };
                if leads {
                    bound(&item.tree, &mut found.names);
                }
                leads
            }
            syn::Item::ExternCrate(item) => item.ident == head,
            _ => false,
        };
        if own {
            found.imports.push(range(item));
        }
    }
    line.map(|line| (found, line))
}

/// The names that a `use` brings in.
fn bound(tree: &syn::UseTree, names: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Path(path) => bound(&path.tree, names),
        syn::UseTree::Name(name) => {
            names.insert(name.ident.to_string());
        }
        syn::UseTree::Rename(name) => {
            names.insert(name.rename.to_string());
        }
        syn::UseTree::Group(group) => group.items.iter().for_each(|one| bound(one, names)),
        syn::UseTree::Glob(_) => {}
    }
}

/// What to do about a crate that a script cannot use here.
fn advice(package: &str) -> &'static str {
    match package {
        "built" | "shadow-rs" => {
            "; it writes facts of the build, such as the time and the versions, as code: \
             `shibac import --run-macros` puts that where it is included"
        }
        name if name.starts_with("vergen") => {
            "; it sets variables that the code reads with `env!`, which shiba takes from where \
             `shibac` is started: set them there"
        }
        "pkg-config" | "system-deps" => {
            "; name the library with `pkg-config` in `[dependencies.c]`"
        }
        "cmake" | "autotools" => {
            "; build the library by hand and name it with `static` in `[dependencies.c]`"
        }
        "bindgen" => "; `import c` reads a header by itself",
        "winres" | "winresource" | "embed-resource" | "tauri-winres" => {
            "; shiba puts no resources into a Windows program"
        }
        _ => "",
    }
}

pub fn main_of(file: &syn::File) -> Option<&syn::ItemFn> {
    file.items.iter().find_map(|item| match item {
        syn::Item::Fn(item) if item.sig.ident == "main" => Some(item),
        _ => None,
    })
}

fn stmt_range(stmt: &Stmt) -> Range<usize> {
    let mut place = range(stmt);
    if let Stmt::Expr(_, Some(semi)) = stmt {
        place.end = range(semi).end;
    }
    place
}

struct Work<'a> {
    source: &'a Path,
    package: &'a CargoPackage,
    script: &'a Path,
    text: String,
    /// The line in the file of each line of `text`.
    lines: Vec<usize>,
    found: Vec<(Kind, usize, String)>,
    /// What was found where it leads.
    follows: Found,
    /// The libraries that it links or compiles.
    links: BTreeSet<String>,
    /// Functions to put at the end of the script, by name.
    helpers: BTreeMap<String, String>,
    /// The build dependencies that are not needed any more.
    done: BTreeSet<String>,
    /// The files it names for cargo to watch.
    watched: Vec<(usize, String)>,
    /// What it asks for in vain, which matters if it runs.
    asked: Vec<(Kind, usize, String)>,
    left: Left,
}

impl Work<'_> {
    /// Whether something is left to run.
    fn convert(&mut self) -> Result<bool, Refused> {
        if self.package.macros {
            return Err((0, crate::cargo::MACRO_CRATE.to_string()));
        }
        self.crates()?;
        let modules = self.modules()?;
        self.tauri()?;
        self.cc()?;
        self.follow(&modules)?;
        self.directives()?;
        self.variables()?;
        let file = self.parsed()?;
        let helpers: BTreeSet<String> = self.helpers.keys().cloned().collect();
        let is_kept = !is_idle(&file, &helpers);
        for text in self.helpers.values() {
            self.text = format!("{}\n\n{}", self.text.trim_end(), text.trim_end());
        }
        self.text.push('\n');
        let last = self.lines.last().copied().unwrap_or(1);
        self.lines.resize(self.text.matches('\n').count() + 1, last);
        if is_kept {
            self.left.files.append(&mut self.watched);
            self.found.append(&mut self.asked);
        }
        Ok(is_kept)
    }

    fn parsed(&self) -> Result<syn::File, Refused> {
        tree::parse(&self.text, syn::parse_file).map_err(|why| {
            let line = why.span().start().line;
            (line, format!("it does not parse as Rust ({why})"))
        })
    }

    fn line(&self, at: usize) -> usize {
        let line = self.text[..at].matches('\n').count();
        self.lines.get(line).copied().unwrap_or(0)
    }

    fn edit(&mut self, edits: Edits) -> Result<(), Refused> {
        if apply(&mut self.text, &mut self.lines, edits) {
            Ok(())
        } else {
            Err((0, "importer bug: two edits overlap".to_string()))
        }
    }

    /// The crates that are not in `std`.
    fn crates(&self) -> Result<(), Refused> {
        let file = self.parsed()?;
        for dep in self.package.build.iter().filter(|dep| !is_std(dep)) {
            if matches!(dep.package.as_str(), "cc" | "tauri-build") && dep.is_crate() {
                continue;
            }
            if let Some((_, line)) = heads(&self.text, &file, &dep.key.replace('-', "_")) {
                let line = self.lines.get(line - 1).copied().unwrap_or(line);
                let why = format!(
                    "it uses `{}`, and `{OUT}` sees no package{}",
                    shown(&dep.package),
                    advice(&dep.package)
                );
                return Err((line, why));
            }
        }
        Ok(())
    }

    /// Its modules in files become part of it as they are, so there is nothing of cargo in them.
    /// Gives the name and the text of each.
    fn modules(&self) -> Result<Vec<(String, String)>, Refused> {
        let reads = |at: usize, what: &str| {
            let why = format!(
                "it has `{what}!`, which reads something when it is compiled, and a `{OUT}` is \
                 compiled elsewhere: read it when it runs"
            );
            Err((at, why))
        };
        if let Some((line, what)) = follow::compiles_with(&self.text) {
            return reads(self.lines.get(line - 1).copied().unwrap_or(line), &what);
        }
        let root = Root {
            rust: self.script.to_path_buf(),
            out: PathBuf::from(OUT),
            children: PathBuf::new(),
            whole: true,
        };
        let files = tree::walk(self.source, &root, &mut Vec::new());
        let above = self.script.parent().unwrap_or(Path::new(""));
        let mut all = Vec::new();
        for item in &self.parsed()?.items {
            let syn::Item::Mod(item) = item else {
                continue;
            };
            let name = item.ident.to_string();
            let own = [format!("{name}.rs"), format!("{name}/mod.rs")].map(|own| above.join(own));
            let module = files.iter().skip(1).find(|file| own.contains(&file.rust));
            let text = module.and_then(|module| tree::read(self.source, &module.rust).ok());
            if let Some(text) = text {
                all.push((name, text));
            } else {
                let line = item.ident.span().start().line;
                let line = self.lines.get(line - 1).copied().unwrap_or(line);
                let why = format!("its module `{}` is no file of the project", shown(&name));
                return Err((line, why));
            }
        }
        for module in files.iter().skip(1) {
            let text = tree::read(self.source, &module.rust).unwrap_or_default();
            if let Some((_, what)) = follow::compiles_with(&text) {
                return reads(0, &what);
            }
            let mut names = Vec::new();
            walk(text.parse().unwrap_or_default(), &mut |all, at| {
                names.extend(string(&all[at]));
            });
            let own = names.iter().any(|name| is_said(name) || is_cargos(name));
            let of_crate = self.package.build.iter().any(|dep| {
                let head = dep.key.replace('-', "_");
                !is_std(dep) && mentions(&text, &BTreeSet::from([head]))
            });
            if own || of_crate {
                let name = shown(&paths::slashed(&module.rust));
                let why = format!(
                    "its module `{name}` tells or asks cargo something, or uses a crate: move \
                     that into the script itself"
                );
                return Err((0, why));
            }
        }
        Ok(all)
    }

    /// Leaves out a script that does what the import does not know.
    fn follow(&mut self, modules: &[(String, String)]) -> Result<(), Refused> {
        let mut read = BTreeSet::new();
        for one in self.reads(&self.parsed()?).all {
            read.insert(one.literal.start);
        }
        let dir = &self.package.dir;
        let script = follow::Script {
            text: &self.text,
            modules,
            vars: &|name| self.gives(name),
            read,
            file: &|path| copied(self.source, dir, path),
            directory: &|path| {
                let place = paths::known(&dir.join(path));
                place.is_some_and(|place| self.source.join(place).is_dir())
            },
        };
        let line = |line: usize| match line {
            0 => 0,
            _ => self.lines.get(line - 1).copied().unwrap_or(line),
        };
        let mut found = follow::follow(&script).map_err(|(at, why)| (line(at), why))?;
        for (at, file) in std::mem::take(&mut found.files) {
            self.watched.push((line(at), file));
        }
        self.follows = found;
        Ok(())
    }

    /// What `build.shiba` finds in a variable of the Rust script.
    fn gives(&self, name: &str) -> Given {
        match self.variable(name) {
            Some(Variable::Same) => Given::OutDir,
            Some(Variable::Named("SHIBA_PKG_DIR")) => Given::PackageDir,
            Some(Variable::Named("SHIBA_PROFILE")) => {
                Given::Texts(vec!["debug".to_string(), "release".to_string()])
            }
            Some(Variable::Value(text)) => Given::Texts(vec![text]),
            Some(Variable::Named(_) | Variable::On(_) | Variable::Made(..)) => Given::Word,
            None if is_cargos(name) => Given::Gone,
            None => Given::Own,
        }
    }

    fn head(&self, package: &str) -> Option<String> {
        let mut deps = self.package.build.iter();
        let dep = deps.find(|dep| dep.package == package && dep.is_crate())?;
        Some(dep.key.replace('-', "_"))
    }

    /// `tauri_build::build()` and what is only for it.
    fn tauri(&mut self) -> Result<(), Refused> {
        let Some(head) = self.head("tauri-build") else {
            return Ok(());
        };
        let file = self.parsed()?;
        self.done.insert("tauri-build".to_string());
        let Some((heads, line)) = heads(&self.text, &file, &head) else {
            return Ok(());
        };
        let line = self.lines.get(line - 1).copied().unwrap_or(line);
        let mut strip = Strip {
            text: &self.text,
            names: heads.names,
            gone: Vec::new(),
            tail: None,
            more: None,
        };
        let main = main_of(&file);
        if let Some(main) = main {
            strip.block(&main.block, true);
        }
        let Strip {
            gone,
            names,
            tail,
            more,
            ..
        } = strip;
        if let Some(at) = more {
            let why = "it does something else in one statement with `tauri_build`";
            return Err((self.line(at), why.to_string()));
        }
        let mut edits = Edits::default();
        let mut asked = BTreeSet::new();
        for place in gone.iter().chain(&heads.imports) {
            let old = &self.text[place.clone()];
            let mut said = false;
            walk(old.parse().unwrap_or_default(), &mut |all, at| {
                said |= string(&all[at]).is_some_and(|text| is_said(&text));
                if let TokenTree::Ident(word) = &all[at] {
                    asked.insert(word.to_string());
                }
            });
            if said {
                return Err((
                    line,
                    "it tells cargo something in one statement with `tauri_build`".to_string(),
                ));
            }
            let needs_value = tail.as_ref() == Some(place)
                && main.is_some_and(|main| !matches!(main.sig.output, syn::ReturnType::Default));
            if needs_value {
                edits.replace(place.clone(), "Ok(())");
            } else {
                edits.replace(line_of(&self.text, place.clone()), "");
            }
        }
        self.edit(edits)?;
        if mentions(&self.text, &names) {
            return Err((
                line,
                "what it does with `tauri_build` is more than statements of `main`".to_string(),
            ));
        }
        let mut text = String::from(
            "`tauri_build` is not needed: the configuration, the front end and the capabilities \
             are in the code, where `generate_context!` was. A Windows program gets no icon, \
             version or manifest; `bundle.resources` and `externalBin` are not put beside the \
             program; the `cfg` `dev` is not set",
        );
        for (name, what) in [
            ("windows_attributes", "nor are the `WindowsAttributes` used"),
            (
                "app_manifest",
                "nor is the `AppManifest`: a page may call each command of the program that its \
                 capabilities do not deny",
            ),
            (
                "plugin",
                "nor are the permissions of the plugins that are declared here",
            ),
            (
                "capabilities_path_pattern",
                "and the capabilities are those in `capabilities`, whatever the pattern here",
            ),
            ("codegen", "nor is the `CodegenContext` made"),
        ] {
            if asked.contains(name) {
                text.push_str(", ");
                text.push_str(what);
            }
        }
        self.found.push((Kind::NotConverted, line, text));
        Ok(())
    }

    /// `cc::Build` with nothing but what `[dependencies.c]` can say.
    fn cc(&mut self) -> Result<(), Refused> {
        let Some(head) = self.head("cc") else {
            return Ok(());
        };
        let file = self.parsed()?;
        self.done.insert("cc".to_string());
        let Some((mut heads, line)) = heads(&self.text, &file, &head) else {
            return Ok(());
        };
        let line = self.lines.get(line - 1).copied().unwrap_or(line);
        let refuse = |line: usize, why: String| {
            let why = format!(
                "{why}: write an entry of `[dependencies.c]` for the C files, or compile them by hand"
            );
            Err((line, why))
        };
        let mut open: BTreeMap<String, CLib> = BTreeMap::new();
        let mut edits = Edits::default();
        let mut libs = Vec::new();
        let mut leaves = false;
        let statements = main_of(&file).map_or(&[][..], |main| &main.block.stmts);
        for stmt in statements {
            let place = stmt_range(stmt);
            let read = builder(stmt).and_then(|(name, expr)| {
                let (base, calls) = chain(expr);
                let first = path_start(base)?;
                let own = match base {
                    Expr::Call(call) if ends(&call.func, &["Build", "new"]) => {
                        heads.names.contains(&first).then_some(None)
                    }
                    Expr::Path(_) => open.contains_key(&first).then_some(Some(first)),
                    _ => None,
                }?;
                Some((name, own, calls))
            });
            let Some((name, own, calls)) = read else {
                leaves |= can_leave(&self.text[place]);
                continue;
            };
            let at = self.line(place.start);
            if leaves || self.text[place.clone()].starts_with('#') {
                return refuse(at, "`cc::Build` may not be reached".to_string());
            }
            let mut lib = (own.as_ref().and_then(|name| open.get(name)).cloned()).unwrap_or(CLib {
                name: String::new(),
                header: String::new(),
                sources: Vec::new(),
                include: Vec::new(),
            });
            for call in calls {
                match build_call(call, &mut lib) {
                    Ok(true) => {
                        let mut made = lib.clone();
                        self.c_files(&mut made, at).or_else(|why| refuse(at, why))?;
                        if (libs.iter()).any(|other: &CLib| other.name == made.name) {
                            return refuse(at, format!("`{}` is compiled twice", made.name));
                        }
                        libs.push(made);
                    }
                    Ok(false) => {}
                    Err(why) => return refuse(at, why),
                }
            }
            if let Some(name) = own.or(name) {
                heads.names.insert(name.clone());
                open.insert(name, lib);
            }
            edits.replace(line_of(&self.text, place), "");
        }
        for import in heads.imports {
            edits.replace(line_of(&self.text, import), "");
        }
        self.edit(edits)?;
        if mentions(&self.text, &heads.names) {
            let why = "it uses `cc` in another way than plain statements of `main`";
            return refuse(line, why.to_string());
        }
        self.links.extend(libs.iter().map(|lib| lib.name.clone()));
        self.left.c = libs;
        Ok(())
    }

    /// Checks the files of `lib`, and finds the headers they include.
    fn c_files(&mut self, lib: &mut CLib, line: usize) -> Result<(), String> {
        let dir = &self.package.dir;
        let known = |path: &str| {
            paths::known(&dir.join(path))
                .filter(|file| self.source.join(file).exists() && paths::inside(self.source, file))
        };
        if lib.sources.is_empty() {
            return Err("`cc::Build` compiles no file".to_string());
        }
        let mut found = Vec::new();
        let missing = |path: &str| format!("`{}` is not in the project", shown(path));
        for path in &lib.sources {
            if Path::new(path).extension().is_none_or(|end| end != "c") {
                return Err(format!("`{}` is not C", shown(path)));
            }
            if !(copied(self.source, dir, path))
                .map_err(|why| format!("it compiles `{}`, {why}", shown(path)))?
            {
                return Err(missing(path));
            }
            let file = known(path).ok_or_else(|| missing(path))?;
            found.push((path.clone(), file));
        }
        for path in &lib.include {
            known(path).ok_or_else(|| missing(path))?;
        }
        let mut headers: Vec<String> = Vec::new();
        let mut at = 0;
        while let Some((_, file)) = found.get(at).cloned() {
            at += 1;
            let bytes = std::fs::read(self.source.join(&file)).unwrap_or_default();
            for name in String::from_utf8_lossy(&bytes).lines().filter_map(included) {
                let beside = file.parent().unwrap_or(Path::new("")).join(&name);
                let below = lib.include.iter().map(|to| dir.join(to).join(&name));
                let header = std::iter::once(beside).chain(below).find_map(|path| {
                    let path = paths::known(&path)?;
                    let is_there = self.source.join(&path).is_file();
                    (is_there && paths::inside(self.source, &path)).then_some(path)
                });
                let Some(header) = header else {
                    continue;
                };
                let path = paths::relative(dir, &header);
                if !found.iter().any(|(_, known)| *known == header) {
                    copied(self.source, dir, &path)
                        .map_err(|why| format!("it includes `{}`, {why}", shown(&path)))?;
                    headers.push(path.clone());
                    found.push((path, header));
                }
            }
        }
        let own = |path: &&String| {
            Path::new(path)
                .file_stem()
                .is_some_and(|stem| stem == &*lib.name)
        };
        // Only `import c` reads it, but an entry has to name one that is there.
        let header = (headers.iter().find(own)).or(headers.first());
        lib.header = header.unwrap_or(&lib.sources[0]).clone();
        (self.left.files).extend(found.into_iter().map(|(path, _)| (line, path)));
        Ok(())
    }

    /// `println!("cargo:..")`.
    fn directives(&mut self) -> Result<(), Refused> {
        let file = self.parsed()?;
        let mut said = Said::default();
        said.visit_file(&file);
        let mut strings = Vec::new();
        walk(self.text.parse().unwrap_or_default(), &mut |all, at| {
            if let Some(text) = string(&all[at]).filter(|text| is_said(text)) {
                strings.push((all[at].span().byte_range(), text));
            }
        });
        let mut edits = Edits::default();
        let mut again: Vec<Again<'_>> = Vec::new();
        let mut always = None;
        let mut handled = BTreeSet::new();
        for one in &said.0 {
            let line = self.line(one.place.start);
            let is_new = one.text.starts_with("cargo::");
            let body = one
                .text
                .trim_start_matches("cargo:")
                .trim_start_matches(':');
            let body = body.strip_suffix('\n').unwrap_or(body);
            let Some((key, value)) = body.split_once('=').filter(|(key, _)| !key.contains('{'))
            else {
                continue;
            };
            if body.contains('\n') {
                continue;
            }
            handled.insert(one.literal.start);
            let gone = |edits: &mut Edits| self.gone(one, edits);
            let end = &one.text[one.text.len() - usize::from(one.text.ends_with('\n'))..];
            let name = one.text.split(':').next().unwrap_or_default();
            // It may be a secret.
            let value_shown = match value.split_once('=') {
                Some((name, value)) if key == "rustc-env" && !value.contains('{') => {
                    format!("{name}=..")
                }
                _ => value.to_string(),
            };
            let shown = shown(&format!(
                "{name}:{}{key}={value_shown}",
                if is_new { ":" } else { "" }
            ));
            let mut told = Vec::new();
            let mut lost = |why: &str| {
                told.push((Kind::NotConverted, line, format!("`{shown}`: {why}")));
            };
            let literal = one.literal.clone();
            let mut say = |text: String| edits.replace(literal.clone(), format!("{text:?}"));
            match key {
                "rerun-if-changed" => {
                    let plain = (!value.contains(['{', '}'])).then(|| value.to_string());
                    again.push((line, plain, one, literal));
                    continue;
                }
                "rerun-if-env-changed" => always = always.or(Some((line, "a variable"))),
                "rustc-link-lib" => match library(value) {
                    Some((name, is_static)) => {
                        if is_static {
                            self.found.push((
                                Kind::Check,
                                line,
                                format!("`{shown}`: the linker takes a shared library of this name if it finds one first"),
                            ));
                        }
                        say(format!("shiba:link-lib={name}{end}"));
                        continue;
                    }
                    None => lost("`shiba:link-lib=` takes only a name, `-l<name>` or `-framework <name>`"),
                },
                "rustc-link-search" => {
                    let split = value.split_once('=');
                    let kinds = ["native", "all", "dependency", "crate", "framework"];
                    let (kind, path) = split
                        .filter(|(kind, _)| kinds.contains(kind))
                        .unwrap_or(("all", value));
                    if matches!(kind, "native" | "all") {
                        let is_path = one.paths && value.starts_with("{}");
                        if path.starts_with('{') && split.is_none() && !is_path {
                            self.found.push((
                                Kind::Check,
                                line,
                                format!("`{shown}`: what is written here must be a path alone, without a kind such as `native=`"),
                            ));
                        }
                        let below = !path.starts_with(['{', '/', '\\']) && !path.contains(":\\");
                        if below && self.package.dir != self.package.workspace {
                            self.found.push((
                                Kind::Check,
                                line,
                                format!("`{shown}`: cargo takes this path from the workspace's directory, shiba from the package's"),
                            ));
                        }
                        say(format!("shiba:link-search={path}{end}"));
                        continue;
                    }
                    lost("shiba looks for libraries only, in directories without a kind");
                }
                // Only for a lint.
                "rustc-check-cfg" => {}
                "rustc-cfg" => lost("a build script cannot set a `cfg` in shiba: make it a feature, or write the condition it stands for"),
                "rustc-env" => {
                    let name = value.split('=').next().unwrap_or_default();
                    if !self.follows.given.contains_key(name) {
                        lost("a build script cannot set a variable for the code in shiba, and this value is not text that `main` always prints: set the variable where `shibac` is started, and `env!` reads it");
                    }
                }
                "warning" => {
                    told.push((
                        Kind::Check,
                        line,
                        format!("`{shown}`: shiba shows what a build script writes only if it fails"),
                    ));
                    self.found.append(&mut told);
                    say(format!("warning: {value}"));
                    edits.replace(one.name.clone(), "eprintln");
                    continue;
                }
                "error" if is_new => {
                    say(value.to_string());
                    edits.replace(one.name.clone(), "panic");
                    continue;
                }
                key if key.starts_with("rustc-") => lost("it has no counterpart: shiba passes no other flags to the compiler or the linker"),
                _ => lost("it is for the build scripts of packages that use this one, which cannot read it in shiba"),
            }
            gone(&mut edits);
            self.found.append(&mut told);
        }
        self.again(&again, always, &mut edits);
        for (place, text) in strings {
            if handled.contains(&place.start) {
                continue;
            }
            let text: String = text.trim().chars().take(60).collect();
            self.found.push((
                Kind::NotConverted,
                self.line(place.start),
                format!("`{}`: what this tells cargo is put together when the script runs, or not by a `println!` of its own: write it as `shiba:link-lib=`, `shiba:link-search=` or `shiba:rerun-if-changed=`", shown(&text)),
            ));
        }
        self.edit(edits)
    }

    /// Takes a line for cargo out, and leaves what its values do.
    fn gone(&self, one: &Say, edits: &mut Edits) {
        let kept: Vec<String> = (one.values.iter())
            .map(|value| format!("&({}),", &self.text[value.clone()]))
            .collect();
        let kept = (!kept.is_empty()).then(|| format!("let _ = ({});", kept.join(" ")));
        match kept {
            None if one.is_stmt => {
                edits.replace(line_of(&self.text, one.whole.clone()), "");
            }
            None => edits.replace(one.place.clone(), "()"),
            Some(kept) if one.is_stmt => edits.replace(one.place.clone(), kept),
            Some(kept) => edits.replace(one.place.clone(), format!("{{ {kept} }}")),
        }
    }

    /// `rerun-if-changed`. Shiba looks at files only, and runs a script that names none in
    /// every build; so does one that names what shiba cannot watch, which is never too seldom.
    fn again(
        &mut self,
        again: &[Again<'_>],
        always: Option<(usize, &'static str)>,
        edits: &mut Edits,
    ) {
        let dir = &self.package.dir;
        let new = |path: &str| -> Option<String> {
            let file = paths::known(&dir.join(path))?;
            if file == *self.script {
                return Some(OUT.to_string());
            }
            if file == dir.join("Cargo.toml") {
                return Some(shiba_pkg::MANIFEST.to_string());
            }
            let is_there = copied(self.source, dir, path) == Ok(true);
            (is_there && !Path::new(path).is_absolute()).then(|| path.to_string())
        };
        let mut always = always;
        for (line, path, ..) in again {
            let what = match path {
                None => "a path that is made when it runs",
                Some(path) if new(path).is_none() => {
                    "what is no file, or another one in the new project"
                }
                Some(_) => continue,
            };
            always = always.or(Some((*line, what)));
        }
        let mut watched = Vec::new();
        for (line, path, one, literal) in again {
            let new = path.as_deref().and_then(new);
            if let Some(new) = new.clone().filter(|_| always.is_none()) {
                if path.as_ref() == Some(&new) {
                    watched.push((*line, new.clone()));
                }
                edits.replace(
                    literal.clone(),
                    format!("{:?}", format!("shiba:rerun-if-changed={new}")),
                );
            } else {
                self.gone(one, edits);
            }
        }
        self.watched.append(&mut watched);
        if let Some((line, what)) = always {
            self.asked.push((
                Kind::Check,
                line,
                format!("`{OUT}` runs in every build: the Rust script asks cargo to watch {what}, and shiba watches files only"),
            ));
        }
    }

    fn reads(&self, file: &syn::File) -> Reads {
        let mut reads = Reads::default();
        for item in &file.items {
            if let syn::Item::Use(item) = item {
                let mut names = BTreeSet::new();
                bound(&item.tree, &mut names);
                reads.bare.extend(names);
            }
        }
        reads.visit_file(file);
        reads
    }

    /// What cargo sets for a build script.
    fn variables(&mut self) -> Result<(), Refused> {
        let file = self.parsed()?;
        let reads = self.reads(&file);
        let mut edits = Edits::default();
        let mut handled = BTreeSet::new();
        for read in &reads.all {
            let Some(new) = self.variable(&read.name) else {
                continue;
            };
            handled.insert(read.literal.start);
            match new {
                Variable::Same => {}
                Variable::Named(name) => edits.replace(read.literal.clone(), format!("{name:?}")),
                Variable::On(condition) => {
                    if let Some((place, is_there)) = &read.asks {
                        let after = self.text[place.end..].trim_start();
                        let is_more = after.starts_with(['.', '?']) || after.starts_with("as ");
                        let new = match (*is_there, is_more) {
                            (true, _) => condition,
                            (false, false) => format!("!{condition}"),
                            (false, true) => format!("(!{condition})"),
                        };
                        edits.replace(place.clone(), new);
                    } else {
                        let name = self.helper("cargo_feature", FEATURE);
                        let new = wrapped(&format!("{name}({condition})"), read.is_os);
                        edits.replace(read.call.clone(), new);
                    }
                }
                Variable::Value(text) => {
                    let new = format!("Ok::<String, std::env::VarError>({text:?}.to_string())");
                    edits.replace(read.call.clone(), wrapped(&new, read.is_os));
                }
                Variable::Made(name, body) => {
                    let name = self.helper(&name, body);
                    edits.replace(read.call.clone(), wrapped(&format!("{name}()"), read.is_os));
                }
            }
        }
        let mut told = Vec::new();
        walk(self.text.parse().unwrap_or_default(), &mut |all, at| {
            let place = all[at].span().byte_range();
            if let Some(name) = string(&all[at]).filter(|name| is_cargos(name)) {
                if !handled.contains(&place.start) {
                    let why = if self.variable(&name).is_some() {
                        "this place was not read as `std::env::var` of it, so it asks for cargo's name"
                    } else {
                        "it is not set here"
                    };
                    told.push((
                        place.start,
                        format!(
                            "`{}`: cargo sets it for a build script, shibac does not: {why}",
                            shown(&name)
                        ),
                    ));
                }
            }
        });
        for (at, text) in told {
            let one = (Kind::NotConverted, self.line(at), text);
            self.asked.push(one);
        }
        self.edit(edits)
    }

    /// The name that a function of the text of `body` has in the script.
    fn helper(&mut self, name: &str, body: &str) -> String {
        let mut free = name.to_string();
        while mentions(&self.text, &BTreeSet::from([free.clone()])) {
            free.push('_');
        }
        let text = body.replace("NAME", &free);
        self.helpers.insert(free.clone(), text);
        free
    }

    /// `None` for a variable that is not cargo's, or that nothing gives here.
    fn variable(&self, name: &str) -> Option<Variable> {
        if name == "OUT_DIR" {
            return Some(Variable::Same);
        }
        let new = match name {
            "CARGO_MANIFEST_DIR" => "SHIBA_PKG_DIR",
            "TARGET" => "SHIBA_TARGET",
            "PROFILE" => "SHIBA_PROFILE",
            _ => "",
        };
        if !new.is_empty() {
            return Some(Variable::Named(new));
        }
        if let Some(key) = name.strip_prefix("CARGO_FEATURE_") {
            let is_it = |one: &&String| one.to_uppercase().replace('-', "_") == key;
            let mut all = self.package.features.keys().filter(is_it);
            let feature = all.next().filter(|_| all.next().is_none())?;
            return Some(Variable::On(format!("cfg!(feature = {feature:?})")));
        }
        if let Some(key) = name.strip_prefix("CARGO_CFG_") {
            let (_, body) = CFGS.iter().find(|(name, _)| *name == key)?;
            return Some(Variable::Made(name.to_lowercase(), body));
        }
        let version = &self.package.version;
        let (short, pre) = version.split_once('-').unwrap_or((version, ""));
        let short = short.split('+').next().unwrap_or_default();
        let part = |at| short.split('.').nth(at).unwrap_or("0");
        let value = match name {
            "CARGO_PKG_NAME" => &self.package.name,
            "CARGO_PKG_VERSION" => version,
            "CARGO_PKG_VERSION_MAJOR" => part(0),
            "CARGO_PKG_VERSION_MINOR" => part(1),
            "CARGO_PKG_VERSION_PATCH" => part(2),
            "CARGO_PKG_VERSION_PRE" => pre.split('+').next().unwrap_or_default(),
            _ => return None,
        };
        Some(Variable::Value(value.to_string()))
    }
}

/// What reads a variable of cargo now.
enum Variable {
    Same,
    /// Another variable.
    Named(&'static str),
    /// It is set if this holds.
    On(String),
    Value(String),
    /// A function, with its text.
    Made(String, &'static str),
}

fn wrapped(call: &str, is_os: bool) -> String {
    if is_os {
        format!("{call}.ok().map(std::ffi::OsString::from)")
    } else {
        call.to_string()
    }
}

const FEATURE: &str = "/// What cargo's variable of a feature would be.
fn NAME(on: bool) -> Result<String, std::env::VarError> {
    if on {
        Ok(\"1\".to_string())
    } else {
        Err(std::env::VarError::NotPresent)
    }
}
";

/// `CARGO_CFG_*` from the target: the `cfg` of a script is that of the machine it runs on.
const CFGS: [(&str, &str); 8] = [
    (
        "TARGET_OS",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    let name = if target.contains(\"darwin\") {
        \"macos\"
    } else if target.contains(\"ios\") {
        \"ios\"
    } else if target.contains(\"windows\") {
        \"windows\"
    } else if target.contains(\"android\") {
        \"android\"
    } else if target.contains(\"linux\") {
        \"linux\"
    } else if target.contains(\"freebsd\") {
        \"freebsd\"
    } else {
        \"unknown\"
    };
    Ok(name.to_string())
}
",
    ),
    (
        "TARGET_ARCH",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    let name = target.split('-').next().unwrap_or(\"\");
    let name = match name {
        \"i386\" | \"i586\" | \"i686\" => \"x86\",
        \"arm64\" => \"aarch64\",
        \"riscv64gc\" => \"riscv64\",
        name if name.starts_with(\"armv\") => \"arm\",
        name => name,
    };
    Ok(name.to_string())
}
",
    ),
    (
        "TARGET_ENV",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    let name = if target.ends_with(\"msvc\") {
        \"msvc\"
    } else if target.contains(\"musl\") {
        \"musl\"
    } else if target.contains(\"gnu\") {
        \"gnu\"
    } else {
        \"\"
    };
    Ok(name.to_string())
}
",
    ),
    (
        "TARGET_FAMILY",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    let name = if target.contains(\"windows\") {
        \"windows\"
    } else if target.starts_with(\"wasm\") {
        \"wasm\"
    } else {
        \"unix\"
    };
    Ok(name.to_string())
}
",
    ),
    (
        "TARGET_POINTER_WIDTH",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    let arch = target.split('-').next().unwrap_or(\"\");
    let width = if arch.contains(\"64\") { \"64\" } else { \"32\" };
    Ok(width.to_string())
}
",
    ),
    (
        "TARGET_ENDIAN",
        "fn NAME() -> Result<String, std::env::VarError> {
    Ok(\"little\".to_string())
}
",
    ),
    (
        "UNIX",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    if target.contains(\"windows\") || target.starts_with(\"wasm\") {
        Err(std::env::VarError::NotPresent)
    } else {
        Ok(String::new())
    }
}
",
    ),
    (
        "WINDOWS",
        "fn NAME() -> Result<String, std::env::VarError> {
    let target = std::env::var(\"SHIBA_TARGET\")?;
    if target.contains(\"windows\") {
        Ok(String::new())
    } else {
        Err(std::env::VarError::NotPresent)
    }
}
",
    ),
];

/// Whether `text` tells cargo something.
fn is_said(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("cargo:"))
}

/// Whether cargo sets the variable `name` for a build script, or some that start so.
fn is_cargos(name: &str) -> bool {
    const PLAIN: [&str; 13] = [
        "CARGO",
        "DEBUG",
        "HOST",
        "NUM_JOBS",
        "OPT_LEVEL",
        "PROFILE",
        "RUSTC",
        "RUSTC_LINKER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTC_WRAPPER",
        "RUSTDOC",
        "RUSTFLAGS",
        "TARGET",
    ];
    let starts = ["CARGO_", "DEP_"];
    PLAIN.contains(&name)
        || !name.contains(' ') && starts.iter().any(|start| name.starts_with(start))
}

/// The name in a line `#include "x"`, or `<x>`, which may be in a directory of the project too.
fn included(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix('#')?.trim_start();
    let rest = rest.strip_prefix("include")?.trim_start();
    let end = match rest.chars().next()? {
        '"' => '"',
        '<' => '>',
        _ => return None,
    };
    let (name, _) = rest[1..].split_once(end)?;
    Some(name.to_string())
}

/// What `rustc-link-lib` names, for `shiba:link-lib=`, and whether it is a static library.
fn library(value: &str) -> Option<(String, bool)> {
    let (kind, name) = match value.split_once('=') {
        Some((kind, _)) if kind.contains(['{', '}']) => return None,
        Some((kind, name)) => (kind, name),
        None => ("dylib", value),
    };
    // `name:other` gives it another name.
    let plain = |ch: char| ch.is_ascii_alphanumeric() || "_.+-".contains(ch);
    let is_name = name.contains('{') && !name.contains(':') || name.chars().all(plain);
    if name.is_empty() || !is_name {
        return None;
    }
    match kind {
        "dylib" => Some((name.to_string(), false)),
        "static" => Some((name.to_string(), true)),
        "framework" => Some((format!("-framework {name}"), false)),
        _ => None,
    }
}

/// The value that calls of methods start with, and those calls.
fn chain(expr: &Expr) -> (&Expr, Vec<&syn::ExprMethodCall>) {
    let mut calls = Vec::new();
    let mut at = expr;
    while let Expr::MethodCall(call) = at {
        calls.push(call);
        at = &call.receiver;
    }
    calls.reverse();
    (at, calls)
}

/// The value of a statement, and the name it gets.
fn builder(stmt: &Stmt) -> Option<(Option<String>, &Expr)> {
    match stmt {
        Stmt::Local(local) => {
            let syn::Pat::Ident(name) = &local.pat else {
                return None;
            };
            let init = local.init.as_ref().filter(|init| init.diverge.is_none())?;
            Some((Some(name.ident.to_string()), &init.expr))
        }
        Stmt::Expr(expr, _) => Some((None, expr)),
        _ => None,
    }
}

/// The first name of a path, or of the one that is called.
fn path_start(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(path) => Some(path.path.segments.first()?.ident.to_string()),
        Expr::Call(call) => path_start(&call.func),
        _ => None,
    }
}

/// Whether `text` may end `main`, so that what follows it is not always reached.
fn can_leave(text: &str) -> bool {
    let mut found = false;
    walk(text.parse().unwrap_or_default(), &mut |all, at| {
        found |= match &all[at] {
            TokenTree::Ident(word) => *word == "return" || *word == "exit",
            _ => false,
        };
    });
    found
}

/// Adds what one call on a `cc::Build` says to `lib`; whether it compiles.
fn build_call(call: &syn::ExprMethodCall, lib: &mut CLib) -> Result<bool, String> {
    let method = call.method.to_string();
    let one = call.args.first().filter(|_| call.args.len() == 1);
    let made = || format!("`{method}` of `cc::Build` is given what is computed");
    match method.as_str() {
        "file" => lib.sources.push(one.and_then(text_of).ok_or_else(made)?),
        "files" => (lib.sources).extend(one.and_then(texts_of).ok_or_else(made)?),
        "include" => lib.include.push(one.and_then(text_of).ok_or_else(made)?),
        "includes" => (lib.include).extend(one.and_then(texts_of).ok_or_else(made)?),
        "warnings" | "extra_warnings" | "cargo_warnings" => {}
        "flag" | "flag_if_supported" => {
            let flag = one.and_then(text_of).ok_or_else(made)?;
            // One about warnings only.
            let passes = ["-Wl,", "-Wa,", "-Wp,"]
                .iter()
                .any(|to| flag.starts_with(to));
            if !flag.starts_with("-W") || passes {
                return Err(format!(
                    "`[dependencies.c]` has no place for the flag `{}`",
                    shown(&flag)
                ));
            }
        }
        "compile" => {
            let name = one.and_then(text_of).ok_or_else(made)?;
            let bare = name
                .strip_prefix("lib")
                .and_then(|name| name.strip_suffix(".a"));
            lib.name = bare.unwrap_or(&name).to_string();
            let plain = |ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
            if lib.name.is_empty() || !lib.name.chars().all(plain) {
                return Err(format!("`{}` is no name for an entry", shown(&name)));
            }
            return Ok(true);
        }
        _ => {
            return Err(format!(
                "`[dependencies.c]` cannot say `{method}` of `cc::Build`"
            ))
        }
    }
    Ok(false)
}

/// Finds the statements that are about some names only.
struct Strip<'a> {
    text: &'a str,
    /// Those, and the variables made of them.
    names: BTreeSet<String>,
    gone: Vec<Range<usize>>,
    /// The value of `main`, if it is one of them.
    tail: Option<Range<usize>>,
    /// Where one of them does more than that.
    more: Option<usize>,
}

impl Strip<'_> {
    fn is_own(&self, place: Range<usize>) -> bool {
        mentions(&self.text[place], &self.names)
    }

    fn block(&mut self, block: &syn::Block, top: bool) {
        for (at, stmt) in block.stmts.iter().enumerate() {
            let place = stmt_range(stmt);
            if !self.is_own(place.clone()) {
                continue;
            }
            match stmt {
                Stmt::Item(_) => continue,
                Stmt::Local(local) => {
                    let mut names = Names(BTreeSet::new());
                    names.visit_pat(&local.pat);
                    self.names.extend(names.0);
                }
                Stmt::Expr(Expr::If(one), _) if !self.is_own(range(&one.cond)) => {
                    self.branches(one);
                    continue;
                }
                Stmt::Expr(Expr::Block(one), _) => {
                    self.block(&one.block, false);
                    continue;
                }
                Stmt::Expr(_, None) if top && at + 1 == block.stmts.len() => {
                    self.tail = Some(place.clone());
                }
                Stmt::Expr(..) | Stmt::Macro(_) => {}
            }
            let mut more = More {
                names: &self.names,
                at: None,
            };
            more.visit_stmt(stmt);
            self.more = self.more.or(more.at);
            self.gone.push(place);
        }
    }

    fn branches(&mut self, one: &syn::ExprIf) {
        self.block(&one.then_branch, false);
        match one.else_branch.as_ref().map(|(_, other)| &**other) {
            Some(Expr::If(other)) if !self.is_own(range(&other.cond)) => self.branches(other),
            Some(Expr::Block(other)) => self.block(&other.block, false),
            _ => {}
        }
    }
}

/// Finds what a statement about `names` does besides: what is not known to be lost with them.
struct More<'a> {
    names: &'a BTreeSet<String>,
    at: Option<usize>,
}

impl More<'_> {
    fn is_own(&self, expr: &Expr) -> bool {
        path_start(chain(expr).0).is_some_and(|name| self.names.contains(&name))
    }
}

impl<'ast> Visit<'ast> for More<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        let is_fine = match expr {
            Expr::Call(call) => {
                let known = [
                    &["Box", "new"][..],
                    &["Default", "default"],
                    &["Err"],
                    &["Ok"],
                    &["Path", "new"],
                    &["PathBuf", "from"],
                    &["Some"],
                    &["String", "from"],
                    &["Vec", "new"],
                    &["env", "var"],
                    &["env", "var_os"],
                ];
                let fails = ends(&call.func, &["process", "exit"])
                    && matches!(call.args.first(), Some(Expr::Lit(syn::ExprLit { lit: syn::Lit::Int(code), .. }))
                        if code.base10_parse::<u8>().is_ok_and(|code| code > 0));
                fails
                    || self.is_own(&call.func)
                    || known.iter().any(|names| ends(&call.func, names))
            }
            Expr::MethodCall(call) => {
                self.is_own(&call.receiver)
                    || is_plain_method(&call.method.to_string())
                    || ["expect", "unwrap"].iter().any(|name| call.method == name)
            }
            Expr::Assign(one) => self.is_own(&one.left),
            Expr::Array(_)
            | Expr::Binary(_)
            | Expr::Block(_)
            | Expr::Closure(_)
            | Expr::Field(_)
            | Expr::If(_)
            | Expr::Let(_)
            | Expr::Lit(_)
            | Expr::Macro(_)
            | Expr::Match(_)
            | Expr::Paren(_)
            | Expr::Path(_)
            | Expr::Reference(_)
            | Expr::Try(_)
            | Expr::Tuple(_)
            | Expr::Unary(_) => true,
            _ => false,
        };
        if !is_fine {
            self.at.get_or_insert(range(expr).start);
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let known = [
            "cfg", "eprint", "eprintln", "format", "matches", "panic", "print", "println", "vec",
        ];
        if !known.iter().any(|name| call.path.is_ident(name)) {
            self.at.get_or_insert(range(call).start);
        }
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.at.get_or_insert(range(item).start);
    }
}

/// Whether a method only gives another form of a text or a path.
fn is_plain_method(name: &str) -> bool {
    let known = [
        "as_deref",
        "as_ref",
        "as_str",
        "clone",
        "display",
        "into",
        "is_err",
        "is_ok",
        "join",
        "to_owned",
        "to_path_buf",
        "to_string",
        "to_string_lossy",
        "trim",
    ];
    known.contains(&name)
}

/// Whether a value may go: nothing is done to get it.
fn is_plain(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(_) | Expr::Path(_) => true,
        Expr::Assign(named) => is_plain(&named.right),
        Expr::Field(one) => is_plain(&one.base),
        Expr::Paren(one) => is_plain(&one.expr),
        Expr::Reference(one) => is_plain(&one.expr),
        Expr::MethodCall(call) => {
            is_plain_method(&call.method.to_string())
                && is_plain(&call.receiver)
                && call.args.iter().all(is_plain)
        }
        _ => false,
    }
}

struct Names(BTreeSet<String>);

impl<'ast> Visit<'ast> for Names {
    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.0.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }
}

/// A `println!("cargo:..")`.
struct Say {
    /// The call, with its `;` if it is a statement.
    place: Range<usize>,
    /// The same with its attributes.
    whole: Range<usize>,
    /// The values that something is done for.
    values: Vec<Range<usize>>,
    /// The name of the macro.
    name: Range<usize>,
    literal: Range<usize>,
    text: String,
    is_stmt: bool,
    /// Whether the first value is `x.display()`.
    paths: bool,
}

#[derive(Default)]
struct Said(Vec<Say>);

impl Said {
    fn add(&mut self, call: &syn::Macro, place: Range<usize>, whole: Option<Range<usize>>) {
        let Some(name) = call.path.get_ident() else {
            return;
        };
        let first = call.tokens.clone().into_iter().next();
        let text = first.as_ref().and_then(string);
        let (Some(first), Some(text)) = (first, text.filter(|text| text.starts_with("cargo:")))
        else {
            return;
        };
        let is_line = match name.to_string().as_str() {
            "println" => true,
            "print" => text.ends_with('\n'),
            _ => false,
        };
        if !is_line {
            return;
        }
        let paths = matches!(arguments(call).get(1), Some(Expr::MethodCall(call)) if call.method == "display");
        let values = arguments(call);
        let values = values
            .iter()
            .filter(|one| !is_plain(one))
            .map(|one| match one {
                Expr::Assign(named) => range(&*named.right),
                one => range(one),
            });
        self.0.push(Say {
            whole: whole.clone().unwrap_or(place.clone()),
            values: values.collect(),
            place,
            name: range(name),
            literal: first.span().byte_range(),
            text,
            is_stmt: whole.is_some(),
            paths,
        });
    }
}

impl<'ast> Visit<'ast> for Said {
    fn visit_stmt_macro(&mut self, call: &'ast syn::StmtMacro) {
        let mut place = range(&call.mac);
        if let Some(semi) = &call.semi_token {
            place.end = range(semi).end;
        }
        let whole = range(call).start..place.end;
        self.add(&call.mac, place, Some(whole));
        for argument in &arguments(&call.mac) {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_macro(&mut self, call: &'ast syn::ExprMacro) {
        self.add(&call.mac, range(&call.mac), None);
        for argument in &arguments(&call.mac) {
            self.visit_expr(argument);
        }
    }
}

/// `env::var("NAME")`.
struct Read {
    call: Range<usize>,
    literal: Range<usize>,
    name: String,
    is_os: bool,
    /// The call with `.is_ok()` or the like after it, and whether that asks if it is set.
    asks: Option<(Range<usize>, bool)>,
}

#[derive(Default)]
struct Reads {
    all: Vec<Read>,
    /// The names that `use` brings in.
    bare: BTreeSet<String>,
}

impl Reads {
    fn read(&self, expr: &Expr) -> Option<Read> {
        let Expr::Call(call) = expr else {
            return None;
        };
        let is_os = ends(&call.func, &["var_os"]);
        let name = if is_os { "var_os" } else { "var" };
        let bare = matches!(&*call.func, Expr::Path(path) if path.path.is_ident(name));
        if !(ends(&call.func, &["env", name]) || bare && self.bare.contains(name)) {
            return None;
        }
        let given = call.args.first().filter(|_| call.args.len() == 1)?;
        let Expr::Lit(literal) = given else {
            return None;
        };
        Some(Read {
            call: range(expr),
            literal: range(literal),
            name: text_of(given)?,
            is_os,
            asks: None,
        })
    }
}

impl<'ast> Visit<'ast> for Reads {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::MethodCall(call) = expr {
            let asks = match call.method.to_string().as_str() {
                "is_ok" | "is_some" => Some(true),
                "is_err" | "is_none" => Some(false),
                _ => None,
            };
            if let (Some(is_there), Some(read)) = (asks, self.read(&call.receiver)) {
                self.all.push(Read {
                    asks: Some((range(expr), is_there)),
                    ..read
                });
                return;
            }
        }
        if let Some(read) = self.read(expr) {
            self.all.push(read);
            return;
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
    }
}

/// Whether running the script changes nothing: it neither links something, nor writes, starts
/// or fails. `helpers` are functions that do not.
fn is_idle(file: &syn::File, helpers: &BTreeSet<String>) -> bool {
    let mut own = helpers.clone();
    for item in &file.items {
        match item {
            syn::Item::Fn(item) => {
                own.insert(item.sig.ident.to_string());
            }
            syn::Item::Use(_) | syn::Item::Const(_) => {}
            _ => return false,
        }
    }
    let mut idle = Idle {
        own,
        helpers,
        is: true,
    };
    idle.visit_file(file);
    idle.is
}

struct Idle<'a> {
    /// The script's functions, which are looked at too.
    own: BTreeSet<String>,
    helpers: &'a BTreeSet<String>,
    is: bool,
}

impl Idle<'_> {
    /// Whether `expr` is a variable that is always set.
    fn is_set(&self, expr: &Expr) -> bool {
        match expr {
            Expr::MethodCall(call) if call.method == "as_deref" || call.method == "as_ref" => {
                self.is_set(&call.receiver)
            }
            Expr::Call(call) => {
                let name = call.args.first().and_then(text_of).unwrap_or_default();
                let always = ["OUT_DIR", "SHIBA_PKG_DIR", "SHIBA_PROFILE", "SHIBA_TARGET"];
                let made = matches!(&*call.func, Expr::Path(path)
                if path.path.get_ident().is_some_and(|name| {
                    let name = name.to_string();
                    self.helpers.contains(&name) && name.starts_with("cargo_cfg_target")
                }));
                made || always.contains(&name.as_str())
                    && (ends(&call.func, &["var"]) || ends(&call.func, &["var_os"]))
            }
            _ => false,
        }
    }
}

impl<'ast> Visit<'ast> for Idle<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Call(call) => {
                let known = [
                    &["env", "var"][..],
                    &["env", "var_os"],
                    &["Path", "new"],
                    &["PathBuf", "from"],
                    &["String", "from"],
                    &["String", "new"],
                    &["Ok"],
                    &["Some"],
                ];
                let own = matches!(&*call.func, Expr::Path(path)
                    if path.path.get_ident().is_some_and(|name| self.own.contains(&name.to_string())));
                self.is &= own || known.iter().any(|names| ends(&call.func, names));
            }
            Expr::MethodCall(call) => {
                let known = [
                    "as_deref",
                    "as_ref",
                    "as_str",
                    "clone",
                    "contains",
                    "display",
                    "ends_with",
                    "is_empty",
                    "is_err",
                    "is_none",
                    "is_ok",
                    "is_some",
                    "join",
                    "ok",
                    "starts_with",
                    "to_owned",
                    "to_string",
                    "unwrap_or",
                    "unwrap_or_default",
                ];
                let name = call.method.to_string();
                self.is &= known.contains(&name.as_str())
                    || (name == "unwrap" || name == "expect") && self.is_set(&call.receiver);
            }
            Expr::Array(_)
            | Expr::Assign(_)
            | Expr::Block(_)
            | Expr::Field(_)
            | Expr::If(_)
            | Expr::Let(_)
            | Expr::Lit(_)
            | Expr::Macro(_)
            | Expr::Match(_)
            | Expr::Paren(_)
            | Expr::Path(_)
            | Expr::Reference(_)
            | Expr::Tuple(_) => {}
            Expr::Binary(one) => {
                self.is &= matches!(
                    one.op,
                    syn::BinOp::And(_) | syn::BinOp::Or(_) | syn::BinOp::Eq(_) | syn::BinOp::Ne(_)
                );
            }
            Expr::Unary(one) => self.is &= matches!(one.op, syn::UnOp::Not(_)),
            // It may fail or never end.
            _ => self.is = false,
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let known = [
            "cfg", "concat", "eprint", "eprintln", "format", "matches", "print", "println",
        ];
        self.is &= known.iter().any(|name| call.path.is_ident(name));
        let first = call.tokens.clone().into_iter().next();
        let text = first.as_ref().and_then(string).unwrap_or_default();
        // One that is not in the text cannot be read.
        self.is &= !text.starts_with("shiba:link-") && !is_said(&text);
        if !call.path.is_ident("cfg") {
            for argument in &arguments(call) {
                self.visit_expr(argument);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{included, is_idle, library};
    use std::collections::BTreeSet;

    #[test]
    fn a_library_is_named_as_shiba_does() {
        let found = |value| library(value).map(|(name, is_static)| format!("{name} {is_static}"));
        assert_eq!(found("z").as_deref(), Some("z false"));
        assert_eq!(found("dylib=z").as_deref(), Some("z false"));
        assert_eq!(found("static=z").as_deref(), Some("z true"));
        assert_eq!(found("{}").as_deref(), Some("{} false"));
        assert_eq!(
            found("framework=Cocoa").as_deref(),
            Some("-framework Cocoa false")
        );
        for other in [
            "static:-bundle=z",
            "raw-dylib=z",
            "z:y",
            "{}=z",
            "{kind}={name}",
            "",
        ] {
            assert_eq!(found(other), None, "{other}");
        }
    }

    #[test]
    fn a_line_of_c_names_its_header() {
        assert_eq!(
            included("#include \"a/b.h\" // x").as_deref(),
            Some("a/b.h")
        );
        assert_eq!(included("  # include <b.h>").as_deref(), Some("b.h"));
        assert_eq!(included("// #include \"a.h\""), None);
        assert_eq!(included("#include NAME"), None);
    }

    #[test]
    fn a_script_that_may_do_something_stays() {
        let idle = |body: &str| {
            let file = syn::parse_file(&format!("fn main() {{ {body} }}")).expect("Rust");
            is_idle(&file, &BTreeSet::new())
        };
        for body in [
            "",
            "println!(\"shiba:rerun-if-changed=a.txt\");",
            "let a = std::env::var(\"X\").unwrap_or_default(); if a == \"1\" { println!(\"{a}\"); }",
            "let at = Path::new(&env::var(\"OUT_DIR\").unwrap()).join(\"a\");",
        ] {
            assert!(idle(body), "{body}");
        }
        for body in [
            "println!(\"shiba:link-lib=z\");",
            "println!(\"cargo:{}\", a);",
            "let a = std::env::var(\"X\").unwrap();",
            "let a = std::env::var(\"X\").expect(\"set X\");",
            "std::fs::write(\"a\", \"b\").unwrap_or_default();",
            "Command::new(\"npm\");",
            "assert!(a);",
            "panic!();",
            "loop {}",
            "let a = b[0];",
            "let a = 1 / b;",
            "f()?;",
            "if x { let e: Result<(), String> = Err(a); }",
        ] {
            assert!(!idle(body), "{body}");
        }
    }
}
