//! Finding the package and building the session that compiles it.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_driver::{Artifacts, Emit, Options, PackageSource, Profile, Resident, Session};
use shiba_pkg::{
    enable_features, resolve_in, sync_lockfile, Locked, Package, ResolveOptions, MANIFEST,
};
use shiba_span::{SourceMap, Span};
use target_lexicon::Triple;

use crate::cli::Globals;
use crate::report::{Report, Status};

/// One package graph, ready to compile.
pub struct Context {
    pub globals: Globals,
    /// The directory holding the root `shiba.toml`.
    pub root: PathBuf,
    /// Every package of the graph, dependencies first and the root last.
    pub packages: Vec<Package>,
    /// These and the optional dependencies that are off: what `shiba.lock` lists.
    pub graph: std::sync::Arc<Vec<Package>>,
    pub out_dir: PathBuf,
    /// The build output directory (`--target-dir`, `SHIBA_TARGET_DIR`, or `<root>/target`).
    pub target_dir: PathBuf,
    pub target: Triple,
    pub std_path: Option<PathBuf>,
    /// What a daemon kept from earlier builds, which `compile` reuses.
    pub resident: RefCell<Option<Resident>>,
    /// What a daemon keeps of `check`'s test pass.
    pub check_tests: RefCell<Option<Resident>>,
    /// The file a script-mode command named: the package is implicit, and
    /// this one file is its whole source.
    pub script: Option<PathBuf>,
    /// The `[[bin]]` being compiled; the package's own program when `None`.
    pub bin: RefCell<Option<shiba_pkg::BinTarget>>,
    /// A check also records each own body's digest (`fix`).
    pub digests: std::cell::Cell<bool>,
    /// What those digests hold, by body.
    pub facts: std::sync::Arc<shiba_driver::DigestCache>,
    /// Ask the check where each name is defined: the project, and the folders of bundled packages.
    pub names: std::cell::RefCell<Option<(PathBuf, Vec<PathBuf>)>>,
    /// The bodies of dependencies are not checked: another check of this command does.
    pub trusts: std::cell::Cell<bool>,
    /// Nor are sizes: a later check does.
    pub unsized_: std::cell::Cell<bool>,
    /// The last check looked for types that are too big, so the next one will.
    pub wide: std::cell::Cell<bool>,
    /// Whether this command has already synced `shiba.lock`. `check`
    /// runs a plain pass and then a `cfg(test)` one, and the second must not
    /// hash every path dependency again.
    pub synced: std::cell::Cell<bool>,
    /// Parses `check`'s plain pass made, for its `cfg(test)` pass to
    /// take instead of parsing the same text again. `check` sets it for the
    /// length of one command.
    pub parses: RefCell<Option<std::sync::Arc<shiba_driver::ParseCache>>>,
    /// This command prints only part of the package (`--only`, a file
    /// argument), so its build may not leave a replay record: the record
    /// claims every warning the build found, and the next check hides a
    /// warning only if the reader saw it.
    pub filtered: std::cell::Cell<bool>,
    /// A served `test` runs its tests where the client stands.
    pub child: Option<ChildEnv>,
}

/// The directory and environment a client of the daemon runs tests in.
#[derive(Debug, Clone)]
pub struct ChildEnv {
    pub cwd: PathBuf,
    pub vars: Vec<(String, String)>,
}

impl ChildEnv {
    /// `command` run in this directory with exactly this environment.
    pub fn apply(&self, command: &mut std::process::Command) {
        command
            .current_dir(&self.cwd)
            .env_clear()
            .envs(self.vars.iter().cloned());
    }
}

/// Add to `report` the diagnostics of `tests` — a `cfg(test)` check — that it
/// does not already have, each span rehomed into `report`'s source map: the two
/// checks number their files separately, so a test-only file's `FileId` names
/// another file, or none, in `report`.
pub fn merge_test_diagnostics(report: &mut Report, mut tests: Report) {
    // The test pass's replayed warnings are merged below, once their
    // spans can be rehomed like the diagnostics'.
    let tests_replayed = std::mem::take(&mut tests.replayed);
    let key = |sources: &shiba_span::SourceMap, diag: &Diagnostic| {
        let span = diag.primary_span();
        let known = !span.is_dummy() && (span.file.0 as usize) < sources.files().len();
        known.then(|| {
            (
                diag.code.to_string(),
                diag.message.clone(),
                sources.path(span.file).to_path_buf(),
                span.lo,
                span.hi,
            )
        })
    };
    let seen: std::collections::HashSet<_> = report
        .diagnostics
        .iter()
        .filter_map(|diag| key(&report.sources, diag))
        .collect();
    let mut ids: std::collections::HashMap<std::path::PathBuf, shiba_span::FileId> =
        (0..report.sources.files().len() as u32)
            .map(shiba_span::FileId)
            .rev()
            .map(|id| (report.sources.path(id).to_path_buf(), id))
            .collect();
    for mut diag in tests.diagnostics {
        let Some(found) = key(&tests.sources, &diag) else {
            continue;
        };
        if seen.contains(&found) {
            continue;
        }
        let mut ok = true;
        let mut rehome = |span: &mut shiba_span::Span| {
            if span.is_dummy() {
                return;
            }
            if (span.file.0 as usize) >= tests.sources.files().len() {
                ok = false;
                return;
            }
            let path = tests.sources.path(span.file);
            let id = *ids.entry(path.to_path_buf()).or_insert_with(|| {
                report
                    .sources
                    .add_file(path, tests.sources.text(span.file).to_string())
            });
            span.file = id;
        };
        for (span, _) in &mut diag.spans {
            rehome(span);
        }
        for fix in &mut diag.fixes {
            rehome(&mut fix.span);
        }
        if ok {
            report.diagnostics.push(diag);
        }
    }
    // A warning the test pass replayed is one the reader has already
    // seen, so the merged report may hide it behind a count too.
    for (span, message) in tests_replayed {
        if span.is_dummy() || (span.file.0 as usize) >= tests.sources.files().len() {
            continue;
        }
        let path = tests.sources.path(span.file).to_path_buf();
        let id = *ids.entry(path.clone()).or_insert_with(|| {
            report
                .sources
                .add_file(path, tests.sources.text(span.file).to_string())
        });
        report.replayed.push((
            Span {
                file: id,
                lo: span.lo,
                hi: span.hi,
            },
            message,
        ));
    }
}

