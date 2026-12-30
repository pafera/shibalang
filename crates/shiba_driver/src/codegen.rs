//! Choosing codegen units and emitting objects.

use super::{
    codegen_package, fs, graph, incremental, internal, parallel_map, partial, store, unit_mismatch,
    Aborted, Architecture, AtomicUsize, Body, CodegenOptions, DefId, ErrorSink, FileId, FxHashMap,
    Gate, GlobalCtxt, Objects, Ordering, Package, Path, PathBuf, Session, SourceMap, Timing,
    LINES_UNIT,
};

use rustc_hash::FxHashSet;
use shiba_typeck::{Read, Reader};

use incremental::Held;
use partial::Src;

impl Session {
    /// Each instance's key (its symbol and the body and item keys it
    /// is built from) and what every instance depends on besides (the
    /// interface and the statics), so the LLVM backend emits only what an
    /// edit changed. Whether a vtable's closure keeps its environment is the
    /// backend's to key.
    pub(super) fn instance_keys(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        name: &str,
    ) -> Option<(Vec<[u8; 32]>, [u8; 32], shiba_mono::Unwinds)> {
        let keys = self.keys.as_ref()?;
        let (symbols, plain): (Vec<String>, Vec<[u8; 32]>) = instances
            .iter()
            .map(|instance| {
                let desc = partial::describe(ctxt, package, &self.kept_closures, name, instance);
                let held = partial::source_keys(keys, package, &desc.sources);
                let key = partial::instance_key(&desc.symbol, &held);
                (desc.symbol, key)
            })
            .unzip();
        // Each key holds what its code read of the unwind analysis.
        let unwinds = {
            let _timing = Timing::start("unwind analysis");
            shiba_mono::may_unwind(
                ctxt,
                name,
                instances,
                &symbols,
                self.overflow_checks(),
                None,
            )
        };
        let each = symbols
            .iter()
            .zip(plain)
            .map(|(symbol, key)| partial::unwind_key(key, unwinds.digest(symbol)))
            .collect();
        let statics = self.statics(ctxt, instances);
        let held = partial::static_items(ctxt, package, keys, name, statics);
        Some((each, partial::llvm_world(keys.interface, &held), unwinds))
    }

    /// What a panic may unwind out of, among `instances` and the glue
    /// they reach; a callee not among them is looked up in `known`.
    pub(super) fn unwinds_of(
        &self,
        ctxt: &GlobalCtxt<'_>,
        instances: &[shiba_mono::Instance],
        name: &str,
        known: Option<&shiba_mono::Unwinds>,
    ) -> shiba_mono::Unwinds {
        let _timing = Timing::start("unwind analysis");
        let symbols: Vec<String> = instances
            .iter()
            .map(|instance| instance.symbol(ctxt, name))
            .collect();
        shiba_mono::may_unwind(
            ctxt,
            name,
            instances,
            &symbols,
            self.overflow_checks(),
            known,
        )
    }

    /// A sparse LLVM build's unwind verdicts: the last build's, with
    /// the edit's instances analysed again. `None` (the edit needs every
    /// instance) when there is no last build, an instance's verdict changed
    /// (its callers, which a sparse build does not emit, would keep their
    /// `call`s or `invoke`s of the old verdict), or its digest is not the
    /// one its key holds.
    pub(super) fn sparse_unwinds(
        &self,
        ctxt: &GlobalCtxt<'_>,
        instances: &[shiba_mono::Instance],
        name: &str,
        sparse: &partial::Sparse,
    ) -> Option<shiba_mono::Unwinds> {
        let dir = incremental::Manifest::dir(&self.options.out_dir).join("llvm");
        let mut known = partial::stored_unwinds(&dir)?;
        if !sparse.items.iter().all(|(symbol, _)| known.knows(symbol)) {
            return None;
        }
        let fresh = self.unwinds_of(ctxt, instances, name, Some(&known));
        for instance in instances {
            let symbol = instance.symbol(ctxt, name);
            if !known.knows(&symbol)
                || known.may(&symbol) != fresh.may(&symbol)
                || sparse
                    .digests
                    .get(&symbol)
                    .copied()
                    .unwrap_or_else(|| known.digest(&symbol))
                    != fresh.digest(&symbol)
            {
                return None;
            }
        }
        known.merge(fresh);
        Some(known)
    }

