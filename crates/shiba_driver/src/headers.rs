//! C header imports, C++ shims and Python bindings.

use super::{
    ast, ccache, codes, cxx_runtime, fs, in_std, incremental, parse_file, python, real_dir,
    resident, tokenize, within, Aborted, Arc, Diagnostic, ErrorSink, Hash, Hasher, Loaded,
    ModulePath, PackageSource, Path, PathBuf, Session, Severity, Span, SystemTime,
};

impl Session {
    /// Generate the module of every `import c` the package declares.
    ///
    /// The bindings are written to `<out>/cimport/<hash>.shiba` and compiled
    /// from there, so a diagnostic names a file the reader can open.
    pub(super) fn import_headers(
        &mut self,
        loaded: &mut Vec<Loaded>,
        pkg: &PackageSource,
    ) -> Result<(), Aborted> {
        let mut generated: Vec<(ModulePath, PathBuf, String)> = Vec::new();
        self.generated.clear();
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        // Asked once, and only if there is a header.
        let mut target: Option<Vec<String>> = None;
        for item in loaded.iter() {
            let config = self.cfg_of(&item.module);
            for declaration in &item.file.items {
                let ast::ItemKind::Import(decl) = &declaration.kind else {
                    continue;
                };
                self.saw_import = true;
                // The filter runs later; what it drops may name a header or a
                // module that is not there.
                if !shiba_resolve::cfg::kept(declaration, &config) {
                    continue;
                }
                // A declaration that already holds an error (an unknown
                // import option, say) is not imported, so it does not cascade.
                if self.diagnostics().iter().any(|diag| {
                    diag.severity == Severity::Error
                        && within(diag.primary_span(), &[declaration.span])
                }) {
                    continue;
                }
                self.foreign_import |= decl.lang != ast::ImportLang::C;
                if decl.lang == ast::ImportLang::Python {
                    match python::generate(&decl.path, &self.options.root) {
                        Ok(source) => {
                            self.python = true;
                            let mut module = item.module.clone();
                            module.0.push(decl.module_name());
                            let path = self.python_file(&decl.path, &source);
                            generated.push((module, path, source));
                        }
                        Err(why) => {
                            errors.push(Diagnostic::error(codes::E1016, declaration.span, why));
                        }
                    }
                    continue;
                }
                if decl.lang == ast::ImportLang::Cpp {
                    let header = self.header_path(pkg, item, &decl.path);
                    let mut includes =
                        vec![self.options.root.clone(), self.options.root.join("src")];
                    for dep in &self.options.c_deps {
                        includes.extend(dep.include.iter().map(|dir| self.options.root.join(dir)));
                    }
                    let mut standard = String::from("c++17");
                    for option in &decl.options {
                        match option.name.name.as_str() {
                            "std" => standard.clone_from(&option.value),
                            "link" => self.cpp_libs.push(option.value.clone()),
                            _ => warnings.push(Diagnostic::warning(
                                codes::W0005,
                                declaration.span,
                                "`instantiate` is not implemented in v0.2; only non-template \
                                 declarations are bound",
                            )),
                        }
                    }
                    if let Some(runtime) = cxx_runtime().map(str::to_string) {
                        if !self.cpp_libs.contains(&runtime) {
                            self.cpp_libs.push(runtime);
                        }
                    }
                    let target = target.get_or_insert_with(|| self.header_target());
                    let lang = shiba_cimport::Lang::Cpp;
                    match shiba_cimport::generate(&header, &includes, lang, target) {
                        Ok(bindings) => {
                            if !bindings.skipped.is_empty() {
                                let names: Vec<&str> = bindings
                                    .skipped
                                    .iter()
                                    .map(|skip| skip.name.as_str())
                                    .collect();
                                warnings.push(Diagnostic::warning(
                                    codes::W0005,
                                    declaration.span,
                                    format!(
                                        "{} declaration(s) of `{}` could not be bound: {}",
                                        names.len(),
                                        decl.path,
                                        names.join(", ")
                                    ),
                                ));
                            }
                            // `c++` is this system's: a check for another one does without.
                            if !bindings.shims.is_empty() && (target.is_empty() || self.links()) {
                                self.compile_cpp_shims(
                                    &header,
                                    &bindings.shims,
                                    &standard,
                                    &includes,
                                    declaration.span,
                                    &mut errors,
                                );
                            }
                            let mut module = item.module.clone();
                            module.0.push(decl.module_name());
                            let path = self.cpp_file(&header, &bindings.source);
                            generated.push((module, path, bindings.source));
                        }
                        Err(why) => errors.push(Diagnostic::error(
                            codes::E1016,
                            declaration.span,
                            self.unread_header(why.message),
                        )),
                    }
                    continue;
                }
                if decl.lang != ast::ImportLang::C {
                    errors.push(Diagnostic::error(
                        codes::E1016,
                        declaration.span,
                        format!(
                            "`import {}` is not implemented in v0.2; declare the items in an `extern \"c\"` block",
                            decl.lang.keyword()
                        ),
                    ));
                    continue;
                }
                let header = self.header_path(pkg, item, &decl.path);
                self.import_headers.push(header.clone());
                let mut includes = vec![self.options.root.clone(), self.options.root.join("src")];
                for dep in &self.options.c_deps {
                    includes.extend(dep.include.iter().map(|dir| self.options.root.join(dir)));
                }
                let target = target.get_or_insert_with(|| self.header_target());
                match self.c_bindings(&header, &includes, target) {
                    Ok((bindings, read)) => {
                        self.import_headers.extend(read);
                        if !bindings.skipped.is_empty() {
                            let names: Vec<&str> =
                                bindings.skipped.iter().map(String::as_str).collect();
                            warnings.push(Diagnostic::warning(
                                codes::W0005,
                                declaration.span,
                                format!(
                                    "{} declaration(s) of `{}` could not be bound: {}",
                                    names.len(),
                                    decl.path,
                                    names.join(", ")
                                ),
                            ));
                        }
                        let mut module = item.module.clone();
                        module.0.push(decl.module_name());
                        let path = self.cimport_file(&header, &bindings.source);
                        generated.push((module, path, bindings.source));
                    }
                    Err(why) => {
                        errors.push(Diagnostic::error(
                            codes::E1016,
                            declaration.span,
                            self.unread_header(why.message),
                        ));
                    }
                }
            }
        }
        for diag in warnings {
            self.emit(diag);
        }
        for diag in errors {
            self.emit(diag);
        }
        for (module, path, text) in generated {
            let id = self.sources.add_file(&path, text.clone());
            self.generated
                .push((path.clone(), incremental::content_key(text.as_bytes()).0));
            let mut sink = ErrorSink::new();
            let tokens = tokenize(id, &text, &mut sink);
            let file = parse_file(id, &text, &tokens, &mut sink);
            self.extend(sink);
            let interface = if self.incremental() {
                incremental::file_interface(
                    &self.sources.portable(id),
                    &text,
                    &file,
                    in_std(&module),
                )
            } else {
                incremental::FileInterface::default()
            };
            loaded.push(Loaded {
                module,
                file,
                id,
                interface: Arc::new(interface),
                expanded: None,
            });
        }
        Ok(())
    }

