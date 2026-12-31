//! C dependencies and build scripts.

use super::{
    codes, fs, incremental, is_link_lib, is_link_search, own_dir, profile_name, staticlib_of,
    Diagnostic, Emit, Loaded, PackageSource, Path, PathBuf, Session, Span, Triple, BUILD_SCRIPT,
};

impl Session {
    /// Add one generated header and archive to the C dependencies.
    pub(super) fn add_c_dep(
        &mut self,
        name: String,
        header: &Path,
        archive: Option<&Path>,
        dir: &Path,
    ) {
        self.options.c_deps.push(shiba_pkg::CDep {
            name,
            header: header.display().to_string(),
            sources: Vec::new(),
            include: vec![dir.to_path_buf()],
            link: Vec::new(),
            static_libs: archive.map(Path::to_path_buf).into_iter().collect(),
            pkg_config: None,
            feature: None,
        });
    }

    /// A Go archive starts its runtime from `.ctors`, which MSVC's CRT does not
    /// run, so the first call would wait forever: start it from `.CRT$XCU`.
    pub(super) fn start_go_runtime(&mut self, dir: &Path, span: Span) {
        let source = dir.join("go_start.c");
        let object = dir.join("go_start.o");
        if self.cpp_objects.contains(&object) {
            return;
        }
        let arch = match self.options.target.architecture {
            target_lexicon::Architecture::Aarch64(_) => "arm64",
            _ => "amd64",
        };
        let text = format!(
            "extern void _rt0_{arch}_windows_lib(void);\n\
             __attribute__((section(\".CRT$XCU\"), used))\n\
             static void (*const start)(void) = _rt0_{arch}_windows_lib;\n"
        );
        if let Err(why) = fs::write(&source, text) {
            self.emit(Diagnostic::error(
                codes::E1014,
                span,
                format!("`{}` could not be written: {why}", source.display()),
            ));
            return;
        }
        let Some((program, mut args)) = shiba_link::toolchain(&self.options.target) else {
            return;
        };
        args.extend([
            String::from("-c"),
            String::from("-o"),
            object.display().to_string(),
            source.display().to_string(),
        ]);
        if self.run_tool(&program, &args, span) {
            self.cpp_objects.push(object);
        }
    }

