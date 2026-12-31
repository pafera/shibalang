//! R56: a build script becomes `build.shiba`. What it tells cargo becomes what shiba reads,
//! and what only cargo or `tauri-build` needs goes. The script is read, never run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;

use crate::bundle::Asked;
use crate::cargo::{CargoPackage, Dep};
use crate::edits::Edits;
use crate::expand::{files_of, Expanded};
use crate::plain::{self, is_below, Given, Plain};
use crate::rules::{range, whole_line};
use crate::tree::{self, Root};
use crate::{builds, deps, features, layout, paths, shown, values, Finding, Kind};

pub const RULE: &str = "R56 build scripts";
/// What a build script is in the new package.
pub const OUT: &str = "build.shiba";

/// Why a script is left out, and the line, or 0.
type Refused = (usize, String);

/// A `rerun-if-changed`: its line, the path if it is a literal, the statement and the literal.
type Again = (usize, Option<String>, Range<usize>, Range<usize>);

/// The paths in `files` of new scripts whose own is another file's too, that, and the package if
/// others have the script.
pub type Renamed = HashMap<PathBuf, (PathBuf, Option<String>)>;

/// Reads each package's build script. One that is to be `build.shiba` is a package of its own
/// at the end of `packages`, with the new text in `files`.
pub fn run(
    source: &Path,
    packages: &mut Vec<CargoPackage>,
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
) -> (Vec<Finding>, Renamed) {
    let mut findings: Vec<Finding> = Vec::new();
    let mut scripts = Vec::new();
    let mut renamed = Renamed::new();
    // Files that several packages have, each with another script or none.
    let mut owners: HashMap<PathBuf, usize> = HashMap::new();
    // Scripts that are something else too: a module, or the script of another package.
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    let mut known: BTreeSet<&PathBuf> = BTreeSet::new();
    let mut shared: BTreeSet<PathBuf> = BTreeSet::new();
    let mut texts = Vec::new();
    for package in packages.iter() {
        let modules = modules_of(source, package);
        for file in modules.union(&files_of(source, &package.dir).into_iter().collect()) {
            *owners.entry(file.clone()).or_default() += 1;
        }
        taken.extend(modules);
        // Before any of them changes.
        let script = package.script.as_ref();
        shared.extend(script.filter(|script| !known.insert(script)).cloned());
        let read = script.filter(|script| paths::inside(source, script));
        texts.push(read.and_then(|script| features::read(source, &source.join(script), files)));
    }
    taken.extend(shared.iter().cloned());
    for (package, read) in packages.iter_mut().zip(texts) {
        let manifest = package.dir.join("Cargo.toml");
        let script = package.script.clone();
        let is_inside = (script.as_ref()).is_some_and(|script| paths::inside(source, script));
        let is_shared = (script.as_ref()).is_some_and(|script| shared.contains(script));
        let whose = is_shared.then(|| package.name.clone());
        let mut done = Done::default();
        let mut has_more = false;
        if let (Some(script), false) = (&script, is_inside) {
            let name = shown(&paths::slashed(script));
            let text = format!("the build script `{name}` is outside the project; not read");
            findings.push(Finding::new(Kind::NotConverted, &manifest, 0, text));
            has_more = true;
        }
        let mut all = modules_of(source, package);
        all.extend(files_of(source, &package.dir));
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
                    let to = (whose.as_ref())
                        .map_or(String::new(), |name| format!(" for `{}`", shown(name)));
                    let text = format!("build script, {size} lines, not converted{to}: {why}");
                    let mut found = Finding::new(Kind::NotConverted, script, line, text);
                    found.is_apart = taken.contains(script);
                    findings.push(found);
                    done.asked.is_tauri = package.build.iter().any(is_tauri);
                }
            }
            let given = std::mem::take(&mut done.given_at);
            let mut texts = Vec::new();
            for file in owners.keys().filter(|_| !given.is_empty()) {
                if file != script || taken.contains(script) {
                    let text = features::read(source, &source.join(file), files);
                    texts.extend(text.map(|text| (all.contains(file), text.text)));
                }
            }
            let at_run_time = values::at_run_time(&texts, given);
            done.found.extend(at_run_time);
            let mut seen = BTreeSet::new();
            for (kind, line, text) in done.found {
                if seen.insert((line, text.clone())) {
                    let mut found = Finding::new(kind, script, line, of(whose.as_deref(), &text));
                    found.is_apart = taken.contains(script);
                    findings.push(found);
                }
            }
        }
        for dep in &package.build {
            let text = format!("build dependency `{}` was left out", shown(&dep.key));
            let found = Finding::new(Kind::Manifest, &manifest, 0, text);
            let is_done = done.is_converted && (is_std(dep) || is_tauri(dep));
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
        for file in all {
            if file == script && !taken.contains(&script) {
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
        let is_asked = done.asked.is_tauri || !done.asked.inputs.is_empty();
        package.asked = is_asked.then_some(done.asked);
        if let Some(text) = done.text {
            let deps = package.build.iter().filter(|dep| is_std(dep)).cloned();
            let mut new = package.for_script(deps.collect());
            let mut place = script.clone();
            if taken.contains(&script) {
                let name = script.file_name().unwrap_or_default().to_string_lossy();
                place.set_file_name(format!("{name}#{}", renamed.len()));
                renamed.insert(place.clone(), (script, whose));
                new.script = Some(place.clone());
            }
            scripts.push(new);
            files.insert(source.join(&place), Arc::new(text));
        }
    }
    packages.extend(scripts);
    (findings, renamed)
}

/// A finding on a script that others have too, for the package that it is about.
pub fn of(package: Option<&str>, text: &str) -> String {
    match package {
        Some(name) => format!("for `{}`: {text}", shown(name)),
        None => text.to_string(),
    }
}

/// The files of the package's modules.
fn modules_of(source: &Path, package: &CargoPackage) -> BTreeSet<PathBuf> {
    let mut all = BTreeSet::new();
    let roots = (package.lib.iter())
        .chain(&package.bins)
        .chain(&package.tests)
        .chain(&package.examples);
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
        #[cfg(unix)]
        if kind.is_file()
            && std::os::unix::fs::PermissionsExt::mode(&kind.permissions()) & 0o111 != 0
        {
            return why("which is a program, and a copy would not be");
        }
    }
    let name = layout::lower(Path::new(file.file_name().unwrap_or_default()));
    if !file.is_file() {
        return why("which is no file");
    }
    let is_ours = [".rs", ".shiba"].iter().any(|end| name.ends_with(end))
        || ["cargo.", "shiba.", "port.", "port-rest."]
            .iter()
            .any(|start| name.starts_with(start));
    if is_ours {
        return why("which is another file in the new project");
    }
    if size > layout::MOST_BYTES {
        return why("which is too large to copy");
    }
    Ok(true)
}