impl Context {
    /// Load the package whose manifest is at or above the working directory.
    #[allow(clippy::result_large_err)]
    pub fn load(globals: Globals) -> Result<Context, Report> {
        let cwd = match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(why) => return Err(Report::internal(format!("the working directory: {why}"))),
        };
        let Some(root) = find_manifest(&cwd) else {
            return Err(Report::usage(format!(
                "no `{MANIFEST}` in `{}` or any parent; run `shibac new <name>`",
                cwd.display()
            )));
        };
        Context::load_at(globals, root)
    }

    /// Load the package whose manifest is in `root`.
    #[allow(clippy::result_large_err)]
    pub fn load_at(globals: Globals, root: PathBuf) -> Result<Context, Report> {
        let target = match &globals.target {
            Some(text) => match Triple::from_str(text) {
                Ok(triple) => triple,
                Err(why) => return Err(Report::usage(format!("`{text}` is not a target: {why}"))),
            },
            None => Triple::host(),
        };
        let mut sink = ErrorSink::new();
        let mut sources = SourceMap::new();
        let options = ResolveOptions {
            locked: Locked::read(&root),
            offline: globals.offline || offline_env(),
        };
        let Some(mut packages) = resolve_in(&root, &mut sink, &mut sources, &options) else {
            let mut report = Report {
                status: Status::Errors,
                ..Report::new()
            };
            report.diagnostics = sink.take();
            report.sources = sources;
            return Err(report);
        };
        let graph = std::sync::Arc::new(packages.clone());
        let enabled = enable_features(
            &mut packages,
            &globals.features,
            globals.no_default_features,
        );
        if let Some(report) = unmet_pin(&packages, &globals) {
            return Err(report);
        }
        let manifest = &packages
            .last()
            .expect("resolve returns the root package last")
            .manifest;
        if let Err(name) = enabled {
            return Err(Report::usage(
                format!(
                    "`{name}` is not a feature of `{}`: `[features]` defines {}",
                    manifest.package.name,
                    if manifest.features.is_empty() {
                        "none".to_string()
                    } else {
                        manifest.features.join(", ")
                    }
                ) + &named_dep(manifest, &name),
            ));
        }
        let clashes = mount_clashes(&packages, &top_modules(&root, &packages));
        if !clashes.is_empty() {
            let mut report = Report {
                status: Status::Errors,
                ..Report::new()
            };
            report.diagnostics = clashes;
            report.sources = sources;
            return Err(report);
        }
        let profile = if globals.release { "release" } else { "debug" };
        let target_dir = target_base(&globals, &root);
        Ok(Context {
            out_dir: if shiba_link::is_host(&target) {
                target_dir.join("shiba").join(profile)
            } else {
                target_dir
                    .join("shiba")
                    .join(target.to_string())
                    .join(profile)
            },
            // In `std/` itself, std is the package: no second copy.
            std_path: if manifest.package.name == "std" {
                Some(root.clone())
            } else {
                globals.std_path.clone().or_else(default_std)
            },
            target_dir,
            globals,
            root,
            packages,
            graph,
            target,
            resident: RefCell::new(None),
            check_tests: RefCell::new(None),
            child: None,
            script: None,
            bin: RefCell::new(None),
            digests: std::cell::Cell::new(false),
            facts: std::sync::Arc::default(),
            names: std::cell::RefCell::new(None),
            trusts: std::cell::Cell::new(false),
            unsized_: std::cell::Cell::new(false),
            wide: std::cell::Cell::new(false),
            synced: std::cell::Cell::new(false),
            parses: RefCell::new(None),
            filtered: std::cell::Cell::new(false),
        })
    }

    /// The context of a script: `shibac run x.shiba` outside any package
    /// compiles that one file, in a cache directory beside the temporary
    /// files so nothing is written next to it.
    #[allow(clippy::result_large_err)]
    pub fn load_script(globals: Globals, file: PathBuf) -> Result<Context, Report> {
        let file = file.canonicalize().unwrap_or(file);
        let root = script_root(&file);
        if let Some(dir) = root.parent() {
            private_script_dir(dir)
                .map_err(|why| Report::internal(format!("{}: {why}", dir.display())))?;
        }
        let manifest = format!(
            "[package]\nname = \"{}\"\nversion = \"0.0.0\"\n",
            script_name(&file)
        );
        let path = root.join(MANIFEST);
        let stale = std::fs::read_to_string(&path)
            .ok()
            .is_none_or(|old| old != manifest);
        let written = if stale {
            // Atomic, so a concurrent run never reads a half-written manifest.
            let temp = root.join(format!("shiba.toml.{}", std::process::id()));
            std::fs::create_dir_all(&root)
                .and_then(|()| std::fs::write(&temp, manifest))
                .and_then(|()| std::fs::rename(&temp, &path))
        } else {
            Ok(())
        };
        if let Err(why) = written {
            return Err(Report::internal(format!("{}: {why}", root.display())));
        }
        let mut ctx = Context::load_at(globals, root)?;
        ctx.script = Some(file);
        Ok(ctx)
    }

    /// The package the working directory is in.
    pub fn root_package(&self) -> &Package {
        self.packages
            .last()
            .expect("resolve returns the root package last")
    }

    /// Whether `path` is a source of the root package itself: below its
    /// directory, but not in a dependency, `std` or `target`.
    pub fn owns(&self, path: &Path) -> bool {
        // A file that does not exist yet (a `Create` fix's) is judged by its
        // nearest existing directory, canonical like the root: on Windows a
        // canonical path is the `\\?\` form, and the plain one never starts with it.
        let canon = |path: &Path| {
            let mut tail = Vec::new();
            let mut head = path;
            loop {
                if let Ok(found) = head.canonicalize() {
                    return tail.iter().rev().fold(found, |dir, name| dir.join(name));
                }
                match (head.parent(), head.file_name()) {
                    (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                        tail.push(name);
                        head = parent;
                    }
                    _ => return path.to_path_buf(),
                }
            }
        };
        let path = canon(path);
        let inside = |root: &Path| path.starts_with(canon(root));
        inside(&self.root)
            && !inside(&self.root.join("target"))
            && !inside(&self.target_dir)
            && !self
                .graph
                .iter()
                .filter(|package| package.root != self.root)
                .any(|package| inside(&package.root))
            && !self
                .std_path
                .as_ref()
                .is_some_and(|std| canon(std) != canon(&self.root) && inside(std))
    }

    /// Write `shiba.lock`, or with `--locked` check that it would not change.
    ///
    /// `check` runs this on each of its two passes, and every pass used
    /// to read and SHA-256 every file of every path dependency. The stamps a
    /// package's files carry say when nothing has changed, so the checksums
    /// are cached against them; the second pass of one command never hashes a
    /// package the first already did.
    #[allow(clippy::result_large_err)]
    pub fn sync_lock(&self) -> Result<(), Report> {
        if self.synced.get() {
            return Ok(());
        }
        let cache = self.build_dir().join(shiba_pkg::out::LOCK_STAMPS);
        sync_lockfile(&self.root, &self.graph, self.globals.locked, Some(&cache))
            .map(|_| self.synced.set(true))
            .map_err(|why| {
                let mut report = Report {
                    status: Status::Errors,
                    ..Report::new()
                };
                report
                    .diagnostics
                    .push(Diagnostic::error(codes::E1013, Span::dummy(), why));
                report
            })
    }

    /// A context of its own for building `bin`, so programs can build
    /// on threads; `resident` goes to the package's own program.
    pub fn for_bin(
        &self,
        bin: Option<shiba_pkg::BinTarget>,
        resident: Option<Resident>,
    ) -> Context {
        Context {
            globals: self.globals.clone(),
            root: self.root.clone(),
            packages: self.packages.clone(),
            graph: self.graph.clone(),
            out_dir: self.out_dir.clone(),
            target_dir: self.target_dir.clone(),
            target: self.target.clone(),
            std_path: self.std_path.clone(),
            resident: RefCell::new(resident),
            check_tests: RefCell::new(None),
            script: self.script.clone(),
            bin: RefCell::new(bin),
            digests: std::cell::Cell::new(self.digests.get()),
            facts: self.facts.clone(),
            names: self.names.clone(),
            trusts: std::cell::Cell::new(self.trusts.get()),
            unsized_: std::cell::Cell::new(self.unsized_.get()),
            wide: std::cell::Cell::new(self.wide.get()),
            synced: std::cell::Cell::new(self.synced.get()),
            parses: RefCell::new(self.parses.borrow().clone()),
            filtered: std::cell::Cell::new(self.filtered.get()),
            child: self.child.clone(),
        }
    }

    /// Whether the package is `std` itself, which names itself in its own
    /// paths and so compiles as std below an empty root.
    pub fn is_std(&self) -> bool {
        self.script.is_none() && self.root_package().manifest.package.name == "std"
    }

    /// The root package's own files: a script's one file, or the package's
    /// `src`; std's under `std::`.
    #[allow(clippy::result_large_err)]
    pub fn root_source(&self) -> Result<PackageSource, Report> {
        let name = self.root_package().manifest.package.name.clone();
        if let Some(file) = &self.script {
            return Ok(PackageSource::script(&name, file));
        }
        if self.is_std() {
            let mut source = PackageSource {
                name: name.clone(),
                files: Vec::new(),
                deps: Vec::new(),
                uses: Vec::new(),
                trees: Vec::new(),
            };
            source
                .add_dependency(&name, &self.root)
                .map_err(|why| Report::internal(format!("{}: {why}", self.root.display())))?;
            return Ok(source);
        }
        let mut source = PackageSource::load(&name, &self.root)
            .map_err(|why| Report::internal(format!("{}: {why}", self.root.display())))?;
        // A `[[bin]]` file is the root of its own program, not a module of
        // this one; the program being built takes the root module from
        // `src/main.shiba`.
        let bins = &self.root_package().manifest.bins;
        let is_bin = |path: &Path| bins.iter().any(|bin| self.root.join(&bin.path) == path);
        source.files.retain(|file| !is_bin(&file.path));
        if let Some(bin) = self.bin.borrow().as_ref() {
            let main = self.root.join("src").join("main.shiba");
            source.files.retain(|file| file.path != main);
            source.files.insert(
                0,
                shiba_driver::PackageFile {
                    module: shiba_resolve::ModulePath::root(),
                    path: self.root.join(&bin.path),
                    text: None,
                },
            );
        }
        // One root module per program; Cargo's `lib.rs` + `main.rs` is
        // two, so say what shiba's shape is instead of `module pkg` twice.
        let roots: Vec<&Path> = (source.files.iter())
            .filter(|file| file.module.is_root())
            .map(|file| file.path.as_path())
            .collect();
        let lib = self.root.join("src").join("lib.shiba");
        if roots.len() > 1 && roots.contains(&lib.as_path()) {
            let program = roots.iter().find(|path| **path != lib).expect("two roots");
            let message = format!(
                "`src/lib.shiba` and `{}` are both the package's root module; a shiba \
                 package has one root per program, and every other file is a module \
                 of it, shared as `pkg::…` by `src/main.shiba` and each `[[bin]]`",
                program
                    .strip_prefix(&self.root)
                    .unwrap_or(program)
                    .display()
            );
            let diag = Diagnostic::error(codes::E0402, Span::dummy(), message).with_extra(
                "note",
                "move `src/lib.shiba`'s items into a module (say `src/core.shiba`, then \
                 `use pkg::core::…`) or into `src/main.shiba`, and delete `src/lib.shiba`; \
                 modules are found from the files, so `mod x;` lines are not needed, and \
                 other programs go in `src/bin/` with a `[[bin]]` entry",
            );
            let mut report = Report {
                status: Status::Errors,
                ..Report::new()
            };
            report.diagnostics.push(diag);
            return Err(report);
        }
        Ok(source)
    }

    /// [`Context::root_source`] plus every `[[bin]]` file, for a command
    /// that reads the package's files without compiling them.
    #[allow(clippy::result_large_err)]
    pub fn root_files(&self) -> Result<PackageSource, Report> {
        let mut source = self.root_source()?;
        if self.script.is_none() {
            for bin in &self.root_package().manifest.bins {
                let path = self.root.join(&bin.path);
                if path.is_file() && source.files.iter().all(|file| file.path != path) {
                    source.files.push(shiba_driver::PackageFile {
                        module: shiba_resolve::ModulePath::root(),
                        path,
                        text: None,
                    });
                }
            }
        }
        Ok(source)
    }

    /// Where the selected program is built: a `[[bin]]` has its own
    /// directory, so its incremental cache is not the package's.
    fn build_dir(&self) -> PathBuf {
        match self.bin.borrow().as_ref() {
            Some(bin) => self.out_dir.join(shiba_pkg::out::BIN).join(&bin.name),
            None => self.out_dir.clone(),
        }
    }

    /// The files to compile: the root package, its dependencies and `std`.
    #[allow(clippy::result_large_err)]
    pub fn source(&self) -> Result<PackageSource, Report> {
        let mut source = self.root_source()?;
        if self.is_std() {
            source.files.insert(
                0,
                shiba_driver::PackageFile {
                    module: shiba_resolve::ModulePath::root(),
                    path: self.out_dir.join(shiba_pkg::out::STD),
                    text: Some(String::new()),
                },
            );
        }
        let mounts = self.mounts();
        // E1012: a mount that names a top module of the root
        // package sits under a synthetic tree name no path spells; the
        // root's module keeps the name (`pkg::<name>`) and the dependency
        // is reached by its mount.
        let top: Vec<String> = (source.files.iter())
            .filter_map(|file| file.module.0.first().map(|name| name.as_str().to_string()))
            .collect();
        for (package, mount) in self.packages.iter().zip(&mounts) {
            // Each key the package writes, and where that dependency is mounted.
            let deps = package.manifest.dependencies.iter().zip(&package.deps);
            let names = deps.map(|(dep, &index)| (dep.name.clone(), mounts[index].clone()));
            source.uses.push((mount.clone(), names.collect()));
            if package.root == self.root {
                continue;
            }
            source
                .add_dependency_under(mount, &tree_name(mount, &top), package)
                .map_err(|why| Report::internal(format!("{}: {why}", package.root.display())))?;
        }
        if let Some(std) = self.std_path.as_ref().filter(|_| !self.is_std()) {
            source
                .add_dependency("std", std)
                .map_err(|why| Report::internal(format!("{}: {why}", std.display())))?;
        }
        Ok(source)
    }

    /// Each package's name in the merged module tree, in `packages` order.
    pub fn mounts(&self) -> Vec<String> {
        mounts(&self.packages)
    }

    /// The session a command runs with, with its own error limit.
    pub fn session_limited(&self, emit: Emit, out_dir: PathBuf, error_limit: usize) -> Session {
        self.session_tolerant(emit, out_dir, error_limit, false)
    }

    /// [`Context::session_limited`], keeping going past errors when `tolerant`
    /// is set, which the editor's index needs.
    pub fn session_tolerant(
        &self,
        emit: Emit,
        out_dir: PathBuf,
        error_limit: usize,
        tolerant: bool,
    ) -> Session {
        self.session_config(emit, out_dir, error_limit, tolerant, false)
    }

    /// A session whose `#[cfg(...)]` answers `test`.
    pub fn session_test(&self, emit: Emit, out_dir: PathBuf) -> Session {
        self.session_config(emit, out_dir, self.globals.error_limit, false, true)
    }

    /// The root's `[dependencies.c]`, then each dependency's with paths made
    /// absolute, so a library's C shim reaches the final link; each under its
    /// package's features.
    fn c_deps(&self) -> Vec<shiba_pkg::CDep> {
        let root = self.root_package();
        let mut deps = root.manifest.c_deps_for(&root.features);
        for package in &self.packages[..self.packages.len() - 1] {
            for mut dep in package.manifest.c_deps_for(&package.features) {
                let root = &package.root;
                dep.header = root.join(&dep.header).display().to_string();
                for path in dep
                    .sources
                    .iter_mut()
                    .chain(&mut dep.include)
                    .chain(&mut dep.static_libs)
                {
                    *path = root.join(&*path);
                }
                if !deps
                    .iter()
                    .any(|known| known.name == dep.name && known.header == dep.header)
                {
                    deps.push(dep);
                }
            }
        }
        deps
    }

    /// Every dependency's package directory: the driver runs each
    /// one's `build.shiba` with the root's, so a dependency's link
    /// directives reach the final link. The root's own script is at
    /// `root`, so it is not repeated here.
    fn build_scripts(&self) -> Vec<(PathBuf, Vec<String>)> {
        self.packages[..self.packages.len() - 1]
            .iter()
            .filter(|package| self.runs_script_in(&package.root))
            .map(|package| (package.root.clone(), package.features.clone()))
            .collect()
    }

    /// Whether [`Globals::scripts_in`] lets the package at `root` run its `build.shiba`.
    fn runs_script_in(&self, root: &Path) -> bool {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        (self.globals.scripts_in.as_ref())
            .is_none_or(|dirs| dirs.iter().any(|dir| real(root).starts_with(real(dir))))
    }

    /// The packages whose `build.shiba` does not run for that reason.
    pub fn scripts_left_out(&self) -> Vec<String> {
        (self.packages.iter())
            .filter(|package| package.root.join(shiba_driver::BUILD_SCRIPT).is_file())
            .filter(|package| !self.runs_script_in(&package.root))
            .map(|package| package.manifest.package.name.clone())
            .collect()
    }

    /// The `#[cfg]` configuration of a test build, which always unwinds.
    pub fn test_config(&self) -> shiba_resolve::cfg::Config {
        shiba_resolve::cfg::Config {
            panic: String::from("unwind"),
            ..self.cfg_config(true)
        }
    }

    /// The `#[cfg]` configuration of this build.
    pub fn cfg_config(&self, is_test: bool) -> shiba_resolve::cfg::Config {
        shiba_resolve::cfg::Config {
            test: is_test,
            debug_assertions: !self.globals.release,
            panic: (self.root_package().manifest)
                .profile_spec(if self.globals.release {
                    "release"
                } else {
                    "debug"
                })
                .and_then(|spec| spec.panic)
                .unwrap_or_else(|| String::from("abort")),
            target_os: cfg_os(&self.target.operating_system),
            target_arch: self.target.architecture.to_string(),
            target_env: cfg_env(&self.target).to_string(),
            target_pointer_width: self
                .target
                .pointer_width()
                .map_or(64, target_lexicon::PointerWidth::bits)
                .to_string(),
            features: self.root_package().features.clone(),
            dep_features: (self.mounts().into_iter().zip(&self.packages))
                .take(self.packages.len() - 1)
                .filter(|(_, package)| !package.features.is_empty())
                .map(|(mount, package)| (mount, package.features.clone()))
                .collect(),
            off_deps: self.off_deps(),
            in_std: false,
        }
    }

    /// Why the root's optional dependency `name` is not there, if it is off.
    pub fn is_off(&self, name: &str) -> Option<String> {
        let root = self.root_package();
        let is_off = root.off.iter().any(|off| off == name);
        is_off.then(|| off_note(root, name, true))
    }

    /// What turns on each optional dependency that is off, by its package's
    /// mount, or `""` for the root.
    fn off_deps(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let last = self.packages.len() - 1;
        (self.mounts().into_iter().zip(&self.packages).enumerate())
            .filter(|(_, (_, package))| !package.off.is_empty())
            .map(|(at, (mount, package))| {
                let is_root = at == last;
                let notes = (package.off.iter())
                    .map(|name| (name.clone(), off_note(package, name, is_root)))
                    .collect();
                (if is_root { String::new() } else { mount }, notes)
            })
            .collect()
    }

    /// The one place `Options` is built, so every entry point agrees on the
    /// `#[cfg(...)]` answers.
    fn session_config(
        &self,
        emit: Emit,
        out_dir: PathBuf,
        error_limit: usize,
        tolerant: bool,
        is_test: bool,
    ) -> Session {
        let mut config = self.cfg_config(is_test);
        let mut profile_spec = self
            .root_package()
            .manifest
            .profile_spec(if self.globals.release {
                "release"
            } else {
                "debug"
            });
        if is_test && config.panic == "abort" {
            // Test builds establish a catch point:
            // `panic::catch`/`catch_unwind` are no-ops under abort, so a
            // panicking seam fn would escape to the harness. Test/debug builds
            // unwind, matching Rust's test profile. Applied after the
            // parse/config keys are formed (the cfg filter is where
            // `panic` is read), so the plain and test passes still share
            // expanded trees: `config_key` must not see the difference.
            config.panic = String::from("unwind");
            if let Some(spec) = profile_spec.as_mut() {
                if spec.panic.is_none() {
                    spec.panic = Some(String::from("unwind"));
                }
            } else {
                profile_spec = Some(shiba_pkg::ProfileSpec {
                    name: if self.globals.release {
                        "release".to_string()
                    } else {
                        "debug".to_string()
                    },
                    opt: None,
                    panic: Some(String::from("unwind")),
                    backend: None,
                    lto: None,
                    overflow_checks: None,
                    target_cpu: None,
                    strip: None,
                    deps_opt: None,
                });
            }
        }
        // What a daemon kept is the package's own program, not a `[[bin]]`.
        let resident = if self.bin.borrow().is_some() {
            None
        } else {
            self.resident.borrow_mut().take()
        };
        let mut session = Session::with_resident(
            Options {
                root: self.root.clone(),
                out_dir,
                profile: if self.globals.release {
                    Profile::Release
                } else {
                    Profile::Debug
                },
                target: self.target.clone(),
                std_path: self.std_path.clone(),
                emit,
                diag_format: self.globals.diag_format(),
                json: self.globals.json,
                strict: self.globals.strict,
                config,
                tolerant,
                error_limit,
                c_deps: self.c_deps(),
                build_scripts: self.build_scripts(),
                root_script: self.runs_script_in(&self.root_package().root),
                go_deps: self.root_package().manifest.go_deps.clone(),
                zig_deps: self.root_package().manifest.zig_deps.clone(),
                rust_deps: self.root_package().manifest.rust_deps.clone(),
                windows: self.root_package().manifest.windows_resources(),
                allow_unsandboxed_build: self.globals.allow_unsandboxed_build,
                profile_spec,
                // The session narrows this to what the cache covers.
                // A filtered run (`--only`, a file argument) prints only
                // part of the package, so it leaves no replay state at all —
                // neither the body keys nor the report record may claim a
                // warning the reader never saw. The next check is then a first
                // check, which prints everything.
                // `--errors-only` keeps the cache. Reading it is always
                // safe — the verdicts do not depend on what gets printed — and
                // `warnings_shown` stops the record from claiming the reader
                // saw what the flag withheld.
                incremental: std::env::var_os("SHIBA_INCREMENTAL").is_none_or(|value| value != "0")
                    && !self.filtered.get(),
                replay: std::env::var_os("SHIBA_REPLAY").is_none_or(|value| value != "0")
                    && !self.filtered.get(),
                warnings_shown: !self.globals.errors_only,
                shared_store: true,
                gate: None,
            },
            resident,
        );
        // `std/` checks every std body, as `SHIBA_CHECK_STD` does.
        if self.is_std() {
            session.check_std();
        }
        if self.globals.in_process {
            session.share_std(shiba_driver::StdCache::global());
        }
        // The same command's second pass takes the first's parses.
        if let Some(cache) = self.parses.borrow().as_ref() {
            session.share_parses(cache.clone());
        }
        if let Some(threads) = self.globals.threads {
            session.set_threads(threads);
        }
        session
    }

    /// Compile the package in `emit` mode and report what happened.
    pub fn compile(&self, emit: Emit) -> Report {
        self.compile_limited(emit, self.globals.error_limit)
    }

    /// Whether the process exits after this command: no daemon, no in-process
    /// caller.
    pub fn exits_after(&self) -> bool {
        !self.globals.in_process && self.resident.borrow().is_none()
    }

    /// [`Context::compile`] for a command that exits after it, so the build's
    /// data is not freed.
    pub fn compile_last(&self, emit: Emit) -> Report {
        self.compile_with(emit, self.globals.error_limit, true)
    }

    /// [`Context::compile`] reporting up to `error_limit` errors.
    pub fn compile_limited(&self, emit: Emit, error_limit: usize) -> Report {
        self.compile_with(emit, error_limit, false)
    }

    /// The package checked with `cfg(test)` on, as `shibac test` compiles it;
    /// `last`: the process exits after it, so nothing is freed.
    pub fn check_tests(&self, error_limit: usize, last: bool) -> Report {
        self.resident.swap(&self.check_tests);
        let report = self.compile_cfg(Emit::Check, error_limit, last, true);
        self.resident.swap(&self.check_tests);
        report
    }

    /// Add to `report` the diagnostics only a `cfg(test)` check gives — a
    /// `*_tests.shiba` file's, and a `#[cfg(test)]` body's — so `fix` reaches a
    /// package's test code too, whatever the rest of the package
    /// reports. What that check knows of names, if it was asked.
    pub fn add_test_diagnostics(&self, report: &mut Report) -> Option<Report> {
        use shiba_diag::Severity;
        let mut tests = self.compile_cfg(Emit::Check, usize::MAX, false, true);
        // A `#[cfg(test)]` body's digest comes from this check only.
        for digest in std::mem::take(&mut tests.digests) {
            let known = report.digests.iter().any(|other| {
                other.path == digest.path && other.name == digest.name && other.lo == digest.lo
            });
            if !known {
                report.digests.push(digest);
            }
        }
        let known = self.names.borrow().is_some().then(|| {
            let mut known = Report::new();
            known.sources = tests.sources.clone();
            known.names = std::mem::take(&mut tests.names);
            known.types = std::mem::take(&mut tests.types);
            known.defaulted = std::mem::take(&mut tests.defaulted);
            known
        });
        merge_test_diagnostics(report, tests);
        if report
            .diagnostics
            .iter()
            .any(|diag| diag.severity == Severity::Error)
        {
            report.status = crate::report::Status::Errors;
        }
        known
    }

    /// One check with `cfg(test)` on, which also has all other code: right for a
    /// package with no code for `cfg(not(test))`.
    pub fn check_all_code(&self) -> Report {
        self.compile_cfg(Emit::Check, usize::MAX, false, true)
    }

    fn compile_with(&self, emit: Emit, error_limit: usize, last: bool) -> Report {
        self.compile_cfg(emit, error_limit, last, false)
    }

    /// Whether `emit` needs the build directory to itself. A check deletes nothing, so it
    /// waits for no build; but a `build.shiba` runs in one place.
    pub fn builds_alone(&self, emit: Emit) -> bool {
        let script =
            |package: &shiba_pkg::Package| package.root.join(shiba_driver::BUILD_SCRIPT).is_file();
        emit != Emit::Check || self.packages.iter().any(script)
    }

    fn compile_cfg(&self, emit: Emit, error_limit: usize, last: bool, is_test: bool) -> Report {
        let building = (self.builds_alone(emit)).then(|| crate::target_lock::hold(&self.out_dir));
        // Read beside the lockfile and the source list (a daemon holds its own).
        if self.resident.borrow().is_none() && !self.globals.in_process {
            shiba_driver::read_manifest_ahead(&self.build_dir());
        }
        if let Err(report) = self.sync_lock() {
            return report;
        }
        shiba_driver::mark("lockfile");
        let source = match self.source() {
            Ok(source) => source,
            Err(report) => return report,
        };
        shiba_driver::mark("source list");
        // A daemon frees the build later instead.
        let resident = self.resident.borrow().is_some() && self.bin.borrow().is_none();
        let mut session = if is_test {
            self.session_config(
                emit,
                self.build_dir().join(shiba_pkg::out::CHECK_TEST),
                error_limit,
                false,
                true,
            )
        } else {
            self.session_limited(emit, self.build_dir(), error_limit)
        };
        let exits = last && !resident && !self.globals.in_process;
        if exits {
            session.skip_teardown();
        }
        if self.digests.get() {
            session.want_digests(Some(self.facts.clone()));
        }
        if self.trusts.get() {
            session.trust_deps();
        }
        if self.unsized_.get() {
            session.skip_sizes();
        } else if self.wide.get() && !self.digests.get() {
            session.keep_bodies();
        }
        if let Some((project, known)) = &*self.names.borrow() {
            // C headers are written there as shiba, and know no JSON.
            let out = self.build_dir();
            let headers = [
                out.join(shiba_pkg::out::CIMPORT),
                out.join(shiba_pkg::out::CHECK_TEST)
                    .join(shiba_pkg::out::CIMPORT),
            ];
            let known: Vec<PathBuf> = known.iter().cloned().chain(headers).collect();
            session.enable_own_index(project, &known);
        }
        shiba_driver::mark("session (manifest read)");
        let mut report = Report::new();
        // The eta's history sits beside the incremental manifest.
        shiba_diag::progress::history(&self.build_dir());
        let compiled = session.compile_package(&source);
        if compiled.is_err() {
            shiba_diag::progress::failed();
        }
        shiba_diag::progress::pause();
        match compiled {
            Ok(mut artifacts) => {
                // A `[[bin]]` is built as the package and lands under its
                // own name beside the package's program.
                if let (Some(bin), Some(built), Emit::Exe) =
                    (self.bin.borrow().as_ref(), artifacts.output.clone(), emit)
                {
                    let named = self.out_dir.join(&bin.name).with_extension(
                        built
                            .extension()
                            .map(std::ffi::OsStr::to_os_string)
                            .unwrap_or_default(),
                    );
                    // A new file renamed over the old, never rewritten in
                    // place: macOS may SIGKILL a rewritten executable it ran
                    // before (its cached code signature no longer matches).
                    let temp =
                        named.with_file_name(format!(".{}.{}", bin.name, std::process::id()));
                    let copied = std::fs::copy(&built, &temp)
                        .and_then(|_| {
                            std::fs::rename(&temp, &named).or_else(|_| {
                                // Windows does not rename over a program that runs.
                                shiba_driver::make_way(&named);
                                std::fs::rename(&temp, &named)
                            })
                        })
                        .inspect_err(|_| {
                            let _ = std::fs::remove_file(&temp);
                        });
                    match copied {
                        Ok(()) => artifacts.output = Some(named),
                        Err(why) => return Report::internal(format!("{}: {why}", named.display())),
                    }
                }
                record(&mut report, artifacts);
            }
            Err(error) => {
                report.status = abort_status(&error, session.diagnostics());
                if let shiba_driver::Aborted::Internal(why) = &error {
                    report.text = Some(format!("{why}\n"));
                }
            }
        }
        shiba_driver::mark("compile_package");
        // A result of an earlier check does not say, so it may be.
        let stats = session.incremental_stats();
        let again = stats.replayed || stats.fast_path;
        self.wide.set(session.found_wide() || again);
        report.diagnostics = session.diagnostics().to_vec();
        report.replayed = session.replayed_warnings();
        report.sources = session.sources().clone();
        report.base = Some(self.root_package().root.clone());
        report.digests = session.take_digests();
        report.names = (session.index().iter())
            .filter_map(|entry| Some((entry.span, entry.def?)))
            .collect();
        report.types = (session.index().iter())
            .filter_map(|entry| Some((entry.span, entry.shape?, entry.holds)))
            .collect();
        report.defaulted = session.defaulted().to_vec();
        report.made = session.made().to_vec();
        // A replay has no text, so the record's answer stands in for it.
        report.test_code = session.incremental_stats().test_code;
        shiba_driver::mark("report copy");
        crate::report::note_std_errors(&mut report, self.std_path.as_deref());
        if let Some(mut resident) = session.take_resident() {
            if building.is_some() {
                // What it left to do deletes objects.
                resident.flush_tail();
            }
            resident.bury(session);
            *self.resident.borrow_mut() = Some(resident);
        } else if exits {
            // Freeing it costs more than the exit that follows.
            std::mem::forget(session);
        }
        report
    }
}