    /// What tells clang the target. A build runs the target's compiler anyway, so that one
    /// says where its headers are; a check runs none.
    fn header_target(&self) -> Vec<String> {
        let target = &self.options.target;
        let mut args = shiba_link::header_args(target);
        if !self.only_checks() && args.iter().any(|arg| arg == "-nostdlibinc") {
            args.extend(shiba_link::compiler_header_dirs(target));
        }
        args
    }

    /// Why clang could not read a header; and for another system, what names its headers.
    fn unread_header(&self, why: String) -> String {
        let target = &self.options.target;
        if shiba_link::is_host(target) || !why.contains("file not found") {
            return why;
        }
        let var = shiba_link::target_cc_env(target);
        format!(
            "{why}; this system's headers are not those of `{target}`: add `--sysroot=<dir>` or \
             `-isystem <dir>` to the C compiler in `{var}`, as in `{var}=\"clang --sysroot=<dir>\"`"
        )
    }

    /// The header an `import c` names, resolved against the package root and
    /// then the importing file's directory; a name that resolves to neither is
    /// left to clang's own include search.
    pub(super) fn header_path(&self, pkg: &PackageSource, item: &Loaded, path: &str) -> PathBuf {
        let named = PathBuf::from(path);
        if named.is_absolute() || named.exists() {
            return named;
        }
        // A `[dependencies.c]` entry says where its header is, and clang cannot
        // search for the file it is given on the command line.
        for dep in &self.options.c_deps {
            let named_file = named.file_name();
            let same = dep.header == path
                || Path::new(&dep.header).file_name() == named_file
                || named_file.is_some_and(|file| {
                    Path::new(file).file_stem() == Path::new(&dep.header).file_stem()
                });
            if !same {
                continue;
            }
            let direct = self.options.root.join(&dep.header);
            if direct.exists() {
                return direct;
            }
            for dir in &dep.include {
                let candidate = self.options.root.join(dir).join(&dep.header);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
        let from_root = self.options.root.join(&named);
        if from_root.exists() {
            return from_root;
        }
        if let Some(file) = pkg.files.iter().find(|file| file.module == item.module) {
            if let Some(dir) = file.path.parent() {
                let from_file = dir.join(&named);
                if from_file.exists() {
                    return from_file;
                }
            }
        }
        named
    }

    /// Compile the shims an `import cpp` generated, which give each bound
    /// function a C symbol.
    pub(super) fn compile_cpp_shims(
        &mut self,
        header: &Path,
        shims: &str,
        standard: &str,
        includes: &[PathBuf],
        span: Span,
        errors: &mut Vec<Diagnostic>,
    ) {
        let dir = self.options.out_dir.join("cpp");
        let _ = fs::create_dir_all(&dir);
        let mut hasher = rustc_hash::FxHasher::default();
        header.hash(&mut hasher);
        shims.hash(&mut hasher);
        let stem = format!("{:016x}", hasher.finish());
        let source = dir.join(format!("{stem}.cpp"));
        let object = dir.join(format!("{stem}.o"));
        if fs::read_to_string(&source).ok().as_deref() != Some(shims) {
            if let Err(why) = fs::write(&source, shims) {
                errors.push(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!("`{}` could not be written: {why}", source.display()),
                ));
                return;
            }
        }
        let mut args = vec![
            format!("-std={standard}"),
            String::from("-O2"),
            String::from("-c"),
            String::from("-o"),
            object.display().to_string(),
        ];
        if cfg!(windows) {
            // The C runtime the link names (`shiba_link`).
            args.push(String::from("-fms-runtime-lib=dll"));
        }
        for dir in includes {
            args.push(format!("-I{}", dir.display()));
        }
        args.push(source.display().to_string());
        let job = ccache::Job {
            program: &shiba_link::cxx_compiler(),
            args: &args,
            source: &source,
            object: &object,
            deps: &object.with_extension("d"),
            target: &self.options.target.to_string(),
        };
        match ccache::compile(&job) {
            Ok(()) => self.cpp_objects.push(object),
            Err(ccache::Failed::Refused(text)) => {
                errors.push(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`c++` failed on the shims of `{}`: {text}",
                        header.display()
                    ),
                ));
            }
            Err(ccache::Failed::Run(why)) => errors.push(Diagnostic::error(
                codes::E1014,
                span,
                format!("`c++` could not be run ({why}); put it on PATH to `import cpp`"),
            )),
        }
    }

    /// The cache file of one C++ header's bindings, written when it changed.
    pub(super) fn cpp_file(&self, header: &Path, source: &str) -> PathBuf {
        let mut hasher = rustc_hash::FxHasher::default();
        header.hash(&mut hasher);
        source.hash(&mut hasher);
        let dir = self.options.out_dir.join("cpp");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join(format!("{:016x}.shiba", hasher.finish()));
        if fs::read_to_string(&path).ok().as_deref() != Some(source) {
            let _ = fs::write(&path, source);
        }
        path
    }

    /// The cache file of one Python module's bindings, written when it changed.
    pub(super) fn python_file(&self, module: &str, source: &str) -> PathBuf {
        let mut hasher = rustc_hash::FxHasher::default();
        module.hash(&mut hasher);
        source.hash(&mut hasher);
        let dir = self.options.out_dir.join("python");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join(format!("{:016x}.shiba", hasher.finish()));
        if fs::read_to_string(&path).ok().as_deref() != Some(source) {
            let _ = fs::write(&path, source);
        }
        path
    }

    /// The bindings of a C header: the ones kept from the last build while
    /// what clang read is unchanged, else generated and kept. And each file it read.
    pub(super) fn c_bindings(
        &self,
        header: &Path,
        includes: &[PathBuf],
        target: &[String],
    ) -> Result<(incremental::Bindings, Vec<PathBuf>), shiba_cimport::Failure> {
        let key = incremental::Bindings::key(header, includes, target);
        let mut hasher = rustc_hash::FxHasher::default();
        header.hash(&mut hasher);
        target.hash(&mut hasher);
        let dir = self.options.out_dir.join("cimport");
        let path = dir.join(format!("{:016x}.json", hasher.finish()));
        if self.incremental() && real_dir(&dir) {
            // A resident hashes an input only when its stamp moved.
            let resident = self.resident.as_ref();
            let hash = |input: &Path| match resident {
                Some(resident) => resident.hash_of(input).map(incremental::Key),
                None => fs::read(input)
                    .ok()
                    .map(|bytes| incremental::content_key(&bytes)),
            };
            if let Some(kept) = incremental::Bindings::load(&path, key, &hash) {
                let read = kept.inputs.iter().map(|(input, _)| input.clone());
                let read = read.collect();
                return Ok((kept, read));
            }
        }
        // What is saved from here on is newer than `started`.
        let started = SystemTime::now();
        resident::pass_tick(started);
        let made = shiba_cimport::generate(header, includes, shiba_cimport::Lang::C, target)?;
        let skipped: Vec<String> = made.skipped.into_iter().map(|skip| skip.name).collect();
        let _ = fs::create_dir_all(&dir);
        if self.incremental() && real_dir(&dir) {
            incremental::Bindings::store(
                &path,
                key,
                &made.inputs,
                started,
                &made.source,
                skipped.clone(),
            );
        }
        let bindings = incremental::Bindings {
            key,
            inputs: Vec::new(),
            source: made.source,
            skipped,
        };
        Ok((bindings, made.inputs))
    }

    /// The cache file of one header's bindings, written when it changed.
    pub(super) fn cimport_file(&self, header: &Path, source: &str) -> PathBuf {
        let mut hasher = rustc_hash::FxHasher::default();
        header.hash(&mut hasher);
        source.hash(&mut hasher);
        let dir = self.options.out_dir.join("cimport");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join(format!("{:016x}.shiba", hasher.finish()));
        if fs::read_to_string(&path).ok().as_deref() != Some(source) {
            let _ = fs::write(&path, source);
        }
        // One file per header: a cache entry for the same header and an older
        // content is stale, and leaving it behind makes the directory grow
        // with every edit to the header.
        let first = source.lines().next().unwrap_or_default().to_string();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let old = entry.path();
                if old == path || old.extension().is_none_or(|ext| ext != "shiba") {
                    continue;
                }
                let same = fs::read_to_string(&old)
                    .ok()
                    .and_then(|text| text.lines().next().map(str::to_string))
                    .is_some_and(|line| line == first);
                if same {
                    let _ = fs::remove_file(&old);
                }
            }
        }
        path
    }
}