/// The crate that a script may use though `std` has none of it.
fn is_tauri(dep: &Dep) -> bool {
    dep.is_crate() && dep.package == "tauri-build"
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
                let (mut name, mut is_plain) = (None, true);
                let _ = attribute.parse_nested_meta(|meta| {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    if meta.path.is_ident("name") {
                        name = Some(value.value());
                    } else {
                        is_plain &= meta.path.is_ident("kind") && value.value() == "dylib";
                    }
                    Ok(())
                });
                if is_plain && name.is_some_and(|name| self.0.contains(&name)) {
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
        "cc" | "cmake" | "autotools" => "; name the C files or the library in `[dependencies.c]`",
        "bindgen" => "; `import c` reads a header by itself",
        "winres" | "winresource" | "embed-resource" | "tauri-winres" => {
            "; write the icon, the manifest and the names of the program in `[windows]` of \
             `shiba.toml`"
        }
        _ => "",
    }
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
    /// The lines that do.
    given_at: BTreeMap<String, usize>,
    /// The libraries that it always links.
    links: BTreeSet<String>,
    /// The files that it needs, and the line that names each.
    left: Vec<(usize, String)>,
    /// What it says of the program's own resources.
    asked: Asked,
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
            if let Some(at) = at.filter(|_| !is_tauri(dep)) {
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
            crates: crates.filter(|dep| is_tauri(dep)).map(head).collect(),
            vars: &|name| match variable(package, name) {
                Some(Variable::Same) => Given::OutDir,
                Some(Variable::Named("SHIBA_PKG_DIR")) => Given::PackageDir,
                Some(Variable::On(_)) => Given::Flag,
                Some(_) => Given::Word,
                None if is_cargos(name) => {
                    Given::Other("which cargo sets for a build script and shibac does not")
                }
                // Cargo may have it from a configuration anywhere above, or of the user.
                None => Given::Other("which cargo's configuration may set"),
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
        self.done.left.append(&mut self.plain.files);
        let mut told = BTreeSet::new();
        for (line, file) in &self.done.left {
            if told.insert(file) {
                let text = format!(
                    "`{}` is copied for the build script: {}",
                    shown(&paths::slashed(&self.package.dir.join(file))),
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

    /// Takes out what is about `tauri-build`, and gives the first place of it.
    fn drop(&mut self) -> Option<usize> {
        let imports = self.plain.imports.iter();
        let mut places: Vec<_> = imports.map(|place| (place.clone(), false)).collect();
        for own in &self.plain.own {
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
        if self.drop().is_none() {
            return;
        }
        self.done.asked.is_tauri = true;
        self.done.asked.is_read = true;
        for setting in std::mem::take(&mut self.plain.settings) {
            let line = self.line(setting.at);
            let is_own = setting.first == Some(plain::What::Own);
            let text = match setting.name.as_str() {
                "app_manifest" if is_own => {
                    "the `AppManifest` is not used: a page may call each command of the program \
                     that its capabilities do not deny"
                }
                "plugin" | "plugins" => {
                    "the permissions of the plugins that are declared here are not used"
                }
                "capabilities_path_pattern" => {
                    "the capabilities are those in `capabilities`, whatever the pattern here"
                }
                "codegen" => "the `CodegenContext` is not made",
                "append_rc_content" => {
                    "this has no counterpart: `[windows]` has the icon, the manifest and the names"
                }
                "static_vc_runtime" => "this has no counterpart",
                _ => {
                    self.done.asked.settings.push((line, setting));
                    continue;
                }
            };
            let text = format!("`{}`: {text}", setting.name);
            self.done.found.push((Kind::NotConverted, line, text));
        }
    }

    /// `println!("cargo:..")`.
    fn directives(&mut self) {
        let mut again: Vec<Again> = Vec::new();
        let mut always = None;
        let has_input = self.plain.says.iter().any(|say| input(say).is_some());
        for one in std::mem::take(&mut self.plain.says) {
            let line = self.line(one.place.start);
            let value = one.value.as_str();
            let start = if one.text.starts_with("cargo::") {
                "cargo::"
            } else {
                "cargo:"
            };
            let (name, rest) = value.split_once('=').unwrap_or((value, ""));
            let plain = |ch: char| ch == '_' || ch.is_alphanumeric();
            // A value may be a secret.
            let shown = shown(&match one.key.as_str() {
                "rustc-cfg" if rest.is_empty() && value.chars().all(plain) => {
                    format!("{start}rustc-cfg={value}")
                }
                "rustc-cfg" if name.trim().chars().all(plain) => {
                    format!("{start}rustc-cfg={} = ..", name.trim())
                }
                "rustc-env" if value.contains('=') && !name.contains('{') => {
                    format!("{start}rustc-env={name}=..")
                }
                key => format!("{start}{key}=.."),
            });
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
                "rustc-link-lib" => {
                    let name = library(value).unwrap_or_default();
                    if one.is_sure {
                        self.done.links.insert(name.clone());
                    }
                    new = Some(format!("shiba:link-lib={name}"));
                }
                // Only for a lint.
                "rustc-check-cfg" => {}
                "rustc-cfg" => lost("a build script cannot set a `cfg` in shiba: make it a feature, or write the condition it stands for"),
                "rustc-env" => {
                    if self.done.given.contains_key(name) {
                        self.done.given_at.insert(name.to_string(), line);
                    } else {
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
                key if key.starts_with("rustc-link-arg") && has_input && is_embed(value) => {}
                key if key.starts_with("rustc-link-arg") && input(&one).is_some() => {
                    let place = input(&one).expect("a path").clone();
                    self.done.asked.inputs.push((line, place, one.is_odd));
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
                    Some(_) => "what is no file, or is not copied as it is",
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
                self.done.left.push((line, new.clone()));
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
                    if self.acts {
                        let text = format!("`{}`: `[env]` of a cargo configuration can set it where cargo does not, and shiba does not read that", shown(&read.name));
                        let line = self.line(read.call.start);
                        self.done.found.push((Kind::Check, line, text));
                    }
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

/// The file that the linker is to take as the program's manifest.
fn input(say: &plain::Say) -> Option<&plain::Place> {
    let (before, place) = say.path.as_ref()?;
    let is_it = |start: &str| before.eq_ignore_ascii_case(start);
    let is_link = say.key == "rustc-link-arg" || say.key == "rustc-link-arg-bins";
    (is_link && (is_it("/MANIFESTINPUT") || is_it("-MANIFESTINPUT"))).then_some(place)
}

/// Whether the linker's argument only says that there is a manifest.
fn is_embed(value: &str) -> bool {
    value
        .trim_start_matches(['/', '-'])
        .eq_ignore_ascii_case("MANIFEST:EMBED")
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
    let short = version.split('+').next().unwrap_or_default();
    let (short, pre) = short.split_once('-').unwrap_or((short, ""));
    let part = |at| short.split('.').nth(at).unwrap_or("0");
    let value = match name {
        "CARGO_PKG_NAME" => &package.name,
        "CARGO_PKG_VERSION" => version,
        "CARGO_PKG_VERSION_MAJOR" => part(0),
        "CARGO_PKG_VERSION_MINOR" => part(1),
        "CARGO_PKG_VERSION_PATCH" => part(2),
        "CARGO_PKG_VERSION_PRE" => pre,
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

/// What `rustc-link-lib` names, for `shiba:link-lib=`, if it is a library of the system.
pub fn library(value: &str) -> Option<String> {
    let (kind, name) = value.split_once('=').unwrap_or(("dylib", value));
    // `name:other` gives it another name.
    let plain = |ch: char| ch.is_ascii_alphanumeric() || "_.+-".contains(ch);
    if name.is_empty() || name.starts_with('-') || !name.chars().all(plain) {
        return None;
    }
    match kind {
        "dylib" => Some(name.to_string()),
        "framework" => Some(format!("-framework {name}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::library;

    #[test]
    fn a_library_of_the_system_is_named_as_shiba_does() {
        assert_eq!(library("z").as_deref(), Some("z"));
        assert_eq!(library("dylib=z").as_deref(), Some("z"));
        assert_eq!(
            library("framework=Cocoa").as_deref(),
            Some("-framework Cocoa")
        );
        for other in [
            "static=z",
            "static:-bundle=z",
            "raw-dylib=z",
            "z:y",
            "{}",
            "",
            "-L.",
        ] {
            assert_eq!(library(other), None, "{other}");
        }
    }
}