/// The `cfg(target_os = "...")` name of an operating system.
///
/// `target_lexicon` calls macOS `darwin`, which is the triple's vendor part; a
/// `#[cfg]` asks the question Rust asks, so the name is `macos`.
/// The commit the lockfile resolved each git dependency at, by package name.
pub(crate) fn offline_env() -> bool {
    std::env::var_os("SHIBA_OFFLINE").is_some_and(|value| value != "0")
}

fn cfg_os(os: &target_lexicon::OperatingSystem) -> String {
    use target_lexicon::OperatingSystem as Os;
    match os {
        Os::MacOSX { .. } | Os::Darwin(_) => "macos".to_string(),
        Os::Wasi | Os::WasiP1 | Os::WasiP2 => "wasi".to_string(),
        other => other.to_string(),
    }
}

/// The `cfg(target_env = "...")` that rustc gives `target`.
fn cfg_env(target: &target_lexicon::Triple) -> &'static str {
    use target_lexicon::OperatingSystem as Os;
    match target.operating_system {
        Os::WasiP1 => return "p1",
        Os::WasiP2 => return "p2",
        _ => {}
    }
    // The ABI follows the name: `gnueabihf`.
    let env = target.environment.to_string();
    ["msvc", "gnu", "musl", "uclibc", "ohos", "sim", "macabi"]
        .into_iter()
        .find(|name| env.starts_with(name))
        .unwrap_or("")
}