    /// Each reached user body's owner whose `BodyKey` has a `base`, with its
    /// start line and the symbol its line base is named by.
    pub(super) fn line_bases_of(
        &self,
        package: &Package,
        name: &str,
    ) -> Vec<(FileId, shiba_span::LineBase)> {
        let Some(keys) = &self.keys else {
            return Vec::new();
        };
        // Only what mono reached: an edit to an unreached body keeps the unit.
        let reached = self.next.as_ref().map(|next| &next.reachable);
        let mut owners: Vec<(DefId, incremental::Key)> = keys
            .bodies
            .iter()
            .filter(|(_, key)| reached.is_none_or(|reached| reached.contains(&key.check)))
            .filter_map(|(&def, key)| Some((incremental::owner(package, def), key.base?)))
            .collect();
        owners.sort_by_key(|(owner, _)| owner.index);
        owners.dedup_by_key(|(owner, _)| *owner);
        owners
            .into_iter()
            .map(|(owner, key)| {
                let span = package.def(owner).span;
                // Named by the path the panic prints, so the symbol does
                // not depend on where the package sits.
                let path = self.sources.portable(span.file);
                let hex = String::from(incremental::named(key, &path));
                let base = shiba_span::LineBase {
                    lo: span.lo,
                    hi: span.hi,
                    line: self.sources.lookup(span).line,
                    symbol: format!("_S{name}::{{line}}{}", &hex[..32]),
                };
                (span.file, base)
            })
            .collect()
    }

    /// The sources codegen reads panic locations from, with the line bases.
    pub(super) fn codegen_sources(&self) -> SourceMap {
        let mut sources = self.sources.clone();
        if !self.line_bases.is_empty() {
            sources.set_line_bases(self.line_bases.clone());
        }
        sources
    }

    /// [`Session::panic_unit`]'s symbols and values.
    pub(super) fn panic_flags(&self) -> Vec<(String, u32)> {
        let wasm = self.options.target.architecture == Architecture::Wasm32;
        let flags = [self.unwinds(), self.uses_llvm() && !wasm];
        // A static library's units refer to both, and may be linked without the runtime.
        let all = self.options.static_library();
        let aborts = (self.options.profile_spec.as_ref())
            .is_some_and(|spec| spec.panic.as_deref() == Some("abort"));
        (shiba_mono::PANIC_FLAGS.into_iter().zip(flags))
            .filter(|(_, set)| all || *set)
            .chain((aborts && !all).then_some(("shiba_rt_panic_aborts", true)))
            .map(|(name, set)| (name.to_string(), u32::from(set)))
            .collect()
    }

