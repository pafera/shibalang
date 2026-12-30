//! R56: a build script becomes `build.shiba`. What it tells cargo becomes what shiba reads,
//! the C files it compiles with `cc` go to the manifest, and what only cargo or `tauri-build`
//! needs goes. The script is read, never run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;
use syn::{Expr, Stmt};

use crate::cargo::{CargoPackage, Dep};
use crate::edits::Edits;
use crate::expand::{files_of, Expanded};
use crate::plain::{self, is_below, Given, Plain};
use crate::rules::{arguments, range, whole_line};
use crate::tree::{self, Root};
use crate::{builds, deps, features, layout, paths, shown, values, Finding, Kind};

pub const RULE: &str = "R56 build scripts";
/// What a build script is in the new package.
pub const OUT: &str = "build.shiba";
const TAURI: &str = "tauri-build";

/// An entry of `[dependencies.c]`, with paths from the package's directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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

/// Why a script is left out, and the line, or 0.
type Refused = (usize, String);

/// A `rerun-if-changed`: its line, the path if it is a literal, the statement and the literal.
type Again = (usize, Option<String>, Range<usize>, Range<usize>);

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
        let script = package.script.clone();
        let is_inside = (script.as_ref()).is_some_and(|script| paths::inside(source, script));
        let read = script.as_ref().filter(|_| is_inside);
        let read = read.and_then(|script| features::read(source, &source.join(script), files));
        let mut done = Done::default();
        let mut has_more = false;
        if let (Some(script), false) = (&script, is_inside) {
            let name = shown(&paths::slashed(script));
            let text = format!("the build script `{name}` is outside the project; not read");
            findings.push(Finding::new(Kind::NotConverted, &manifest, 0, text));
            has_more = true;
        }
        let mut named = BTreeSet::new();
        if let (Some(script), Some(text)) = (&script, read) {
            let size = text.text.lines().count();
            has_more = values::may_set(package, &text.text);
            named = values::named(&text.text);
            match Work::convert(source, package, script, text) {
                Ok(all) => {
                    done = all;
                    has_more = false;
                }
                Err((line, why)) => {
                    let text = format!("build script, {size} lines, not converted: {why}");
                    done.found.push((Kind::NotConverted, line, text));
                }
            }
            let mut seen = BTreeSet::new();
            for (kind, line, text) in done.found {
                if seen.insert((line, text.clone())) {
                    findings.push(Finding::new(kind, script, line, text));
                }
            }
        }
        for dep in &package.build {
            let text = format!("build dependency `{}` was left out", shown(&dep.key));
            let found = Finding::new(Kind::Manifest, &manifest, 0, text);
            let is_done = done.is_converted && (is_std(dep) || own(dep).is_some());
            if !is_done && !findings.contains(&found) {
                findings.push(found);
            }
        }
        let Some(script) = script else {
            continue;
        };
        let known = values::Known {
            given: done.given,
            named,
            has_more,
        };
        for file in modules_of(source, package) {
            if file == script {
                continue;
            }
            let is_shared = owners.get(&file).is_some_and(|count| *count > 1);
            let of = (&*script, is_shared);
            values::put(source, &file, of, &known, files, &mut findings);
            if !done.links.is_empty() && !is_shared {
                unlink(source, &file, &done.links, files);
            }
        }
        package.left = done.left;
        if let Some(text) = done.text {
            let deps = package.build.iter().filter(|dep| is_std(dep)).cloned();
            scripts.push(package.for_script(deps.collect()));
            files.insert(source.join(&script), Arc::new(text));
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
        };
        let modules = tree::walk(source, &root, &mut Vec::new());
        all.extend(modules.into_iter().map(|module| module.rust));
    }
    all
}