    /// Build the `[dependencies.rust]` crates as staticlibs and add them as C
    /// dependencies: the archive is linked, and the crate's C header — named by
    /// `header`, or written by `cbindgen` — is what `import c` binds (SPEC §8.3).
    pub(super) fn build_rust_deps(&mut self, loaded: &[Loaded]) {
        let deps = self.options.rust_deps.clone();
        if deps.is_empty() {
            return;
        }
        let span = loaded
            .iter()
            .find(|item| item.module.is_root())
            .map_or_else(Span::dummy, |item| Span::new(item.id, 0, 0));
        let dir = self.options.out_dir.join(shiba_pkg::out::FFI);
        let _ = fs::create_dir_all(&dir);
        for dep in deps {
            let crate_dir = self.options.root.join(&dep.path);
            let manifest = crate_dir.join("Cargo.toml");
            if !manifest.is_file() {
                self.emit(Diagnostic::error(
                    codes::E1003,
                    span,
                    format!(
                        "`{}` holds no `Cargo.toml`; a rust dependency names a crate directory",
                        dep.path.display()
                    ),
                ));
                continue;
            }
            let mut args = vec![
                String::from("rustc"),
                String::from("--release"),
                String::from("--lib"),
                String::from("--crate-type"),
                String::from("staticlib"),
                String::from("--message-format"),
                String::from("json-render-diagnostics"),
            ];
            if !dep.features.is_empty() {
                args.push(String::from("--features"));
                args.push(dep.features.join(","));
            }
            args.push(String::from("--manifest-path"));
            args.push(manifest.display().to_string());
            let Some(stdout) = self.run_tool_output("cargo", &args, span) else {
                continue;
            };
            let Some(archive) = staticlib_of(&stdout) else {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`cargo rustc` wrote no staticlib for `{}`; a rust dependency needs a \
                         `#[no_mangle] pub extern \"C\"` surface in its library target",
                        dep.path.display()
                    ),
                ));
                continue;
            };
            let header = if let Some(header) = &dep.header {
                let named = self.options.root.join(header);
                if named.is_file() {
                    named
                } else {
                    crate_dir.join(header)
                }
            } else {
                let out = dir.join(format!("{}.h", dep.name));
                match self.cbindgen(&crate_dir, &out, span) {
                    Some(header) => header,
                    None => continue,
                }
            };
            if !header.is_file() {
                self.emit(Diagnostic::error(
                    codes::E1003,
                    span,
                    format!(
                        "`{}` names no header at `{}`; a rust dependency needs the C header of \
                         its exported functions",
                        dep.name,
                        header.display()
                    ),
                ));
                continue;
            }
            self.add_c_dep(dep.name, &header, Some(&archive), &dir);
        }
    }

    /// Run `cbindgen` over a crate to write the header of its C surface.
    pub(super) fn cbindgen(&mut self, crate_dir: &Path, out: &Path, span: Span) -> Option<PathBuf> {
        let args = vec![
            String::from("--crate"),
            String::from("."),
            String::from("--output"),
            out.display().to_string(),
            String::from("--lang"),
            String::from("c"),
        ];
        let run = std::process::Command::new("cbindgen")
            .current_dir(crate_dir)
            .args(&args)
            .output();
        match run {
            Ok(output) if output.status.success() && out.is_file() => Some(out.to_path_buf()),
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stderr).into_owned();
                let message = format!("`cbindgen` failed: {text}");
                let own = format!("`cbindgen` failed ({})", output.status);
                self.emit(Diagnostic::error(codes::E1014, span, message).with_own_words(own));
                None
            }
            Err(why) => {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`cbindgen` could not be run ({why}); install it, or name the crate's \
                         `header` in `shiba.toml`"
                    ),
                ));
                None
            }
        }
    }

    /// Compile and run the `build.shiba` of the root package and of every
    /// dependency in the graph, recording the link directives each prints
    /// (SPEC §12.4). A dependency's directives reach the final link as its
    /// `[dependencies.c]` entry does: root first, then deps in
    /// resolver order; a missing script is skipped.
    ///
    /// Target gating is the script's, as in cargo: a script that prints a
    /// directive for one target and must not for another checks
    /// `SHIBA_TARGET` itself (both `packages/usernotify` and
    /// `packages/webview` do). The driver runs dep scripts on every
    /// consumer build, cross-target included, so an ungated dep script
    /// puts its directive on a foreign link line -- that is the script's
    /// bug, not the driver's.
    ///
    /// Reuse is the stamp in each script's own build dir, exactly as for
    /// the root script (`reuse_build_script`): a script naming no
    /// `shiba:rerun-if-changed=` file runs on every build (cargo's
    /// semantics, and what both shipped scripts rely on, since their
    /// stamp is per output dir rather than per target); a script naming
    /// files is reused while none of them -- and not the script itself --
    /// is newer than its stamp. Dep scripts are not special here, so
    /// they neither recompile more nor less often than a root script.
    pub(super) fn run_build_scripts(&mut self) {
        // Each build redoes the lookup, so a resident session's next
        // build records its scripts again (the reuse check is one stat).
        self.build_scripts.clear();
        self.scripts_run.clear();
        let roots = self.script_roots();
        self.script_prints.clear();
        self.script_marks = None;
        let marks = || -> Vec<_> {
            let scripts = roots.iter().map(|(root, _)| root.join(BUILD_SCRIPT));
            scripts.map(|path| mark_of(&path)).collect()
        };
        let before = (!self.reach_roots.is_empty()).then(marks);
        for (root, features) in &roots {
            self.run_build_script(root, features);
        }
        if before.is_some_and(|before| before == marks()) {
            self.script_marks = self.mark_scripts();
        }
    }

    /// The packages whose `build.shiba` runs, if there, with their features.
    fn script_roots(&self) -> Vec<(PathBuf, Vec<String>)> {
        let options = &self.options;
        let own =
            (options.root_script).then(|| (options.root.clone(), options.config.features.clone()));
        (own.into_iter())
            .chain(options.build_scripts.iter().cloned())
            .collect()
    }

    /// Whether a build would run one of the scripts again.
    pub(super) fn stale_script(&self) -> bool {
        (self.script_roots().iter()).any(|(root, features)| {
            let dir = self.build_dir_for(root);
            let (stamp, record) = (dir.join("stamp"), dir.join("directives.txt"));
            let given = format!("features={}", features.join(","));
            root.join(BUILD_SCRIPT).is_file()
                && (self.reuse_build_script(root, &given, &stamp, &record)).is_none()
        })
    }

    /// Whether `path` is in the root package or in one with a script.
    pub(super) fn in_package(&self, path: &Path) -> bool {
        let scripts = self.script_prints.iter().map(|(root, _)| root);
        (scripts.chain([&self.options.root])).any(|root| path.starts_with(root))
    }

    /// Whether the linker may find one of the `libs` elsewhere than in the
    /// system's directories.
    fn found_outside(&self, libs: &[&str]) -> bool {
        let Ok(here) = std::env::current_dir() else {
            return true;
        };
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        // `link.exe` looks in its working directory, then in `LIB`.
        let ours = |dir: &Path| dir.starts_with(&here) || self.in_package(dir);
        let named = |lib: &&str| {
            let name = lib.strip_prefix("-l").unwrap_or(lib);
            here.join(format!("{}.lib", name.trim_end_matches(".lib")))
                .exists()
        };
        !libs.is_empty()
            && (set("LIBRARY_PATH").is_some()
                || libs.iter().any(named)
                || cfg!(windows) && set("LIB").is_some_and(|dirs| names_one_of_ours(&dirs, &ours)))
    }

    /// Every file the build scripts depend on or wrote, each with what tells it
    /// from another one in its place. `None` when that may not be all that the
    /// program takes from them: a key made of it could miss a change.
    pub(super) fn mark_scripts(&self) -> Option<Vec<(PathBuf, String)>> {
        let plain = |dep: &shiba_pkg::CDep| {
            dep.pkg_config.is_none()
                && dep.static_libs.is_empty()
                && dep.link.iter().all(|flag| is_link_lib(flag))
        };
        // Its arguments may name anything.
        let compiler = |name: &str| {
            let text = std::env::var_os(name).unwrap_or_default();
            text.to_string_lossy().split_whitespace().count() > 1
        };
        let own = shiba_link::target_cc_env(&self.options.target);
        if self.unnamed_script()
            || !self.options.c_deps.iter().all(plain)
            || compiler("SHIBA_CC")
            || compiler(&own)
        {
            return None;
        }
        let mut files = Vec::new();
        let links = self.options.c_deps.iter().flat_map(|dep| &dep.link);
        let mut libs: Vec<&str> = links.map(String::as_str).collect();
        for (root, directives) in &self.script_prints {
            let out = self.build_dir_for(root).join("out");
            let mut inputs = vec![BUILD_SCRIPT];
            for line in directives {
                if let Some(path) = line.strip_prefix("shiba:rerun-if-changed=") {
                    inputs.push(path);
                } else {
                    let lib = line.strip_prefix("shiba:link-lib=")?;
                    libs.push(Some(lib).filter(|lib| is_link_lib(lib))?);
                }
            }
            for input in inputs {
                let path = root.join(input);
                let inside = |dir: &Path| {
                    let below = path.strip_prefix(dir).ok()?;
                    let plain = |part| matches!(part, std::path::Component::Normal(_));
                    below.components().all(plain).then_some(below)
                };
                if inside(&out).is_some() {
                    continue;
                }
                // A folder put in the place of another is newer than the build,
                // though the files in it are not. A link tells nothing.
                let mut at = root.clone();
                for part in inside(root)? {
                    if crate::resident::changed_since(&at, self.build_started) {
                        return None;
                    }
                    at.push(part);
                    if fs::symlink_metadata(&at).ok()?.is_symlink() {
                        return None;
                    }
                }
                if crate::resident::changed_since(&path, self.build_started) {
                    return None;
                }
                files.push(path);
            }
            if fs::symlink_metadata(&out).ok()?.is_symlink() {
                return None;
            }
            let mut dirs = vec![out];
            while let Some(dir) = dirs.pop() {
                for entry in fs::read_dir(dir).ok()? {
                    let entry = entry.ok()?;
                    let kind = entry.file_type().ok()?;
                    if kind.is_dir() {
                        dirs.push(entry.path());
                    } else if kind.is_file() {
                        files.push(entry.path());
                    } else {
                        return None;
                    }
                }
            }
        }
        if self.found_outside(&libs) {
            return None;
        }
        files.sort();
        files.dedup();
        (files.into_iter())
            .map(|path| mark_of(&path).map(|mark| (path, mark)))
            .collect()
    }

    /// Every `build.shiba` this build runs, in run order (each script
    /// once, as `run_build_script` dedups), with the `SHIBA_TARGET` and
    /// `SHIBA_PROFILE` each is given.
    pub(super) fn build_script_specs(&self) -> Vec<(PathBuf, String, String)> {
        let own = self.options.root_script.then(|| self.options.root.clone());
        let roots = own.into_iter().chain(
            self.options
                .build_scripts
                .iter()
                .map(|(root, _)| root.clone()),
        );
        let target = self.options.target.to_string();
        let profile = profile_name(self.options.profile).to_string();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut specs = Vec::new();
        for root in roots {
            let script = root.join(BUILD_SCRIPT);
            if !script.is_file() || seen.contains(&script) {
                continue;
            }
            seen.push(script.clone());
            specs.push((script, target.clone(), profile.clone()));
        }
        specs
    }

    /// Remember one script's inputs for the replay record: its own
    /// path, the variables it was given, and each file it named, resolved
    /// against the package root. A path the script named is hashed as it is
    /// (no containment check): a `..`-escaping or absolute name is hashed
    /// where it points, as `include_str` does.
    pub(super) fn note_build_script(
        &mut self,
        package_root: &Path,
        script: &Path,
        directives: &[String],
    ) {
        let named: Vec<PathBuf> = directives
            .iter()
            .filter_map(|line| line.strip_prefix("shiba:rerun-if-changed="))
            .map(|path| package_root.join(path))
            .collect();
        self.scripts_run.push(incremental::BuildScript {
            script: script.to_path_buf(),
            target: self.options.target.to_string(),
            profile: profile_name(self.options.profile).to_string(),
            named,
        });
        let printed = (package_root.to_path_buf(), directives.to_vec());
        self.script_prints.push(printed);
    }

    /// Where one package's build script runs and records its directives:
    /// `<out>/.build` for the root package, `<out>/.build/<stem>-<hash>` for
    /// a dependency, so two packages' scripts never share a stamp.
    pub(super) fn build_dir_for(&self, package_root: &Path) -> PathBuf {
        let build = self.options.out_dir.join(shiba_pkg::out::BUILD);
        if package_root == self.options.root {
            return build;
        }
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        package_root.hash(&mut hasher);
        let stem = package_root.file_name().map_or_else(
            || "dep".to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        build.join(format!("{stem}-{:016x}", hasher.finish()))
    }

    /// Compile and run `<package_root>/build.shiba`, recording the link
    /// directives it prints (SPEC §12.4).
    pub(super) fn run_build_script(&mut self, package_root: &Path, features: &[String]) {
        let script = package_root.join(BUILD_SCRIPT);
        if !script.is_file() {
            return;
        }
        if self.build_scripts.contains(&script) {
            return;
        }
        self.build_scripts.push(script.clone());
        let dir = self.build_dir_for(package_root);
        let _ = fs::create_dir_all(&dir);
        let stamp = dir.join("stamp");
        let record = dir.join("directives.txt");
        // The record's first line: other features may make other directives.
        let given = format!("features={}", features.join(","));
        if let Some(directives) = self.reuse_build_script(package_root, &given, &stamp, &record) {
            self.note_build_script(package_root, &script, &directives);
            self.apply_build_directives(package_root, &directives);
            return;
        }
        let span = Span::dummy();
        let Some(binary) = self.compile_build_script(&script, features, &dir) else {
            return;
        };
        let out_dir = dir.join("out");
        // The script's own temp dir, gone once it has run.
        let tmp = dir.join(format!("tmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        if let Err(why) = own_dir(&out_dir).and_then(|()| own_dir(&tmp)) {
            self.emit(Diagnostic::error(
                codes::E1014,
                span,
                format!("`build.shiba`'s directories in `{}`: {why}", dir.display()),
            ));
            return;
        }
        let Some(mut prefix) = self.sandbox_prefix(&out_dir, &tmp) else {
            let _ = fs::remove_dir_all(&tmp);
            return;
        };
        prefix.push(binary.display().to_string());
        let program = prefix.remove(0);
        let output = std::process::Command::new(&program)
            .current_dir(package_root)
            .args(&prefix)
            .env("OUT_DIR", &out_dir)
            .env("TMPDIR", &tmp)
            .env("SHIBA_PKG_DIR", package_root)
            .env("SHIBA_TARGET", self.options.target.to_string())
            .env("SHIBA_PROFILE", profile_name(self.options.profile))
            .output();
        let _ = fs::remove_dir_all(&tmp);
        match output {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let directives: Vec<String> = stdout
                    .lines()
                    .filter(|line| line.starts_with("shiba:"))
                    .map(str::to_string)
                    .collect();
                let _ = fs::write(&record, format!("{given}\n{}", directives.join("\n")));
                // The time the build began: a file the script named that was
                // saved while it ran is newer.
                let _ = fs::write(&stamp, script_dates(package_root, &record, &directives))
                    .and_then(|()| fs::File::options().write(true).open(&stamp))
                    .and_then(|file| file.set_modified(self.build_started));
                self.note_build_script(package_root, &script, &directives);
                self.apply_build_directives(package_root, &directives);
            }
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stderr).into_owned();
                let message = format!(
                    "`build.shiba` in `{}` failed: {text}",
                    package_root.display()
                );
                let own = format!("{} failed ({})", script_of(package_root), output.status);
                self.emit(Diagnostic::error(codes::E1014, span, message).with_own_words(own));
            }
            Err(why) => self.emit(Diagnostic::error(
                codes::E1014,
                span,
                format!("`{program}` could not be run: {why}"),
            )),
        }
    }

    /// The directives a previous run recorded, when it had the same features
    /// and no file it named changed.
    ///
    /// A script that names nothing runs on every build, as cargo's does.
    pub(super) fn reuse_build_script(
        &self,
        package_root: &Path,
        given: &str,
        stamp: &Path,
        record: &Path,
    ) -> Option<Vec<String>> {
        let text = fs::read_to_string(record).ok()?;
        let stamp_time = fs::metadata(stamp).and_then(|meta| meta.modified()).ok()?;
        let done = fs::metadata(record).and_then(|meta| meta.modified()).ok()?;
        let mut lines = text.lines();
        if lines.next() != Some(given) {
            return None;
        }
        let directives: Vec<String> = lines.map(str::to_string).collect();
        let named: Vec<&str> = directives
            .iter()
            .filter_map(|line| line.strip_prefix("shiba:rerun-if-changed="))
            .collect();
        if named.is_empty() {
            return None;
        }
        // The script itself always counts: editing it re-runs it.
        let stale = std::iter::once(BUILD_SCRIPT).chain(named).any(|path| {
            let path = package_root.join(path);
            // What the script wrote in its own directory is older than the record,
            // which is written once it is done.
            let own = record.with_file_name("out");
            if path.starts_with(own) {
                let made = fs::metadata(&path).and_then(|meta| meta.modified());
                return made.map_or(true, |made| made > done);
            }
            crate::resident::changed_since(&path, stamp_time)
        });
        let dates = script_dates(package_root, record, &directives);
        let same = fs::read_to_string(stamp).is_ok_and(|kept| kept == dates);
        (same && !stale).then_some(directives)
    }

    /// Add what `build.shiba` asked the link to carry; a `link-search` path
    /// is relative to the package that printed it.
    pub(super) fn apply_build_directives(&mut self, package_root: &Path, directives: &[String]) {
        for line in directives {
            if let Some(name) = line.strip_prefix("shiba:link-lib=") {
                if is_link_lib(name) {
                    self.build_libs.push(name.to_string());
                } else {
                    self.bad_directive(package_root, line, "a library name");
                }
            } else if let Some(dir) = line.strip_prefix("shiba:link-search=") {
                if is_link_search(dir) {
                    let dir = package_root.join(dir);
                    let flag = format!("{}{}", shiba_link::SEARCH_DIR, dir.display());
                    self.build_libs.push(flag);
                } else {
                    self.bad_directive(package_root, line, "a path");
                }
            }
        }
    }

    pub(super) fn bad_directive(&mut self, package_root: &Path, line: &str, want: &str) {
        let message = format!(
            "`build.shiba` in `{}` printed `{line}`, which is not {want}",
            package_root.display()
        );
        let own = format!(
            "{} printed a `shiba:` line that is not {want}",
            script_of(package_root)
        );
        let diag = Diagnostic::error(codes::E1014, Span::dummy(), message);
        self.emit(diag.with_own_words(own));
    }

    /// Build `build.shiba` as its own package, in `<dir>/script`.
    pub(super) fn compile_build_script(
        &mut self,
        script: &Path,
        features: &[String],
        dir: &Path,
    ) -> Option<PathBuf> {
        let span = Span::dummy();
        let root = dir.join("script");
        let _ = fs::remove_dir_all(&root);
        let prepared = fs::create_dir_all(root.join("src"))
            .and_then(|()| {
                fs::write(
                    root.join(shiba_pkg::MANIFEST),
                    "[package]\nname = \"build_script\"\nversion = \"0.0.0\"\n",
                )
            })
            .and_then(|()| fs::copy(script, root.join("src/main.shiba")));
        if let Err(why) = prepared {
            self.emit(Diagnostic::error(
                codes::E1014,
                span,
                format!("`build.shiba` could not be prepared: {why}"),
            ));
            return None;
        }
        let mut source = match PackageSource::load("build_script", &root) {
            Ok(source) => source,
            Err(why) => {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!("`build.shiba` could not be read: {why}"),
                ));
                return None;
            }
        };
        if let Some(std) = self.options.std_path.clone() {
            let _ = source.add_dependency("std", &std);
        }
        let mut options = self.options.clone();
        options.root.clone_from(&root);
        options.out_dir = dir.join("target");
        options.emit = Emit::Exe;
        // The script runs on this machine, whatever `--target` says.
        options.target = Triple::host();
        let host = shiba_resolve::cfg::Config::default();
        options.config.target_os = host.target_os;
        options.config.target_arch = host.target_arch;
        options.config.target_env = host.target_env;
        options.config.target_pointer_width = host.target_pointer_width;
        options.config.features = features.to_vec();
        options.config.dep_features.clear();
        options.config.off_deps.clear();
        options.c_deps = Vec::new();
        options.build_scripts = Vec::new();
        options.go_deps = Vec::new();
        options.zig_deps = Vec::new();
        options.rust_deps = Vec::new();
        options.windows = None;
        options.allow_unsandboxed_build = true;
        let mut session = Session::new(options);
        match session.compile_package(&source) {
            Ok(artifacts) => artifacts.output,
            Err(why) => {
                let message = format!(
                    "`build.shiba` does not compile ({why}); the generated package is in `{}`",
                    root.display()
                );
                let diag = Diagnostic::error(codes::E1014, span, message);
                self.emit(diag.with_own_words("a `build.shiba` does not compile"));
                None
            }
        }
    }

    /// The command prefix that runs a build script inside a sandbox.
    ///
    /// A machine with neither `sandbox-exec` nor `bwrap` refuses rather than
    /// running the script unconfined, unless the caller allowed that.
    pub(super) fn sandbox_prefix(&mut self, out_dir: &Path, tmp: &Path) -> Option<Vec<String>> {
        // The sandboxes match resolved paths. Only the parent is resolved: a
        // script owns the last component and may make it a link.
        let real = |path: &Path| {
            let parent = path.parent().and_then(|dir| dir.canonicalize().ok());
            let real = match (parent, path.file_name()) {
                (Some(parent), Some(name)) => parent.join(name),
                _ => path.to_path_buf(),
            };
            real.display().to_string()
        };
        let sandbox = crate::sandbox();
        if sandbox == Some("sandbox-exec") {
            // Paths are parameters, never profile text.
            let profile = "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n\
                 (allow file-write* (subpath (param \"OUT\")) (subpath (param \"TMP\")) \
                 (literal \"/dev/null\") (literal \"/dev/stdout\") (literal \"/dev/stderr\"))\n";
            return Some(vec![
                String::from("sandbox-exec"),
                String::from("-D"),
                format!("OUT={}", real(out_dir)),
                String::from("-D"),
                format!("TMP={}", real(tmp)),
                String::from("-p"),
                String::from(profile),
            ]);
        }
        if sandbox == Some("bwrap") {
            let (out, tmp) = (real(out_dir), real(tmp));
            let mut args = vec!["bwrap", "--ro-bind", "/", "/", "--bind", &out, &out];
            args.extend(["--bind", &tmp, &tmp, "--unshare-net", "--unshare-pid"]);
            args.extend(["--new-session", "--die-with-parent"]);
            args.extend(["--dev", "/dev", "--proc", "/proc", "--"]);
            return Some(args.into_iter().map(String::from).collect());
        }
        if self.options.allow_unsandboxed_build {
            return Some(Vec::new());
        }
        let message = "`build.shiba` needs a sandbox and this machine has neither `sandbox-exec` \
                       nor `bwrap`; pass `--allow-unsandboxed-build` to run it anyway";
        let diag = Diagnostic::error(codes::E1014, Span::dummy(), message);
        self.emit(diag.with_own_words(message));
        None
    }

    /// Run a toolchain command in the package root and return its stdout,
    /// reporting `E1014` when it cannot be run or refuses.
    pub(super) fn run_tool_output(
        &mut self,
        program: &str,
        args: &[String],
        span: Span,
    ) -> Option<String> {
        match std::process::Command::new(program)
            .current_dir(&self.options.root)
            .args(args)
            .output()
        {
            Ok(output) if output.status.success() => {
                Some(String::from_utf8_lossy(&output.stdout).into_owned())
            }
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stderr).into_owned();
                let message = format!("`{program} {}` failed: {text}", args.join(" "));
                let own = format!("`{program}` failed ({})", output.status);
                self.emit(Diagnostic::error(codes::E1014, span, message).with_own_words(own));
                None
            }
            Err(why) => {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`{program}` could not be run ({why}); put it on PATH to build a `{program}` dependency"
                    ),
                ));
                None
            }
        }
    }

    /// Run a toolchain command in the package root, reporting `E1014` when it
    /// cannot be run or refuses.
    pub(super) fn run_tool(&mut self, program: &str, args: &[String], span: Span) -> bool {
        self.run_tool_output(program, args, span).is_some()
    }
}

