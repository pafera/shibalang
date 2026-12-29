//! Repeating the last result when no input has changed.

use super::{
    c_object_path, depfile_inputs, fs, incremental, mark, package_has_test_code, parallel_map,
    resident, timing_on, Aborted, Artifacts, DiagFormat, Diagnostic, Emit, FileId, FxHashMap,
    FxHashSet, PackageSource, Path, PathBuf, Resident, Session,
};

impl Session {
    /// This build's stamped and read files, into the resident's stats.
    pub(super) fn count_reads(&mut self) {
        let Some(resident) = &mut self.resident else {
            return;
        };
        let (stamped, read) = resident.reads.take();
        resident.stats.files_stamped = stamped;
        resident.stats.files_read = read;
        if timing_on() {
            eprintln!("files: {stamped} stamped, {read} read");
        }
    }

    /// A build whose tree stamp, emit mode and output all match the
    /// manifest returns the cached artifacts without reading a source file.
    ///
    /// Never for a resident session (it has its own file probes), a build that
    /// emitted a diagnostic, or a file compiled from in-memory text.
    pub(super) fn fast_path(&mut self, pkg: &PackageSource) -> Option<Artifacts> {
        if self.resident.is_some()
            || !self.incremental()
            || self.check_std
            || self.digests.is_some()
        {
            return None;
        }
        if pkg.files.iter().any(|item| item.text.is_some()) {
            return None;
        }
        let manifest = self.manifest.as_ref()?;
        if !manifest.quiet {
            return None;
        }
        let mut files: Vec<&Path> = pkg.files.iter().map(|item| item.path.as_path()).collect();
        // The last build's tree stamp covered the files its includes read.
        files.extend(manifest.included.iter().map(PathBuf::as_path));
        let started = self.build_started;
        let tree = incremental::tree_stamp(&self.options, self.options.emit, &files, started);
        if tree.is_none() || manifest.tree != tree {
            return None;
        }
        let artifacts = match self.options.emit {
            Emit::Check => Artifacts::default(),
            Emit::Exe | Emit::Cdylib | Emit::Staticlib => {
                let (path, recorded) = manifest.output.as_ref()?;
                if incremental::output_file_stamp(path)? != *recorded {
                    return None;
                }
                Artifacts {
                    output: Some(path.clone()),
                    ..Artifacts::default()
                }
            }
            Emit::Object => incremental::objects_unchanged(&manifest.objects)?,
            _ => return None,
        };
        if timing_on() {
            eprintln!("fast-path");
        }
        self.stats.fast_path = true;
        Some(artifacts)
    }

    /// Whether a build of `pkg` may leave or use a replay record:
    /// never in-memory text, as for the fast path. A resident session
    /// replays too, since it starts each build with an empty source map and
    /// sink, so a replayed report names its files as a fresh build's does.
    pub(super) fn replays(&self, pkg: &PackageSource) -> bool {
        // A test build's generated entry is in memory; the record
        // holds its hash, as for a file.
        self.options.replay
            && self.incremental()
            && !self.check_std
            && self.digests.is_none()
            && (!self.reach_roots.is_empty() || pkg.files.iter().all(|item| item.text.is_none()))
    }

    /// The in-memory texts of `pkg`, by path.
    pub(super) fn overlays(pkg: &PackageSource) -> FxHashMap<&Path, &str> {
        (pkg.files.iter())
            .filter_map(|item| Some((item.path.as_path(), item.text.as_deref()?)))
            .collect()
    }

    /// The compiler, the package's file list and every option but how the
    /// report is rendered, which a replay does afresh.
    pub(super) fn replay_global(&self, pkg: &PackageSource) -> incremental::Key {
        let global = incremental::GlobalKey {
            options: &self.options,
            llvm: self.uses_llvm(),
            files: pkg.files.iter().map(|item| item.path.as_path()).collect(),
        }
        .key();
        let mut options = self.options.clone();
        options.json = false;
        options.diag_format = DiagFormat::Human;
        let headers = shiba_link::header_args(&options.target);
        // Another compiler may have other headers, and links otherwise.
        let cc = std::env::var_os(shiba_link::target_cc_env(&options.target));
        incremental::replay_key(global, &format!("{options:?}{headers:?}{cc:?}"))
    }