/// How an aborted compilation ends: errors in the package, or (no errors, or
/// no C compiler) a compiler that could not run.
pub fn abort_status(error: &shiba_driver::Aborted, diagnostics: &[Diagnostic]) -> Status {
    if error.errors() == 0 || diagnostics.iter().any(|diag| diag.code == codes::E1014) {
        Status::Internal
    } else {
        Status::Errors
    }
}

/// Keep what the compilation produced.
fn record(report: &mut Report, artifacts: Artifacts) {
    if let Some(object) = artifacts.object {
        report.artifacts.push(object.display().to_string());
    }
    if let Some(output) = artifacts.output {
        report.artifacts.push(output.display().to_string());
        report.output = Some(output);
    }
    if let Some(text) = artifacts.text {
        report.text = Some(text);
    }
    for path in artifacts.extra {
        report.artifacts.push(path.display().to_string());
    }
}

/// The flag, else `SHIBA_TARGET_DIR` (empty is unset), absolute from the
/// working directory. Read once by the client: a daemon takes the request's.
pub fn effective_target_dir(globals: &Globals) -> Option<PathBuf> {
    effective_with(globals, std::env::var_os("SHIBA_TARGET_DIR"))
}

/// [`effective_target_dir`] with the variable's value given.
pub fn effective_with(globals: &Globals, env: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let dir = globals
        .target_dir
        .clone()
        .or_else(|| env.filter(|dir| !dir.is_empty()).map(PathBuf::from))?;
    Some(absolute(dir))
}