/// Whether the file `path` of the package in `dir` is copied as it is. `Ok(false)`: there is
/// none.
fn copied(source: &Path, dir: &Path, path: &str) -> Result<bool, String> {
    let why = |why: &str| Err(why.to_string());
    if !is_below(path) {
        return why("which may be outside the package");
    }
    let mut file = source.join(dir);
    let mut size = 0;
    for part in Path::new(path) {
        let name = part.to_string_lossy();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            return why("which is hidden or built, so it is not copied");
        }
        file.push(part);
        let Ok(kind) = std::fs::symlink_metadata(&file) else {
            return Ok(false);
        };
        if kind.is_symlink() {
            return why("which is or goes through a link, so it is not copied");
        }
        size = kind.len();
    }
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    if !file.is_file() {
        return why("which is no file");
    }
    if name.ends_with(".rs") || name.starts_with("Cargo.") || name.starts_with("shiba.") {
        return why("which is another file in the new project");
    }
    if size > layout::MOST_BYTES {
        return why("which is too large to copy");
    }
    Ok(true)
}

/// Whether a `.gitignore` between the project's top and `file` may name it. When unsure, it does.
fn may_be_ignored(source: &Path, file: &Path) -> bool {
    file.ancestors().skip(1).any(|dir| {
        let rules = source.join(dir).join(".gitignore");
        if std::fs::symlink_metadata(&rules).is_err() {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(rules) else {
            return true;
        };
        let below = file.strip_prefix(dir).unwrap_or(file).to_string_lossy();
        let below = below.to_lowercase();
        text.lines().map(str::trim).any(|rule| {
            let is_rule = !rule.is_empty() && !rule.starts_with(['#', '!']);
            let last = rule.trim_end_matches('/').rsplit('/').next();
            let last = last.unwrap_or_default().to_lowercase();
            is_rule && below.split(['/', '\\']).any(|name| may_match(&last, name))
        })
    })
}

/// Whether the text of `rule` before its first sign that stands for others, and that after its
/// last, are in `name`.
fn may_match(rule: &str, name: &str) -> bool {
    let signs = ['*', '?', '[', ']', '\\'];
    match (rule.find(signs), rule.rfind(signs)) {
        (Some(first), Some(last)) => {
            name.starts_with(&rule[..first]) && name.ends_with(&rule[last + 1..])
        }
        _ => name == rule,
    }
}

/// Whether the project's cargo configuration for the package in `dir` may set the variable.
fn is_configured(source: &Path, dir: &Path, name: &str) -> bool {
    dir.ancestors().any(|dir| {
        [".cargo/config.toml", ".cargo/config"].iter().any(|file| {
            let file = dir.join(file);
            if std::fs::symlink_metadata(source.join(&file)).is_err() {
                return false;
            }
            let text = std::fs::read_to_string(source.join(&file)).unwrap_or_default();
            // A name with an escape cannot be found, and an `include` names another file.
            let is_plain = paths::inside(source, &file) && !text.contains(['\\']);
            !is_plain || text.contains(name) || text.contains("include")
        })
    })
}

/// The crate, if it is one of those that a script may use though `std` has none of it.
fn own(dep: &Dep) -> Option<&'static str> {
    let known = [TAURI, "cc"];
    known
        .into_iter()
        .find(|name| dep.is_crate() && dep.package == *name)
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

/// What becomes of a script.
#[derive(Default)]
struct Done {
    is_converted: bool,
    /// Unless nothing is left to run.
    text: Option<Expanded>,
    found: Vec<(Kind, usize, String)>,
    /// The variables that it sets for the code.
    given: BTreeMap<String, String>,
    /// The libraries that it always links or compiles.
    links: BTreeSet<String>,
    left: Left,
}

struct Work<'a> {
    source: &'a Path,
    package: &'a CargoPackage,
    script: &'a Path,
    old: Expanded,
    plain: Plain,
    edits: Edits,
    /// What the edits take out.
    gone: Vec<Range<usize>>,
    /// Functions to put at the end of the script, by name.
    helpers: BTreeMap<String, String>,
    /// Whether running it does something.
    acts: bool,
    done: Done,
}