/// The script of the package in `root`, by the name of that directory.
fn script_of(root: &Path) -> String {
    // The root itself may be `.`.
    let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let name = real.file_name().unwrap_or_default().to_string_lossy();
    format!("the `build.shiba` in `{name}`")
}

/// Whether `dirs`, a list as `LIB` has it, names a relative folder or one of `ours`.
pub(crate) fn names_one_of_ours(dirs: &std::ffi::OsStr, ours: &dyn Fn(&Path) -> bool) -> bool {
    (std::env::split_paths(dirs))
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| dir.is_relative() || ours(&dir))
}

/// What tells the file at `path` from another one: its stamp, and its content
/// where a stamp is not enough. `None` when it cannot be read.
fn mark_of(path: &Path) -> Option<String> {
    fs::File::open(path).ok()?;
    let hash = cfg!(not(unix)).then(|| crate::resident::content_hash(path));
    Some(format!("{:?}", (crate::resident::Stamp::of(path)?, hash)))
}

/// The dates of `build.shiba` and of the files it named, but for what it wrote itself.
fn script_dates(package_root: &Path, record: &Path, directives: &[String]) -> String {
    let own = record.with_file_name("out");
    let named = (directives.iter()).filter_map(|line| line.strip_prefix("shiba:rerun-if-changed="));
    let paths: Vec<PathBuf> = std::iter::once(BUILD_SCRIPT)
        .chain(named)
        .map(|path| package_root.join(path))
        .filter(|path| !path.starts_with(&own))
        .collect();
    crate::resident::dates(paths.iter().map(PathBuf::as_path))
}