/// `dir` from the working directory, `.` and `..` folded out.
fn absolute(dir: PathBuf) -> PathBuf {
    let Ok(cwd) = std::env::current_dir() else {
        return dir;
    };
    let mut out = PathBuf::new();
    for part in cwd.join(dir).components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The directory `shiba/` and `doc/` build output sit in.
pub fn target_base(globals: &Globals, root: &Path) -> PathBuf {
    match &globals.target_dir {
        Some(dir) => absolute(dir.clone()),
        None => root.join("target"),
    }
}

/// The cache directory of a script's implicit package.
fn script_root(file: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    file.hash(&mut hasher);
    // Per user: the temp directory may be shared.
    #[cfg(unix)]
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let dir = format!("shiba-script-{}", unsafe { libc::geteuid() });
    #[cfg(not(unix))]
    let dir = "shiba-script";
    std::env::temp_dir()
        .join(dir)
        .join(format!("{:016x}", hasher.finish()))
}

/// What to ask for instead of the feature `name`, an optional dependency's name.
fn named_dep(manifest: &shiba_pkg::Manifest, name: &str) -> String {
    let features = manifest.features_with(name.strip_prefix("dep:").unwrap_or(name));
    match features.first() {
        Some(feature) => format!("; the feature `{feature}` turns that dependency on"),
        None => String::new(),
    }
}

/// How to turn on the optional dependency `name` of `package`.
fn off_note(package: &Package, name: &str, is_root: bool) -> String {
    let own = &package.manifest.package.name;
    let features = package.manifest.features_with(name);
    // `default` is off here only by `--no-default-features`.
    let Some(first) = (features.iter().find(|name| **name != "default")).or(features.first())
    else {
        return format!(
            "`{name}` is an optional dependency of `{own}` that no feature turns on: add \
             `dep:{name}` to a list in its `[features]`"
        );
    };
    let all: Vec<String> = (features.iter())
        .map(|feature| format!("`{feature}`"))
        .collect();
    let which = match all.as_slice() {
        [one] => format!("the feature {one}"),
        all => format!("each of the features {}", all.join(", ")),
    };
    let how = if is_root {
        format!(
            "; build with `--features {first}`, and put `#[cfg(feature = \"{first}\")]` on \
             code that uses it"
        )
    } else {
        String::new()
    };
    format!("`{name}` is an optional dependency of `{own}` that is off: {which} turns it on{how}")
}

/// Create `dir` `0700`, or accept it only as this user's private directory.
fn private_script_dir(dir: &Path) -> Result<(), String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => {}
        Err(why) if why.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(why) => return Err(why.to_string()),
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|why| why.to_string())?;
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        meta.uid() == unsafe { libc::geteuid() } && meta.mode().trailing_zeros() >= 6
    };
    #[cfg(not(unix))]
    let private = true;
    if meta.is_dir() && private {
        Ok(())
    } else {
        Err("must be a directory of this user that only it can open (0700)".into())
    }
}