impl Work<'_> {
    fn convert(
        source: &Path,
        package: &CargoPackage,
        script: &Path,
        old: Expanded,
    ) -> Result<Done, Refused> {
        if package.macros {
            return Err((0, crate::cargo::MACRO_CRATE.to_string()));
        }
        let line = |at: usize| {
            let line = old.text[..at].matches('\n').count();
            old.lines.get(line).copied().unwrap_or(0)
        };
        let head = |dep: &Dep| dep.key.replace('-', "_");
        for dep in package.build.iter().filter(|dep| !is_std(dep)) {
            let head = head(dep);
            let mut at = None;
            walk(old.text.parse().unwrap_or_default(), &mut |all, one| {
                if matches!(&all[one], TokenTree::Ident(word) if *word == head) {
                    at.get_or_insert(all[one].span().byte_range().start);
                }
            });
            if let Some(at) = at.filter(|_| own(dep).is_none()) {
                let why = format!(
                    "it uses `{}`, and `{OUT}` sees no package{}",
                    shown(&dep.package),
                    advice(&dep.package)
                );
                return Err((line(at), why));
            }
        }
        let file = syn::parse_file(&old.text).map_err(|why| {
            let at = why.span().start().line;
            let at = old.lines.get(at.max(1) - 1).copied().unwrap_or(0);
            (at, "it does not parse as Rust".to_string())
        })?;
        let crates = package.build.iter();
        let form = plain::Script {
            text: &old.text,
            crates: crates
                .filter_map(|dep| Some((head(dep), own(dep)?)))
                .collect(),
            vars: &|name| match variable(package, name) {
                Some(Variable::Same) => Given::OutDir,
                Some(Variable::Named("SHIBA_PKG_DIR")) => Given::PackageDir,
                Some(Variable::On(_)) => Given::Flag,
                Some(_) => Given::Word,
                None if is_cargos(name) => {
                    Given::Other("which cargo sets for a build script and shibac does not")
                }
                None if is_configured(source, &package.dir, name) => {
                    Given::Other("which the project's cargo configuration may set")
                }
                None => Given::Own,
            },
            file: &|path| copied(source, &package.dir, path),
        };
        let mut plain = plain::read(&form, &file).map_err(|(at, why)| (line(at), why))?;
        for (at, _) in &mut plain.files {
            *at = line(*at);
        }
        let mut work = Work {
            source,
            package,
            script,
            acts: plain.acts,
            old,
            plain,
            edits: Edits::default(),
            gone: Vec::new(),
            helpers: BTreeMap::new(),
            done: Done::default(),
        };
        work.done.given = work.plain.given();
        work.tauri();
        work.cc(&file)?;
        work.directives();
        work.variables();
        work.finish()
    }

    fn finish(mut self) -> Result<Done, Refused> {
        self.done.is_converted = true;
        let (mut text, mut lines) = (self.old.text, self.old.lines);
        if !apply(&mut text, &mut lines, self.edits) {
            return Err((0, "importer bug: two edits overlap".to_string()));
        }
        if self.acts {
            for helper in self.helpers.values() {
                text = format!("{}\n\n{}", text.trim_end(), helper.trim_end());
            }
            text.push('\n');
            let last = lines.last().copied().unwrap_or(1);
            lines.resize(text.matches('\n').count() + 1, last);
            let html = 0;
            self.done.text = Some(Expanded { text, lines, html });
        }
        self.done
            .left
            .files
            .extend(std::mem::take(&mut self.plain.files));
        let dir = &self.package.dir;
        let mut told = BTreeSet::new();
        for (line, file) in &self.done.left.files {
            if may_be_ignored(self.source, &dir.join(file)) && told.insert(file) {
                let text = format!(
                    "`{}` is copied for the build script, and a `.gitignore` may name it: {}",
                    shown(file),
                    builds::MAY_HOLD
                );
                self.done.found.push((Kind::Check, *line, text));
            }
        }
        Ok(self.done)
    }

    fn line(&self, at: usize) -> usize {
        let line = self.old.text[..at].matches('\n').count();
        self.old.lines.get(line).copied().unwrap_or(0)
    }

    fn cut(&mut self, place: Range<usize>) {
        self.edits
            .replace(line_of(&self.old.text, place.clone()), "");
        self.gone.push(place);
    }

    /// Takes out what is about `package`, and gives the first place of it.
    fn drop(&mut self, package: &str) -> Option<usize> {
        let mut places = Vec::new();
        for (_, place) in self.plain.imports.iter().filter(|(of, _)| *of == package) {
            places.push((place.clone(), false));
        }
        for own in self.plain.own.iter().filter(|own| own.package == package) {
            places.push((own.place.clone(), own.is_value));
        }
        let first = places.iter().map(|(place, _)| place.start).min();
        for (place, is_value) in places {
            if is_value {
                self.edits.replace(place.clone(), "Ok(())");
                self.gone.push(place);
            } else {
                self.cut(place);
            }
        }
        first
    }

    /// `tauri_build::build()` and what is only for it.
    fn tauri(&mut self) {
        let Some(at) = self.drop(TAURI) else {
            return;
        };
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
            if self.old.text.contains(&format!(".{name}(")) {
                text.push_str(", ");
                text.push_str(what);
            }
        }
        let line = self.line(at);
        self.done.found.push((Kind::NotConverted, line, text));
    }

    /// `cc::Build` with nothing but what `[dependencies.c]` can say.
    fn cc(&mut self, file: &syn::File) -> Result<(), Refused> {
        let mut open: BTreeMap<String, CLib> = BTreeMap::new();
        let mut libs: Vec<CLib> = Vec::new();
        let stmts = main_of(file).map_or(&[][..], |main| &main.block.stmts);
        let mut places = Vec::new();
        for own in self.plain.own.iter().filter(|own| own.package == "cc") {
            places.push((own.place.clone(), own.is_sure));
        }
        for (place, is_sure) in places {
            let at = self.line(place.start);
            let refuse = |why: String| {
                let why = format!(
                    "{why}: write an entry of `[dependencies.c]` for the C files, or compile them \
                     by hand"
                );
                (at, why)
            };
            let stmt = stmts.iter().find(|stmt| is_sure && range(*stmt) == place);
            let read = stmt.and_then(builder).and_then(|(name, expr)| {
                let (base, calls) = chain(expr);
                match base {
                    Expr::Call(call) if ends(&call.func, &["Build", "new"]) => {
                        Some((name, None, calls))
                    }
                    Expr::Path(path) => {
                        let own = path.path.get_ident()?.to_string();
                        open.contains_key(&own).then_some((name, Some(own), calls))
                    }
                    _ => None,
                }
            });
            let Some((name, own, calls)) = read else {
                let why = "it uses `cc` in another way than plain statements of `main`";
                return Err(refuse(why.to_string()));
            };
            let old = own.as_ref().and_then(|own| open.get(own));
            let mut lib = old.cloned().unwrap_or_default();
            for call in calls {
                if build_call(call, &mut lib).map_err(refuse)? {
                    let mut made = lib.clone();
                    self.c_files(&mut made, at).map_err(refuse)?;
                    if libs.iter().any(|other| other.name == made.name) {
                        return Err(refuse(format!("`{}` is compiled twice", made.name)));
                    }
                    libs.push(made);
                }
            }
            if let Some(name) = own.or(name) {
                open.insert(name, lib);
            }
        }
        self.drop("cc");
        (self.done.links).extend(libs.iter().map(|lib| lib.name.clone()));
        self.done.left.c = libs;
        Ok(())
    }

    /// Checks the files of `lib`, and finds the headers they include.
    fn c_files(&mut self, lib: &mut CLib, line: usize) -> Result<(), String> {
        let dir = &self.package.dir;
        let known = |path: &str| {
            paths::known(&dir.join(path))
                .filter(|_| is_below(path))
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
        (self.done.left.files).extend(found.into_iter().map(|(path, _)| (line, path)));
        Ok(())
    }

    /// `println!("cargo:..")`.
    fn directives(&mut self) {
        let mut again: Vec<Again> = Vec::new();
        let mut always = None;
        for one in std::mem::take(&mut self.plain.says) {
            let line = self.line(one.place.start);
            let value = one.value.as_str();
            // It may be a secret.
            let told = match value.split_once('=') {
                Some((name, value)) if one.key == "rustc-env" && !value.contains('{') => one
                    .text
                    .replace(&format!("={name}={value}"), &format!("={name}=..")),
                _ => one.text.clone(),
            };
            let shown = shown(&told);
            let mut new = None;
            let mut lost = |why: &str| {
                let text = format!("`{shown}`: {why}");
                self.done.found.push((Kind::NotConverted, line, text));
            };
            match one.key.as_str() {
                "rerun-if-changed" => {
                    let plain = (!value.contains(['{', '}'])).then(|| value.to_string());
                    again.push((line, plain, one.place, one.literal));
                    continue;
                }
                "rerun-if-env-changed" => always = always.or(Some((line, "a variable"))),
                "rustc-link-lib" => match library(value) {
                    Some((name, is_static)) => {
                        if one.is_sure && !name.contains(['{', ' ']) {
                            self.done.links.insert(name.clone());
                        }
                        if is_static {
                            let text = format!("`{shown}`: the linker takes a shared library of this name if it finds one first");
                            self.done.found.push((Kind::Check, line, text));
                        }
                        new = Some(format!("shiba:link-lib={name}"));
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
                        let below = !path.starts_with(['{', '/', '\\']) && !path.contains(":\\");
                        if below && self.package.dir != self.package.workspace {
                            let text = format!("`{shown}`: cargo takes this path from the workspace's directory, shiba from the package's");
                            self.done.found.push((Kind::Check, line, text));
                        }
                        new = Some(format!("shiba:link-search={path}"));
                    } else {
                        lost("shiba looks for libraries only, in directories without a kind");
                    }
                }
                // Only for a lint.
                "rustc-check-cfg" => {}
                "rustc-cfg" => lost("a build script cannot set a `cfg` in shiba: make it a feature, or write the condition it stands for"),
                "rustc-env" => {
                    let name = value.split('=').next().unwrap_or_default();
                    if !self.done.given.contains_key(name) {
                        lost("a build script cannot set a variable for the code in shiba, and this value is not text that `main` always prints: set the variable where `shibac` is started, and `env!` reads it");
                    }
                }
                "warning" => {
                    let text = format!("`{shown}`: shiba shows what a build script writes only if it fails");
                    self.done.found.push((Kind::Check, line, text));
                    self.edits.replace(one.literal, format!("{:?}", format!("warning: {value}")));
                    self.edits.replace(one.name, "eprintln");
                    continue;
                }
                "error" if one.text.starts_with("cargo::") => {
                    self.edits.replace(one.literal, format!("{value:?}"));
                    self.edits.replace(one.name, "panic");
                    self.acts = true;
                    continue;
                }
                key if key.starts_with("rustc-") => lost("it has no counterpart: shiba passes no other flags to the compiler or the linker"),
                _ => lost("it is for the build scripts of packages that use this one, which cannot read it in shiba"),
            }
            if let Some(new) = new {
                self.acts = true;
                self.edits.replace(one.literal, format!("{new:?}"));
            } else {
                self.cut(one.place);
            }
        }
        self.again(again, always);
    }

    /// `rerun-if-changed`. Shiba looks at files only, and runs a script that names none in
    /// every build; so does one that names what shiba cannot watch, which is never too seldom.
    fn again(&mut self, again: Vec<Again>, always: Option<(usize, &'static str)>) {
        let dir = &self.package.dir;
        let new = |path: &str| -> Option<String> {
            let file = paths::known(&dir.join(path))?;
            if file == *self.script {
                return Some(OUT.to_string());
            }
            if file == dir.join("Cargo.toml") {
                return Some(shiba_pkg::MANIFEST.to_string());
            }
            (copied(self.source, dir, path) == Ok(true)).then(|| path.to_string())
        };
        let mut always = always;
        let mut all = Vec::new();
        for (line, path, place, literal) in again {
            let new = path.as_deref().and_then(new);
            if new.is_none() {
                let what = match path {
                    None => "a path that is made when it runs",
                    Some(_) => "what is no file, or another one in the new project",
                };
                always = always.or(Some((line, what)));
            }
            all.push((line, path, new, place, literal));
        }
        for (line, path, new, place, literal) in all {
            let Some(new) = new.filter(|_| always.is_none()) else {
                self.cut(place);
                continue;
            };
            if self.acts && path.as_ref() == Some(&new) {
                self.done.left.files.push((line, new.clone()));
            }
            let new = format!("{:?}", format!("shiba:rerun-if-changed={new}"));
            self.edits.replace(literal, new);
        }
        if let Some((line, what)) = always.filter(|_| self.acts) {
            let text = format!("`{OUT}` runs in every build: the Rust script asks cargo to watch {what}, and shiba watches files only");
            self.done.found.push((Kind::Check, line, text));
        }
    }

    /// What cargo sets for a build script.
    fn variables(&mut self) {
        for read in std::mem::take(&mut self.plain.reads) {
            let is_gone = |gone: &Range<usize>| gone.contains(&read.call.start);
            if self.gone.iter().any(is_gone) {
                continue;
            }
            let (place, new) = match (variable(self.package, &read.name), read.asks) {
                (Some(Variable::Named(name)), _) => (read.literal, format!("{name:?}")),
                (Some(Variable::On(condition)), Some((place, is_there))) => {
                    let not = if is_there { "" } else { "!" };
                    (place, format!("{not}{condition}"))
                }
                (Some(Variable::Value(text)), _) => {
                    let new = format!("Ok::<String, std::env::VarError>({text:?}.to_string())");
                    (read.call, wrapped(new, read.is_os))
                }
                (Some(Variable::Made(name, body)), _) => {
                    let mut free = name;
                    while self.old.text.contains(&free) {
                        free.push('_');
                    }
                    self.helpers
                        .insert(free.clone(), body.replace("NAME", &free));
                    (read.call, wrapped(format!("{free}()"), read.is_os))
                }
                _ => continue,
            };
            self.edits.replace(place, new);
        }
    }
}

/// `None` for a variable that is not cargo's, or that nothing gives here.
fn variable(package: &CargoPackage, name: &str) -> Option<Variable> {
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
        let mut all = package.features.keys().filter(is_it);
        let feature = all.next().filter(|_| all.next().is_none())?;
        return Some(Variable::On(format!("cfg!(feature = {feature:?})")));
    }
    if let Some(key) = name.strip_prefix("CARGO_CFG_") {
        let target = "std::env::var(\"SHIBA_TARGET\").unwrap_or_default()";
        let windows = format!("{target}.contains(\"windows\")");
        match key {
            "WINDOWS" => return Some(Variable::On(windows)),
            "UNIX" => {
                let web = format!("{target}.starts_with(\"wasm\")");
                return Some(Variable::On(format!("(!{windows} && !{web})")));
            }
            _ => {}
        }
        let (_, body) = CFGS.iter().find(|(name, _)| *name == key)?;
        return Some(Variable::Made(
            format!("cargo_cfg_{}", key.to_lowercase()),
            body,
        ));
    }
    let version = &package.version;
    let (short, pre) = version.split_once('-').unwrap_or((version, ""));
    let short = short.split('+').next().unwrap_or_default();
    let part = |at| short.split('.').nth(at).unwrap_or("0");
    let value = match name {
        "CARGO_PKG_NAME" => &package.name,
        "CARGO_PKG_VERSION" => version,
        "CARGO_PKG_VERSION_MAJOR" => part(0),
        "CARGO_PKG_VERSION_MINOR" => part(1),
        "CARGO_PKG_VERSION_PATCH" => part(2),
        "CARGO_PKG_VERSION_PRE" => pre.split('+').next().unwrap_or_default(),
        _ => return None,
    };
    Some(Variable::Value(value.to_string()))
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

fn wrapped(call: String, is_os: bool) -> String {
    if is_os {
        format!("{call}.ok().map(std::ffi::OsString::from)")
    } else {
        call
    }
}

/// `CARGO_CFG_*` from the target: the `cfg` of a script is that of the machine it runs on.
const CFGS: [(&str, &str); 6] = [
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
];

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

#[cfg(test)]
mod tests {
    use super::{included, library, may_match};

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
    fn a_rule_of_git_may_match() {
        for (rule, name, does) in [
            ("own.txt", "own.txt", true),
            ("own.txt", "own.txt2", false),
            ("*.txt", "own.txt", true),
            ("*.txt", "own.json", false),
            ("o?n.[tj]*", "own.txt", true),
            ("a*", "own.txt", false),
        ] {
            assert_eq!(may_match(rule, name), does, "{rule} {name}");
        }
    }
}