    /// The object telling the runtime how a panic unwinds: it defines
    /// `shiba_rt_panic_unwinds` under `panic = "unwind"` (the main thread
    /// drops before the program ends), `shiba_rt_panic_aborts` if the profile
    /// asks for `panic = "abort"`, and `shiba_rt_dwarf_frames` when LLVM emitted
    /// native code (frames drop through landing pads); the runtime's weak
    /// defaults are 0. A static library's defines both. `None` when there is
    /// nothing to define. Rewritten only on a change, so a link stamp stays
    /// valid.
    pub(super) fn panic_unit(
        &mut self,
        options: &CodegenOptions,
    ) -> Result<Option<PathBuf>, Aborted> {
        let flags = self.panic_flags();
        if flags.is_empty() {
            return Ok(None);
        }
        let bytes = if self.uses_llvm() {
            let llvm = self.llvm_options(&options.package, options.is_program, false);
            shiba_codegen_llvm::line_object(&llvm, &flags)
                .unwrap_or_else(|| Err("the panic unit needs the `llvm` feature".to_string()))
        } else {
            shiba_codegen::line_object(options, &flags)
        }
        .map_err(Aborted::Internal)?;
        let path = self
            .options
            .out_dir
            .join(format!("{}.panic.o", options.package));
        if fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
            fs::write(&path, &bytes).map_err(internal)?;
        }
        Ok(Some(path))
    }

    /// The locations unit defining every line base, kept under `cgu/`
    /// by its key like a codegen unit; `None` with no line base.
    pub(super) fn line_unit(
        &mut self,
        options: &CodegenOptions,
        cache: &Path,
    ) -> Result<Option<PathBuf>, Aborted> {
        let Some(keys) = &self.keys else {
            return Ok(None);
        };
        if self.line_bases.is_empty() {
            return Ok(None);
        }
        let mut bases: Vec<(String, u32)> = self
            .line_bases
            .iter()
            .map(|(_, base)| (base.symbol.clone(), base.line))
            .collect();
        bases.sort();
        let key = incremental::lines_key(keys.global, &bases);
        let file = format!("{}.o", String::from(key));
        let mut path = cache.join("cgu").join(&file);
        // As a unit: the last manifest names it and the file is there.
        let named = self
            .manifest
            .as_ref()
            .and_then(|old| old.cgus.get(LINES_UNIT))
            == Some(&(key, file.clone()));
        if named && fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            self.stats.cgus_reused += 1;
        } else {
            let shared = store::dir(self.options.shared_store)
                .zip(keys.shared)
                .map(|(dir, global)| (dir, incremental::lines_key(global, &bases)));
            let taken = shared
                .as_ref()
                .and_then(|(dir, key)| store::fetch(dir, *key));
            let fetched = taken.is_some();
            let bytes = if let Some(bytes) = taken {
                self.stats.cgus_shared += 1;
                Ok(bytes)
            } else if self.uses_llvm() {
                let llvm = self.llvm_options(&options.package, options.is_program, false);
                shiba_codegen_llvm::line_object(&llvm, &bases).unwrap_or_else(|| {
                    Err("the locations unit needs the `llvm` feature".to_string())
                })
            } else {
                shiba_codegen::line_object(options, &bases)
            }
            .map_err(Aborted::Internal)?;
            if !fetched {
                self.stats.cgus_built += 1;
                if let Some((dir, key)) = &shared {
                    store::publish(dir, *key, &bytes);
                }
            }
            if incremental::Manifest::store_object(cache, &file, &bytes).is_err() {
                // An unusable cache only costs the next build its reuse.
                path = self
                    .options
                    .out_dir
                    .join(format!("{}.lines.o", options.package));
                fs::write(&path, &bytes).map_err(internal)?;
                return Ok(Some(path));
            }
        }
        if let Some(next) = &mut self.next {
            next.cgus.insert(LINES_UNIT.to_string(), (key, file));
        }
        Ok(Some(path))
    }

    /// The whole program in one object, `<out>/<name>.o`.
    /// With `sparse`, `instances` are only what an edit's partitions
    /// need, and `None` says the edit needs every instance.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn whole_codegen(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        options: &CodegenOptions,
        name: &str,
        sparse: Option<&partial::Sparse>,
        given: Option<std::sync::Arc<shiba_mono::Unwinds>>,
    ) -> Result<Option<Objects>, Aborted> {
        let llvm = self.uses_llvm();
        let mut reused = 0;
        // Each object's cache path, a key of its bytes.
        let mut named: Option<Vec<PathBuf>> = None;
        // The whole object's key in the shared store, when every one of
        // its inputs is keyed (no sparse list, no `SHIBA_MONO_VERIFY`). The
        // instance keys run the unwind analysis, so they are made once and the
        // LLVM path below reuses them.
        let dir = (self.keys.as_ref()).and_then(|_| store::dir(self.options.shared_store));
        let keyed = match (&dir, sparse.is_none() && !self.verify_mono) {
            (Some(_), true) => self.instance_keys(ctxt, package, instances, &options.package),
            _ => None,
        };
        let shared = dir
            .as_ref()
            .zip(keyed.as_ref())
            .and_then(|(dir, (each, world, _))| {
                let shared = self.keys.as_ref()?.shared;
                let key = partial::shared_whole(
                    shared,
                    &options.package,
                    options.is_program,
                    *world,
                    each,
                )?;
                Some((dir.clone(), key))
            });
        let taken = shared
            .as_ref()
            .and_then(|(dir, key)| store::fetch(dir, *key))
            .and_then(|blob| partial::decode_whole(&blob));
        let fetched = taken.is_some();
        let (objects, sink) = if let Some(objects) = taken {
            self.stats.cgus_shared += 1;
            (objects, ErrorSink::new())
        } else {
            let _timing = Timing::start(if llvm { "codegen-llvm" } else { "codegen" });
            if llvm {
                // Its kept closures as mono left them, a whole list's included.
                let mut llvm = self.llvm_options(&options.package, options.is_program, true);
                llvm.kept_statics.clone_from(&options.kept_statics);
                (llvm.calling_statics).clone_from(&options.calling_statics);
                if let Some(cache) = &mut llvm.cache {
                    if let Some(sparse) = sparse {
                        let key: FxHashMap<&str, [u8; 32]> = sparse
                            .items
                            .iter()
                            .map(|(symbol, key)| (symbol.as_str(), *key))
                            .collect();
                        let present: Option<Vec<[u8; 32]>> = instances
                            .iter()
                            .map(|instance| {
                                key.get(instance.symbol(ctxt, &options.package).as_str())
                                    .copied()
                            })
                            .collect();
                        let Some(present) = present else {
                            return Ok(None);
                        };
                        cache.instances = Some((present, sparse.world));
                        cache.statics.clone_from(&sparse.statics);
                        cache.sparse = Some(sparse.items.clone());
                    } else {
                        cache.statics = self.statics(ctxt, instances);
                        let keyed = match keyed {
                            Some(keyed) => Some(keyed),
                            None => self.instance_keys(ctxt, package, instances, &options.package),
                        };
                        if let Some((each, world, unwinds)) = keyed {
                            cache.instances = Some((each, world));
                            partial::save_unwinds(&cache.dir, &unwinds);
                            llvm.unwinds = Some(std::sync::Arc::new(unwinds));
                        }
                    }
                }
                if let Some(given) = given {
                    llvm.unwinds = Some(given);
                }
                llvm.gate = self.llvm_gate();
                let reuse = sparse.and_then(|sparse| sparse.reuse.as_ref());
                let (objects, sink) = if let Some(files) = reuse {
                    // No key changed; `SHIBA_MONO_VERIFY` emits whole and compares.
                    if self.verify_mono {
                        return Ok(None);
                    }
                    let mut objects = Vec::new();
                    for path in files {
                        let Ok(bytes) = fs::read(path) else {
                            return Ok(None);
                        };
                        objects.push(shiba_codegen_llvm::ObjectFile {
                            name: options.package.clone(),
                            bytes,
                            reused: true,
                            file: path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned()),
                        });
                    }
                    (objects, ErrorSink::new())
                } else if sparse.is_some() {
                    match shiba_codegen_llvm::codegen_sparse(ctxt, instances, &llvm) {
                        Some(objects) => (objects, ErrorSink::new()),
                        None => return Ok(None),
                    }
                } else {
                    shiba_codegen_llvm::codegen_package(ctxt, instances, &llvm)
                };
                reused = objects.iter().filter(|object| object.reused).count();
                named = llvm.cache.as_ref().and_then(|cache| {
                    objects
                        .iter()
                        .map(|object| Some(cache.dir.join(object.file.as_ref()?)))
                        .collect()
                });
                (
                    objects
                        .into_iter()
                        .map(|object| shiba_codegen::ObjectFile {
                            name: object.name,
                            bytes: object.bytes,
                        })
                        .collect::<Vec<_>>(),
                    sink,
                )
            } else {
                match codegen_package(ctxt, instances, options) {
                    (Some(object), sink) => (vec![object], sink),
                    (None, sink) => (Vec::new(), sink),
                }
            }
        };
        self.extend_anchored(sink, package);
        if self.has_errors() {
            return Err(self.aborted());
        }
        if objects.is_empty() && self.gate().is_some_and(Gate::shut) {
            return Ok(Some((Vec::new(), None)));
        }
        let Some(_) = objects.first() else {
            return Err(Aborted::Internal(format!(
                "code generation produced no object for `{name}`"
            )));
        };
        self.stats.cgus_built = objects.len() - reused;
        self.stats.cgus_reused = reused;
        if let Some((dir, key)) = &shared {
            if fetched {
                self.stats.cgus_built = 0;
            } else {
                store::publish(dir, *key, &partial::encode_whole(&objects));
            }
            store::used(dir);
        }
        fs::create_dir_all(&self.options.out_dir).map_err(internal)?;
        let mut paths = Vec::new();
        {
            let _timing = Timing::start("write");
            for (index, object) in objects.iter().enumerate() {
                // One module can be written as several objects, one per
                // thread; the first keeps the plain name.
                let file = if index == 0 {
                    format!("{name}.o")
                } else {
                    format!("{name}.{index}.o")
                };
                let path = self.options.out_dir.join(file);
                fs::write(&path, &object.bytes).map_err(internal)?;
                paths.push(path);
            }
        }
        Ok(Some((paths, named)))
    }

    /// One object per codegen unit under `cache`, building only the units
    /// the last manifest does not hold (docs/architecture.md, Incremental builds): a unit is the
    /// owner module of each instance, plus [`shiba_codegen::GLUE_UNIT`] for
    /// drop glue, vtables and statics.
    pub(super) fn split_codegen(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        options: &CodegenOptions,
        cache: &Path,
    ) -> Result<Vec<PathBuf>, Aborted> {
        let _timing = Timing::start("codegen");
        let Some(keys) = &self.keys else {
            return Ok(Vec::new());
        };
        let (descs, table) = self.whole_table(ctxt, package, instances, options, cache, keys);
        let split = match shiba_codegen::Units::new(ctxt, instances, options, &table.plans) {
            Ok(split) => split,
            Err(sink) => {
                self.extend_anchored(sink, package);
                return Err(self.aborted());
            }
        };
        // What the next build's mono starts from.
        let graph = self.recorded.take().map(|(ids, uses)| {
            partial::build_graph(
                ctxt,
                package,
                keys,
                options.is_program,
                instances,
                &descs,
                &ids,
                &uses,
                split.main(),
                split.renamed(),
            )
        });
        let paths = self.emit_units(package, &split, &table, cache)?;
        self.verify_code_reads(ctxt, package, &options.package, &descs, graph.as_ref())?;
        self.next_graph = graph;
        self.note_reach(ctxt, package);
        Ok(paths)
    }

    /// `SHIBA_MONO_VERIFY`: what the check of each body, and each constant's value, read must be
    /// in its key. What others take from the text of a constant, a `const fn` or a fn that returns
    /// `impl Trait` is held by its item's key alone.
    pub(super) fn verify_body_reads(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
    ) -> Result<(), Aborted> {
        let Some(keys) = self.keys.as_ref().filter(|_| incremental::tracing()) else {
            return Ok(());
        };
        let mut by: FxHashMap<DefId, FxHashSet<Read>> = FxHashMap::default();
        let reads = taken(package);
        // An error's own search for a like name reads every item, and nothing is kept of the body.
        if self.has_errors() {
            return Ok(());
        }
        for (reader, read) in reads {
            if let Reader::Body(def) = reader {
                by.entry(incremental::owner(package, def))
                    .or_default()
                    .insert(read);
            }
        }
        let mut readers = Vec::new();
        for (def, reads) in by {
            let data = package.def(def);
            if !keys.deps.user(data.span.file) {
                continue;
            }
            let read_by_text = incremental::text_in_item(package, def) || ctxt.returns_opaque(def);
            let held = if read_by_text {
                Held::Item(def)
            } else {
                Held::Body(def)
            };
            let name = format!("the body of `{}`", incremental::site_path(package, def));
            let mut held = vec![held];
            held.extend(keys.searched_items(ctxt, package, def));
            readers.push((name, held, reads));
        }
        self.unkeyed(package, keys, &readers)
    }

    /// The same for what the code of each instance read, and for the instances it uses.
    fn verify_code_reads(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        name: &str,
        descs: &[partial::Desc],
        graph: Option<&graph::Graph>,
    ) -> Result<(), Aborted> {
        let Some(keys) = self.keys.as_ref().filter(|_| incremental::tracing()) else {
            return Ok(());
        };
        let mut by: FxHashMap<String, FxHashSet<Read>> = FxHashMap::default();
        for (reader, read) in taken(package) {
            use shiba_mono::Use;
            let symbol = match reader {
                Reader::Body(_) => continue,
                Reader::Code(symbol) => symbol.to_string(),
                Reader::Instance(def, hash) => Use::Fn(def, hash.to_string()).symbol(ctxt, name),
                Reader::Glue(key) => Use::Glue(key.to_string()).symbol(ctxt, name),
            };
            by.entry(symbol).or_default().insert(read);
        }
        for node in graph.iter().flat_map(|graph| &graph.nodes) {
            let graph = graph.expect("its node");
            for used in node
                .uses
                .iter()
                .filter_map(|&at| graph.nodes[at as usize].def)
            {
                let (pkg, index, _) = &graph.defs[used as usize];
                let read = Read::Def(DefId::new(shiba_hir::PkgId(*pkg), *index));
                by.entry(node.symbol.clone()).or_default().insert(read);
            }
        }
        let mut readers = Vec::new();
        for desc in descs {
            let Some(reads) = by.remove(&desc.symbol) else {
                continue;
            };
            let owner = |def| incremental::owner(package, def);
            let mut held = Vec::new();
            for source in &desc.sources {
                match *source {
                    Src::Body(def) => held.push(Held::Body(def)),
                    Src::Closure(def, _) | Src::ClosureBody(def, _) => {
                        held.push(Held::Body(owner(def)));
                    }
                    Src::Opaque(def) => held.extend([Held::Body(def), Held::Item(def)]),
                    Src::Item(def) if owner(def) != def => held.push(Held::Body(owner(def))),
                    Src::Item(def) => held.push(Held::Item(def)),
                    Src::Types(_) => {}
                }
            }
            readers.push((format!("the code of `{}`", desc.symbol), held, reads));
        }
        self.unkeyed(package, keys, &readers)
    }

    fn unkeyed(
        &self,
        package: &Package,
        keys: &incremental::Keys,
        readers: &[(String, Vec<Held>, FxHashSet<Read>)],
    ) -> Result<(), Aborted> {
        let missing = incremental::unkeyed_reads(package, &self.sources, &keys.deps, readers);
        if missing.is_empty() {
            return Ok(());
        }
        Err(Aborted::Internal(format!(
            "{} reads that no key holds:\n  {}",
            missing.len(),
            missing[..missing.len().min(40)].join("\n  ")
        )))
    }

    /// Every instance's unit item and the units they make.
    pub(super) fn whole_table(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        options: &CodegenOptions,
        cache: &Path,
        keys: &incremental::Keys,
    ) -> (Vec<partial::Desc>, partial::Table) {
        let descs: Vec<partial::Desc> = instances
            .iter()
            .map(|instance| {
                partial::describe(
                    ctxt,
                    package,
                    &self.kept_closures,
                    &options.package,
                    instance,
                )
            })
            .collect();
        let items = descs
            .iter()
            .enumerate()
            .map(|(index, desc)| partial::UnitItem {
                unit: desc.unit.clone(),
                symbol: desc.symbol.clone(),
                keys: partial::source_keys(keys, package, &desc.sources),
                instance: Some(index),
            })
            .collect();
        let statics = partial::static_items(
            ctxt,
            package,
            keys,
            &options.package,
            self.statics(ctxt, instances),
        );
        let table = partial::unit_table(
            keys,
            options.is_program,
            &options.package,
            self.manifest.as_ref().map(|old| &old.cgus),
            cache,
            items,
            statics,
        );
        (descs, table)
    }

    /// Emit the units of `table` the cache lacks, each on a worker of its
    /// own, and record every unit in the next manifest.
    pub(super) fn emit_units(
        &mut self,
        package: &Package,
        split: &shiba_codegen::Units<'_, '_>,
        table: &partial::Table,
        cache: &Path,
    ) -> Result<Vec<PathBuf>, Aborted> {
        let plans = &table.plans;
        let cgus = &table.cgus;
        let built: Vec<usize> = (0..plans.len()).filter(|&unit| plans[unit].build).collect();
        let shared = store::dir(self.options.shared_store);
        let taken = AtomicUsize::new(0);
        let done = parallel_map(self.threads, &built, |&unit| {
            // Another target dir may have built it.
            let key = shared.as_deref().zip(table.shared[unit]);
            if let Some(bytes) = key.and_then(|(dir, key)| store::fetch(dir, key)) {
                let (_, file) = &cgus[&plans[unit].name];
                taken.fetch_add(1, Ordering::Relaxed);
                let stored = incremental::Manifest::store_object(cache, file, &bytes);
                return (Some(stored), None);
            }
            let (object, sink) = split.emit(unit);
            let written = object.map(|object| {
                let (_, file) = &cgus[&object.name];
                if let Some((dir, key)) = key {
                    store::publish(dir, key, &object.bytes);
                }
                incremental::Manifest::store_object(cache, file, &object.bytes)
            });
            (written, Some(sink))
        });
        // The first unit that failed speaks for all, as one object would.
        for (written, sink) in done {
            match written {
                Some(Ok(_)) => {}
                Some(Err(why)) => return Err(internal(why)),
                None => {
                    if let Some(sink) = sink {
                        self.extend_anchored(sink, package);
                    }
                    return Err(self.aborted());
                }
            }
        }
        let taken = taken.into_inner();
        if let Some(dir) = &shared {
            store::used(dir);
        }
        self.stats.cgus_shared = taken;
        self.stats.cgus_built = built.len() - taken;
        self.stats.cgus_reused = plans.len() - built.len();
        let paths = cgus
            .values()
            .map(|(_, file)| cache.join("cgu").join(file))
            .collect();
        if let Some(next) = &mut self.next {
            next.cgus.clone_from(cgus);
        }
        Ok(paths)
    }

    /// `SHIBA_MONO_VERIFY`: the whole collection must plan the units the
    /// partial one planned, and emit the same bytes for each one built.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn verify_partial(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        bodies: &FxHashMap<DefId, Body>,
        options: &CodegenOptions,
        cache: &Path,
        planned: &partial::Table,
        split: &shiba_codegen::Units<'_, '_>,
    ) -> Result<(), Aborted> {
        let stats = self.stats;
        let reachable = self
            .next
            .as_ref()
            .map(|next| (next.reachable.clone(), next.reachable_count));
        let (instances, _) = self.collect_lazily(ctxt, bodies.into(), false);
        self.stats = stats;
        if let (Some(next), Some((keys, count))) = (&mut self.next, reachable) {
            next.reachable = keys;
            next.reachable_count = count;
        }
        let Some(keys) = &self.keys else {
            return Ok(());
        };
        let (descs, whole) = self.whole_table(ctxt, package, &instances, options, cache, keys);
        if whole.cgus == planned.cgus {
            let units = shiba_codegen::Units::new(ctxt, &instances, options, &whole.plans)
                .map_err(|_| Aborted::Internal("partial mono: no target".to_string()))?;
            for (unit, plan) in planned.plans.iter().enumerate() {
                if !plan.build {
                    continue;
                }
                let other = whole.plans.iter().position(|whole| whole.name == plan.name);
                let bytes = |object: (Option<shiba_codegen::ObjectFile>, ErrorSink)| {
                    object.0.map(|object| object.bytes)
                };
                let partial = bytes(split.emit(unit));
                let whole = other.and_then(|other| bytes(units.emit(other)));
                if partial != whole {
                    return Err(Aborted::Internal(format!(
                        "partial mono: unit `{}` differs between the partial mono and the whole one",
                        plan.name
                    )));
                }
            }
            return Ok(());
        }
        Err(unit_mismatch(&descs, &whole, planned))
    }

    /// `SHIBA_MONO_VERIFY`: a partial plan whose codegen collected
    /// whole must have planned the units the whole collection plans.
    pub(super) fn verify_whole(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        options: &CodegenOptions,
        cache: &Path,
        planned: &partial::Table,
    ) -> Result<(), Aborted> {
        let Some(keys) = &self.keys else {
            return Ok(());
        };
        let (descs, whole) = self.whole_table(ctxt, package, instances, options, cache, keys);
        if whole.cgus == planned.cgus {
            return Ok(());
        }
        Err(unit_mismatch(&descs, &whole, planned))
    }

    /// `SHIBA_MONO_VERIFY`: a sparse list's units, keys and world
    /// must be the whole collection's.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn verify_sparse(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        bodies: &FxHashMap<DefId, Body>,
        options: &CodegenOptions,
        cache: &Path,
        planned: &partial::Table,
        sparse: &partial::Sparse,
    ) -> Result<(), Aborted> {
        let stats = self.stats;
        let kept = self.kept_closures.clone();
        let reachable = self
            .next
            .as_ref()
            .map(|next| (next.reachable.clone(), next.reachable_count));
        let (instances, _) = self.collect_lazily(ctxt, bodies.into(), false);
        self.stats = stats;
        if let (Some(next), Some((keys, count))) = (&mut self.next, reachable) {
            next.reachable = keys;
            next.reachable_count = count;
        }
        // Keyed with what the whole collection learned of every
        // closure, then codegen sees the partial build's.
        let verified = self
            .verify_whole(ctxt, package, &instances, options, cache, planned)
            .map(|()| self.instance_keys(ctxt, package, &instances, &options.package));
        self.kept_closures = kept;
        let Some((keys, world, _)) = verified? else {
            return Ok(());
        };
        let mut whole: Vec<(String, [u8; 32])> = instances
            .iter()
            .map(|instance| instance.symbol(ctxt, &options.package))
            .zip(keys)
            .collect();
        whole.sort_unstable();
        let mut items = sparse.items.clone();
        items.sort_unstable();
        if whole != items || world != sparse.world {
            let differing = whole
                .iter()
                .zip(&items)
                .find(|(a, b)| a != b)
                .map(|(a, _)| a.0.clone());
            return Err(Aborted::Internal(format!(
                "sparse mono: the sparse keys differ from the whole collection's ({} vs {} instances, world {}, first `{differing:?}`)",
                items.len(),
                whole.len(),
                if world == sparse.world { "same" } else { "differs" }
            )));
        }
        Ok(())
    }

    /// The graph of a whole collection that recorded its uses, for a build
    /// that reuses no object.
    pub(super) fn whole_graph(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        instances: &[shiba_mono::Instance],
        options: &CodegenOptions,
    ) -> Option<graph::Graph> {
        let (ids, uses) = self.recorded.take()?;
        if self.reuse_objects() {
            return None;
        }
        let keys = self.keys.as_ref()?;
        let _timing = Timing::start("graph");
        let descs: Vec<partial::Desc> = parallel_map(self.threads, instances, |instance| {
            partial::describe(
                ctxt,
                package,
                &self.kept_closures,
                &options.package,
                instance,
            )
        });
        let (main, renamed) = shiba_codegen::entry(ctxt, instances, options);
        Some(partial::build_graph(
            ctxt,
            package,
            keys,
            options.is_program,
            instances,
            &descs,
            &ids,
            &uses,
            main,
            renamed.is_some(),
        ))
    }
}

/// What was recorded since the last call.
fn taken(package: &Package) -> FxHashSet<(Reader, Read)> {
    package
        .reads()
        .map(shiba_hir::Reads::take)
        .unwrap_or_default()
}