/// A script's package name: its file stem, in the characters a package name
/// may use.
fn script_name(file: &Path) -> String {
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("script");
    let mut name: String = stem
        .chars()
        .map(|ch| match ch {
            'a'..='z' | '0'..='9' | '_' => ch,
            'A'..='Z' => ch.to_ascii_lowercase(),
            _ => '_',
        })
        .collect();
    if !name.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        name.insert(0, 's');
    }
    name
}

/// The directory at or above `dir` that holds a `shiba.toml`.
pub fn find_manifest(dir: &Path) -> Option<PathBuf> {
    let mut dir = dir;
    loop {
        if dir.join(MANIFEST).is_file() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

/// `std` next to the binary: `../std` when installed, `../../std` in the tree;
/// else the tree it was built from, so a `CARGO_TARGET_DIR` outside the tree
/// still finds it (as `shiba_link::runtime_archive` does).
pub fn default_std() -> Option<PathBuf> {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // Through a symlink, the binary's own directory.
    let beside = std::env::current_exe()
        .ok()
        .map(|exe| exe.canonicalize().unwrap_or(exe))
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .map(|dir| [dir.join("std"), dir.join("..").join("..").join("std")])
        .into_iter()
        .flatten();
    beside.chain([built]).find(|path| path.is_dir())
}

/// A package's name in the merged module tree: its mount, or a synthetic
/// name when the mount is a top module of the root (E1012).
fn tree_name(mount: &str, root_top: &[String]) -> String {
    if root_top.iter().any(|top| top == mount) {
        format!("\u{1}dep {mount}")
    } else {
        mount.to_string()
    }
}

/// Where each package is mounted: under the root's key when the root lists
/// it, else under its own name. The root's entry is its own name.
fn mounts(packages: &[Package]) -> Vec<String> {
    let mut mounts: Vec<String> = (packages.iter())
        .map(|package| package.manifest.package.name.clone())
        .collect();
    if let Some(root) = packages.last() {
        let keys = root.manifest.dependencies.iter().zip(&root.deps);
        // The first key wins when the root lists a package twice.
        for (dependency, &index) in keys.rev() {
            mounts[index].clone_from(&dependency.name);
        }
    }
    mounts
}

/// The root package's top-level module names, `[[bin]]` files aside.
fn top_modules(root: &Path, packages: &[Package]) -> Vec<String> {
    let Some(package) = packages.last() else {
        return Vec::new();
    };
    let Ok(source) = PackageSource::load(&package.manifest.package.name, root) else {
        return Vec::new();
    };
    let bins = &package.manifest.bins;
    let is_bin = |path: &Path| bins.iter().any(|bin| root.join(&bin.path) == path);
    let mut names: Vec<String> = (source.files.iter())
        .filter(|file| !is_bin(&file.path))
        .filter_map(|file| file.module.0.first().map(|name| name.as_str().to_string()))
        .collect();
    names.dedup();
    names
}

/// E1012 for a mount that is `std`, `pkg`, a `std` module or another
/// package's mount, on a key that names that package. A mount named like a
/// top module of the root package is no clash (E1012): the module
/// is reached only as `pkg::<name>` and the dependency only as `<name>::`,
/// so no path resolves two ways; the resolver keeps the two apart.
fn mount_clashes(packages: &[Package], modules: &[String]) -> Vec<Diagnostic> {
    let mounts = mounts(packages);
    let key_of = |index: usize| {
        let keys = packages
            .iter()
            .rev()
            .flat_map(|package| (package.manifest.dependencies.iter()).zip(&package.deps));
        keys.filter(|&(_, &dep)| dep == index)
            .map(|(dependency, _)| dependency)
            .next()
    };
    let span_of = |index: usize| key_of(index).map_or_else(Span::dummy, |key| key.span);
    let mut out = Vec::new();
    let dependencies = mounts.len().saturating_sub(1);
    for (index, mount) in mounts.iter().enumerate().take(dependencies) {
        let message = if shiba_pkg::is_reserved_mount(mount) {
            format!(
                "`{}` would be mounted as `{mount}`, which `std` or `pkg` holds; \
                 rename it in the root's `[dependencies]`",
                packages[index].manifest.package.name
            )
        } else if let Some(first) = mounts[..index].iter().position(|other| other == mount) {
            format!(
                "`{}` and `{}` would both be mounted as `{mount}`; rename one in the \
                 root's `[dependencies]`",
                packages[first].manifest.package.name, packages[index].manifest.package.name
            )
        } else if modules.contains(mount) {
            // E1012: the root's module is reached only as
            // `pkg::<mount>` and the dependency only as `<mount>::`, so no
            // path resolves two ways.
            continue;
        } else {
            continue;
        };
        out.push(Diagnostic::error(codes::E1012, span_of(index), message));
    }
    out
}

/// The first package (root first) whose `shibac` pin this compiler
/// misses, as a one-line `E1019` refusal.
fn unmet_pin(packages: &[Package], globals: &Globals) -> Option<Report> {
    let this = env!("CARGO_PKG_VERSION");
    let version = shiba_pkg::Version::parse(this)?;
    // `SHIBA_IGNORE_PIN=1` skips the root's pin (the last package).
    let ignore = std::env::var_os("SHIBA_IGNORE_PIN").is_some_and(|v| v == "1");
    let (name, req) = packages.iter().rev().enumerate().find_map(|(i, package)| {
        let meta = &package.manifest.package;
        let req = meta.shibac.as_ref()?;
        if req.matches(&version) {
            return None;
        }
        if ignore && i == 0 {
            eprintln!(
                "note: SHIBA_IGNORE_PIN=1: ignoring `{}` needing shibac {req}",
                meta.name
            );
            return None;
        }
        Some((&meta.name, req))
    })?;
    let message = format!("`{name}` needs shibac {req}; this is shibac {this}");
    // Outside `--json` the line is the whole output: no error count.
    Some(Report {
        status: Status::Errors,
        text: Some(format!("error[E1019]: {message}\n")),
        raw: !globals.json,
        diagnostics: vec![Diagnostic::error(codes::E1019, Span::dummy(), message)],
        ..Report::new()
    })
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn report(files: &[&str], diag_file: u32) -> Report {
        let mut r = Report::new();
        for f in files {
            r.sources.add_file(*f, "let x = 1\n");
        }
        r.diagnostics.push(Diagnostic::error(
            codes::E1019,
            Span::new(shiba_span::FileId(diag_file), 0, 3),
            "m",
        ));
        r
    }

    #[test]
    fn merge_shares_one_file_id_per_path() {
        let mut a = report(&["a.shiba"], 0);
        let mut t = report(&["x.shiba", "a.shiba", "b.shiba"], 1);
        t.diagnostics.push(Diagnostic::error(
            codes::E1019,
            Span::new(shiba_span::FileId(2), 0, 3),
            "n",
        ));
        t.diagnostics.push(Diagnostic::error(
            codes::E1019,
            Span::new(shiba_span::FileId(2), 1, 3),
            "o",
        ));
        let tests = std::mem::replace(&mut t, Report::new());
        merge_test_diagnostics(&mut a, tests);
        let files: Vec<_> = (0..a.sources.files().len() as u32)
            .map(|i| a.sources.path(shiba_span::FileId(i)).to_path_buf())
            .collect();
        assert_eq!(files, [PathBuf::from("a.shiba"), PathBuf::from("b.shiba")]);
        let ids: Vec<u32> = a
            .diagnostics
            .iter()
            .map(|d| d.primary_span().file.0)
            .collect();
        assert_eq!(ids, [0, 1, 1]);
    }
}