    /// A build that reads the bytes the last one read reports what it
    /// reported and does nothing else. Contents are compared, not mtimes, so
    /// this holds with warnings and with C dependencies, where the tree stamp
    /// records nothing.
    pub(super) fn replay_path(&mut self, pkg: &PackageSource) -> Option<Artifacts> {
        if !self.replays(pkg) || !self.sources.files().is_empty() || !self.sink.is_empty() {
            return None;
        }
        let emit = format!("{:?}", self.options.emit);
        let dir = incremental::Manifest::dir(&self.options.out_dir);
        let replay = incremental::Replay::load(&dir, &emit)?;
        mark("replay: loaded");
        if self.resident.is_none()
            && replay.stamps.len() == replay.files.len() + replay.inputs.len()
        {
            let stamps = &replay.stamps[replay.files.len()..];
            let held = (replay.inputs.iter().zip(stamps))
                .filter_map(|((path, key), stamp)| Some((path.clone(), (Some((*stamp)?), *key))));
            self.hashes
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(held);
        }
        if replay.global != self.replay_global(pkg) || replay.emit != emit {
            return None;
        }
        // Every `build.shiba` this build would run must be in the
        // record, given the same target and profile, and each must name the
        // files it reads. Its text and the files it named are in `inputs`,
        // checked with the rest below.
        let specs = self.build_script_specs();
        let listed: std::collections::BTreeSet<&Path> = replay
            .inputs
            .iter()
            .map(|(path, _)| path.as_path())
            .collect();
        if replay.scripts.len() != specs.len()
            || replay.scripts.iter().zip(&specs).any(|(held, want)| {
                held.named.is_empty()
                    || held
                        .named
                        .iter()
                        .any(|path| !listed.contains(path.as_path()))
                    || (&held.script, &held.target, &held.profile) != (&want.0, &want.1, &want.2)
            })
        {
            return None;
        }
        // A file's length is a necessary condition for its content, so a
        // build whose files' lengths differ rejects the record without
        // reading or hashing anything.
        if replay.sizes.len() != replay.files.len() {
            return None;
        }
        // A build that asks what its tests reach replays only a record that
        // answers it.
        let reach = if self.reach_roots.is_empty() {
            None
        } else {
            match &replay.reach {
                Some((roots, keys)) if *roots == self.reach_roots => Some(keys.clone()),
                _ => return None,
            }
        };
        let overlays = Self::overlays(pkg);
        let read: Vec<&(PathBuf, incremental::Key)> =
            replay.files.iter().chain(&replay.inputs).collect();
        // A file whose recorded stamp still holds is not read. Its key
        // stands. A file with an overlay, or one whose record has no stamp (an
        // older record, or a file written within `RACY` of its build), is read
        // and hashed as before.
        let recorded: &[Option<resident::Stamp>] = if replay.stamps.len() == read.len() {
            &replay.stamps
        } else {
            &[]
        };
        let now: Vec<Option<resident::Stamp>> = parallel_map(self.threads, &read, |(path, _)| {
            if overlays.contains_key(path.as_path()) {
                return None;
            }
            resident::Stamp::of(path)
        });
        mark("replay: stamps");
        // A file's length is a necessary condition for its content, and
        // the stamp already carries it: a file is `stat`ed once, not twice.
        for (at, (path, _)) in replay.files.iter().enumerate() {
            let now = match overlays.get(path.as_path()) {
                Some(text) => Some(text.len() as u64),
                None => now[at].map(resident::Stamp::len),
            };
            if now.as_ref() != Some(&replay.sizes[at]) {
                return None;
            }
        }
        mark("replay: sizes");
        let artifacts = match self.options.emit {
            Emit::Check => Artifacts::default(),
            Emit::Exe | Emit::Cdylib | Emit::Staticlib => {
                let (path, recorded) = replay.output.as_ref()?;
                if incremental::output_file_stamp(path)? != *recorded {
                    return None;
                }
                Artifacts {
                    output: Some(path.clone()),
                    ..Artifacts::default()
                }
            }
            Emit::Object => incremental::objects_unchanged(&replay.objects)?,
            _ => return None,
        };
        let trusted: Vec<bool> = (0..read.len())
            .map(|at| {
                let then = recorded.get(at).copied().flatten();
                then.is_some() && then == now[at]
            })
            .collect();
        // Only the files no stamp vouches for are read and hashed; a trusted
        // one keeps its recorded key, and its text is read later only when a
        // replayed diagnostic names it.
        let untrusted: Vec<usize> = (0..read.len()).filter(|&at| !trusted[at]).collect();
        let hashed = parallel_map(self.threads, &untrusted, |&at| {
            let path = &read[at].0;
            let bytes = match overlays.get(path.as_path()) {
                Some(text) => text.as_bytes().to_vec(),
                None => fs::read(path).ok()?,
            };
            let key = incremental::content_key(&bytes);
            Some((bytes, key))
        });
        mark("replay: hashed");
        if let Some(resident) = &self.resident {
            let disk = (untrusted.iter())
                .filter(|&&at| !overlays.contains_key(read[at].0.as_path()))
                .count();
            resident.reads.stamped(read.len() - untrusted.len());
            resident.reads.read(disk);
        }
        let mut files_read = 0usize;
        let mut rendered = 0usize;
        let mut bytes: Vec<Option<(Vec<u8>, incremental::Key)>> = vec![None; read.len()];
        for (&at, hashed) in untrusted.iter().zip(hashed) {
            if at < replay.files.len() {
                files_read += 1;
            }
            bytes[at] = hashed;
        }
        let same = read
            .iter()
            .zip(&bytes)
            .zip(&trusted)
            .all(|(((_, key), bytes), &trust)| match bytes {
                Some((_, now)) => now == key,
                None => trust,
            });
        // A file that is not read has no text, so it is added to the source map
        // only when something needs it: the diagnostics' spans are restored
        // from the record, and a human render reads the line from the file.
        let mut texts = Vec::with_capacity(replay.files.len());
        for (bytes, &trust) in bytes.into_iter().zip(&trusted).take(replay.files.len()) {
            texts.push(match bytes {
                Some((bytes, key)) => Some((String::from_utf8(bytes).ok()?, key)),
                None if trust => None,
                None => return None,
            });
        }
        if !same {
            // What was read is what `load` is about to ask for, and its
            // hash what `record_replay` is.
            for ((path, _), text) in replay.files.iter().zip(texts) {
                if overlays.contains_key(path.as_path()) {
                    continue;
                }
                if let Some((text, key)) = text {
                    self.read_ahead.insert(path.clone(), text);
                    self.read_keys.insert(path.clone(), key);
                }
            }
            // The stamp each was read under, for a resident's `load`.
            for (at, (path, _)) in replay.files.iter().enumerate() {
                if self.read_ahead.contains_key(path) {
                    self.read_stamps.insert(path.clone(), now[at]);
                }
            }
            return None;
        }
        // Read only now, once the record is known to be the one this
        // build replays. A changed file rejects the record above, and its
        // diagnostics are 88-91% of what the record holds. The nonce is the
        // record's own, so a build that stored since `load` cannot have its
        // diagnostics replayed as this record's.
        let diagnostics: Vec<Diagnostic> =
            incremental::Replay::load_diagnostics(&dir, &emit, replay.diagnostics_key?)?
                .iter()
                .map(incremental::StoredDiagnostic::restore)
                .collect::<Option<_>>()?;
        // The same files in the same order, so each span names its file again.
        // A trusted file was not read to verify the record; its text is read
        // only when a replayed diagnostic names it, which is what a render
        // needs to print the line. Everything else gets an empty text:
        // no span can reach it, because no diagnostic names it.
        let mut named: FxHashSet<FileId> = FxHashSet::default();
        for diag in &diagnostics {
            named.extend(diag.spans.iter().map(|(span, _)| span.file));
            named.extend(diag.fixes.iter().map(|fix| fix.span.file));
        }
        // The id each file is about to get, from the map's own length rather
        // than from the loop's index: a file added earlier would otherwise
        // name the wrong one.
        let base = self.sources.files().len() as u32;
        let mut render: Vec<Option<String>> = texts
            .iter()
            .map(|text| text.as_ref().map(|(text, _)| text.clone()))
            .collect();
        // On the threads: a big package's warnings name hundreds of files, and
        // reading them one at a time was slower than the hashing this removes.
        let wanted: Vec<usize> = (0..render.len())
            .filter(|&at| render[at].is_none() && named.contains(&FileId(base + at as u32)))
            .collect();
        rendered += wanted.len();
        // A resident's text a stamp vouches for is not read to render.
        let resident = self.resident.as_ref();
        let texts_read = parallel_map(self.threads, &wanted, |&at| {
            let path = &replay.files[at].0;
            if let Some(resident) = resident {
                if let Some(text) = resident.held_text(path) {
                    resident.reads.stamped(1);
                    return Some(text.to_string());
                }
                resident.reads.read(1);
            }
            fs::read_to_string(path).ok()
        });
        for (&at, text) in wanted.iter().zip(texts_read) {
            render[at] = Some(text?);
        }
        for ((path, _), text) in replay.files.iter().zip(render) {
            self.sources
                .add_file(path.clone(), text.unwrap_or_default());
        }
        for diag in diagnostics {
            // This replay reports what the last check already printed,
            // so a second check may hide it behind a count. Unless that
            // check withheld it, in which case this is its first showing.
            if diag.severity == shiba_diag::Severity::Warning && replay.shown {
                let at = (diag.primary_span(), diag.message.clone());
                self.replayed_own.insert(at);
            }
            self.sink.emit(diag);
        }
        // This build showed warnings the record said were withheld, so the
        // next one may fold them. The record is otherwise left as it was —
        // rewriting it would re-touch every file the scanner reads.
        if !replay.shown && self.options.warnings_shown {
            let _ = replay.set_shown(&dir, true);
        }
        if timing_on() {
            // Two counts, because they mean different things: `files_read` were
            // re-read to *verify* the record (the number the stamps removed),
            // and `rendered` were read for a diagnostic's line and column,
            // which is what a render needs and no stamp can answer. The
            // inputs are not counted: `shiba.lock` is written by this very
            // build, so its stamp is never settled and it is always read.
            let render = if rendered > 0 {
                format!(", {rendered} read to render")
            } else {
                String::new()
            };
            eprintln!(
                "replay: {files_read} of {} files read{render}",
                replay.files.len()
            );
        }
        self.reach = reach;
        self.stats.replayed = true;
        self.stats.test_code = replay.test_code;
        Some(artifacts)
    }

    /// The content key of each of `paths`, `None` for one that cannot be read. A
    /// file is read once in a build, or not at all when the last record vouches
    /// for it, so the build asks at its end whether one changed since it began.
    pub(super) fn content_keys(&self, paths: &[PathBuf]) -> Vec<Option<incremental::Key>> {
        let (hashes, resident) = (&self.hashes, self.resident.as_ref());
        let held = || {
            hashes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        parallel_map(self.threads, paths, |path| {
            let known = held().get(path).copied();
            if let Some((stamp, key)) = known {
                if stamp.is_none() || stamp == resident::Stamp::of(path) {
                    return Some(key);
                }
            }
            let key = match resident {
                Some(resident) => incremental::Key(resident.hash_of(path)?),
                None => incremental::content_key(&fs::read(path).ok()?),
            };
            held().insert(path.clone(), (None, key));
            Some(key)
        })
    }

    /// The files clang and the C compiler read for this build, and the sources,
    /// static libraries and build scripts' libraries it links.
    fn c_reads(&self) -> Vec<PathBuf> {
        let options = &self.options;
        let mut read = self.import_headers.clone();
        if !self.links() {
            return read;
        }
        // What a script wrote, `script_files` has.
        let named = self.script_libs.iter();
        read.extend(named.filter(|path| !self.made_by_script(path)).cloned());
        for dep in &options.c_deps {
            read.extend(dep.static_libs.iter().map(|path| options.root.join(path)));
            for source in &dep.sources {
                read.push(options.root.join(source));
                let object = c_object_path(&options.out_dir.join(".c"), &dep.name, source);
                if let Ok(text) = fs::read_to_string(object.with_extension("d")) {
                    read.extend(depfile_inputs(&text));
                }
            }
        }
        read
    }

    /// What a build may read that is no shiba source or include: [`Self::c_reads`],
    /// the manifest, the lockfile, and each C dependency's header, sources, static
    /// libraries and the files beside its headers.
    pub(super) fn c_inputs(&self) -> Vec<PathBuf> {
        let options = &self.options;
        let mut read = self.c_reads();
        for name in ["shiba.toml", "shiba.lock"] {
            read.push(options.root.join(name));
        }
        for dep in &options.c_deps {
            read.push(options.root.join(&dep.header));
            read.extend(dep.sources.iter().map(|path| options.root.join(path)));
            read.extend(dep.static_libs.iter().map(|path| options.root.join(path)));
            // The headers beside the one imported, which it may include.
            for dir in &dep.include {
                let Ok(entries) = fs::read_dir(options.root.join(dir)) else {
                    continue;
                };
                read.extend(entries.flatten().map(|entry| entry.path()));
            }
        }
        read
    }

    /// Leave the record `replay_path` reads, after a build with no error
    /// whose every input can be listed; otherwise leave none.
    pub(super) fn record_replay(
        &mut self,
        pkg: &PackageSource,
        result: &Result<Artifacts, Aborted>,
    ) {
        if self.is_part() || !self.replays(pkg) || self.stats.fast_path || self.stats.replayed {
            return;
        }
        let emit = format!("{:?}", self.options.emit);
        let dir = incremental::Manifest::dir(&self.options.out_dir);
        let options = &self.options;
        // A `build.shiba` is a listed input only when it names the
        // files it reads and each of them is there now; a script naming
        // nothing, or naming a file that is absent, could read anything (a
        // later-created file would otherwise leave the record standing).
        let unnamed = self.unnamed_script();
        let unlisted = self.foreign_import
            || self.python
            || !options.go_deps.is_empty()
            || !options.zig_deps.is_empty()
            || !options.rust_deps.is_empty()
            || unnamed
            || self.elsewhere
            || self.unsettled;
        let artifacts = match result {
            Ok(artifacts) if !self.has_errors() && !unlisted => artifacts,
            _ => {
                incremental::Replay::forget(&dir, &emit);
                return;
            }
        };
        // Each script's own text and every file it named are inputs
        // like a header or a manifest: the replay hashes and compares them.
        let mut certain: FxHashSet<PathBuf> = self.included.iter().cloned().collect();
        for script in &self.scripts_run {
            certain.insert(script.script.clone());
            certain.extend(script.named.iter().cloned());
        }
        certain.extend(self.c_reads());
        let mut read = self.c_inputs();
        read.extend(certain.iter().cloned());
        read.sort();
        read.dedup();
        // Every input is hashed with `content_key`, never with the
        // resolver's SHA-256. The replay check recomputes these with
        // `content_key`, so a record holding the resolver's hash was rejected
        // on every build that read an `include_str`/`include_bytes`.
        let inputs: Vec<Option<(PathBuf, incremental::Key)>> = (read.iter())
            .zip(self.content_keys(&read))
            .map(|(path, key)| Some((path.clone(), key?)))
            .collect();
        // One that this build read and is gone now went since. The others need not
        // be there: a manifest, a lockfile, a header found elsewhere.
        let gone = (read.iter().zip(&inputs))
            .any(|(path, found)| found.is_none() && certain.contains(path));
        let inputs: Vec<(PathBuf, incremental::Key)> = inputs.into_iter().flatten().collect();
        // They were hashed just now, after the build read them: one that changed
        // since the build began may hold what it did not see.
        let start = self.build_started;
        if gone || (inputs.iter()).any(|(path, _)| resident::changed_since(path, start)) {
            incremental::Replay::forget(&dir, &emit);
            return;
        }
        // A text `load` took from the replay check keeps the hash made there,
        // and one the resident already read keeps the hash its probe made:
        // only a file neither has read is hashed here.
        let keys = &self.read_keys;
        let resident = self.resident.as_ref();
        let overlays = Self::overlays(pkg);
        let source_files = self.sources.files();
        let mut files: Vec<(PathBuf, Option<incremental::Key>)> = source_files
            .iter()
            .map(|file| {
                // An in-memory text is hashed as it is, never by its path.
                let disk = !overlays.contains_key(file.path.as_path());
                let key = (keys.get(&file.path).copied().filter(|_| disk)).or_else(|| {
                    resident
                        .filter(|_| disk)
                        .and_then(|resident| resident.content_key(&file.path))
                });
                (file.path.clone(), key)
            })
            .collect();
        let missing: Vec<usize> = (0..files.len())
            .filter(|&at| files[at].1.is_none())
            .collect();
        let hashed = parallel_map(self.threads, &missing, |&at| {
            incremental::content_key(source_files[at].text.as_bytes())
        });
        for (&at, key) in missing.iter().zip(hashed) {
            files[at].1 = Some(key);
        }
        let files: Vec<(PathBuf, incremental::Key)> = files
            .into_iter()
            .filter_map(|(path, key)| Some((path, key?)))
            .collect();
        let sizes: Vec<u64> = self
            .sources
            .files()
            .iter()
            .map(|file| file.text.len() as u64)
            .collect();
        let output = artifacts
            .output
            .as_ref()
            .and_then(|path| incremental::output_file_stamp(path).map(|key| (path.clone(), key)));
        // The stamp each file had when this build began, so a replay
        // can trust it instead of reading the file again. The record's order
        // is `files` then `inputs`, and a file the caller gave text for (an
        // overlay) is never trusted: its text is not on disk.
        let stamps: Vec<Option<resident::Stamp>> = {
            let start = self.build_started;
            files
                .iter()
                .chain(inputs.iter())
                .map(|(path, _)| {
                    if overlays.contains_key(path.as_path()) {
                        return None;
                    }
                    resident::Stamp::of(path).and_then(|stamp| stamp.settled(start))
                })
                .collect()
        };
        let replay = incremental::Replay {
            format: incremental::CACHE_FORMAT,
            global: self.replay_global(pkg),
            emit,
            // A record only says the reader saw its warnings when this
            // build showed them; `--errors-only` does not.
            shown: self.options.warnings_shown,
            files,
            sizes,
            inputs,
            stamps,
            // What each script was given and printed, so a replay can
            // tell the same script-and-target from another.
            scripts: self.scripts_run.clone(),
            // Whether the root package holds test code. A `--no-tests`
            // check reports it, and a replay has no text to look at.
            test_code: Some(package_has_test_code(
                self.sources.files(),
                &self.options.root,
            )),
            output,
            objects: match self.options.emit {
                Emit::Object => incremental::object_stamps(artifacts),
                _ => Vec::new(),
            },
            reach: (!self.reach_roots.is_empty())
                .then(|| Some((self.reach_roots.clone(), self.reach.clone()?)))
                .flatten(),
            diagnostics: self
                .diagnostics()
                .iter()
                .map(incremental::StoredDiagnostic::of)
                .collect(),
            diagnostics_key: Some(incremental::fresh_nonce()),
        };
        // A record that cannot be written only costs the next build its replay.
        self.tail(move |_| {
            let _ = replay.store(&dir);
        });
    }

    /// Run `job` now, or leave it to the resident's `flush_tail`.
    pub(super) fn tail(&mut self, job: impl FnOnce(Option<&mut Resident>) + Send + 'static) {
        match &mut self.resident {
            Some(resident) if resident.defer_tail => resident
                .tail
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Box::new(move |r| job(Some(r)))),
            resident => job(resident.as_mut()),
        }
    }
}
