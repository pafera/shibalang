//! Driving the lowering of one package into an object file.

use inkwell::context::Context;
use inkwell::memory_buffer::MemoryBuffer;
use inkwell::module::{Linkage, Module};
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple,
};
use inkwell::types::BasicTypeEnum;
use inkwell::values::{AnyValue, AsValueRef, FunctionValue, GlobalValue};
use inkwell::GlobalVisibility;
use inkwell::OptimizationLevel;
use shiba_mono::Instance;
use shiba_sir::{Body, Local};
use shiba_span::hex;
use shiba_typeck::GlobalCtxt;
use shiba_types::{IntTy, Ty, TyKind};

use crate::abi;
use crate::attributes;
use crate::glue;
use crate::lower::BodyLower;
use crate::shim;
use crate::{ObjectFile, Options};

/// The symbol the C runtime calls to start a shibalang program.
const ENTRY: &str = "_S_shiba_main";

/// The most instructions (not counting `alloca`/`load`/`store`) of a body
/// another partition keeps a copy of to inline. A bigger limit recovers more
/// of the whole module's inlining; a smaller one means an edit to a body
/// rebuilds fewer partitions. `SHIBA_LLVM_IMPORT` overrides it.
///
/// 50 beats 100: clean-build CPU is 23% lower and a first edit 13% lower. 15
/// makes split builds slower: `SPLIT=8 sh bench/runtime/run.sh` reads dijkstra
/// +163%, vm +90%. Any change here must keep that run within 2%.
const IMPORT_LIMIT: u64 = 50;

/// A body over `IMPORT_SMALL` is copied only into the partitions of
/// its callers when at most `IMPORT_FAN` other partitions call it. A hub
/// edit then rebuilds one partition (`within_root`: 9 CPU-s against 81),
/// and `SPLIT=8 OLD_IMPORT=50 sh bench/runtime/run.sh` stays within 1.7%.
const IMPORT_SMALL: u64 = 15;
const IMPORT_FAN: usize = 3;

/// A module with fewer instructions than this stays one module: it builds
/// in a few seconds, and the forced split costs two of the 17 runtime
/// benchmarks 2% and 10%.
const SPLIT_FLOOR: u64 = 100_000;

/// The fewest instructions a partition holds on average, and the bounds on
/// the count. Every partition optimizes its own copies of the small bodies
/// it calls (as much IR as it owns, on a large package), so many small ones cost
/// more than they save.
const PART_WEIGHT: u64 = 20_000;
const MIN_PARTS: usize = 4;
const MAX_PARTS: usize = 32;

/// An edit moves the bodies it changed into an extra partition when
/// they weigh at most this share (1/n) of their own partition, and all moved
/// bodies at most half an average partition.
const EDIT_SHARE: u64 = 8;

/// An edit rebuilds each of its dirty partitions as up to this many
/// pieces on their own threads, and its pieces at most `EDIT_THREADS` all
/// told. The count follows the edit, never the host. The budget is
/// split between them by weight, so a heavy partition gets more pieces than
/// a light one and each thread's share is even.
const EDIT_PIECES: usize = 8;
const EDIT_THREADS: usize = 16;

/// The least weight a piece is worth a thread for; on a large package a
/// partition weighs 17k-190k. `SHIBA_LLVM_PIECE` overrides it.
const PIECE_WEIGHT: u64 = 4_000;

fn piece_weight() -> u64 {
    let text = std::env::var("SHIBA_LLVM_PIECE").ok();
    text.and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(PIECE_WEIGHT)
        .max(1)
}

/// The files a partition's object is kept in: `<key>.o`, or for one an edit
/// built in `n` pieces, `<key>.s<n>.o` and `<key>.s<n>.<i>.o`.
fn piece_files(name: &str) -> Vec<String> {
    let count = name
        .strip_suffix(".o")
        .and_then(|stem| stem.rsplit_once(".s"))
        .and_then(|(_, n)| n.parse::<usize>().ok())
        .filter(|&n| n > 1);
    let Some(count) = count else {
        return vec![name.to_string()];
    };
    let stem = &name[..name.len() - 2];
    std::iter::once(name.to_string())
        .chain((1..count).map(|piece| format!("{stem}.{piece}.o")))
        .collect()
}

/// Whether `SHIBA_LLVM_TIME` is set in this process's environment.
///
/// Read once: the 17 sites that check it sit in emit's hot paths, and a
/// `var` call there is a lock plus a scan of the environment on every call.
/// Tests that want it set spawn a child process with the variable set.
fn llvm_timing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIBA_LLVM_TIME").is_some())
}

fn import_limit() -> u64 {
    let text = std::env::var("SHIBA_LLVM_IMPORT").ok();
    text.and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(IMPORT_LIMIT)
}

/// What `SHIBA_LLVM_SPLIT` asks for: `None` for the built-in rule, `Some(0)`
/// never split, `Some(n)` exactly `n` partitions whatever the module's size
/// and profile. Forcing a count is how a small program reaches the split.
fn split_request() -> Option<usize> {
    let text = std::env::var("SHIBA_LLVM_SPLIT").ok()?;
    text.trim().parse::<usize>().ok()
}

/// Emit `instances` as one object file.
pub(super) fn package(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> Result<Vec<ObjectFile>, String> {
    if let Some(objects) = emit_package(ctxt, instances, options, true)? {
        return Ok(objects);
    }
    if llvm_timing() {
        eprintln!("  llvm partial: retried whole");
    }
    emit_package(ctxt, instances, options, false)?
        .ok_or_else(|| String::from("a whole module asked to be emitted again"))
}

/// [`package`]; `Ok(None)` when an edit emitted only the partitions it
/// changed and found it reaches what the last plan does not place.
#[allow(clippy::too_many_lines)]
fn emit_package(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
    partial: bool,
) -> Result<Option<Vec<ObjectFile>>, String> {
    // `SHIBA_LLVM_TIME=1` splits this backend's cost, emitting the IR
    // included. `SHIBA_LLVM_SPLIT=<n>` asks for a fixed partition count.
    let timing = llvm_timing();
    let at = std::cell::Cell::new(std::time::Instant::now());
    macro_rules! mark {
        ($name:expr) => {
            if timing {
                eprintln!(
                    "  llvm {}: {:?}",
                    $name,
                    at.replace(std::time::Instant::now()).elapsed()
                );
            }
        };
    }
    init_target(&options.target);
    let triple = TargetTriple::create(&options.target.to_string());
    let machine = machine(
        &triple,
        &options.target,
        options.optimize,
        options.target_cpu.as_deref(),
    )?;
    let context = Context::create();
    // A sparse list starts from the last build's declarations.
    let sparse = options
        .cache
        .as_ref()
        .and_then(|cache| Some((cache, cache.sparse.as_ref()?)));
    let module = match sparse {
        Some((cache, _)) => match load_decls(&context, cache) {
            Some(module) => {
                module.set_name(&options.package);
                module.set_source_file_name(&options.package);
                module
            }
            None => return Ok(whole("no declarations")),
        },
        None => context.create_module(&options.package),
    };
    module.set_triple(&triple);
    module.set_data_layout(&machine.get_target_data().get_data_layout());
    let builder = context.create_builder();

    let symbols: Vec<String> = instances
        .iter()
        .map(|instance| instance.symbol(ctxt, &options.package))
        .collect();
    // What a panic cannot unwind out of is `nounwind`; a call to it
    // stays a call.
    let unwinds = match &options.unwinds {
        Some(unwinds) => std::sync::Arc::clone(unwinds),
        None => std::sync::Arc::new(shiba_mono::may_unwind(
            ctxt,
            &options.package,
            instances,
            &symbols,
            options.overflow_checks,
            None,
        )),
    };
    if std::env::var_os("SHIBA_UNWIND_STATS").is_some() {
        let (none, all) = unwinds.counts();
        eprintln!("unwind: {none} of {all} cannot unwind");
    }
    if let Some(pattern) = std::env::var_os("SHIBA_UNWIND_WHY") {
        let pattern = pattern.to_string_lossy();
        for symbol in &symbols {
            if symbol.contains(pattern.as_ref()) && unwinds.may(symbol) {
                eprintln!("unwind: {}", unwinds.why(symbol).join("\n  <- "));
            }
        }
    }
    // Declare every function first: a body may call one defined later.
    let Some((declared, wrapped)) = declare_all(
        ctxt,
        &context,
        &module,
        &builder,
        instances,
        &symbols,
        options,
        sparse.is_some(),
        &unwinds,
    )?
    else {
        return Ok(whole("a changed signature"));
    };
    let fns = || {
        instances
            .iter()
            .filter_map(|instance| match instance {
                Instance::Fn { body, def, .. } => Some((body, *def)),
                _ => None,
            })
            .zip(declared.iter())
    };
    mark!("declare");
    // Each instance's symbol and key, each body's name and head.
    let keyed = options
        .cache
        .as_ref()
        .and_then(|cache| Some((cache, cache.instances.as_ref()?)))
        .filter(|(_, (keys, _))| keys.len() == instances.len() && plan_wanted(options));
    let mut record = keyed.map(|(cache, (keys, world))| {
        record_of(
            ctxt, instances, keys, &symbols, &declared, cache, *world, options,
        )
    });
    let state = record
        .as_ref()
        .filter(|_| partial)
        .and_then(|record| State::load(record, options));
    if let Some((_, all)) = sparse {
        let (Some(record), Some(state)) = (&mut record, &state) else {
            return Ok(whole("no last state"));
        };
        let Some(changed) = record.fill(state, all, true) else {
            return Ok(whole("a changed body is missing"));
        };
        // Its old declaration is no longer its own; a body naming it
        // declares it again.
        for name in changed {
            if let Some(function) = module.get_function(&name) {
                // SAFETY: a declaration nothing uses yet.
                unsafe {
                    if inkwell::llvm_sys::core::LLVMGetFirstUse(function.as_value_ref()).is_null() {
                        function.delete();
                    }
                }
            }
        }
    }
    // What the next sparse build starts from.
    let decls = keyed.map(|_| module.write_bitcode_to_memory());
    let reuse: Option<Partial> = state.and_then(|state| state.dirty(record.as_ref()?, options));
    if sparse.is_some() && reuse.is_none() {
        return Ok(None);
    }
    let wanted = |name: &str| {
        reuse.as_ref().is_none_or(|reuse| {
            reuse
                .state
                .plan
                .functions
                .get(name)
                .is_some_and(|placed| reuse.dirty[placed.part])
        })
    };

    mark!("record");
    // An edit emits what its partitions reached last time, and lowering
    // asks for any other vtable it names (`define_body`'s `vtable`).
    let needed: Option<std::collections::HashSet<&str>> = reuse.as_ref().map(Partial::needed);
    let index_of: std::collections::HashMap<&str, usize> = {
        let mut index_of = std::collections::HashMap::new();
        for (index, symbol) in symbols.iter().enumerate() {
            index_of.entry(symbol.as_str()).or_insert(index);
        }
        index_of
    };
    let ret_of = |symbol: &str| match instances.get(*index_of.get(symbol)?)? {
        Instance::Fn { body, .. } => Some(body.local(Local::RETURN).ty),
        _ => None,
    };
    // First the drop glue, which a body's `Drop` terminator calls by name,
    // all declared in symbol order before any vtable names one.
    let mut glues: Vec<Ty> = Vec::new();
    let mut seen: std::collections::HashSet<Ty> = std::collections::HashSet::new();
    let mut add = |ty: Ty| {
        if seen.insert(ty) {
            glues.push(ty);
        }
    };
    for instance in instances {
        match instance {
            Instance::DropGlue(ty) => add(*ty),
            Instance::Fn { body, .. } => {
                for block in &body.blocks {
                    if let shiba_sir::Terminator::Drop { place, .. } = &block.term {
                        add(place.ty(body, ctxt));
                    }
                }
            }
            Instance::Vtable(ty, _) => {
                if shiba_borrowck::needs_drop(ctxt, *ty) {
                    add(*ty);
                }
            }
        }
    }
    // By symbol: two closures display alike and are different types.
    let mut glues: Vec<(String, Ty)> = glues
        .into_iter()
        .map(|ty| (glue::symbol(ctxt, &options.package, ty), ty))
        .collect();
    glues.sort_by(|a, b| a.0.cmp(&b.0));
    glues.dedup_by(|a, b| a.0 == b.0);
    let emit = glue::Emit {
        cx: &context,
        builder: &builder,
        module: &module,
        package: &options.package,
    };
    let mut glue_of: std::collections::HashMap<String, Ty> = std::collections::HashMap::new();
    let mut defined: Vec<(FunctionValue<'_>, Ty)> = Vec::new();
    for (name, ty) in glues {
        let function = match module.get_function(&name) {
            // A vtable or a body may have declared it already.
            Some(function) if function.count_basic_blocks() > 0 => continue,
            Some(function) => function,
            // One the edit's partitions did not reach is declared by
            // the body that calls it.
            None if needed
                .as_ref()
                .is_some_and(|needed| !needed.contains(name.as_str())) =>
            {
                glue_of.insert(name, ty);
                continue;
            }
            None => module.add_function(&name, glue::signature(&context), Some(linkage())),
        };
        if wanted(&name) {
            defined.push((function, ty));
        } else {
            glue_of.insert(name, ty);
        }
    }

    mark!("glue");
    let vtables = Vtables {
        ctxt,
        context: &context,
        module: &module,
        options,
        ret_of: &ret_of,
    };
    // Then the vtables, which a `&T -> &dyn Trait` cast points at; by
    // symbol, so their shims keep one order whatever list holds them.
    let mut tables: Vec<(&Instance, &String)> = instances.iter().zip(&symbols).collect();
    tables.sort_by(|a, b| a.1.cmp(b.1));
    for (instance, name) in tables {
        let Instance::Vtable(ty, reference) = instance else {
            continue;
        };
        if module.get_global(name).is_some() {
            continue;
        }
        if needed
            .as_ref()
            .is_some_and(|needed| !needed.contains(name.as_str()))
        {
            // Its glue is declared where the whole module declares it.
            if shiba_borrowck::needs_drop(ctxt, *ty) {
                let glue_name = glue::symbol(ctxt, &options.package, *ty);
                if needed
                    .as_ref()
                    .is_some_and(|needed| needed.contains(glue_name.as_str()))
                    && module.get_function(&glue_name).is_none()
                {
                    module.add_function(&glue_name, glue::signature(&context), Some(linkage()));
                }
            }
            continue;
        }
        vtables.emit(&builder, *ty, reference, name)?;
    }
    // Lowering's way to a vtable this build did not emit up front.
    let on_demand = |name: &str| {
        let Some(Instance::Vtable(ty, reference)) = instances.get(*index_of.get(name)?) else {
            return None;
        };
        if timing {
            eprintln!("  llvm partial: `{name}` on demand");
        }
        // Its own builder: the body being lowered keeps its place.
        vtables
            .emit(&context.create_builder(), *ty, reference, name)
            .ok()
    };
    let on_demand: Option<crate::lower::VtableFn<'_, '_>> = needed.is_some().then_some(&on_demand);
    mark!("vtables");
    for function in module.get_functions() {
        if let Ok(name) = function.get_name().to_str() {
            if !unwinds.may(name) {
                add_attributes(&context, function, &["nounwind"]);
            }
        }
    }
    mark!("unwinds");
    for (function, ty) in defined {
        glue::define(ctxt, &emit, ty, function);
    }
    mark!("glue bodies");
    // Then define the bodies.
    let define = |body: &Body, def: shiba_hir::DefId, name: &str, function| {
        define_body(
            ctxt,
            &context,
            &builder,
            &module,
            &options.package,
            &options.sources,
            body,
            function,
            shiba_mono::has_attr(ctxt, def, "track_caller"),
            shiba_mono::cannot_unwind(ctxt, def),
            options.overflow_checks,
            on_demand,
            &unwinds,
        )
        .map_err(|message| format!("`{name}`: {message}"))
    };
    let mut body_of: std::collections::HashMap<&str, (&Body, shiba_hir::DefId)> =
        std::collections::HashMap::new();
    let mut order: Vec<_> = fns().collect();
    if sparse.is_some() {
        // In the order the whole module defines them.
        let at: std::collections::HashMap<FunctionValue<'_>, usize> = module
            .get_functions()
            .enumerate()
            .map(|(at, function)| (function, at))
            .collect();
        order.sort_by_key(|(_, (_, function))| at.get(function).copied());
    }
    // Emitting the bodies is about a seventh of a release codegen.
    shiba_diag::progress::count("fns", order.len(), 0.0, 0.15);
    for ((body, def), (name, function)) in order {
        if wanted(name) {
            define(body, def, name, *function)?;
        } else {
            body_of.insert(name, (body, def));
        }
        shiba_diag::progress::tick();
    }
    if let Some((def, main)) = wrapped {
        define_entry(
            ctxt, &context, &builder, &module, options, instances, def, &main,
        )?;
    }
    mark!("bodies");
    // The bodies a rebuilt partition copies, until none is missing.
    if let Some(reuse) = &reuse {
        // A written static its owner defines, whether or not a body here
        // names it; first, so the copies below cover what it names.
        let statics = options
            .cache
            .as_ref()
            .map_or(&[][..], |cache| &cache.statics[..]);
        if let (false, Some(((body, _), _))) = (statics.is_empty(), fns().next()) {
            let mut lower = BodyLower::new(
                &context,
                ctxt,
                &builder,
                &module,
                &options.package,
                &options.sources,
                body,
            );
            lower.vtable = on_demand;
            for &def in statics {
                let symbol =
                    shiba_mono::symbol(ctxt, &options.package, def, &shiba_types::Substs::empty());
                let part =
                    (stable_hash(symbol.as_bytes()) % reuse.state.plan.count as u64) as usize;
                if reuse.dirty[part] && module.get_global(&symbol).is_none() {
                    lower.static_addr(def);
                }
            }
        }
        let mut copies: Vec<&String> = reuse
            .state
            .plan
            .functions
            .iter()
            .filter(|(_, placed)| placed.import && !reuse.dirty[placed.part])
            .map(|(name, _)| name)
            .collect();
        copies.sort_unstable();
        loop {
            let mut added = false;
            for name in &copies {
                let Some(function) = module.get_function(name) else {
                    continue;
                };
                if function.count_basic_blocks() > 0 || !used_by_code(function.as_value_ref(), 0) {
                    continue;
                }
                if let Some(&(body, def)) = body_of.get(name.as_str()) {
                    define(body, def, name, function)?;
                    added = true;
                } else if let Some(ty) = glue_of.get(name.as_str()) {
                    glue::define(ctxt, &emit, *ty, function);
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
    }

    // What nothing emitted names is neither keyed nor verified.
    if needed.is_some() {
        let functions: Vec<FunctionValue<'_>> = module.get_functions().collect();
        for function in functions {
            // SAFETY: reading the use list of, then deleting, a live
            // declaration nothing uses.
            unsafe {
                let unused =
                    inkwell::llvm_sys::core::LLVMGetFirstUse(function.as_value_ref()).is_null();
                if unused && function.count_basic_blocks() == 0 {
                    function.delete();
                }
            }
        }
    }
    mark!("copies");
    // `SHIBA_LLVM_IR=1`: dump the whole module's IR (before optimizing),
    // as SPEC §11.7 says; `SHIBA_LLVM_IR_OPT=1` dumps it after O3.
    if std::env::var("SHIBA_LLVM_IR").is_ok() {
        eprintln!(
            "=== {} ===\n{}",
            options.package,
            module.print_to_string().to_string()
        );
    }
    // Declarations too: a partition cut from the whole module keeps the
    // attributes of what it only declares, and keys alike.
    for function in module.get_functions() {
        frame_pointer(&context, function, &options.target);
    }
    if let Err(error) = module.verify() {
        return Err(format!(
            "the generated module does not verify: {}",
            error.to_string()
        ));
    }
    mark!("verify");
    // Before the passes too, so they see plain calls.
    strip_unwind(&module, &machine)?;
    // A fresh module's key is its IR and what shapes the rest.
    if let (Some(gate), None, None) = (&options.gate, &reuse, sparse) {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(&gate.salt);
        let shape = (
            options.optimize,
            options.lto,
            options.whole,
            options.is_program,
            options.target.to_string(),
            &options.target_cpu,
        );
        hasher.update(format!("{shape:?}").as_bytes());
        hasher.update(gate.scrub(module.write_bitcode_to_memory().as_slice()));
        if !gate.ask(&hasher.finalize().into()) {
            return Ok(Some(Vec::new()));
        }
    }
    // The program is one module, so LTO's job is to say nothing outside it
    // calls the mangled symbols.
    if options.lto && options.is_program {
        internalize(&module);
        // Most of the module is std nothing reaches: findlite emits 1,316
        // functions and keeps 210. O3 runs its function pipeline over every
        // one of them, so drop the dead ones while that is still cheap. Not
        // in a partial module, whose callers are mostly not in it.
        if options.optimize && reuse.is_none() {
            module
                .run_passes(
                    "globaldce",
                    &machine,
                    inkwell::passes::PassBuilderOptions::create(),
                )
                .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))?;
            mark!("dce");
        }
    }
    if let Some(count) = std::env::var("SHIBA_LLVM_TOP")
        .ok()
        .and_then(|n| n.parse().ok())
    {
        top_functions(&module, &machine, count);
    }
    // A module big enough to be worth splitting is optimized *and* written in
    // parts: each partition runs the same pipeline over its own functions and
    // the small bodies of the others. `None` keeps the whole module here.
    let mut written: Vec<Built> = Vec::new();
    // Only an unsplit module's build leaves its whole state.
    if let Some(cache) = &options.cache {
        let _ = std::fs::remove_file(cache.dir.join(WHOLE));
    }
    if let Some(mut reuse) = reuse {
        // A rebuilt partition's body another partition now calls (a
        // moved body's callee) is no longer local to it.
        let shared: Vec<String> = module
            .get_functions()
            .filter(|function| function.count_basic_blocks() > 0)
            .filter_map(|function| {
                let name = function.get_name().to_str().ok()?;
                let functions = &reuse.state.plan.functions;
                let placed = functions.get(name)?;
                let outside = placed.local
                    && reuse.dirty[placed.part]
                    && users_of(function).is_none_or(|users| {
                        users.iter().any(|user| {
                            functions
                                .get(user)
                                .is_none_or(|user| user.part != placed.part || user.import)
                        })
                    });
                outside.then(|| name.to_string())
            })
            .collect();
        for name in shared {
            if let Some(placed) = reuse.state.plan.functions.get_mut(&name) {
                placed.local = false;
            }
        }
        // What the whole module's cut would declare hidden.
        for function in module.get_functions() {
            if function.count_basic_blocks() == 0
                && mangled(function.get_name())
                && reuse
                    .state
                    .plan
                    .functions
                    .contains_key(function.get_name().to_str().unwrap_or_default())
            {
                function
                    .as_global_value()
                    .set_visibility(GlobalVisibility::Hidden);
            }
        }
        let Some(record) = &record else {
            return Ok(None);
        };
        // In a sparse module, every instance's name.
        let names: std::collections::HashSet<&str> = match sparse {
            Some(_) => record
                .items
                .values()
                .map(|(name, _, _)| name.as_str())
                .collect(),
            None => std::collections::HashSet::new(),
        };
        let ours = |name: &str| {
            body_of.contains_key(name) || glue_of.contains_key(name) || names.contains(name)
        };
        let Some(done) = write_partitions(
            &reuse.state.plan,
            &module,
            options,
            &triple,
            Some((&reuse, &ours)),
        )?
        else {
            return Ok(None);
        };
        written = done.built;
        let dirty = reuse.dirty.clone();
        State::save(
            reuse.state.update(record, &dirty, done.names, &done.seen),
            record.cache,
            decls.as_ref(),
        );
        mark!("parts");
    } else if let Some(parts) = plan_partitions(&module, options) {
        mark!("split");
        let Some(done) = write_partitions(&parts, &module, options, &triple, None)? else {
            return Err(String::from(
                "a whole module's partitions could not be written",
            ));
        };
        written = done.built;
        if let Some(record) = &record {
            let base: Vec<&str> = done.names.iter().flatten().map(String::as_str).collect();
            let text = format!("{}\n{}", items_print(&record.items), base.join("\n"));
            let _ = std::fs::write(record.cache.dir.join(BASE), text);
            State::save(
                State::record(parts, record, done.names, &done.seen),
                record.cache,
                decls.as_ref(),
            );
        }
        mark!("parts");
    } else {
        // An unsplit module is one object, kept under its IR's key, so an
        // edit it does not reach (another `[[bin]]`'s) only relinks it.
        let file = record
            .as_ref()
            .map(|record| whole_name(&module, record.cache, options));
        let found = record
            .as_ref()
            .zip(file.as_ref())
            .and_then(|(record, name)| std::fs::read(record.cache.dir.join(name)).ok())
            .filter(|bytes| !bytes.is_empty());
        // What lets an edit this module does not see emit nothing.
        if let (Some(cache), Some(record), Some(file)) = (&options.cache, &record, &file) {
            let path = cache.dir.join(WHOLE);
            let key = whole_key(
                record.world,
                record
                    .items
                    .iter()
                    .map(|(symbol, (_, key, _))| (symbol.as_str(), key)),
            );
            let temp = path.with_extension(format!("tmp{}", std::process::id()));
            let text = format!("{WHOLE_FORMAT}\n{key}\n{file}\n");
            let _ = std::fs::create_dir_all(&cache.dir);
            if std::fs::write(&temp, text).is_err() || std::fs::rename(&temp, &path).is_err() {
                let _ = std::fs::remove_file(&temp);
            }
        }
        if let Some(bytes) = found {
            written.push(Built {
                bytes,
                reused: true,
                file,
            });
            mark!("whole reused");
        } else {
            if options.optimize {
                inline_leaves(&module, &machine)?;
                mark!("leaves");
                module
                    .run_passes(
                        OPTIMIZE,
                        &machine,
                        inkwell::passes::PassBuilderOptions::create(),
                    )
                    .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))?;
                mark!("o3");
            }
            // After the passes, which is the only place a removed check can be seen.
            // `SHIBA_LLVM_IR_OPT=1` (SPEC §11.7) dumps the optimized IR.
            if std::env::var("SHIBA_LLVM_IR_OPT").is_ok() {
                eprintln!(
                    "=== {} (optimized) ===\n{}",
                    options.package,
                    module.print_to_string().to_string()
                );
            }
            let bytes = write_object(&module, &machine)?;
            if let (Some(cache), Some(name)) = (&options.cache, &file) {
                keep(cache, name, &bytes, 0);
            }
            written.push(Built {
                bytes,
                reused: false,
                file,
            });
            mark!("write");
        }
    }
    // Only this build's partitions stay in the cache.
    if let Some(cache) = &options.cache {
        prune(cache, &written);
    }
    // The module's data (an `include_bytes`) is not held twice.
    drop(builder);
    drop(module);
    mark!("drop");
    Ok(Some(
        written
            .into_iter()
            .map(|built| ObjectFile {
                name: options.package.clone(),
                bytes: built.bytes,
                reused: built.reused,
                file: built.file,
            })
            .collect(),
    ))
}

/// The instances an edit's partitions need, by symbol, when the last
/// build's state places every other one; `instances` are the ones the
/// driver has (the changed bodies'), the cache's `sparse` list all of them.
pub(super) fn needed(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> Option<crate::Needed> {
    let cache = options.cache.as_ref()?;
    let (keys, world) = cache.instances.as_ref()?;
    let all = cache.sparse.as_ref()?;
    if keys.len() != instances.len() || !plan_wanted(options) {
        return whole("no split");
    }
    // An unsplit module whose instances and world are the last build's.
    let key = whole_key(
        salted(*world, cache, options),
        all.iter().map(|(symbol, key)| (symbol.as_str(), key)),
    );
    if let Some(file) = whole_unchanged(cache, &key) {
        if llvm_timing() {
            eprintln!("  llvm partial: unchanged, {} instances", all.len());
        }
        return Some(crate::Needed {
            symbols: Vec::new(),
            entry: false,
            reuse: Some(vec![file]),
        });
    }
    let context = Context::create();
    let module = context.create_module(&options.package);
    let builder = context.create_builder();
    let symbols: Vec<String> = instances
        .iter()
        .map(|instance| instance.symbol(ctxt, &options.package))
        .collect();
    let unwinds = options.unwinds.clone().unwrap_or_default();
    let declared = declare_all(
        ctxt, &context, &module, &builder, instances, &symbols, options, false, &unwinds,
    );
    let Ok(Some((declared, _))) = declared else {
        return whole("a changed body cannot be declared");
    };
    let mut record = record_of(
        ctxt, instances, keys, &symbols, &declared, cache, *world, options,
    );
    let Some(state) = State::load(&record, options) else {
        return whole("no last state");
    };
    let Some(changed) = record.fill(&state, all, false) else {
        return whole("a new instance");
    };
    let partial = state.dirty(&record, options)?;
    // A split module no key of which changed, its objects all there.
    let same =
        changed.is_empty() && !partial.dirty.contains(&true) && partial.state.items == record.items;
    if same {
        if llvm_timing() {
            eprintln!("  llvm partial: unchanged, {} instances", all.len());
        }
        // Every piece of a partition an edit built in pieces.
        let files = partial
            .state
            .names
            .iter()
            .flat_map(|name| piece_files(name));
        return Some(crate::Needed {
            symbols: Vec::new(),
            entry: false,
            reuse: Some(files.collect()),
        });
    }
    let by_name: std::collections::HashMap<&str, &str> = record
        .items
        .iter()
        .filter(|(_, (name, _, _))| !name.is_empty())
        .map(|(symbol, (name, _, _))| (name.as_str(), symbol.as_str()))
        .collect();
    let mut names = partial.needed();
    // A clean partition's body another one calls is declared from the
    // last build's declarations; one it copies, or glue, is defined again.
    names.retain(|name| {
        partial
            .state
            .plan
            .functions
            .get(*name)
            .is_none_or(|placed| {
                placed.import || partial.dirty[placed.part] || name.contains("::{drop glue}::")
            })
    });
    // A changed body is declared afresh, as the whole module would.
    names.extend(changed.iter().map(String::as_str));
    if llvm_timing() {
        eprintln!(
            "  llvm partial: {} of {} instances needed",
            names.len(),
            all.len()
        );
    }
    Some(crate::Needed {
        reuse: None,
        entry: names.contains(ENTRY) && !by_name.contains_key(ENTRY),
        symbols: names
            .iter()
            .map(|name| by_name.get(name).unwrap_or(name).to_string())
            .collect(),
    })
}

/// Whether a build may emit from a sparse list: the last build left
/// its state and declarations.
pub(super) fn resumable(options: &Options) -> bool {
    options.cache.as_ref().is_some_and(|cache| {
        plan_wanted(options)
            && ((cache.dir.join(STATE).is_file() && cache.dir.join(DECLS).is_file())
                || cache.dir.join(WHOLE).is_file())
    })
}

/// [`package`] from a sparse list; `None` when it needs every instance.
pub(super) fn sparse(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> Option<Vec<ObjectFile>> {
    match emit_package(ctxt, instances, options, true) {
        Ok(objects) => objects,
        Err(why) => whole(&why),
    }
}

/// The declarations the last split build saved.
const DECLS: &str = "decls.bc";

fn load_decls<'ctx>(context: &'ctx Context, cache: &crate::Cache) -> Option<Module<'ctx>> {
    let buffer = MemoryBuffer::create_from_file(&cache.dir.join(DECLS)).ok()?;
    Module::parse_bitcode_from_buffer(&buffer, context).ok()
}

/// Remove every attribute of `function`, its parameters' and its return's.
fn clear_attributes(function: FunctionValue<'_>) {
    use inkwell::llvm_sys::core as llvm;
    let value = function.as_value_ref();
    // SAFETY: reading, then removing, the attributes of a live function.
    unsafe {
        let params = llvm::LLVMCountParams(value);
        for index in std::iter::once(u32::MAX).chain(0..=params) {
            let count = llvm::LLVMGetAttributeCountAtIndex(value, index) as usize;
            if count == 0 {
                continue;
            }
            let mut attrs = vec![std::ptr::null_mut(); count];
            llvm::LLVMGetAttributesAtIndex(value, index, attrs.as_mut_ptr());
            for attr in attrs {
                if llvm::LLVMIsStringAttribute(attr) != 0 {
                    let mut len = 0;
                    let key = llvm::LLVMGetStringAttributeKind(attr, &raw mut len);
                    llvm::LLVMRemoveStringAttributeAtIndex(value, index, key, len);
                } else {
                    let kind = llvm::LLVMGetEnumAttributeKind(attr);
                    llvm::LLVMRemoveEnumAttributeAtIndex(value, index, kind);
                }
            }
        }
    }
}

/// Declare each function of `instances` with its attributes, and say which
/// `main` [`define_entry`] wraps. With `sparse`, a declaration the module
/// already holds keeps its place and gets its attributes again; `None` when
/// its type changed.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn declare_all<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    context: &'ctx Context,
    module: &Module<'ctx>,
    builder: &inkwell::builder::Builder<'ctx>,
    instances: &[Instance],
    symbols: &[String],
    options: &Options,
    sparse: bool,
    unwinds: &shiba_mono::Unwinds,
) -> Result<
    Option<(
        Vec<(String, FunctionValue<'ctx>)>,
        Option<(shiba_hir::DefId, String)>,
    )>,
    String,
> {
    let mut declared: Vec<(String, FunctionValue<'_>)> = Vec::new();
    let mut wrapped: Option<(shiba_hir::DefId, String)> = None;
    let mut fresh: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (instance, symbol) in instances.iter().zip(symbols) {
        let Instance::Fn { body, .. } = instance else {
            continue;
        };
        let symbol = symbol.clone();
        let name = entry_name(ctxt, instance, &symbol, options);
        // A `main` returning a `Result` keeps its name; `define_entry` wraps it.
        if let (Instance::Fn { def, .. }, true) = (instance, options.is_program) {
            let unit = matches!(
                shiba_mono::layout_of(ctxt, body.local(Local::RETURN).ty).abi,
                shiba_mono::Abi::Zst
            );
            if name == ENTRY && !unit {
                wrapped = Some((*def, symbol.clone()));
            }
        }
        let name = if wrapped.as_ref().is_some_and(|(_, main)| *main == symbol) {
            symbol.clone()
        } else {
            name
        };
        let params: Vec<Ty> = (1..=body.arg_count)
            .map(|index| body.local(Local(index as u32)).ty)
            .collect();
        let ret = body.local(Local::RETURN).ty;
        let Some(sig) = abi::signature(context, ctxt, &params, ret) else {
            return Err(format!("`{name}` has a signature LLVM cannot emit"));
        };
        // A `#[track_caller]` body takes its caller's location last.
        let sig = match instance {
            Instance::Fn { def, .. } if abi::tracked(ctxt, *def) => {
                abi::with_location(context, sig)
            }
            _ => sig,
        };
        let function = if let Some(function) = module.get_function(&name) {
            if sparse && fresh.insert(name.clone()) {
                if function.get_type() != sig {
                    return Ok(None);
                }
                clear_attributes(function);
            }
            function
        } else {
            fresh.insert(name.clone());
            module.add_function(&name, sig, Some(linkage()))
        };
        if let Instance::Fn { def, .. } = instance {
            add_attributes(context, function, &attributes::function_attrs(ctxt, *def));
            // In the head a caller's partition is keyed by.
            if unwinds.knows(&symbol) && !unwinds.may(&symbol) {
                add_attributes(context, function, &["nounwind"]);
            }
            extend_narrow_parameters(context, function, ctxt, *def);
        }
        declared.push((name, function));
    }
    // What `init_locals` adds, before any body: a body this build does not
    // emit is then declared as the whole module's cut would declare it.
    let bodies = instances.iter().filter_map(|instance| match instance {
        Instance::Fn { body, .. } => Some(body),
        _ => None,
    });
    for (body, (_, function)) in bodies.zip(&declared) {
        let lower = BodyLower::new(
            context,
            ctxt,
            builder,
            module,
            &options.package,
            &options.sources,
            body,
        );
        lower.param_attrs(body, *function);
    }
    Ok(Some((declared, wrapped)))
}

/// The record of `instances`: each one's emitted name, key and head;
/// a vtable's head says whether its closure keeps its environment.
#[allow(clippy::too_many_arguments)]
fn record_of<'a>(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    keys: &[[u8; 32]],
    symbols: &[String],
    declared: &[(String, FunctionValue<'_>)],
    cache: &'a crate::Cache,
    world: [u8; 32],
    options: &Options,
) -> Record<'a> {
    let mut emitted = declared.iter();
    let mut items = std::collections::HashMap::new();
    for ((instance, key), symbol) in instances.iter().zip(keys).zip(symbols) {
        // A vtable's name stays empty: it is a global, not a body.
        let named = match instance {
            Instance::Fn { .. } => emitted
                .next()
                .map(|(name, function)| (name.clone(), head_of(*function))),
            Instance::DropGlue(_) => Some((symbol.clone(), 0)),
            Instance::Vtable(ty, _) => match ctxt.tcx().kind(*ty) {
                TyKind::Closure(def, _) => Some((
                    String::new(),
                    u64::from(options.kept_closures.contains(&def)),
                )),
                _ => None,
            },
        };
        let (name, head) = named.unwrap_or_default();
        items.insert(symbol.clone(), (name, *key, head));
    }
    let world = salted(world, cache, options);
    Record {
        cache,
        world,
        items,
    }
}

/// The objects' salt too: another compiler or profile is another world.
fn salted(world: [u8; 32], cache: &crate::Cache, options: &Options) -> [u8; 32] {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(world);
    hasher.update(&cache.salt);
    hasher.update([u8::from(options.optimize)]);
    hasher.finalize().into()
}

/// What an unsplit module's last build left: the key of its
/// instances and world, and its object's cache name.
const WHOLE: &str = "whole.txt";

/// The instances of the last whole split build, then its objects,
/// which the cache keeps while edits build pieces, so a revert to those
/// instances links them again.
const BASE: &str = "base.txt";

/// What a build's instances hash to, for [`BASE`].
fn items_print(items: &std::collections::HashMap<String, (String, [u8; 32], u64)>) -> String {
    let mut sorted: Vec<_> = items.iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut bytes = Vec::new();
    for (symbol, (name, key, head)) in sorted {
        put(&mut bytes, symbol.as_bytes());
        put(&mut bytes, name.as_bytes());
        bytes.extend_from_slice(key);
        num(&mut bytes, *head);
    }
    hex(&sha(&bytes))
}
const WHOLE_FORMAT: &str = "shiba-llvm-whole 1";

/// The key of every instance (by symbol) and the salted world.
fn whole_key<'a>(world: [u8; 32], items: impl Iterator<Item = (&'a str, &'a [u8; 32])>) -> String {
    use sha2::Digest;
    let mut items: Vec<_> = items.collect();
    items.sort_unstable();
    let mut hasher = sha2::Sha256::new();
    hasher.update(world);
    hasher.update((items.len() as u64).to_le_bytes());
    for (symbol, key) in items {
        hasher.update((symbol.len() as u64).to_le_bytes());
        hasher.update(symbol.as_bytes());
        hasher.update(key);
    }
    hex(&hasher.finalize())
}

/// The cached object of the last unsplit build of the same instances
/// and world.
fn whole_unchanged(cache: &crate::Cache, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(cache.dir.join(WHOLE)).ok()?;
    let mut lines = text.lines();
    if lines.next()? != WHOLE_FORMAT || lines.next()? != key {
        return None;
    }
    let file = lines.next()?;
    (lines.next().is_none() && cache.dir.join(file).is_file()).then(|| file.to_string())
}

/// The cache name of an unsplit module's object: its bitcode, the compiler
/// and the profile.
fn whole_name(module: &Module<'_>, cache: &crate::Cache, options: &Options) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(&cache.salt);
    hasher.update([u8::from(options.optimize)]);
    hasher.update(module.write_bitcode_to_memory().as_slice());
    hex(&hasher.finalize()) + ".o"
}

/// What a vtable is emitted with.
struct Vtables<'a, 'ctx, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    context: &'ctx Context,
    module: &'a Module<'ctx>,
    options: &'a Options,
    /// The return type of the body a symbol names.
    ret_of: &'a dyn Fn(&str) -> Option<Ty>,
}

impl<'ctx> Vtables<'_, 'ctx, '_> {
    /// The vtable of `ty` for `reference`: a read-only array of pointers,
    /// drop glue, size, alignment, then one slot per method of the trait, in
    /// declaration order — the layout `shiba_mono::VTABLE_*` names.
    fn emit(
        &self,
        builder: &inkwell::builder::Builder<'ctx>,
        ty: Ty,
        reference: &shiba_types::TraitRef,
        name: &str,
    ) -> Result<GlobalValue<'ctx>, String> {
        let Vtables {
            ctxt,
            context,
            module,
            options,
            ret_of: _,
        } = *self;
        let ty = &ty;
        let ptr = context.ptr_type(inkwell::AddressSpace::default());
        let word = usize_type(context, ctxt);
        let layout = shiba_mono::layout_of(ctxt, *ty);
        let mut slots = Vec::new();
        // A type with nothing to drop has a null drop slot.
        slots.push(if shiba_borrowck::needs_drop(ctxt, *ty) {
            let glue_name = glue::symbol(ctxt, &options.package, *ty);
            let glue_sig = glue::signature(context);
            let drop_fn = match module.get_function(&glue_name) {
                Some(function) => function,
                None => module.add_function(&glue_name, glue_sig, Some(linkage())),
            };
            drop_fn.as_global_value().as_pointer_value()
        } else {
            ptr.const_null()
        });
        slots.push(word.const_int(layout.size, false).const_to_pointer(ptr));
        slots.push(word.const_int(layout.align, false).const_to_pointer(ptr));
        // A closure behind `dyn Fn` is called through the first method slot.
        if let Some((shim, _)) = self.fn_trait_shim(builder, *ty, reference, name)? {
            slots.push(shim.as_global_value().as_pointer_value());
        }
        for (method, substs) in shiba_mono::vtable_methods(ctxt, *ty, reference) {
            let symbol = shiba_mono::symbol(ctxt, &options.package, method, &substs);
            let Some(sig) = abi::signature_of_def(context, ctxt, method, &substs) else {
                continue;
            };
            let function = match module.get_function(&symbol) {
                Some(function) => function,
                None => module.add_function(&symbol, sig, Some(linkage())),
            };
            // A `dyn` call passes no location: a tracked method goes through a shim.
            let function = if abi::tracked(ctxt, method) {
                abi::untracked_shim(context, module, &symbol, sig)
                    .ok_or("a `#[track_caller]` shim could not be built")?
            } else {
                function
            };
            slots.push(function.as_global_value().as_pointer_value());
        }
        // Then one slot per supertrait, holding its vtable for `ty`.
        let concrete = shiba_types::TraitRef {
            trait_: reference.trait_,
            self_ty: *ty,
            substs: reference.substs.clone(),
        };
        let supers = shiba_mono::upcast_vtable_refs(ctxt, reference, &concrete);
        if !supers.is_empty() {
            let own = shiba_typeck::object_methods(ctxt, &concrete).len();
            while slots.len() < 3 + own {
                slots.push(ptr.const_null());
            }
        }
        for up in supers {
            let symbol = Instance::Vtable(*ty, up.clone()).symbol(ctxt, &options.package);
            let table = match module.get_global(&symbol) {
                Some(table) => table,
                None => self.emit(&context.create_builder(), *ty, &up, &symbol)?,
            };
            slots.push(table.as_pointer_value());
        }
        let init = ptr.const_array(&slots);
        let global = module.add_global(init.get_type(), None, name);
        global.set_initializer(&init);
        global.set_constant(true);
        global.set_alignment(u32::try_from(shiba_mono::pointer_size(ctxt)).unwrap_or(8));
        Ok(global)
    }

    /// The vtable call slot a `dyn Fn*` needs for `ty`, with the
    /// index of the slot's data pointer. A closure, a `fn` item and a `fn`
    /// pointer have one of their own; a `Box<F>` has `F`'s, as Rust's blanket
    /// `impl<F: Fn<A> + ?Sized> Fn<A> for Box<F>` does.
    fn fn_trait_shim(
        &self,
        builder: &inkwell::builder::Builder<'ctx>,
        ty: Ty,
        reference: &shiba_types::TraitRef,
        vtable: &str,
    ) -> Result<Option<(FunctionValue<'ctx>, usize)>, String> {
        let Vtables {
            ctxt,
            context,
            module,
            options,
            ret_of,
        } = *self;
        if !shiba_mono::is_fn_trait(ctxt, reference.trait_) {
            return Ok(None);
        }
        let tcx = ctxt.tcx();
        Ok(Some(match tcx.kind(ty) {
            TyKind::Closure(def, substs) => {
                let once = tcx.def_name(reference.trait_).as_str() == "FnOnce";
                let kept = once && options.kept_closures.contains(&def);
                shim::define(
                    ctxt,
                    context,
                    builder,
                    module,
                    &options.package,
                    ret_of,
                    (ty, def, &substs),
                    vtable,
                    kept,
                )?
            }
            TyKind::FnPtr(..) => shim::define_fn_ptr(ctxt, context, builder, module, ty, vtable)?,
            // A `fn` item's data pointer is the ZST itself, which the shim drops.
            TyKind::FnDef(def, substs) => shim::define_fn_item(
                ctxt,
                context,
                builder,
                module,
                &options.package,
                def,
                &substs,
                vtable,
            )?,
            // `Box<F>` is `F` behind it.
            TyKind::Adt(id, substs) if tcx.def_name(id).as_str() == "Box" => {
                let inner = substs.ty(0).ok_or("a `Box` of nothing")?;
                let nested =
                    Instance::Vtable(inner, reference.clone()).symbol(ctxt, &options.package);
                let Some((target, sret)) =
                    self.fn_trait_shim(builder, inner, reference, &nested)?
                else {
                    return Err(format!("`{}` has no `dyn Fn*` call slot", ty.display(tcx)));
                };
                (
                    shim::define_box(context, builder, module, target, sret, vtable)?,
                    sret,
                )
            }
            _ => return Ok(None),
        }))
    }
}

/// One function of the module being split.
struct Placed {
    /// The partition that defines it.
    part: usize,
    /// Small enough that every partition calling it keeps a copy to inline.
    import: bool,
    /// Nothing outside its partition names it.
    local: bool,
    /// Instructions (`weight_of`).
    weight: u64,
    /// The partition and `local` the whole build gave it.
    home: usize,
    home_local: bool,
}

/// How the module is cut up.
struct Plan {
    /// The partitions a whole build makes; what owns a global and keys see.
    count: usize,
    /// Each defined function, by name.
    functions: std::collections::HashMap<String, Placed>,
    /// Each partition's weight; the edit partition, when there is one,
    /// is the last.
    load: Vec<u64>,
}

impl Plan {
    /// The partitions, the edit partition included.
    fn parts(&self) -> usize {
        self.load.len()
    }
}

/// A partition's object, built or found in the cache under `file`.
struct Built {
    bytes: Vec<u8>,
    reused: bool,
    file: Option<String>,
}

/// Whether `plan_partitions` would split before it weighs the module.
fn plan_wanted(options: &Options) -> bool {
    match split_request() {
        Some(count) => count >= 2,
        None => options.lto && !options.whole && options.is_program && options.optimize,
    }
}

/// `_S<package>::…`, which `internalize` makes internal; the entry point
/// has no `::`.
fn mangled(name: &std::ffi::CStr) -> bool {
    let name = name.to_bytes();
    name.starts_with(b"_S") && name.windows(2).any(|pair| pair == b"::")
}

/// The release pipeline. `mergefunc` folds functions that are the
/// same instructions, as drop glue of many types is: 16 kB less text on
/// a large package, no slower.
const OPTIMIZE: &str = "default<O3>,mergefunc";

/// O3's function simplification passes, which most of a function's cost is.
const FUNCTION_PIPELINE: &str =
    "sroa,early-cse,simplifycfg,instcombine<no-verify-fixpoint>,jump-threading,\
     correlated-propagation,reassociate,loop-mssa(licm),gvn,memcpyopt,dse,adce,\
     simplifycfg,instcombine<no-verify-fixpoint>";

/// `SHIBA_LLVM_TOP=N`: the N functions whose [`FUNCTION_PIPELINE`] takes
/// longest, run one by one on a copy of the module (the build is unchanged;
/// inlining is not in it, so a caller's own size is what it measures).
fn top_functions(module: &Module<'_>, machine: &TargetMachine, count: usize) {
    use inkwell::llvm_sys::transforms::pass_builder as pb;
    let copy = module.clone();
    let options = inkwell::passes::PassBuilderOptions::create();
    let passes = std::ffi::CString::new(FUNCTION_PIPELINE).expect("no NUL");
    let mut times: Vec<(std::time::Duration, String)> = Vec::new();
    // The first runs set up the pass builder's caches: not a function's cost.
    let warm = module.clone();
    let defined = |function: &FunctionValue<'_>| function.count_basic_blocks() > 0;
    for function in warm.get_functions().filter(defined).take(4) {
        // SAFETY: as below.
        unsafe {
            pb::LLVMRunPassesOnFunction(
                function.as_value_ref(),
                passes.as_ptr(),
                machine.as_mut_ptr(),
                options.as_mut_ptr(),
            );
        }
    }
    for function in copy.get_functions() {
        if !defined(&function) {
            continue;
        }
        let start = std::time::Instant::now();
        // SAFETY: a defined function of a live module, with a live machine.
        let error = unsafe {
            pb::LLVMRunPassesOnFunction(
                function.as_value_ref(),
                passes.as_ptr(),
                machine.as_mut_ptr(),
                options.as_mut_ptr(),
            )
        };
        if !error.is_null() {
            return;
        }
        let name = function.get_name().to_string_lossy().into_owned();
        times.push((start.elapsed(), name));
    }
    let total: std::time::Duration = times.iter().map(|(time, _)| *time).sum();
    times.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    eprintln!(
        "  llvm top {count} of {} functions ({total:.2?} in all):",
        times.len()
    );
    for (time, name) in times.iter().take(count) {
        let share = time.as_secs_f64() * 100.0 / total.as_secs_f64().max(1e-9);
        eprintln!("    {time:>10.2?} {share:5.1}%  {name}");
    }
}

/// A declared function's type and attributes: what a caller compiled
/// against it sees.
fn head_of(function: FunctionValue<'_>) -> u64 {
    use inkwell::llvm_sys::core as llvm;
    // Test-only: heads ignore `nounwind`, so only the key digest can
    // invalidate a caller whose callee's verdict changed.
    static DIGEST_ONLY: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let skip = *DIGEST_ONLY.get_or_init(|| {
        std::env::var_os("SHIBA_TEST_UNWIND_DIGEST_ONLY")
            .map(|_| inkwell::attributes::Attribute::get_named_enum_kind_id("nounwind"))
    });
    let mut text = function.get_type().print_to_string().to_bytes().to_vec();
    let value = function.as_value_ref();
    // SAFETY: reading the attributes of a live function.
    unsafe {
        let params = llvm::LLVMCountParams(value);
        for index in std::iter::once(u32::MAX).chain(0..=params) {
            let count = llvm::LLVMGetAttributeCountAtIndex(value, index) as usize;
            if count == 0 {
                continue;
            }
            let mut attrs = vec![std::ptr::null_mut(); count];
            llvm::LLVMGetAttributesAtIndex(value, index, attrs.as_mut_ptr());
            text.extend(index.to_le_bytes());
            for attr in attrs {
                if llvm::LLVMIsEnumAttribute(attr) != 0 {
                    if skip == Some(llvm::LLVMGetEnumAttributeKind(attr)) {
                        continue;
                    }
                    text.extend(llvm::LLVMGetEnumAttributeKind(attr).to_le_bytes());
                    text.extend(llvm::LLVMGetEnumAttributeValue(attr).to_le_bytes());
                }
            }
        }
    }
    stable_hash(&text)
}

/// Whether an instruction uses `value`, directly or through constants and
/// the globals they initialize, or a written global's initializer names it
/// (its owner's cut keeps the copy, as the whole module's does).
fn used_by_code(value: inkwell::llvm_sys::prelude::LLVMValueRef, depth: u32) -> bool {
    use inkwell::llvm_sys::core as llvm;
    if depth > 8 {
        return true;
    }
    // SAFETY: walking the use list of a live value.
    unsafe {
        let mut at = llvm::LLVMGetFirstUse(value);
        while !at.is_null() {
            let user = llvm::LLVMGetUser(at);
            let written = !llvm::LLVMIsAGlobalVariable(user).is_null()
                && llvm::LLVMIsGlobalConstant(user) == 0
                && !llvm::LLVMGetInitializer(user).is_null();
            if written || !llvm::LLVMIsAInstruction(user).is_null() || used_by_code(user, depth + 1)
            {
                return true;
            }
            at = llvm::LLVMGetNextUse(at);
        }
    }
    false
}

/// The instances of this build, by symbol: the name a body is
/// emitted under (empty for glue and vtables), its key and its head.
struct Record<'a> {
    cache: &'a crate::Cache,
    world: [u8; 32],
    items: std::collections::HashMap<String, (String, [u8; 32], u64)>,
}

impl Record<'_> {
    /// Every instance of `all` the record lacks, as the last state
    /// has it, its head taken as changed when its key is. `None` for one
    /// the state lacks, or (`strict`) a changed one the last plan defines;
    /// otherwise the names of the changed ones, which no partition defines.
    fn fill(
        &mut self,
        state: &State,
        all: &[(String, [u8; 32])],
        strict: bool,
    ) -> Option<Vec<String>> {
        let mut changed = Vec::new();
        for (symbol, key) in all {
            if self.items.contains_key(symbol) {
                continue;
            }
            let (name, old, head) = state.items.get(symbol)?;
            if old != key {
                if strict && state.plan.functions.contains_key(name) {
                    if llvm_timing() {
                        eprintln!("  llvm partial: `{symbol}` changed and is missing");
                    }
                    return None;
                }
                changed.push(name.clone());
            }
            let head = if old == key { *head } else { !*head };
            self.items
                .insert(symbol.clone(), (name.clone(), *key, head));
        }
        Some(changed)
    }
}

/// What a split build leaves for the next: its plan, each
/// partition's object name, the partitions whose keys reached each body,
/// the instances and the written globals.
struct State {
    world: [u8; 32],
    plan: Plan,
    names: Vec<String>,
    seen_by: std::collections::HashMap<String, Vec<usize>>,
    items: std::collections::HashMap<String, (String, [u8; 32], u64)>,
    writable: std::collections::HashSet<String>,
    /// Each moved body's key when it moved.
    origin: std::collections::HashMap<String, [u8; 32]>,
}

/// An edit's partitions: the last state and which partitions it rebuilds.
struct Partial {
    state: State,
    dirty: Vec<bool>,
    /// The whole build's objects, when this build's instances are its.
    base: Option<Vec<String>>,
}

/// A `,`-joined partition list. An empty field is no partition, which a
/// sparse build writes for a promoted global no emitted partition
/// reached; reading it as one empty name dropped the whole plan.
fn seen_list(seen: &str, parts: usize) -> Option<Vec<usize>> {
    if seen.is_empty() {
        return Some(Vec::new());
    }
    seen.split(',')
        .map(|part| part.parse().ok().filter(|&part| part < parts))
        .collect()
}

const STATE: &str = "plan.txt";

/// No partial module, and why (`SHIBA_LLVM_TIME`).
fn whole<T>(why: &str) -> Option<T> {
    if llvm_timing() {
        eprintln!("  llvm partial: whole, {why}");
    }
    None
}
const STATE_FORMAT: &str = "shiba-llvm-plan 3";

fn unhex(text: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if text.len() != 64 {
        return None;
    }
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(at * 2..at * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

impl State {
    /// The state a whole build leaves.
    fn record(
        plan: Plan,
        record: &Record<'_>,
        names: Vec<Option<String>>,
        seen: &[Option<Vec<Seen>>],
    ) -> Option<State> {
        let mut state = State {
            world: record.world,
            plan,
            names: names.into_iter().collect::<Option<Vec<String>>>()?,
            seen_by: std::collections::HashMap::new(),
            items: record.items.clone(),
            writable: std::collections::HashSet::new(),
            origin: std::collections::HashMap::new(),
        };
        state.note(seen);
        Some(state)
    }

    /// This edit's state: the last one with the rebuilt partitions' names
    /// and reach, and this build's instances.
    fn update(
        mut self,
        record: &Record<'_>,
        dirty: &[bool],
        names: Vec<Option<String>>,
        seen: &[Option<Vec<Seen>>],
    ) -> Option<State> {
        for (part, name) in names.into_iter().enumerate() {
            if dirty[part] {
                *self.names.get_mut(part)? = name?;
            }
        }
        for parts in self.seen_by.values_mut() {
            parts.retain(|&part| !dirty[part]);
        }
        self.note(seen);
        self.items.clone_from(&record.items);
        Some(self)
    }

    fn note(&mut self, seen: &[Option<Vec<Seen>>]) {
        for (part, reached) in seen.iter().enumerate() {
            for item in reached.iter().flatten() {
                if item.kind == ChunkKind::Global {
                    if item.writable {
                        self.writable.insert(item.name.clone());
                    }
                    self.seen_by
                        .entry(item.name.clone())
                        .or_default()
                        .push(part);
                } else if self
                    .plan
                    .functions
                    .get(&item.name)
                    .is_some_and(|placed| placed.part != part)
                {
                    self.seen_by
                        .entry(item.name.clone())
                        .or_default()
                        .push(part);
                }
            }
        }
    }

    fn text(&self) -> Option<String> {
        use std::fmt::Write as _;
        let clean = |name: &str| !name.contains(['\t', '\n']);
        let mut out = format!(
            "{STATE_FORMAT}\n{}\n{}\n",
            hex(&self.world),
            self.plan.count
        );
        let load: Vec<String> = self.plan.load.iter().map(u64::to_string).collect();
        let _ = writeln!(out, "{}", load.join(" "));
        let _ = writeln!(out, "{}", self.names.join(" "));
        let mut functions: Vec<_> = self.plan.functions.iter().collect();
        functions.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for (name, placed) in functions {
            if !clean(name) {
                return None;
            }
            let seen: Vec<String> = self
                .seen_by
                .get(name)
                .into_iter()
                .flatten()
                .map(usize::to_string)
                .collect();
            let _ = writeln!(
                out,
                "F\t{name}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                placed.part,
                u8::from(placed.import),
                u8::from(placed.local),
                seen.join(","),
                placed.weight,
                placed.home,
                u8::from(placed.home_local)
            );
        }
        let mut items: Vec<_> = self.items.iter().collect();
        items.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for (symbol, (name, key, head)) in items {
            if !clean(symbol) || !clean(name) {
                return None;
            }
            let _ = writeln!(out, "I\t{symbol}\t{name}\t{}\t{head:016x}", hex(key));
        }
        let mut writable: Vec<_> = self.writable.iter().collect();
        writable.sort_unstable();
        for name in writable {
            if !clean(name) {
                return None;
            }
            let _ = writeln!(out, "G\t{name}");
        }
        // The partitions each global was reached from.
        let mut globals: Vec<_> = self
            .seen_by
            .iter()
            .filter(|(name, _)| !self.plan.functions.contains_key(*name))
            .collect();
        globals.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for (name, parts) in globals {
            if !clean(name) {
                return None;
            }
            let parts: Vec<String> = parts.iter().map(usize::to_string).collect();
            let _ = writeln!(out, "V\t{name}\t{}", parts.join(","));
        }
        let mut origin: Vec<_> = self.origin.iter().collect();
        origin.sort_unstable();
        for (name, key) in origin {
            let _ = writeln!(out, "O\t{name}\t{}", hex(key));
        }
        Some(out)
    }

    /// Write the state beside the objects; a state that cannot be written
    /// is removed, so the next build is whole.
    /// With the module's declarations, which a sparse build starts from.
    fn save(state: Option<State>, cache: &crate::Cache, decls: Option<&MemoryBuffer>) {
        let path = cache.dir.join(STATE);
        let decls_path = cache.dir.join(DECLS);
        let write = |path: &std::path::Path, bytes: &[u8]| {
            let temp = path.with_extension(format!("tmp{}", std::process::id()));
            let done = std::fs::write(&temp, bytes).is_ok() && std::fs::rename(&temp, path).is_ok();
            if !done {
                let _ = std::fs::remove_file(&temp);
                let _ = std::fs::remove_file(path);
            }
            done
        };
        let _ = std::fs::remove_file(&decls_path);
        let Some(text) = state.as_ref().and_then(State::text) else {
            let _ = std::fs::remove_file(&path);
            return;
        };
        if write(&path, text.as_bytes()) {
            if let Some(decls) = decls {
                write(&decls_path, decls.as_slice());
            }
        }
    }

    /// The last build's state, when it was made with the same options and
    /// the same world.
    fn load(record: &Record<'_>, options: &Options) -> Option<State> {
        let text = std::fs::read_to_string(record.cache.dir.join(STATE)).ok()?;
        let mut lines = text.lines();
        if lines.next()? != STATE_FORMAT || unhex(lines.next()?)? != record.world {
            return whole("another world");
        }
        let count: usize = lines.next()?.parse().ok()?;
        if split_request().is_some_and(|asked| asked != count) || count == 0 {
            return None;
        }
        let load: Vec<u64> = lines
            .next()?
            .split(' ')
            .map(|word| word.parse().ok())
            .collect::<Option<_>>()?;
        let names: Vec<String> = lines.next()?.split(' ').map(String::from).collect();
        let parts = names.len();
        if load.len() != parts || !(parts == count || parts == count + 1) {
            return None;
        }
        let mut state = State {
            world: record.world,
            plan: Plan {
                count,
                functions: std::collections::HashMap::new(),
                load,
            },
            names,
            seen_by: std::collections::HashMap::new(),
            items: std::collections::HashMap::new(),
            writable: std::collections::HashSet::new(),
            origin: std::collections::HashMap::new(),
        };
        let _ = options;
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields[..] {
                ["F", name, part, import, local, seen, weight, home, home_local] => {
                    let part: usize = part.parse().ok().filter(|&part| part < parts)?;
                    let placed = Placed {
                        part,
                        import: import == "1",
                        local: local == "1",
                        weight: weight.parse().ok()?,
                        home: home.parse().ok().filter(|&home| home < count)?,
                        home_local: home_local == "1",
                    };
                    let reached = seen_list(seen, parts)?;
                    if !reached.is_empty() {
                        state.seen_by.insert(name.to_string(), reached);
                    }
                    state.plan.functions.insert(name.to_string(), placed);
                }
                ["I", symbol, name, key, head] => {
                    let head = u64::from_str_radix(head, 16).ok()?;
                    state
                        .items
                        .insert(symbol.to_string(), (name.to_string(), unhex(key)?, head));
                }
                ["G", name] => {
                    state.writable.insert(name.to_string());
                }
                ["V", name, seen] => {
                    let parts = seen_list(seen, parts)?;
                    state.seen_by.insert(name.to_string(), parts);
                }
                ["O", name, key] => {
                    state.origin.insert(name.to_string(), unhex(key)?);
                }
                _ => return None,
            }
        }
        Some(state)
    }

    /// The partitions this build's instances change, or `None` when the
    /// last plan does not fit them or most partitions change.
    fn dirty(mut self, record: &Record<'_>, _options: &Options) -> Option<Partial> {
        if record.items.len() != self.items.len() {
            return whole("other instances");
        }
        let mut dirty = self.place_edits(record);
        for (symbol, (name, key, head)) in &record.items {
            let Some((old_name, old_key, old_head)) = self.items.get(symbol) else {
                return whole("a new instance");
            };
            if old_name != name {
                return whole("a renamed body");
            }
            let reached = self.seen_by.get(name).map_or(&[][..], Vec::as_slice);
            // A vtable's head is whether its closure keeps its environment.
            if old_key != key || (name.is_empty() && old_head != head) {
                // A vtable: every partition that copies it, and its call shim.
                if name.is_empty() {
                    for &part in self.seen_by.get(symbol).into_iter().flatten() {
                        dirty[part] = true;
                    }
                    let shim = format!("{symbol}::call");
                    if let Some(placed) = self.plan.functions.get(&shim) {
                        dirty[placed.part] = true;
                        if placed.import {
                            for &part in self.seen_by.get(&shim).into_iter().flatten() {
                                dirty[part] = true;
                            }
                        }
                    }
                } else if let Some(placed) = self.plan.functions.get(name) {
                    dirty[placed.part] = true;
                    if placed.import {
                        for &part in reached {
                            dirty[part] = true;
                        }
                    }
                }
            }
            if old_head != head {
                for &part in reached {
                    dirty[part] = true;
                }
            }
        }
        for (part, name) in self.names.iter().enumerate() {
            let pieces = piece_files(name);
            if !pieces
                .iter()
                .all(|file| record.cache.dir.join(file).is_file())
            {
                dirty[part] = true;
            }
        }
        let rebuilt = dirty.iter().filter(|&&dirty| dirty).count();
        if rebuilt * 2 > self.plan.count {
            return whole("most partitions change");
        }
        if llvm_timing() {
            eprintln!(
                "  llvm partial: {rebuilt} of {} partitions",
                self.plan.count
            );
        }
        let base = std::fs::read_to_string(record.cache.dir.join(BASE)).ok();
        let base = base.and_then(|text| {
            let mut lines = text.lines();
            (lines.next()? == items_print(&record.items)).then_some(())?;
            let names: Vec<String> = lines.map(String::from).collect();
            (names.len() == self.plan.count).then_some(names)
        });
        Some(Partial {
            state: self,
            dirty,
            base,
        })
    }

    /// Move the bodies this edit changed, when they are a small share
    /// of their partition, into an edit partition of their own, so the next
    /// edit of them rebuilds only that; a moved body whose key is back to
    /// the one it moved with goes home, so a revert rebuilds the whole
    /// build's partition. The partitions whose bodies moved, both ways, are
    /// dirty.
    fn place_edits(&mut self, record: &Record<'_>) -> Vec<bool> {
        let count = self.plan.count;
        let edit = count;
        let mut now: std::collections::HashMap<&str, &[u8; 32]> = std::collections::HashMap::new();
        let mut last: std::collections::HashMap<&str, &[u8; 32]> = std::collections::HashMap::new();
        for (symbol, (name, key, _)) in &record.items {
            if let (false, Some((_, old, _))) = (name.is_empty(), self.items.get(symbol)) {
                now.insert(name, key);
                last.insert(name, old);
            }
        }
        let mut moved: Vec<Vec<&str>> = vec![Vec::new(); count];
        for (name, placed) in &self.plan.functions {
            let stays = if placed.part == edit {
                self.origin.get(name) != now.get(name.as_str()).copied()
            } else {
                now.get(name.as_str()) != last.get(name.as_str())
                    && !placed.import
                    && name.starts_with("_S")
                    && name.contains("::")
                    && !name.ends_with("::{untracked}")
            };
            if stays {
                moved[placed.home].push(name);
            }
        }
        let weight = |names: &[&str]| -> u64 {
            names
                .iter()
                .map(|name| self.plan.functions[*name].weight)
                .sum()
        };
        for (part, names) in moved.iter_mut().enumerate() {
            if weight(names) * EDIT_SHARE > self.plan.load[part] {
                names.clear();
            }
        }
        let total: u64 = self.plan.load[..count].iter().sum();
        let edited: u64 = moved.iter().map(|names| weight(names)).sum();
        if edited * 2 * count as u64 > total {
            moved.iter_mut().for_each(Vec::clear);
        }
        let moved: Vec<std::collections::HashSet<String>> = moved
            .into_iter()
            .map(|names| names.into_iter().map(String::from).collect())
            .collect();
        let mut dirty = vec![false; count];
        for (name, placed) in &mut self.plan.functions {
            let home = placed.home;
            let stays = moved[home].contains(name);
            if stays != (placed.part == edit) {
                dirty[home] = true;
                if stays {
                    let key = last.get(name.as_str()).map_or([0; 32], |key| **key);
                    self.origin.insert(name.clone(), key);
                } else {
                    self.origin.remove(name);
                }
            }
            if stays {
                placed.part = edit;
                placed.local = false;
            } else {
                placed.part = home;
                if moved[home].is_empty() {
                    placed.local = placed.home_local;
                }
            }
        }
        let edited: u64 = moved
            .iter()
            .flatten()
            .map(|name| self.plan.functions[name].weight)
            .sum();
        let changed = dirty.iter().any(|&dirty| dirty);
        let name = self.names.get(edit).cloned().unwrap_or_default();
        self.plan.load.truncate(count);
        self.names.truncate(count);
        if moved.iter().any(|names| !names.is_empty()) {
            if llvm_timing() {
                let bodies = moved
                    .iter()
                    .map(std::collections::HashSet::len)
                    .sum::<usize>();
                eprintln!("  llvm partial: {bodies} bodies in the edit partition");
            }
            self.plan.load.push(edited);
            self.names.push(name);
            dirty.push(changed);
        } else {
            for parts in self.seen_by.values_mut() {
                parts.retain(|&part| part < count);
            }
        }
        dirty
    }
}

impl Partial {
    /// What the rebuilt partitions reached last time: their bodies,
    /// what they copied or named, and each such vtable's call shim.
    fn needed(&self) -> std::collections::HashSet<&str> {
        let mut needed: std::collections::HashSet<&str> = self
            .state
            .plan
            .functions
            .iter()
            .filter(|(_, placed)| self.dirty[placed.part])
            .map(|(name, _)| name.as_str())
            .collect();
        for (name, parts) in &self.state.seen_by {
            if parts.iter().any(|&part| self.dirty[part]) {
                needed.insert(name);
            }
        }
        // A vtable's call shim is made with it.
        let shims: Vec<&str> = needed
            .iter()
            .filter_map(|name| name.strip_suffix("::call"))
            .collect();
        needed.extend(shims);
        needed
    }

    /// Whether the partial module holds all the rebuilt partitions need, as
    /// the last plan placed it: every body they define, a copy of every body
    /// they inline, nothing of ours the plan does not place, and no written
    /// global the last build had not.
    fn complete(
        &self,
        module: &Module<'_>,
        seen: &[Option<Vec<Seen>>],
        ours: &dyn Fn(&str) -> bool,
    ) -> bool {
        let functions = &self.state.plan.functions;
        for (name, placed) in functions {
            if !self.dirty[placed.part] {
                continue;
            }
            // A body lowering makes on the way, at a place that depends on
            // what else was emitted.
            let defined = module
                .get_function(name)
                .is_some_and(|function| function.count_basic_blocks() > 0);
            if name.ends_with("::{untracked}") || !defined {
                return false;
            }
        }
        // A body local to another partition cannot be named from this one.
        let reachable =
            |placed: &Placed, part: usize| placed.part == part || placed.import || !placed.local;
        for (part, reached) in seen.iter().enumerate() {
            for item in reached.iter().flatten() {
                let fits = match item.kind {
                    ChunkKind::Define => functions
                        .get(&item.name)
                        .is_some_and(|placed| reachable(placed, part)),
                    ChunkKind::Declare => match functions.get(&item.name) {
                        Some(placed) => !placed.import && reachable(placed, part),
                        None => !ours(&item.name),
                    },
                    ChunkKind::Global => !item.writable || self.state.writable.contains(&item.name),
                };
                if !fits {
                    if llvm_timing() {
                        eprintln!("  llvm partial: `{}` is not in the last plan", item.name);
                    }
                    return false;
                }
            }
        }
        true
    }
}

/// Moves whole units off any partition over 1.25x the mean onto the lightest
/// (heaviest unit that still lowers the maximum, ties by hash); returns the loads.
fn balance(
    keyed: &mut std::collections::HashMap<String, (u64, usize)>,
    count: usize,
    total: u64,
) -> Vec<u64> {
    // Comparisons count in 1/32 of a mean partition, so a small edit rarely
    // changes a choice. Loads sum exact weights (summing each unit's
    // rounded-down weight lost the small units, so a partition of many
    // read as light).
    let step = (total / count as u64 / 32).max(1);
    let mut load = vec![0u64; count];
    for (weight, part) in keyed.values() {
        load[*part] += weight;
    }
    let mut order: Vec<(String, u64)> = keyed
        .iter()
        .map(|(unit, (weight, _))| (unit.clone(), *weight))
        .collect();
    order.sort_by_key(|(unit, weight)| {
        (
            std::cmp::Reverse(weight / step),
            stable_hash(unit.as_bytes()),
        )
    });
    let cap = total / count as u64 * 5 / 4 / step;
    for _ in 0..order.len() {
        let (high, light) = (0..count).fold((0, 0), |(high, light), part| {
            (
                if load[part] > load[high] { part } else { high },
                if load[part] < load[light] {
                    part
                } else {
                    light
                },
            )
        });
        if load[high] / step <= cap {
            break;
        }
        let Some((unit, weight)) = order.iter().find(|(unit, weight)| {
            keyed[unit].1 == high && (load[light] + weight) / step < load[high] / step
        }) else {
            break;
        };
        load[high] -= weight;
        load[light] += weight;
        if let Some(slot) = keyed.get_mut(unit.as_str()) {
            slot.1 = light;
        }
    }
    load
}

/// `chained[i]` (function `i`'s unit through single-caller chains), or its
/// own key `own(i)` when the unit outweighs `heavy`: a unit's lightest
/// members stay while they fit under `heavy`, the rest go on their own (a
/// test binary's runners each call many tests once).
fn unchain(
    weights: &[u64],
    chained: Vec<String>,
    own: impl Fn(usize) -> String,
    heavy: u64,
) -> Vec<String> {
    let mut members: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (index, unit) in chained.iter().enumerate() {
        members.entry(unit.as_str()).or_default().push(index);
    }
    let mut detached = vec![false; chained.len()];
    for list in members.values_mut() {
        if list.iter().map(|&index| weights[index]).sum::<u64>() <= heavy {
            continue;
        }
        list.sort_by_key(|&index| (weights[index], index));
        let mut kept = 0u64;
        for &index in list.iter() {
            if kept + weights[index] <= heavy {
                kept += weights[index];
            } else {
                detached[index] = true;
            }
        }
    }
    chained
        .into_iter()
        .enumerate()
        .map(|(index, unit)| if detached[index] { own(index) } else { unit })
        .collect()
}

/// FNV-1a: the same on every host and in every build of the compiler.
fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The module a symbol belongs to (`…::a::b` of `…::a::b::f::<hash>` and of
/// `…::a::b::{impl T}::f::<hash>`); `None` for drop glue and vtable shims.
fn group_of(name: &str) -> Option<&str> {
    let mut cut = name.len();
    if let Some(at) = name.find("::{") {
        cut = at;
    } else {
        for _ in 0..2 {
            cut = name[..cut].rfind("::").unwrap_or(0);
        }
    }
    let group = &name[..cut];
    group.contains("::").then_some(group)
}

/// The functions whose bodies use `function`, or `None` when something
/// else (a vtable, another constant) holds its address.
fn users_of(function: FunctionValue<'_>) -> Option<Vec<String>> {
    use inkwell::llvm_sys::core as llvm;
    let mut users: Vec<String> = Vec::new();
    // SAFETY: the use list of a live function; an instruction has a block
    // and a block a function.
    unsafe {
        let mut at = llvm::LLVMGetFirstUse(function.as_value_ref());
        while !at.is_null() {
            let user = llvm::LLVMGetUser(at);
            if llvm::LLVMIsAInstruction(user).is_null() {
                return None;
            }
            let holder = llvm::LLVMGetBasicBlockParent(llvm::LLVMGetInstructionParent(user));
            let mut len = 0usize;
            let name = llvm::LLVMGetValueName2(holder, &raw mut len);
            let name = std::slice::from_raw_parts(name.cast::<u8>(), len);
            let name = std::str::from_utf8(name).ok()?;
            if users.last().is_none_or(|last| last != name) {
                users.push(name.to_string());
            }
            at = llvm::LLVMGetNextUse(at);
        }
    }
    users.sort_unstable();
    users.dedup();
    Some(users)
}

/// Instructions that survive `mem2reg`: unoptimized IR spills every local.
fn weight_of(function: FunctionValue<'_>) -> u64 {
    use inkwell::values::InstructionOpcode;
    let mut weight = 0u64;
    for block in function.get_basic_blocks() {
        for inst in block.get_instructions() {
            if !matches!(
                inst.get_opcode(),
                InstructionOpcode::Alloca | InstructionOpcode::Load | InstructionOpcode::Store
            ) {
                weight += 1;
            }
        }
    }
    weight
}

/// Each defined function's direct callers.
fn callers_of(module: &Module<'_>) -> std::collections::HashMap<String, Vec<String>> {
    use inkwell::llvm_sys::core as llvm;
    use inkwell::values::InstructionOpcode;
    let mut out: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for function in module.get_functions() {
        let Ok(name) = function.get_name().to_str() else {
            continue;
        };
        for block in function.get_basic_blocks() {
            for inst in block.get_instructions() {
                if !matches!(
                    inst.get_opcode(),
                    InstructionOpcode::Call | InstructionOpcode::Invoke
                ) {
                    continue;
                }
                // SAFETY: a call's called operand.
                let callee = unsafe {
                    let callee = llvm::LLVMGetCalledValue(inst.as_value_ref());
                    if callee.is_null() || llvm::LLVMIsAFunction(callee).is_null() {
                        continue;
                    }
                    let mut len = 0usize;
                    let text = llvm::LLVMGetValueName2(callee, &raw mut len);
                    std::slice::from_raw_parts(text.cast::<u8>(), len)
                };
                if let Ok(callee) = std::str::from_utf8(callee) {
                    out.entry(callee.to_string())
                        .or_default()
                        .push(name.to_string());
                }
            }
        }
    }
    out
}

/// How the module is cut up, or `None` when one object is the right thing:
/// `lto = "fat"`, a library, an unoptimized build, or a module below
/// [`SPLIT_FLOOR`]. `SHIBA_LLVM_SPLIT=<n>` overrides all of it.
fn plan_partitions(module: &Module<'_>, options: &Options) -> Option<Plan> {
    let asked = split_request();
    if asked.is_some_and(|count| count < 2) {
        return None;
    }
    let splits = options.lto && !options.whole && options.is_program && options.optimize;
    if asked.is_none() && !splits {
        return None;
    }
    let limit = import_limit();
    let never: Vec<u32> = ["noinline", "optnone", "cold"]
        .iter()
        .map(|name| inkwell::attributes::Attribute::get_named_enum_kind_id(name))
        .collect();
    // `SHIBA_LLVM_IMPORT` asks for the flat rule.
    let flat = std::env::var("SHIBA_LLVM_IMPORT").is_ok();
    let mut sized: Vec<(String, u64, bool)> = Vec::new();
    let mut total = 0u64;
    for function in module.get_functions() {
        if function.count_basic_blocks() == 0
            || function.get_linkage() == Linkage::AvailableExternally
        {
            continue;
        }
        let Ok(name) = function.get_name().to_str() else {
            return None;
        };
        let weight = weight_of(function);
        let kept_out = name == ENTRY
            || never.iter().any(|&kind| {
                function
                    .get_enum_attribute(inkwell::attributes::AttributeLoc::Function, kind)
                    .is_some()
            });
        total += weight;
        sized.push((name.to_string(), weight, weight <= limit && !kept_out));
    }
    if llvm_timing() {
        eprintln!("  llvm module: {} functions, weight {total}", sized.len());
    }
    // The count follows the module, never the host: the objects are part of
    // the build's output. A power of two, so growth rarely moves it. Rounded
    // up, not down: the module's weight over `PART_WEIGHT` is how many
    // partitions it is worth, and the partition an edit rebuilds is one of
    // them, so the extra ones buy edit latency with clean-build work.
    let count = match asked {
        Some(count) => count,
        None if total < SPLIT_FLOOR => return None,
        None => ((total / PART_WEIGHT).max(1) as usize)
            .next_power_of_two()
            .clamp(MIN_PARTS, MAX_PARTS),
    };
    // A module's functions are built together, so its private helpers stay
    // private; one heavier than an average partition is spread by function.
    let mut groups: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for (name, weight, _) in &sized {
        if let Some(group) = group_of(name) {
            *groups.entry(group).or_default() += weight;
        }
    }
    let heavy = total / count as u64;
    let key_of = |name: &str| -> String {
        match group_of(name) {
            Some(group) if groups[group] <= heavy => group.to_string(),
            _ => name.to_string(),
        }
    };
    let known: std::collections::HashSet<&str> = sized.iter().map(|(n, _, _)| n.as_str()).collect();
    let mut users: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for function in module.get_functions() {
        let Some(name) = function.get_name().to_str().ok() else {
            continue;
        };
        if !known.contains(name) || !is_local(function.get_linkage()) {
            continue;
        }
        if let Some(found) = users_of(function) {
            users.insert(name.to_string(), found);
        }
    }
    // A function one other body calls goes where its caller is: the whole
    // module would inline it there whatever its size. So the unit placed is
    // the key of the chain's end.
    let unit_of = |name: &str| -> String {
        let mut at = name;
        for _ in 0..8 {
            match users.get(at).map(Vec::as_slice) {
                Some([only]) if only != at && known.contains(only.as_str()) => at = only,
                _ => break,
            }
        }
        key_of(at)
    };
    // A chain unit heavier than a mean partition (a test binary's
    // runners each call many tests once) is split back into its members.
    let chained = unchain(
        &sized
            .iter()
            .map(|(_, weight, _)| *weight)
            .collect::<Vec<_>>(),
        sized.iter().map(|(name, _, _)| unit_of(name)).collect(),
        |index| key_of(&sized[index].0),
        heavy,
    );
    // Hash placement keeps a unit put across edits; `balance` then moves
    // units only off an overfull partition.
    let mut keyed: std::collections::HashMap<String, (u64, usize)> =
        std::collections::HashMap::new();
    let mut units: Vec<String> = Vec::with_capacity(sized.len());
    for ((_, weight, _), unit) in sized.iter().zip(chained) {
        let slot = keyed
            .entry(unit.clone())
            .or_insert_with_key(|unit| (0, (stable_hash(unit.as_bytes()) % count as u64) as usize));
        slot.0 += weight;
        units.push(unit);
    }
    let load = balance(&mut keyed, count, total);
    let mut functions = std::collections::HashMap::new();
    for ((name, weight, import), unit) in sized.iter().zip(&units) {
        let part = keyed[unit].1;
        let placed = Placed {
            part,
            import: *import,
            local: false,
            weight: *weight,
            home: part,
            home_local: false,
        };
        functions.insert(name.clone(), placed);
    }
    // A body over `IMPORT_SMALL` that callers in more than
    // `IMPORT_FAN` other partitions call is not copied: an edit to it would
    // rebuild each of them.
    if !flat {
        let callers = callers_of(module);
        let mut wide: Vec<String> = Vec::new();
        for (name, placed) in &functions {
            if !placed.import || placed.weight <= IMPORT_SMALL {
                continue;
            }
            let mut parts: Vec<usize> = callers
                .get(name)
                .into_iter()
                .flatten()
                .filter_map(|caller| functions.get(caller).map(|caller| caller.part))
                .filter(|&part| part != placed.part)
                .collect();
            parts.sort_unstable();
            parts.dedup();
            if parts.len() > IMPORT_FAN {
                wide.push(name.clone());
            }
        }
        if llvm_timing() {
            eprintln!("  llvm import: {} wide bodies not copied", wide.len());
        }
        for name in wide {
            if let Some(placed) = functions.get_mut(&name) {
                placed.import = false;
            }
        }
    }
    // A function only its own partition calls, from bodies no other
    // partition copies, keeps its internal linkage there.
    let mut locals: Vec<&String> = Vec::new();
    for (name, found) in &users {
        let part = functions[name].part;
        let inside = |user: &String| {
            functions
                .get(user)
                .is_some_and(|user| user.part == part && !user.import)
        };
        if found.iter().all(inside) {
            locals.push(name);
        }
    }
    for name in locals {
        if let Some(placed) = functions.get_mut(name) {
            placed.local = true;
        }
    }
    for placed in functions.values_mut() {
        placed.home = placed.part;
        placed.home_local = placed.local;
    }
    if llvm_timing() {
        eprintln!("  llvm loads: {load:?}");
    }
    Some(Plan {
        count,
        functions,
        load,
    })
}

/// Give compiler-made constants short names that depend only on what they
/// hold: a `loc.<path>:<line>:<col>` costs more in the symbol table than its
/// record, and a counter (`cdata.7`) would move with an edit elsewhere.
fn name_constants(module: &Module<'_>) {
    let globals: Vec<GlobalValue<'_>> = module.get_globals().collect();
    for global in globals {
        if global.is_declaration() {
            continue;
        }
        let name = global.get_name().to_bytes().to_vec();
        let made = [&b"loc."[..], b"cstr."]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        let hash = if made {
            stable_hash(&name)
        } else if name.is_empty() || name.starts_with(b"cdata") || name.starts_with(b"str.") {
            // By content: `str.<hash>.<n>` numbers in emission order what
            // it could not compare (an empty string). An inner record is made, and so renamed, before its holder.
            let Some(init) = global.get_initializer() else {
                continue;
            };
            stable_hash(init.print_to_string().to_bytes())
        } else {
            continue;
        };
        let name = format!("shiba.k.{hash:016x}");
        // Two bodies made the same record: one global, whichever bodies a
        // partial module emits.
        if let Some(held) = module.get_global(&name) {
            let text = |global: GlobalValue<'_>| {
                global
                    .get_initializer()
                    .map(|init| init.print_to_string().to_string())
            };
            let same = text(held) == text(global)
                && held.get_alignment() == global.get_alignment()
                && held.get_linkage() == global.get_linkage()
                && held.is_constant() == global.is_constant();
            if same {
                global
                    .as_pointer_value()
                    .replace_all_uses_with(held.as_pointer_value());
                // SAFETY: nothing uses it any more.
                unsafe { global.delete() };
                continue;
            }
        }
        global.set_name(&name);
    }
}

/// Recreate every global in name order: lowering adds them in the order
/// bodies first name them, which depends on what a build emitted.
fn sort_globals(module: &Module<'_>) {
    use inkwell::llvm_sys::core as llvm;
    let mut globals: Vec<GlobalValue<'_>> = module
        .get_globals()
        .filter(|global| !global.get_name().to_bytes().starts_with(b"llvm."))
        .collect();
    globals.sort_by(|a, b| a.get_name().cmp(b.get_name()));
    for global in globals {
        let old = global.as_value_ref();
        let name = global.get_name().to_owned();
        // SAFETY: `old` is a live global of `module`; the copy has its type
        // and properties, takes its uses, and `old` is deleted with none left.
        unsafe {
            let new = llvm::LLVMAddGlobalInAddressSpace(
                module.as_mut_ptr(),
                llvm::LLVMGlobalGetValueType(old),
                c"".as_ptr(),
                llvm::LLVMGetPointerAddressSpace(llvm::LLVMTypeOf(old)),
            );
            let init = llvm::LLVMGetInitializer(old);
            if !init.is_null() {
                llvm::LLVMSetInitializer(new, init);
            }
            llvm::LLVMSetLinkage(new, llvm::LLVMGetLinkage(old));
            llvm::LLVMSetVisibility(new, llvm::LLVMGetVisibility(old));
            llvm::LLVMSetGlobalConstant(new, llvm::LLVMIsGlobalConstant(old));
            llvm::LLVMSetAlignment(new, llvm::LLVMGetAlignment(old));
            llvm::LLVMSetUnnamedAddress(new, llvm::LLVMGetUnnamedAddress(old));
            llvm::LLVMSetThreadLocalMode(new, llvm::LLVMGetThreadLocalMode(old));
            llvm::LLVMSetExternallyInitialized(new, llvm::LLVMIsExternallyInitialized(old));
            llvm::LLVMSetDLLStorageClass(new, llvm::LLVMGetDLLStorageClass(old));
            let section = llvm::LLVMGetSection(old);
            if !section.is_null() && *section != 0 {
                llvm::LLVMSetSection(new, section);
            }
            let comdat = inkwell::llvm_sys::comdat::LLVMGetComdat(old);
            if !comdat.is_null() {
                inkwell::llvm_sys::comdat::LLVMSetComdat(new, comdat);
            }
            llvm::LLVMReplaceAllUsesWith(old, new);
            llvm::LLVMDeleteGlobal(old);
            llvm::LLVMSetValueName2(new, name.as_ptr(), name.as_bytes().len());
        }
    }
}

/// Write one object per partition. The keys come first, from the whole
/// module's text, so a reused partition is never cut or parsed; the missed
/// ones are cut from the module by halves (`grow`).
fn write_partitions(
    plan: &Plan,
    module: &Module<'_>,
    options: &Options,
    triple: &TargetTriple,
    partial: Option<(&Partial, Ours<'_>)>,
) -> Result<Option<Written>, String> {
    name_constants(module);
    let timing = llvm_timing();
    let started = std::time::Instant::now();
    let threads = match options.threads {
        0 => std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
        asked => asked,
    }
    .clamp(1, plan.parts());
    // A partial module keys only the partitions it rebuilds; the
    // others keep the last build's names.
    let keyed: Vec<usize> = (0..plan.parts())
        .filter(|&part| partial.is_none_or(|(reuse, _)| reuse.dirty[part]))
        .collect();
    let mut names: Vec<Option<String>> = vec![None; plan.parts()];
    let mut seen: Vec<Option<Vec<Seen>>> = (0..plan.parts()).map(|_| None).collect();
    if let Some(cache) = &options.cache {
        let keys = partition_keys(module, plan, cache, options, threads, &keyed);
        for (&part, (name, reached)) in keyed.iter().zip(keys) {
            names[part] = name;
            seen[part] = Some(reached);
        }
    }
    let mut pieces = vec![1; plan.parts()];
    if let Some((reuse, ours)) = partial {
        if !reuse.complete(module, &seen, ours) {
            return Ok(None);
        }
        for (part, name) in names.iter_mut().enumerate() {
            if !reuse.dirty[part] {
                *name = reuse.state.names.get(part).cloned();
            }
        }
        // A dirty partition is a whole build's 1/count; its pieces
        // build at once. The edit partition is small already.
        let cache = options.cache.as_ref();
        let mut building: Vec<usize> = Vec::new();
        for part in (0..plan.count).filter(|&part| reuse.dirty[part]) {
            // A revert links the whole build's objects again.
            let base = reuse.base.as_ref().and_then(|base| base.get(part));
            if let Some((name, cache)) = base.zip(cache) {
                if cache.dir.join(name).is_file() {
                    names[part] = Some(name.clone());
                    continue;
                }
            }
            let whole = names[part]
                .as_ref()
                .zip(cache)
                .is_some_and(|(name, cache)| cache.dir.join(name).is_file());
            if !whole {
                building.push(part);
            }
        }
        // As few pieces as keep every piece under one weight, so the
        // heaviest partition is not the critical path while light ones idle.
        // Equal counts made it one: a partition weighs 17k-190k on a large package.
        // The weight floor still keeps a piece worth its thread, and the
        // count follows the edit, never the host.
        let budget = EDIT_THREADS.max(building.len());
        let mut low = 1;
        let mut high = building
            .iter()
            .map(|&part| plan.load[part])
            .max()
            .unwrap_or(1)
            .max(1);
        while low < high {
            let target = low + (high - low) / 2;
            let wanted: usize = building
                .iter()
                .map(|&part| {
                    let load = plan.load[part];
                    usize::try_from(load.div_ceil(target))
                        .unwrap_or(EDIT_PIECES)
                        .clamp(1, EDIT_PIECES)
                })
                .sum();
            if wanted <= budget {
                high = target;
            } else {
                low = target + 1;
            }
        }
        for &part in &building {
            let load = plan.load[part];
            pieces[part] = usize::try_from(load.div_ceil(low))
                .unwrap_or(EDIT_PIECES)
                .clamp(1, EDIT_PIECES)
                .min(usize::try_from(load / piece_weight()).unwrap_or(EDIT_PIECES))
                .max(1);
        }
        for &part in &building {
            if pieces[part] > 1 {
                if let Some(name) = &mut names[part] {
                    *name = format!("{}.s{}.o", name.trim_end_matches(".o"), pieces[part]);
                }
            }
        }
        if timing {
            for &part in &building {
                eprintln!(
                    "  llvm edit: part[{part}] load {} pieces {}",
                    plan.load[part], pieces[part]
                );
            }
        }
    }
    let mut slots: Vec<Option<Result<Vec<Built>, String>>> =
        (0..plan.parts()).map(|_| None).collect();
    let mut missed: Vec<usize> = Vec::new();
    let mut fetched = 0usize;
    // The rest of codegen is optimizing and writing these units.
    shiba_diag::progress::count("units", plan.parts(), 0.2, 1.0);
    for (index, name) in names.iter().enumerate() {
        let found = match (&options.cache, name) {
            (Some(cache), Some(name)) => piece_files(name)
                .into_iter()
                .map(|file| {
                    // A file this checkout never built is taken from
                    // the shared store, and copied in for the next build.
                    let local = std::fs::read(cache.dir.join(&file))
                        .ok()
                        .filter(|bytes| !bytes.is_empty());
                    let bytes = local.or_else(|| {
                        let shared = cache.shared.as_ref()?;
                        let bytes = fetch_shared(shared, &file)?;
                        fetched += 1;
                        keep(cache, &file, &bytes, index);
                        Some(bytes)
                    })?;
                    Some(Built {
                        bytes,
                        reused: true,
                        file: Some(file),
                    })
                })
                .collect::<Option<Vec<Built>>>(),
            _ => None,
        };
        match found {
            Some(built) => {
                if timing {
                    eprintln!("  llvm part[{index}] reused");
                }
                slots[index] = Some(Ok(built));
                shiba_diag::progress::tick();
            }
            // A partition the partial module does not hold cannot be built.
            None if partial.is_some_and(|(reuse, _)| !reuse.dirty[index]) => return Ok(None),
            None => missed.push(index),
        }
    }
    if fetched > 0 && timing {
        eprintln!("  llvm shared: {fetched} objects");
    }
    if timing {
        eprintln!("  llvm keys: {:?}", started.elapsed());
    }
    if options.threads <= 2 {
        give_back_freed();
    }
    let shared = Shared {
        plan,
        options,
        triple,
        names: &names,
        pieces: &pieces,
        free: std::sync::Mutex::new(Free {
            threads,
            bytes: 0,
            budget: None,
        }),
        wake: std::sync::Condvar::new(),
        done: std::sync::Mutex::new(Vec::new()),
        live: std::sync::Mutex::new((0, 0)),
    };
    // Heaviest first: the first of each half is built where it is, unparsed.
    missed.sort_by_key(|&part| (std::cmp::Reverse(plan.load[part]), part));
    if !missed.is_empty() {
        std::thread::scope(|scope| {
            let permit = Permit::take(&shared, 0);
            let live = Live::new(&shared);
            let permit = grow(scope, &shared, Held::Root(module), missed, permit);
            // The count drops before the permit frees a child to parse.
            drop(live);
            drop(permit);
        });
    }
    let most_live = shared
        .live
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .1;
    if timing && most_live > 0 {
        eprintln!("  llvm live: {most_live} modules at most");
    }
    let done = shared
        .done
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (index, built) in done {
        // A panic's error comes last and wins.
        slots[index] = Some(built);
    }
    let built = slots
        .into_iter()
        .map(|slot| slot.unwrap_or_else(|| Err(String::from("a partition was never written"))))
        .collect::<Result<Vec<Vec<Built>>, String>>()?;
    let built = built.into_iter().flatten().collect();
    Ok(Some(Written {
        built,
        names,
        seen,
        #[cfg(test)]
        most_live,
    }))
}

/// Whether a name is one of this module's bodies or glue.
type Ours<'a> = &'a dyn Fn(&str) -> bool;

/// What [`write_partitions`] made: the objects, each partition's cache name,
/// and what each keyed partition's key reached.
struct Written {
    built: Vec<Built>,
    names: Vec<Option<String>>,
    seen: Vec<Option<Vec<Seen>>>,
    /// The most partition modules alive at once.
    #[cfg(test)]
    most_live: usize,
}

/// What the partition builders share.
struct Shared<'a> {
    plan: &'a Plan,
    options: &'a Options,
    triple: &'a TargetTriple,
    /// Each partition's cache file, when there is a cache.
    names: &'a [Option<String>],
    /// How many pieces each partition is built in.
    pieces: &'a [usize],
    /// Threads that may optimize at once, and bitcode bytes modules may hold.
    free: std::sync::Mutex<Free>,
    wake: std::sync::Condvar,
    done: std::sync::Mutex<Vec<(usize, Pieces)>>,
    /// Partition modules alive now, and the most at once.
    live: std::sync::Mutex<(usize, usize)>,
}

/// A partition's objects, one unless built in pieces.
type Pieces = Result<Vec<Built>, String>;

impl Shared<'_> {
    fn finish(&self, index: usize, built: Result<Vec<Built>, String>) {
        let mut done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        done.push((index, built));
        shiba_diag::progress::tick();
    }

    fn machine(&self) -> Result<TargetMachine, String> {
        let options = self.options;
        machine(
            self.triple,
            &options.target,
            options.optimize,
            options.target_cpu.as_deref(),
        )
    }
}

/// What [`Permit`]s may still take.
struct Free {
    threads: usize,
    /// Bytes left of `budget`; below 0 when a holder outgrew its guess.
    bytes: i64,
    /// The first bitcode written: the whole module's.
    budget: Option<i64>,
}

/// A thread of `Shared::free` and some of its bytes, given back when dropped
/// (a panic included). Each partition module holds one from before it
/// is parsed until its object is written, so at most `threads` modules are
/// alive at once. And they weigh at most about the whole module's
/// bitcode together. Holders never wait, so none deadlock.
struct Permit<'a> {
    shared: &'a Shared<'a>,
    weight: i64,
}

impl<'a> Permit<'a> {
    fn take(shared: &'a Shared<'a>, weight: i64) -> Self {
        let lock = shared.free.lock();
        let mut free = lock.unwrap_or_else(std::sync::PoisonError::into_inner);
        while free.threads == 0 || free.bytes < weight.min(free.budget.unwrap_or(0)) {
            free = shared
                .wake
                .wait(free)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        free.threads -= 1;
        free.bytes -= weight;
        Permit { shared, weight }
    }

    /// The module now weighs `bytes`, its last bitcode's size.
    fn weigh(&mut self, bytes: i64) {
        let lock = self.shared.free.lock();
        let mut free = lock.unwrap_or_else(std::sync::PoisonError::into_inner);
        if free.budget.is_none() {
            // Sized from the machine's memory (0: the whole module's).
            let percent = i64::from(self.shared.options.budget_percent).max(1);
            let budget = if self.shared.options.budget_percent == 0 {
                bytes
            } else {
                bytes.saturating_mul(percent) / 100
            };
            free.budget = Some(budget);
            free.bytes += budget;
        }
        free.bytes += self.weight - bytes;
        self.weight = bytes;
        self.shared.wake.notify_all();
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let lock = self.shared.free.lock();
        let mut free = lock.unwrap_or_else(std::sync::PoisonError::into_inner);
        free.threads += 1;
        free.bytes += self.weight;
        self.shared.wake.notify_all();
    }
}

/// Counts a partition module in `Shared::live` while alive.
struct Live<'a>(&'a Shared<'a>);

impl<'a> Live<'a> {
    fn new(shared: &'a Shared<'a>) -> Self {
        let mut live = shared
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        live.0 += 1;
        live.1 = live.1.max(live.0);
        Live(shared)
    }
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        self.0
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0 -= 1;
    }
}

/// A partition module: the caller's, or one parsed from bitcode, which is
/// dropped once its leaf is cloned.
enum Held<'r, 'c> {
    Root(&'r Module<'c>),
    Parsed(Module<'c>),
}

impl<'c> std::ops::Deref for Held<'_, 'c> {
    type Target = Module<'c>;
    fn deref(&self) -> &Module<'c> {
        match self {
            Held::Root(module) => module,
            Held::Parsed(module) => module,
        }
    }
}

/// A child's bitcode, moved to its thread uncopied.
struct Bitcode(MemoryBuffer<'static>);

// SAFETY: an LLVM memory buffer is plain owned bytes, tied to no context.
unsafe impl Send for Bitcode {}

/// Build `parts` from `module`, which defines at least their functions. One
/// partition is cut in place. More are first cut to their union, then half
/// go to a new thread as bitcode: each copy is at most half the module it
/// came from, so a clean build parses about `log2(count)` modules, not
/// `count`, and an edit that misses one partition parses only that one.
/// `permit` is the module's; a child takes its own before it parses,
/// so the modules alive at once are bounded by the permits. It is given
/// back to be dropped after the module's context.
fn grow<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    shared: &'env Shared<'env>,
    module: Held<'_, '_>,
    parts: Vec<usize>,
    mut permit: Permit<'env>,
) -> Permit<'env> {
    if let [index] = parts[..] {
        shared.finish(index, write_partition(module, shared, index));
        return permit;
    }
    // What one level of the halving costs a thread, so the split's share
    // of an edit can be read against its partitions' builds.
    let timing = llvm_timing();
    let at = std::sync::Mutex::new(std::time::Instant::now());
    let count = parts.len();
    let mark = |name: &str| {
        if timing {
            let mut at = at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let took = at.elapsed();
            *at = std::time::Instant::now();
            eprintln!("  llvm grow[{count}] {name}: {took:?}");
        }
    };
    keep_only(&module, shared.plan, &parts);
    mark("keep_only");
    let dce = shared.machine().and_then(|machine| {
        module
            .run_passes(
                "globaldce,strip-dead-prototypes",
                &machine,
                inkwell::passes::PassBuilderOptions::create(),
            )
            .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))
    });
    mark("dce");
    if let Err(message) = dce {
        for index in parts {
            shared.finish(index, Err(message.clone()));
        }
        return permit;
    }
    let bitcode = Bitcode(module.write_bitcode_to_memory());
    mark("write");
    let bytes = i64::try_from(bitcode.0.get_size()).unwrap_or(i64::MAX);
    permit.weigh(bytes);
    if timing {
        eprintln!("  llvm grow[{count}] bytes: {bytes}");
    }
    // Alternate, so both halves weigh about the same and stay heaviest first.
    let mine: Vec<usize> = parts.iter().copied().step_by(2).collect();
    let theirs: Vec<usize> = parts.iter().copied().skip(1).step_by(2).collect();
    // The child's guess until it writes its own bitcode.
    let load = |parts: &[usize]| {
        parts
            .iter()
            .map(|&part| shared.plan.load[part])
            .sum::<u64>()
    };
    let share = (u128::from(load(&theirs)) * bytes as u128)
        .checked_div(u128::from(load(&parts)))
        .map_or(bytes, |share| i64::try_from(share).unwrap_or(bytes));
    scope.spawn(move || {
        // Whole, not its field: only `Bitcode` is `Send`.
        let bitcode = bitcode;
        let first = theirs[0];
        let grown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let permit = Permit::take(shared, share);
            // Declared before the context, so dropped after it.
            let mut _kept = None;
            let _live = Live::new(shared);
            let context = Context::create();
            let parsed = parse_cut(&context, bitcode.0, shared.plan, &theirs);
            if timing {
                eprintln!("  llvm grow[{count}] parse: on a thread");
            }
            match parsed {
                Ok(module) => {
                    _kept = Some(grow(scope, shared, Held::Parsed(module), theirs, permit));
                }
                Err(message) => {
                    for index in theirs {
                        shared.finish(index, Err(message.clone()));
                    }
                }
            }
        }));
        if grown.is_err() {
            let message = String::from("an object-writing thread panicked");
            shared.finish(first, Err(message));
        }
    });
    grow(scope, shared, module, mine, permit)
}

/// Hands freed pages back to the system before the partitions are
/// built, so a few threads on a small machine start from what is live.
fn give_back_freed() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone asks every zone; a goal of 0 frees all it can.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim` has no preconditions.
        unsafe { malloc_trim(0) };
    }
}

/// Read `bitcode` lazily and materialize only the bodies
/// [`keep_only`] keeps for `parts`; the others become declarations unread.
fn parse_cut<'c>(
    context: &'c Context,
    bitcode: MemoryBuffer<'static>,
    plan: &Plan,
    parts: &[usize],
) -> Result<Module<'c>, String> {
    use inkwell::llvm_sys::{bit_reader, core as llvm};
    let mut raw = std::ptr::null_mut();
    // SAFETY: LLVM takes the buffer; the module keeps it.
    let failed = unsafe {
        bit_reader::LLVMGetBitcodeModuleInContext2(
            context.raw(),
            bitcode.as_mut_ptr(),
            &raw mut raw,
        )
    };
    std::mem::forget(bitcode);
    if failed != 0 || raw.is_null() {
        return Err(String::from("LLVM could not read a partition"));
    }
    // SAFETY: a module LLVM just made in `context`, owned here.
    let module = unsafe { Module::new(raw) };
    let functions: Vec<FunctionValue<'_>> = module.get_functions().collect();
    // SAFETY: `functions` are `module`'s; running a function pass manager
    // with no passes only materializes its function.
    unsafe {
        let manager = llvm::LLVMCreateFunctionPassManagerForModule(raw);
        llvm::LLVMInitializeFunctionPassManager(manager);
        for function in functions {
            if llvm::LLVMIsDeclaration(function.as_value_ref()) != 0 {
                continue;
            }
            let placed = function
                .get_name()
                .to_str()
                .ok()
                .and_then(|name| plan.functions.get(name));
            match placed {
                Some(placed) if !parts.contains(&placed.part) && !placed.import => {
                    let local = is_local(function.as_global_value().get_linkage());
                    declare_only(&module, function, local);
                }
                _ => {
                    llvm::LLVMRunFunctionPassManager(manager, function.as_value_ref());
                }
            }
        }
        llvm::LLVMFinalizeFunctionPassManager(manager);
        llvm::LLVMDisposePassManager(manager);
    }
    Ok(module)
}

/// Turn every body no partition of `parts` defines or copies into a
/// declaration, and make visible what their cuts will, so `globaldce` keeps
/// what another partition names.
fn keep_only(module: &Module<'_>, plan: &Plan, parts: &[usize]) {
    for global in module.get_globals() {
        if !global.is_declaration() && is_local(global.get_linkage()) && !global.is_constant() {
            global.set_linkage(Linkage::External);
            global.set_visibility(GlobalVisibility::Hidden);
        }
    }
    let functions: Vec<FunctionValue<'_>> = module.get_functions().collect();
    for function in functions {
        if function.count_basic_blocks() == 0 {
            continue;
        }
        let Some(placed) = function
            .get_name()
            .to_str()
            .ok()
            .and_then(|name| plan.functions.get(name))
        else {
            continue;
        };
        let value = function.as_global_value();
        let local = is_local(value.get_linkage());
        if parts.contains(&placed.part) {
            if local && !placed.local {
                value.set_linkage(Linkage::External);
                value.set_visibility(GlobalVisibility::Hidden);
            }
        } else if !placed.import {
            declare_only(module, function, local);
        }
    }
}

/// A function or global of the module, as keys see it.
struct Chunk<'m> {
    kind: ChunkKind,
    name: &'m [u8],
    value: Raw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkKind {
    Define,
    Declare,
    Global,
}

/// What a chunk contributes to keys: the hash of its IR (a function's
/// declaration separately, for partitions that only declare it), and the
/// chunks it names.
struct Hashed {
    full: [u8; 32],
    /// A function as `declare_only` leaves it, whether this module
    /// defines or only declares it.
    decl: [u8; 32],
    refs: Vec<usize>,
}

/// An LLVM value or context the key threads share. They only read the
/// module; what would change the context is behind [`Walk::md`]'s lock.
#[derive(Clone, Copy)]
struct Raw<T = LLVMValueRef>(T);

// SAFETY: see `Raw`.
unsafe impl<T> Send for Raw<T> {}
// SAFETY: see `Raw`.
unsafe impl<T> Sync for Raw<T> {}

use inkwell::llvm_sys::prelude::{LLVMContextRef, LLVMMetadataRef, LLVMTypeRef, LLVMValueRef};

/// Hashes pointers, which are already spread.
#[derive(Default)]
struct PtrHash(u64);

impl std::hash::Hasher for PtrHash {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0 = stable_hash(bytes);
    }

    fn write_usize(&mut self, n: usize) {
        self.0 = (n as u64 >> 3).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type PtrMap<V> = std::collections::HashMap<usize, V, std::hash::BuildHasherDefault<PtrHash>>;

fn num(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    num(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}

/// The bytes of a C string LLVM owns; empty for null.
///
/// # Safety
/// `text` is null or a live NUL-terminated string.
unsafe fn c_bytes<'a>(text: *const std::ffi::c_char) -> &'a [u8] {
    if text.is_null() {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::ffi::CStr::from_ptr(text).to_bytes() }
}

/// The bytes of a length-and-pointer string LLVM owns.
///
/// # Safety
/// `text` is null or points at `len` live bytes.
unsafe fn len_bytes<'a>(text: *const std::ffi::c_char, len: usize) -> &'a [u8] {
    if text.is_null() {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(text.cast(), len) }
}

/// The name of a value, as LLVM holds it.
///
/// # Safety
/// `value` is live.
unsafe fn value_name<'a>(value: LLVMValueRef) -> &'a [u8] {
    let mut len = 0;
    // SAFETY: the caller's.
    unsafe {
        len_bytes(
            inkwell::llvm_sys::core::LLVMGetValueName2(value, &raw mut len),
            len,
        )
    }
}

/// One key thread's walk over the module's IR: everything that reaches the
/// object, in a fixed order, with values named by position (locals), name
/// (globals) or printed text (constants). `None` is IR the walk does not
/// know, whose partitions get no key.
struct Walk<'a> {
    index: &'a std::collections::HashMap<&'a [u8], usize>,
    context: Raw<LLVMContextRef>,
    md: &'a std::sync::Mutex<()>,
    types: PtrMap<[u8; 32]>,
    printed: PtrMap<[u8; 32]>,
    reach: PtrMap<Box<[usize]>>,
    locals: PtrMap<u64>,
}

impl Walk<'_> {
    fn ty(&mut self, ty: LLVMTypeRef) -> Option<[u8; 32]> {
        use inkwell::llvm_sys::core as llvm;
        use inkwell::llvm_sys::LLVMTypeKind as K;
        if let Some(hash) = self.types.get(&(ty as usize)) {
            return Some(*hash);
        }
        let mut out = Vec::new();
        // SAFETY: `ty` is a live type of the module's context.
        unsafe {
            let kind = llvm::LLVMGetTypeKind(ty);
            num(&mut out, kind as u64);
            match kind {
                K::LLVMIntegerTypeKind => num(&mut out, u64::from(llvm::LLVMGetIntTypeWidth(ty))),
                K::LLVMPointerTypeKind => {
                    num(&mut out, u64::from(llvm::LLVMGetPointerAddressSpace(ty)));
                }
                K::LLVMArrayTypeKind => {
                    num(&mut out, llvm::LLVMGetArrayLength2(ty));
                    out.extend(self.ty(llvm::LLVMGetElementType(ty))?);
                }
                K::LLVMVectorTypeKind | K::LLVMScalableVectorTypeKind => {
                    num(&mut out, u64::from(llvm::LLVMGetVectorSize(ty)));
                    out.extend(self.ty(llvm::LLVMGetElementType(ty))?);
                }
                K::LLVMStructTypeKind => {
                    put(&mut out, c_bytes(llvm::LLVMGetStructName(ty)));
                    num(&mut out, u64::from(llvm::LLVMIsLiteralStruct(ty) != 0));
                    num(&mut out, u64::from(llvm::LLVMIsPackedStruct(ty) != 0));
                    num(&mut out, u64::from(llvm::LLVMIsOpaqueStruct(ty) != 0));
                    let count = llvm::LLVMCountStructElementTypes(ty);
                    let mut fields = vec![std::ptr::null_mut(); count as usize];
                    llvm::LLVMGetStructElementTypes(ty, fields.as_mut_ptr());
                    num(&mut out, u64::from(count));
                    for field in fields {
                        out.extend(self.ty(field)?);
                    }
                }
                K::LLVMFunctionTypeKind => {
                    out.extend(self.ty(llvm::LLVMGetReturnType(ty))?);
                    num(&mut out, u64::from(llvm::LLVMIsFunctionVarArg(ty) != 0));
                    let count = llvm::LLVMCountParamTypes(ty);
                    let mut params = vec![std::ptr::null_mut(); count as usize];
                    llvm::LLVMGetParamTypes(ty, params.as_mut_ptr());
                    num(&mut out, u64::from(count));
                    for param in params {
                        out.extend(self.ty(param)?);
                    }
                }
                K::LLVMVoidTypeKind
                | K::LLVMHalfTypeKind
                | K::LLVMBFloatTypeKind
                | K::LLVMFloatTypeKind
                | K::LLVMDoubleTypeKind
                | K::LLVMX86_FP80TypeKind
                | K::LLVMFP128TypeKind
                | K::LLVMPPC_FP128TypeKind
                | K::LLVMLabelTypeKind
                | K::LLVMMetadataTypeKind
                | K::LLVMTokenTypeKind => {}
                _ => return None,
            }
        }
        let hash = sha(&out);
        self.types.insert(ty as usize, hash);
        Some(hash)
    }

    /// A constant's hash: a global's name, or the printed constant.
    fn constant(&mut self, value: LLVMValueRef) -> Option<[u8; 32]> {
        use inkwell::llvm_sys::core as llvm;
        if let Some(hash) = self.printed.get(&(value as usize)) {
            return Some(*hash);
        }
        // SAFETY: `value` is a live constant; the printed text is disposed.
        let hash = unsafe {
            if llvm::LLVMIsAGlobalValue(value).is_null() {
                // Printed without a module: a global by its name, never a
                // slot number (`<badref>` when it has none).
                let text = llvm::LLVMPrintValueToString(value);
                let bytes = c_bytes(text);
                let bad = bytes.windows(8).any(|word| word == b"<badref>");
                let hash = sha(bytes);
                llvm::LLVMDisposeMessage(text);
                if bad {
                    return None;
                }
                hash
            } else {
                let name = value_name(value);
                if name.is_empty() {
                    return None;
                }
                let mut out = vec![b'@'];
                out.extend_from_slice(name);
                sha(&out)
            }
        };
        self.printed.insert(value as usize, hash);
        Some(hash)
    }

    /// Add the chunks a constant names to `refs`.
    fn reach(&mut self, value: LLVMValueRef, refs: &mut Vec<usize>) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        if let Some(found) = self.reach.get(&(value as usize)) {
            refs.extend_from_slice(found);
            return Some(());
        }
        let mut own = Vec::new();
        // SAFETY: `value` is a live constant.
        unsafe {
            if llvm::LLVMIsAGlobalValue(value).is_null() {
                for at in 0..llvm::LLVMGetNumOperands(value).max(0) as u32 {
                    let operand = llvm::LLVMGetOperand(value, at);
                    if !operand.is_null() && !llvm::LLVMIsAConstant(operand).is_null() {
                        self.reach(operand, &mut own)?;
                    }
                }
                own.sort_unstable();
                own.dedup();
            } else {
                own.push(*self.index.get(value_name(value))?);
            }
        }
        refs.extend_from_slice(&own);
        self.reach.insert(value as usize, own.into_boxed_slice());
        Some(())
    }

    /// A metadata node, string or constant, with what it names.
    fn metadata(&mut self, out: &mut Vec<u8>, md: LLVMMetadataRef, depth: u32) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        if depth > 32 {
            return None;
        }
        let md_lock = self.md;
        let lock = md_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `md` is live; making it a value changes the context, which
        // only one thread does at a time.
        unsafe {
            let value = llvm::LLVMMetadataAsValue(self.context.0, md);
            if !llvm::LLVMIsAMDString(value).is_null() {
                let mut len = 0;
                out.push(b'S');
                put(
                    out,
                    len_bytes(llvm::LLVMGetMDString(value, &raw mut len), len as usize),
                );
                return Some(());
            }
            if llvm::LLVMIsAMDNode(value).is_null() {
                return None;
            }
            let count = llvm::LLVMGetMDNodeNumOperands(value);
            let mut operands = vec![std::ptr::null_mut(); count as usize];
            llvm::LLVMGetMDNodeOperands(value, operands.as_mut_ptr());
            drop(lock);
            out.push(b'N');
            num(out, u64::from(count));
            for operand in operands {
                if operand.is_null() {
                    out.push(b'z');
                } else if llvm::LLVMGetValueKind(operand)
                    == inkwell::llvm_sys::LLVMValueKind::LLVMMetadataAsValueValueKind
                {
                    self.metadata(out, llvm::LLVMValueAsMetadata(operand), depth + 1)?;
                } else if !llvm::LLVMIsAConstant(operand).is_null()
                    && llvm::LLVMIsAGlobalValue(operand).is_null()
                {
                    out.push(b'c');
                    out.extend(self.constant(operand)?);
                } else {
                    return None;
                }
            }
        }
        Some(())
    }

    /// Metadata attached to a function, global or instruction.
    fn attached(&mut self, out: &mut Vec<u8>, value: LLVMValueRef, global: bool) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        // SAFETY: `value` is live; the entries are disposed.
        unsafe {
            let mut count = 0;
            let entries = if global {
                llvm::LLVMGlobalCopyAllMetadata(value, &raw mut count)
            } else if llvm::LLVMHasMetadata(value) != 0 {
                llvm::LLVMInstructionGetAllMetadataOtherThanDebugLoc(value, &raw mut count)
            } else {
                return Some(());
            };
            num(out, count as u64);
            let mut known = Some(());
            for at in 0..count as u32 {
                num(
                    out,
                    u64::from(llvm::LLVMValueMetadataEntriesGetKind(entries, at)),
                );
                let md = llvm::LLVMValueMetadataEntriesGetMetadata(entries, at);
                known = known.and_then(|()| self.metadata(out, md, 0));
            }
            if !entries.is_null() {
                llvm::LLVMDisposeValueMetadataEntries(entries);
            }
            known
        }
    }

    /// The attributes at each index, in the order LLVM keeps them.
    fn attributes(
        &mut self,
        out: &mut Vec<u8>,
        indices: u32,
        count: impl Fn(u32) -> u32,
        get: impl Fn(u32, *mut inkwell::llvm_sys::prelude::LLVMAttributeRef),
    ) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        for index in std::iter::once(u32::MAX).chain(0..=indices) {
            let n = count(index);
            num(out, u64::from(n));
            if n == 0 {
                continue;
            }
            num(out, u64::from(index));
            let mut attrs = vec![std::ptr::null_mut(); n as usize];
            get(index, attrs.as_mut_ptr());
            for attr in attrs {
                // SAFETY: a live attribute.
                unsafe {
                    let kind = llvm::LLVMGetEnumAttributeKind(attr);
                    if llvm::LLVMIsStringAttribute(attr) != 0 {
                        let (mut klen, mut vlen) = (0, 0);
                        out.push(b's');
                        let key = llvm::LLVMGetStringAttributeKind(attr, &raw mut klen);
                        put(out, len_bytes(key, klen as usize));
                        let value = llvm::LLVMGetStringAttributeValue(attr, &raw mut vlen);
                        put(out, len_bytes(value, vlen as usize));
                    } else if llvm::LLVMIsTypeAttribute(attr) != 0 {
                        out.push(b't');
                        num(out, u64::from(kind));
                        out.extend(self.ty(llvm::LLVMGetTypeAttributeValue(attr))?);
                    } else if llvm::LLVMIsEnumAttribute(attr) != 0 {
                        out.push(b'e');
                        num(out, u64::from(kind));
                        num(out, llvm::LLVMGetEnumAttributeValue(attr));
                    } else {
                        return None;
                    }
                }
            }
        }
        Some(())
    }

    /// What a function or global is apart from its body or initializer.
    fn global_head(&mut self, out: &mut Vec<u8>, value: LLVMValueRef) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        // SAFETY: `value` is a live global of the module.
        unsafe {
            put(out, value_name(value));
            num(out, llvm::LLVMGetLinkage(value) as u64);
            num(out, llvm::LLVMGetVisibility(value) as u64);
            num(out, llvm::LLVMGetDLLStorageClass(value) as u64);
            num(out, llvm::LLVMGetUnnamedAddress(value) as u64);
            num(out, u64::from(llvm::LLVMGetAlignment(value)));
            put(out, c_bytes(llvm::LLVMGetSection(value)));
            let comdat = inkwell::llvm_sys::comdat::LLVMGetComdat(value);
            num(out, u64::from(!comdat.is_null()));
            if !comdat.is_null() {
                let kind = inkwell::llvm_sys::comdat::LLVMGetComdatSelectionKind(comdat);
                num(out, kind as u64);
            }
            num(
                out,
                u64::from(llvm::LLVMGetPointerAddressSpace(llvm::LLVMTypeOf(value))),
            );
            out.extend(self.ty(llvm::LLVMGlobalGetValueType(value))?);
        }
        self.attached(out, value, true)
    }

    /// The declaration `declare_only` leaves of a body (its name,
    /// type, calling convention, attributes, and hidden when it was local),
    /// or a declaration as it is: a partition's key is then the same whether
    /// the module it was cut from defined the bodies it only calls (a whole
    /// build) or declared them (an edit's partial module).
    fn declared(&mut self, function: LLVMValueRef, define: bool) -> Option<[u8; 32]> {
        use inkwell::llvm_sys::core as llvm;
        let mut out = vec![b'f'];
        // SAFETY: `function` is a live function of the module.
        unsafe {
            put(&mut out, value_name(function));
            let linkage = llvm::LLVMGetLinkage(function);
            let visibility = llvm::LLVMGetVisibility(function);
            let local = matches!(
                linkage,
                inkwell::llvm_sys::LLVMLinkage::LLVMInternalLinkage
                    | inkwell::llvm_sys::LLVMLinkage::LLVMPrivateLinkage
            );
            let hidden = inkwell::llvm_sys::LLVMVisibility::LLVMHiddenVisibility;
            // What `declare_only` copies of a body; the rest is left unset.
            let (linkage, visibility, dll, unnamed, align, section, comdat, personality, gc) =
                if define {
                    (
                        inkwell::llvm_sys::LLVMLinkage::LLVMExternalLinkage as u64,
                        if local { hidden } else { visibility } as u64,
                        0,
                        0,
                        0,
                        &b""[..],
                        false,
                        false,
                        &b""[..],
                    )
                } else {
                    (
                        linkage as u64,
                        visibility as u64,
                        llvm::LLVMGetDLLStorageClass(function) as u64,
                        llvm::LLVMGetUnnamedAddress(function) as u64,
                        u64::from(llvm::LLVMGetAlignment(function)),
                        c_bytes(llvm::LLVMGetSection(function)),
                        !inkwell::llvm_sys::comdat::LLVMGetComdat(function).is_null(),
                        llvm::LLVMHasPersonalityFn(function) != 0,
                        c_bytes(llvm::LLVMGetGC(function)),
                    )
                };
            for n in [linkage, visibility, dll, unnamed, align] {
                num(&mut out, n);
            }
            put(&mut out, section);
            num(&mut out, u64::from(comdat));
            num(&mut out, u64::from(personality));
            put(&mut out, gc);
            num(
                &mut out,
                u64::from(llvm::LLVMGetPointerAddressSpace(llvm::LLVMTypeOf(function))),
            );
            out.extend(self.ty(llvm::LLVMGlobalGetValueType(function))?);
            num(&mut out, u64::from(llvm::LLVMGetFunctionCallConv(function)));
            let params = llvm::LLVMCountParams(function);
            self.attributes(
                &mut out,
                params,
                |index| llvm::LLVMGetAttributeCountAtIndex(function, index),
                |index, attrs| llvm::LLVMGetAttributesAtIndex(function, index, attrs),
            )?;
            if define {
                num(&mut out, 0);
            } else {
                self.attached(&mut out, function, true)?;
            }
        }
        Some(sha(&out))
    }

    /// A function's signature: what a partition that only declares it keeps.
    fn function_head(
        &mut self,
        out: &mut Vec<u8>,
        function: LLVMValueRef,
        refs: &mut Vec<usize>,
    ) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        self.global_head(out, function)?;
        // SAFETY: `function` is a live function of the module.
        unsafe {
            num(out, u64::from(llvm::LLVMGetFunctionCallConv(function)));
            put(out, c_bytes(llvm::LLVMGetGC(function)));
            let params = llvm::LLVMCountParams(function);
            self.attributes(
                out,
                params,
                |index| llvm::LLVMGetAttributeCountAtIndex(function, index),
                |index, attrs| llvm::LLVMGetAttributesAtIndex(function, index, attrs),
            )?;
            for (has, get) in [
                (
                    llvm::LLVMHasPersonalityFn(function),
                    llvm::LLVMGetPersonalityFn
                        as unsafe extern "C" fn(LLVMValueRef) -> LLVMValueRef,
                ),
                (llvm::LLVMHasPrefixData(function), llvm::LLVMGetPrefixData),
                (
                    llvm::LLVMHasPrologueData(function),
                    llvm::LLVMGetPrologueData,
                ),
            ] {
                num(out, u64::from(has != 0));
                if has != 0 {
                    let value = get(function);
                    out.extend(self.constant(value)?);
                    self.reach(value, refs)?;
                }
            }
        }
        Some(())
    }

    fn operand(
        &mut self,
        out: &mut Vec<u8>,
        value: LLVMValueRef,
        refs: &mut Vec<usize>,
    ) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        use inkwell::llvm_sys::LLVMValueKind as V;
        if value.is_null() {
            out.push(b'z');
            return Some(());
        }
        // SAFETY: `value` is a live operand.
        unsafe {
            match llvm::LLVMGetValueKind(value) {
                V::LLVMInstructionValueKind
                | V::LLVMArgumentValueKind
                | V::LLVMBasicBlockValueKind => {
                    out.push(b'l');
                    num(out, *self.locals.get(&(value as usize))?);
                }
                V::LLVMFunctionValueKind
                | V::LLVMGlobalVariableValueKind
                | V::LLVMGlobalAliasValueKind
                | V::LLVMGlobalIFuncValueKind => {
                    out.push(b'g');
                    let name = value_name(value);
                    put(out, name);
                    refs.push(*self.index.get(name)?);
                }
                V::LLVMInlineAsmValueKind => {
                    let (mut alen, mut clen) = (0, 0);
                    out.push(b'a');
                    let asm = llvm::LLVMGetInlineAsmAsmString(value, &raw mut alen);
                    put(out, len_bytes(asm, alen));
                    let constraints = llvm::LLVMGetInlineAsmConstraintString(value, &raw mut clen);
                    put(out, len_bytes(constraints, clen));
                    num(out, llvm::LLVMGetInlineAsmDialect(value) as u64);
                    num(
                        out,
                        u64::from(llvm::LLVMGetInlineAsmHasSideEffects(value) != 0),
                    );
                    num(
                        out,
                        u64::from(llvm::LLVMGetInlineAsmNeedsAlignedStack(value) != 0),
                    );
                    num(out, u64::from(llvm::LLVMGetInlineAsmCanUnwind(value) != 0));
                    out.extend(self.ty(llvm::LLVMGetInlineAsmFunctionType(value))?);
                }
                V::LLVMMetadataAsValueValueKind => {
                    out.push(b'm');
                    self.metadata(out, llvm::LLVMValueAsMetadata(value), 0)?;
                }
                V::LLVMMemoryUseValueKind
                | V::LLVMMemoryDefValueKind
                | V::LLVMMemoryPhiValueKind => {
                    return None;
                }
                _ => {
                    out.push(b'c');
                    out.extend(self.constant(value)?);
                    self.reach(value, refs)?;
                }
            }
        }
        Some(())
    }

    /// Everything about one instruction that its operands and type do not
    /// say: flags, orderings, alignments, indices, attributes, bundles.
    fn details(&mut self, out: &mut Vec<u8>, inst: LLVMValueRef) -> Option<()> {
        use inkwell::llvm_sys::core as llvm;
        use inkwell::llvm_sys::LLVMOpcode as O;
        let flag = |out: &mut Vec<u8>, on: i32| out.push(u8::from(on != 0));
        // SAFETY: `inst` is a live instruction of the module.
        unsafe {
            let opcode = llvm::LLVMGetInstructionOpcode(inst);
            num(out, opcode as u64);
            if llvm::LLVMCanValueUseFastMathFlags(inst) != 0 {
                num(out, u64::from(llvm::LLVMGetFastMathFlags(inst)));
            }
            let memory = |out: &mut Vec<u8>| {
                num(out, u64::from(llvm::LLVMGetAlignment(inst)));
                flag(out, llvm::LLVMGetVolatile(inst));
                let atomic = llvm::LLVMIsAtomic(inst) != 0;
                out.push(u8::from(atomic));
                if atomic {
                    num(out, u64::from(llvm::LLVMGetAtomicSyncScopeID(inst)));
                }
            };
            match opcode {
                O::LLVMAdd | O::LLVMSub | O::LLVMMul | O::LLVMShl | O::LLVMTrunc => {
                    flag(out, llvm::LLVMGetNUW(inst));
                    flag(out, llvm::LLVMGetNSW(inst));
                }
                O::LLVMUDiv | O::LLVMSDiv | O::LLVMLShr | O::LLVMAShr => {
                    flag(out, llvm::LLVMGetExact(inst));
                }
                O::LLVMOr => flag(out, llvm::LLVMGetIsDisjoint(inst)),
                O::LLVMZExt | O::LLVMUIToFP => flag(out, llvm::LLVMGetNNeg(inst)),
                O::LLVMGetElementPtr => {
                    out.extend(self.ty(llvm::LLVMGetGEPSourceElementType(inst))?);
                    num(out, u64::from(llvm::LLVMGEPGetNoWrapFlags(inst)));
                }
                O::LLVMICmp => {
                    num(out, llvm::LLVMGetICmpPredicate(inst) as u64);
                    flag(out, llvm::LLVMGetICmpSameSign(inst));
                }
                O::LLVMFCmp => num(out, llvm::LLVMGetFCmpPredicate(inst) as u64),
                O::LLVMAlloca => {
                    out.extend(self.ty(llvm::LLVMGetAllocatedType(inst))?);
                    num(out, u64::from(llvm::LLVMGetAlignment(inst)));
                }
                O::LLVMLoad | O::LLVMStore => {
                    memory(out);
                    num(out, llvm::LLVMGetOrdering(inst) as u64);
                }
                O::LLVMAtomicRMW => {
                    memory(out);
                    num(out, llvm::LLVMGetOrdering(inst) as u64);
                    num(out, llvm::LLVMGetAtomicRMWBinOp(inst) as u64);
                }
                O::LLVMAtomicCmpXchg => {
                    memory(out);
                    num(out, llvm::LLVMGetCmpXchgSuccessOrdering(inst) as u64);
                    num(out, llvm::LLVMGetCmpXchgFailureOrdering(inst) as u64);
                    flag(out, llvm::LLVMGetWeak(inst));
                }
                O::LLVMFence => {
                    num(out, llvm::LLVMGetOrdering(inst) as u64);
                    num(out, u64::from(llvm::LLVMGetAtomicSyncScopeID(inst)));
                }
                O::LLVMCall | O::LLVMInvoke | O::LLVMCallBr => {
                    if opcode == O::LLVMCall {
                        num(out, llvm::LLVMGetTailCallKind(inst) as u64);
                    }
                    out.extend(self.ty(llvm::LLVMGetCalledFunctionType(inst))?);
                    num(out, u64::from(llvm::LLVMGetInstructionCallConv(inst)));
                    self.attributes(
                        out,
                        llvm::LLVMGetNumArgOperands(inst),
                        |index| llvm::LLVMGetCallSiteAttributeCount(inst, index),
                        |index, attrs| llvm::LLVMGetCallSiteAttributes(inst, index, attrs),
                    )?;
                    let bundles = llvm::LLVMGetNumOperandBundles(inst);
                    num(out, u64::from(bundles));
                    for at in 0..bundles {
                        let bundle = llvm::LLVMGetOperandBundleAtIndex(inst, at);
                        let mut len = 0;
                        put(
                            out,
                            len_bytes(llvm::LLVMGetOperandBundleTag(bundle, &raw mut len), len),
                        );
                        num(out, u64::from(llvm::LLVMGetNumOperandBundleArgs(bundle)));
                        llvm::LLVMDisposeOperandBundle(bundle);
                    }
                }
                O::LLVMExtractValue | O::LLVMInsertValue => {
                    let count = llvm::LLVMGetNumIndices(inst);
                    let indices = llvm::LLVMGetIndices(inst);
                    num(out, u64::from(count));
                    for at in 0..count as usize {
                        num(out, u64::from(*indices.add(at)));
                    }
                }
                O::LLVMShuffleVector => {
                    let count = llvm::LLVMGetNumMaskElements(inst);
                    num(out, u64::from(count));
                    for at in 0..count {
                        num(out, llvm::LLVMGetMaskValue(inst, at) as u64);
                    }
                }
                O::LLVMPHI => {
                    for at in 0..llvm::LLVMCountIncoming(inst) {
                        let block =
                            llvm::LLVMBasicBlockAsValue(llvm::LLVMGetIncomingBlock(inst, at));
                        num(out, *self.locals.get(&(block as usize))?);
                    }
                }
                O::LLVMLandingPad => flag(out, llvm::LLVMIsCleanup(inst)),
                O::LLVMRet
                | O::LLVMUncondBr
                | O::LLVMCondBr
                | O::LLVMSwitch
                | O::LLVMIndirectBr
                | O::LLVMUnreachable
                | O::LLVMResume
                | O::LLVMFNeg
                | O::LLVMFAdd
                | O::LLVMFSub
                | O::LLVMFMul
                | O::LLVMFDiv
                | O::LLVMFRem
                | O::LLVMURem
                | O::LLVMSRem
                | O::LLVMAnd
                | O::LLVMXor
                | O::LLVMSExt
                | O::LLVMFPToUI
                | O::LLVMFPToSI
                | O::LLVMSIToFP
                | O::LLVMFPTrunc
                | O::LLVMFPExt
                | O::LLVMPtrToInt
                | O::LLVMPtrToAddr
                | O::LLVMIntToPtr
                | O::LLVMBitCast
                | O::LLVMAddrSpaceCast
                | O::LLVMSelect
                | O::LLVMVAArg
                | O::LLVMExtractElement
                | O::LLVMInsertElement
                | O::LLVMFreeze => {}
                _ => return None,
            }
        }
        Some(())
    }

    /// One chunk: its head and full hashes and what it names.
    fn chunk(&mut self, chunk: &Chunk<'_>) -> Option<Hashed> {
        use inkwell::llvm_sys::core as llvm;
        let value = chunk.value.0;
        let mut out = Vec::new();
        let mut refs = Vec::new();
        if chunk.kind == ChunkKind::Global {
            out.push(b'G');
            self.global_head(&mut out, value)?;
            // SAFETY: a live global variable of the module.
            unsafe {
                num(&mut out, llvm::LLVMGetThreadLocalMode(value) as u64);
                num(
                    &mut out,
                    u64::from(llvm::LLVMIsExternallyInitialized(value) != 0),
                );
                num(&mut out, u64::from(llvm::LLVMIsGlobalConstant(value) != 0));
                let init = llvm::LLVMGetInitializer(value);
                num(&mut out, u64::from(!init.is_null()));
                if !init.is_null() {
                    out.extend(self.constant(init)?);
                    self.reach(init, &mut refs)?;
                }
            }
            let full = sha(&out);
            refs.sort_unstable();
            refs.dedup();
            return Some(Hashed {
                full,
                decl: full,
                refs,
            });
        }
        out.push(b'F');
        self.function_head(&mut out, value, &mut refs)?;
        let head = sha(&out);
        let decl = self.declared(value, chunk.kind == ChunkKind::Define)?;
        if chunk.kind == ChunkKind::Declare {
            return Some(Hashed {
                full: head,
                decl,
                refs: Vec::new(),
            });
        }
        // SAFETY: a live function of the module and its blocks.
        unsafe {
            self.locals.clear();
            let mut at = 0u64;
            let mut param = llvm::LLVMGetFirstParam(value);
            while !param.is_null() {
                self.locals.insert(param as usize, at);
                put(&mut out, value_name(param));
                at += 1;
                param = llvm::LLVMGetNextParam(param);
            }
            let mut block = llvm::LLVMGetFirstBasicBlock(value);
            while !block.is_null() {
                self.locals
                    .insert(llvm::LLVMBasicBlockAsValue(block) as usize, at);
                at += 1;
                let mut inst = llvm::LLVMGetFirstInstruction(block);
                while !inst.is_null() {
                    self.locals.insert(inst as usize, at);
                    at += 1;
                    inst = llvm::LLVMGetNextInstruction(inst);
                }
                block = llvm::LLVMGetNextBasicBlock(block);
            }
            let mut block = llvm::LLVMGetFirstBasicBlock(value);
            while !block.is_null() {
                out.push(b'B');
                put(&mut out, value_name(llvm::LLVMBasicBlockAsValue(block)));
                let mut inst = llvm::LLVMGetFirstInstruction(block);
                while !inst.is_null() {
                    if !llvm::LLVMGetFirstDbgRecord(inst).is_null() {
                        return None;
                    }
                    out.push(b'I');
                    put(&mut out, value_name(inst));
                    out.extend(self.ty(llvm::LLVMTypeOf(inst))?);
                    self.details(&mut out, inst)?;
                    let operands = llvm::LLVMGetNumOperands(inst).max(0) as u32;
                    num(&mut out, u64::from(operands));
                    for at in 0..operands {
                        self.operand(&mut out, llvm::LLVMGetOperand(inst, at), &mut refs)?;
                    }
                    self.attached(&mut out, inst, false)?;
                    inst = llvm::LLVMGetNextInstruction(inst);
                }
                block = llvm::LLVMGetNextBasicBlock(block);
            }
        }
        refs.sort_unstable();
        refs.dedup();
        Some(Hashed {
            full: sha(&out),
            decl,
            refs,
        })
    }
}

/// Run `work` over `0..len` on `threads` threads, in order, each with its own
/// `state`.
fn par_map<S, R: Send>(
    len: usize,
    threads: usize,
    state: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, usize) -> R + Sync,
) -> Vec<R> {
    let step = len.div_ceil(threads.max(1)).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..len)
            .step_by(step)
            .map(|start| {
                let (work, state) = (&work, &state);
                scope.spawn(move || {
                    let mut state = state();
                    (start..(start + step).min(len))
                        .map(|at| work(&mut state, at))
                        .collect::<Vec<R>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// The module's globals, then its functions, in module order.
fn chunks_of<'m>(module: &'m Module<'_>) -> Vec<Chunk<'m>> {
    let mut chunks: Vec<Chunk<'_>> = Vec::new();
    for global in module.get_globals() {
        chunks.push(Chunk {
            kind: ChunkKind::Global,
            // SAFETY: a live global; its name lives as long as the module
            // is not changed, which it is not until the keys are made.
            name: unsafe { value_name(global.as_value_ref()) },
            value: Raw(global.as_value_ref()),
        });
    }
    for function in module.get_functions() {
        let kind = if function.count_basic_blocks() == 0 {
            ChunkKind::Declare
        } else {
            ChunkKind::Define
        };
        chunks.push(Chunk {
            kind,
            // SAFETY: as for globals.
            name: unsafe { value_name(function.as_value_ref()) },
            value: Raw(function.as_value_ref()),
        });
    }
    chunks
}

/// Each partition's object file name, from the uncut module's IR, and what
/// its key reached. A key covers everything the partition's cut keeps: its
/// bodies, the copies and globals they reach (each with the role the cut
/// gives it), the declarations they name, and what every partition shares
/// (target, layout, module asm and named metadata). Each chunk is hashed once
/// from its own IR (a constant by its printed text, a type by its structure),
/// in parallel, and only by the threads' reads. It may cover more than the
/// cut keeps, which costs a rebuild and never a wrong object. Bodies hash in
/// module order; the rest sorted, since the order they were first named in
/// means nothing. A partition that reaches IR the walk does not know gets no
/// key and is always built.
fn partition_keys(
    module: &Module<'_>,
    plan: &Plan,
    cache: &crate::Cache,
    options: &Options,
    threads: usize,
    parts: &[usize],
) -> Vec<(Option<String>, Vec<Seen>)> {
    use inkwell::llvm_sys::core as llvm;
    use sha2::Digest;
    let chunks = chunks_of(module);
    let index: std::collections::HashMap<&[u8], usize> = chunks
        .iter()
        .enumerate()
        .map(|(at, chunk)| (chunk.name, at))
        .collect();
    let md = std::sync::Mutex::new(());
    // SAFETY: a live module.
    let context = Raw(unsafe { llvm::LLVMGetModuleContext(module.as_mut_ptr()) });
    let walk = || Walk {
        index: &index,
        context,
        md: &md,
        types: PtrMap::default(),
        printed: PtrMap::default(),
        reach: PtrMap::default(),
        locals: PtrMap::default(),
    };
    let hashed: Vec<Option<Hashed>> = par_map(chunks.len(), threads, walk, |walk, at| {
        walk.chunk(&chunks[at])
    });
    // Where the cut puts each chunk: the plan's placement of a body, the
    // owner of a global. A body the plan does not know is kept everywhere.
    let placed: Vec<Option<&Placed>> = chunks
        .iter()
        .map(|chunk| plan.functions.get(std::str::from_utf8(chunk.name).ok()?))
        .collect();
    let owner: Vec<usize> = chunks
        .iter()
        .map(|chunk| (stable_hash(chunk.name) % plan.count as u64) as usize)
        .collect();
    // A global `cut_partition` has its owner define: a root of
    // the owner's key even when none of its bodies names it.
    let defined: Vec<bool> = module
        .get_globals()
        .map(|global| {
            !(global.is_declaration() || global.is_constant() && is_local(global.get_linkage()))
        })
        .collect();
    let mut common = sha2::Sha256::new();
    common.update(&cache.salt);
    common.update([u8::from(options.optimize)]);
    common.update((plan.count as u64).to_le_bytes());
    let mut shared = Vec::new();
    let mut known = Some(());
    // SAFETY: the module is live; only this thread runs now.
    unsafe {
        let raw = module.as_mut_ptr();
        put(&mut shared, c_bytes(llvm::LLVMGetTarget(raw)));
        put(&mut shared, c_bytes(llvm::LLVMGetDataLayoutStr(raw)));
        let mut len = 0;
        put(
            &mut shared,
            len_bytes(llvm::LLVMGetSourceFileName(raw, &raw mut len), len),
        );
        put(
            &mut shared,
            len_bytes(llvm::LLVMGetModuleInlineAsm(raw, &raw mut len), len),
        );
        let mut walk = walk();
        let mut named = llvm::LLVMGetFirstNamedMetadata(raw);
        while !named.is_null() {
            let name = llvm::LLVMGetNamedMetadataName(named, &raw mut len);
            let name = len_bytes(name, len);
            put(&mut shared, name);
            let count = llvm::LLVMGetNamedMetadataNumOperands(raw, name.as_ptr().cast());
            let mut nodes = vec![std::ptr::null_mut(); count as usize];
            llvm::LLVMGetNamedMetadataOperands(raw, name.as_ptr().cast(), nodes.as_mut_ptr());
            num(&mut shared, u64::from(count));
            for node in nodes {
                known = known
                    .and_then(|()| walk.metadata(&mut shared, llvm::LLVMValueAsMetadata(node), 0));
            }
            named = llvm::LLVMGetNextNamedMetadata(named);
        }
    }
    common.update(&shared);
    if known.is_none() && llvm_timing() {
        eprintln!("  llvm keys: named metadata the keys do not know");
    }
    par_map(
        parts.len(),
        threads,
        || (),
        |(), at| {
            let part = parts[at];
            let mut seen = vec![false; chunks.len()];
            let mut stack: Vec<usize> = Vec::new();
            for (at, chunk) in chunks.iter().enumerate() {
                let root = match chunk.kind {
                    ChunkKind::Define => placed[at].is_none_or(|placed| placed.part == part),
                    ChunkKind::Global => {
                        chunk.name.starts_with(b"llvm.") || (defined[at] && owner[at] == part)
                    }
                    ChunkKind::Declare => false,
                };
                if root {
                    seen[at] = true;
                    stack.push(at);
                }
            }
            let mut keyed = known.is_some();
            let mut loose: Vec<(u8, [u8; 32])> = Vec::new();
            while let Some(at) = stack.pop() {
                let Some(hashed) = &hashed[at] else {
                    keyed = false;
                    continue;
                };
                let (role, expand) = match (chunks[at].kind, placed[at]) {
                    (ChunkKind::Define, None) => (b'K', true),
                    (ChunkKind::Define, Some(placed)) if placed.part == part => {
                        (if placed.local { b'L' } else { b'D' }, true)
                    }
                    (ChunkKind::Define, Some(placed)) if placed.import => (b'I', true),
                    (ChunkKind::Define, Some(_)) => (b'X', false),
                    (ChunkKind::Global, _) => (if owner[at] == part { b'O' } else { b'G' }, true),
                    // A body the plan places elsewhere, which a partial
                    // module declares, keys as the whole module's cut would.
                    (ChunkKind::Declare, Some(placed)) if placed.part != part && !placed.import => {
                        (b'X', false)
                    }
                    (ChunkKind::Declare, _) => (b'd', false),
                };
                if role == b'X' {
                    loose.push((role, hashed.decl));
                } else if chunks[at].kind != ChunkKind::Define {
                    loose.push((role, hashed.full));
                }
                if expand {
                    for &target in &hashed.refs {
                        if !seen[target] {
                            seen[target] = true;
                            stack.push(target);
                        }
                    }
                }
            }
            loose.sort_unstable();
            let mut hasher = common.clone();
            for (at, chunk) in chunks.iter().enumerate() {
                let body = chunk.kind == ChunkKind::Define
                    && placed[at].is_none_or(|placed| placed.part == part || placed.import);
                if let (true, true, Some(hashed)) = (seen[at], body, &hashed[at]) {
                    let role = match placed[at] {
                        None => b'K',
                        Some(placed) if placed.part != part => b'I',
                        Some(placed) if placed.local => b'L',
                        Some(_) => b'D',
                    };
                    hasher.update([role]);
                    hasher.update(hashed.full);
                }
            }
            hasher.update(b"\0");
            for (role, hash) in loose {
                hasher.update([role]);
                hasher.update(hash);
            }
            let name = keyed.then(|| hex(&hasher.finalize()) + ".o");
            // The bodies, declarations and named globals it reached.
            let reached = chunks
                .iter()
                .enumerate()
                .filter(|&(at, chunk)| {
                    seen[at]
                        && (chunk.kind != ChunkKind::Global
                            || !chunk.name.starts_with(b"llvm.")
                                && !chunk.name.starts_with(b"shiba.k."))
                })
                .map(|(_, chunk)| Seen {
                    name: String::from_utf8_lossy(chunk.name).into_owned(),
                    kind: chunk.kind,
                    // SAFETY: a live global.
                    writable: chunk.kind == ChunkKind::Global
                        && unsafe { llvm::LLVMIsGlobalConstant(chunk.value.0) } == 0,
                })
                .collect();
            (name, reached)
        },
    )
}

/// A chunk a partition's key reached.
struct Seen {
    name: String,
    kind: ChunkKind,
    /// A global that is not a constant.
    writable: bool,
}

/// Store an object in the cache; one that cannot be written is a miss next
/// time, not an error.
fn keep(cache: &crate::Cache, name: &str, bytes: &[u8], index: usize) {
    let path = cache.dir.join(name);
    let temp = path.with_extension(format!("tmp{}.{index}", std::process::id()));
    let _ = std::fs::create_dir_all(&cache.dir);
    if std::fs::write(&temp, bytes).is_err() || std::fs::rename(&temp, &path).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    // And in the shared store, keyed by the name itself (which the
    // portable salt made path-free), so another checkout may take it.
    if let Some(dir) = &cache.shared {
        publish_shared(dir, name, bytes);
    }
}

/// The store's entry for a partition object named `name`.
fn shared_entry(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let hex = name.trim_end_matches(".o");
    let shard = hex.get(..2).unwrap_or("00");
    dir.join(shard).join(name)
}

/// `bytes` under `name` in the shared store, unless a whole-looking
/// entry is there. A header carries the length and a digest, so a torn or
/// corrupt entry is a miss.
fn publish_shared(dir: &std::path::Path, name: &str, bytes: &[u8]) {
    use sha2::{Digest, Sha256};
    const MAGIC: &[u8; 8] = b"SHLLVM\x01\0";
    const HEADER: usize = 8 + 8 + 32;
    let path = shared_entry(dir, name);
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == (HEADER + bytes.len()) as u64) {
        return;
    }
    let Some(parent) = path.parent() else { return };
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = std::path::PathBuf::from(temp);
    let written = std::fs::create_dir_all(parent).is_ok()
        && std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&temp)
            .and_then(|mut file| {
                use std::io::Write;
                file.write_all(MAGIC)?;
                file.write_all(&(bytes.len() as u64).to_le_bytes())?;
                file.write_all(&Sha256::digest(bytes))?;
                file.write_all(bytes)
            })
            .is_ok()
        && std::fs::rename(&temp, &path).is_ok();
    if !written {
        let _ = std::fs::remove_file(&temp);
    }
}

/// The object `name` holds in the shared store, when it is whole. A bad
/// entry is removed.
fn fetch_shared(dir: &std::path::Path, name: &str) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    const MAGIC: &[u8; 8] = b"SHLLVM\x01\0";
    const HEADER: usize = 8 + 8 + 32;
    let path = shared_entry(dir, name);
    let raw = std::fs::read(&path).ok()?;
    let whole = raw.len() >= HEADER
        && raw[..8] == MAGIC[..]
        && raw[8..16] == ((raw.len() - HEADER) as u64).to_le_bytes()
        && raw[16..HEADER] == Sha256::digest(&raw[HEADER..])[..];
    if !whole {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(raw[HEADER..].to_vec())
}

/// Delete the cached objects this build did not use, but for [`BASE`]'s.
fn prune(cache: &crate::Cache, written: &[Built]) {
    let base = std::fs::read_to_string(cache.dir.join(BASE)).unwrap_or_default();
    let used: std::collections::HashSet<&str> = written
        .iter()
        .filter_map(|built| built.file.as_deref())
        .chain(base.lines())
        .collect();
    let Ok(entries) = std::fs::read_dir(&cache.dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| {
            // `unwind` is the driver's unwind analysis.
            used.contains(name)
                || name == STATE
                || name == DECLS
                || name == WHOLE
                || name == BASE
                || name == "unwind"
        }) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Turn a defined function into a declaration of the same name, type and
/// attributes. Erasing its blocks in place leaves constants that name them.
fn declare_only(module: &Module<'_>, function: FunctionValue<'_>, hide: bool) {
    use inkwell::llvm_sys::core as llvm;
    let old = function.as_value_ref();
    let name = function.get_name().to_owned();
    // SAFETY: `old` is a live function of `module`; the replacement has its
    // type, takes its uses, and `old` is deleted with none left.
    unsafe {
        let new = llvm::LLVMAddFunction(
            module.as_mut_ptr(),
            c"".as_ptr(),
            llvm::LLVMGlobalGetValueType(old),
        );
        let params = llvm::LLVMCountParams(old);
        for index in std::iter::once(u32::MAX).chain(0..=params) {
            let count = llvm::LLVMGetAttributeCountAtIndex(old, index) as usize;
            if count == 0 {
                continue;
            }
            let mut attrs = vec![std::ptr::null_mut(); count];
            llvm::LLVMGetAttributesAtIndex(old, index, attrs.as_mut_ptr());
            for attr in attrs {
                llvm::LLVMAddAttributeAtIndex(new, index, attr);
            }
        }
        llvm::LLVMSetFunctionCallConv(new, llvm::LLVMGetFunctionCallConv(old));
        if llvm::LLVMIsDeclaration(old) != 0 {
            // Already a declaration: only its place in the module moves.
            llvm::LLVMSetLinkage(new, llvm::LLVMGetLinkage(old));
            llvm::LLVMSetUnnamedAddress(new, llvm::LLVMGetUnnamedAddress(old));
        }
        if hide {
            llvm::LLVMSetVisibility(new, inkwell::llvm_sys::LLVMVisibility::LLVMHiddenVisibility);
        } else {
            llvm::LLVMSetVisibility(new, llvm::LLVMGetVisibility(old));
        }
        llvm::LLVMReplaceAllUsesWith(old, new);
        llvm::LLVMDeleteFunction(old);
        llvm::LLVMSetValueName2(new, name.as_ptr(), name.as_bytes().len());
    }
}

fn is_local(linkage: Linkage) -> bool {
    matches!(linkage, Linkage::Internal | Linkage::Private)
}

/// Cut the module down to what partition `index` defines and may inline.
fn cut_partition(module: &Module<'_>, plan: &Plan, index: usize, options: &Options) {
    use inkwell::llvm_sys::core as llvm;
    let macho = options.target.binary_format == target_lexicon::BinaryFormat::Macho;
    for global in module.get_globals() {
        if global.is_declaration() {
            continue;
        }
        let local = is_local(global.get_linkage());
        if global.is_constant() && local {
            // Every partition that reads a constant keeps its bytes to fold
            // through, and the linker keeps one copy.
            global.set_linkage(Linkage::LinkOnceODR);
            global.set_visibility(GlobalVisibility::Hidden);
            if !macho {
                // SAFETY: a live global of a live module; ELF, COFF and wasm
                // drop the other copies through the comdat.
                unsafe {
                    let name = global.get_name();
                    let comdat = inkwell::llvm_sys::comdat::LLVMGetOrInsertComdat(
                        module.as_mut_ptr(),
                        name.as_ptr(),
                    );
                    inkwell::llvm_sys::comdat::LLVMSetComdat(global.as_value_ref(), comdat);
                }
            }
            continue;
        }
        // Written, or visible outside: one partition defines it.
        let owner = (stable_hash(global.get_name().to_bytes()) % plan.count as u64) as usize;
        if owner != index {
            // SAFETY: clearing an initializer leaves a declaration.
            unsafe {
                llvm::LLVMSetInitializer(global.as_value_ref(), std::ptr::null_mut());
            }
        }
        if local {
            global.set_linkage(Linkage::External);
            global.set_visibility(GlobalVisibility::Hidden);
        }
    }
    let functions: Vec<FunctionValue<'_>> = module.get_functions().collect();
    for function in functions {
        if function.count_basic_blocks() == 0 {
            continue;
        }
        let Some(placed) = function
            .get_name()
            .to_str()
            .ok()
            .and_then(|name| plan.functions.get(name))
        else {
            continue;
        };
        let value: GlobalValue<'_> = function.as_global_value();
        let local = is_local(value.get_linkage());
        if placed.part == index {
            // The other objects call it by name; hidden keeps it out of the
            // program's exported names.
            if local && !placed.local {
                value.set_linkage(Linkage::External);
                value.set_visibility(GlobalVisibility::Hidden);
            }
        } else if placed.import {
            // A copy for the inliner, which the object does not write.
            value.set_linkage(Linkage::AvailableExternally);
            if local {
                value.set_visibility(GlobalVisibility::Hidden);
            }
        } else {
            declare_only(module, function, local);
        }
    }
}

/// Cut `module` down to partition `index` and build its object, storing it
/// in the cache under the partition's key.
fn write_partition(
    module: Held<'_, '_>,
    shared: &Shared<'_>,
    index: usize,
) -> Result<Vec<Built>, String> {
    let options = shared.options;
    let timing = llvm_timing();
    let started = std::time::Instant::now();
    let at = std::cell::Cell::new(started);
    let mark = |name: &str| {
        if timing {
            let took = at.replace(std::time::Instant::now()).elapsed();
            eprintln!("  llvm part[{index}] {name}: {took:?}");
        }
    };
    let machine = shared.machine()?;
    let run = |module: &Module<'_>, passes: &str| {
        module
            .run_passes(
                passes,
                &machine,
                inkwell::passes::PassBuilderOptions::create(),
            )
            .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))
    };
    cut_partition(&module, shared.plan, index, options);
    mark("cut");
    // Drop the copies and declarations nothing here uses, so the partition
    // holds only what its object depends on.
    run(&module, "globaldce,strip-dead-prototypes")?;
    mark("dce");
    // Each piece settles its own module.
    if shared.pieces[index] > 1 {
        let built = write_pieces(&module, shared, index, shared.pieces[index]);
        mark("pieces");
        return built;
    }
    let module = &{
        let settled = settled(&module);
        drop(module);
        settled
    };
    mark("clone");
    // `SHIBA_LLVM_PARTS=<dir>` writes what each partition is built from.
    if let Some(dir) = std::env::var_os("SHIBA_LLVM_PARTS") {
        let path = std::path::Path::new(&dir).join(format!("{index}.ll"));
        let _ = module.print_to_file(path);
    }
    if options.optimize {
        inline_leaves(module, &machine)?;
        run(module, OPTIMIZE)?;
    }
    mark("o3");
    let bytes = write_object(module, &machine)?;
    mark("write");
    let file = shared.names[index].clone();
    if let (Some(cache), Some(name)) = (&options.cache, &file) {
        keep(cache, name, &bytes, index);
    }
    if timing {
        eprintln!("  llvm part[{index}] built: {:?}", started.elapsed());
    }
    Ok(vec![Built {
        bytes,
        reused: false,
        file,
    }])
}

/// The cut module with its declarations sorted, cloned in module order.
/// The cuts on the way here depend on which partitions this build missed,
/// and so do the order of declarations and of each value's uses; sorting
/// the one and cloning for the other make the object the same whatever
/// the path.
fn settled<'c>(module: &Module<'c>) -> Module<'c> {
    let mut declared: Vec<FunctionValue<'_>> = module
        .get_functions()
        .filter(|function| {
            function.count_basic_blocks() == 0
                && !function.get_name().to_bytes().starts_with(b"llvm.")
        })
        .collect();
    declared.sort_by(|a, b| a.get_name().cmp(b.get_name()));
    for function in declared {
        declare_only(module, function, false);
    }
    sort_globals(module);
    // SAFETY: a live module; the clone, in the same context, makes its uses
    // in module order and has no dead constants'.
    unsafe {
        Module::new(inkwell::llvm_sys::core::LLVMCloneModule(
            module.as_mut_ptr(),
        ))
    }
}

/// Build partition `index` as `count` objects at once. Its bodies are
/// dealt heaviest first to the lightest piece; each piece defines its own,
/// keeps the small ones of the others to inline, and declares the rest.
fn write_pieces(
    module: &Module<'_>,
    shared: &Shared<'_>,
    index: usize,
    count: usize,
) -> Result<Vec<Built>, String> {
    let mut own: Vec<(String, u64)> = module
        .get_functions()
        .filter(|function| {
            function.count_basic_blocks() > 0
                && function.get_linkage() != Linkage::AvailableExternally
        })
        .filter_map(|function| {
            let name = function.get_name().to_str().ok()?.to_string();
            Some((name, weight_of(function)))
        })
        .collect();
    own.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut load = vec![0u64; count];
    let mut piece_of: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (name, weight) in own {
        let piece = (0..count).min_by_key(|&piece| load[piece]).unwrap_or(0);
        load[piece] += weight;
        piece_of.insert(name, piece);
    }
    let bitcode = module.write_bitcode_to_memory().as_slice().to_vec();
    let files: Vec<Option<String>> = match &shared.names[index] {
        Some(name) => piece_files(name).into_iter().map(Some).collect(),
        None => vec![None; count],
    };
    let (bitcode, piece_of, files) = (&bitcode, &piece_of, &files);
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..count)
            .map(|piece| {
                scope.spawn(move || {
                    let file = files.get(piece).cloned().flatten();
                    write_piece(bitcode, shared, index, piece, piece_of, file)
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err(String::from("a piece-writing thread panicked")))
            })
            .collect()
    })
}

/// One of [`write_pieces`]' objects, from the partition's bitcode.
fn write_piece(
    bitcode: &[u8],
    shared: &Shared<'_>,
    index: usize,
    piece: usize,
    piece_of: &std::collections::HashMap<String, usize>,
    file: Option<String>,
) -> Result<Built, String> {
    use inkwell::llvm_sys::core as llvm;
    let options = shared.options;
    let context = Context::create();
    let buffer = MemoryBuffer::create_from_memory_range_copy(bitcode, "shiba-piece");
    let module = context
        .create_module_from_ir(buffer)
        .map_err(|error| format!("LLVM could not read a piece: {}", error.to_string()))?;
    let functions: Vec<FunctionValue<'_>> = module.get_functions().collect();
    for function in functions {
        let Some(&home) = function
            .get_name()
            .to_str()
            .ok()
            .and_then(|name| piece_of.get(name))
        else {
            continue;
        };
        let value = function.as_global_value();
        let local = is_local(value.get_linkage());
        if home == piece {
            if local {
                value.set_linkage(Linkage::External);
                value.set_visibility(GlobalVisibility::Hidden);
            }
            continue;
        }
        let small = function
            .get_name()
            .to_str()
            .ok()
            .and_then(|name| shared.plan.functions.get(name))
            .is_some_and(|placed| placed.import);
        if small {
            value.set_linkage(Linkage::AvailableExternally);
            value.set_visibility(GlobalVisibility::Hidden);
        } else {
            declare_only(&module, function, true);
        }
    }
    // What one partition defines once, piece 0 defines.
    for global in module.get_globals() {
        let linkage = global.get_linkage();
        if global.is_declaration() || linkage == Linkage::LinkOnceODR {
            continue;
        }
        if is_local(linkage) {
            global.set_linkage(Linkage::External);
            global.set_visibility(GlobalVisibility::Hidden);
        }
        if piece != 0 {
            // SAFETY: clearing an initializer leaves a declaration.
            unsafe {
                llvm::LLVMSetInitializer(global.as_value_ref(), std::ptr::null_mut());
            }
        }
    }
    let machine = shared.machine()?;
    let run = |module: &Module<'_>, passes: &str| {
        module
            .run_passes(
                passes,
                &machine,
                inkwell::passes::PassBuilderOptions::create(),
            )
            .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))
    };
    run(&module, "globaldce,strip-dead-prototypes")?;
    let module = settled(&module);
    if options.optimize {
        inline_leaves(&module, &machine)?;
        run(&module, OPTIMIZE)?;
    }
    let bytes = write_object(&module, &machine)?;
    if let (Some(cache), Some(name)) = (&options.cache, &file) {
        keep(cache, name, &bytes, index * EDIT_PIECES + piece);
    }
    Ok(Built {
        bytes,
        reused: false,
        file,
    })
}

/// The object bytes of `module`.
fn write_object(module: &Module<'_>, machine: &TargetMachine) -> Result<Vec<u8>, String> {
    strip_unwind(module, machine)?;
    match machine.write_to_memory_buffer(module, FileType::Object) {
        Ok(buffer) => Ok(buffer.as_slice().to_vec()),
        Err(error) => Err(format!(
            "LLVM could not write the object: {}",
            error.to_string()
        )),
    }
}

/// Windows: no landing pads. The MSVC target has no Itanium unwinder
/// (`_Unwind_Resume`, a GCC personality), so a panic there does not drop the
/// LLVM frames' values: the runtime releases the held locks and jumps to the
/// catch point (`thread.c`'s `forced_unwind`). Every `invoke` becomes a
/// `call` and a branch to its normal block, the pads left unreachable are
/// deleted, and no function keeps a personality. A no-op elsewhere, and on a
/// module already stripped.
fn strip_unwind(module: &Module<'_>, machine: &TargetMachine) -> Result<(), String> {
    use inkwell::llvm_sys::core as llvm;
    use inkwell::values::InstructionOpcode;
    if !machine
        .get_triple()
        .as_str()
        .to_string_lossy()
        .contains("windows")
    {
        return Ok(());
    }
    let functions: Vec<FunctionValue<'_>> = module
        .get_functions()
        // SAFETY: reads whether the function has a personality.
        .filter(|function| unsafe { llvm::LLVMHasPersonalityFn(function.as_value_ref()) } != 0)
        .collect();
    if functions.is_empty() {
        return Ok(());
    }
    let cx = module.get_context();
    let nounwind = cx.create_enum_attribute(
        inkwell::attributes::Attribute::get_named_enum_kind_id("nounwind"),
        0,
    );
    // SAFETY: each `invoke` is rebuilt as a `call` of the same callee, type,
    // arguments, calling convention, attributes and location, placed before
    // it; its uses move to the call, then it is erased. Only terminators are
    // read after the block changed.
    unsafe {
        let builder =
            llvm::LLVMCreateBuilderInContext(llvm::LLVMGetModuleContext(module.as_mut_ptr()));
        for function in &functions {
            for block in function.get_basic_blocks() {
                let Some(term) = block.get_terminator() else {
                    continue;
                };
                if term.get_opcode() != InstructionOpcode::Invoke {
                    continue;
                }
                let invoke = term.as_value_ref();
                let count = llvm::LLVMGetNumArgOperands(invoke);
                let mut args: Vec<_> = (0..count)
                    .map(|i| llvm::LLVMGetOperand(invoke, i))
                    .collect();
                llvm::LLVMPositionBuilderBefore(builder, invoke);
                let call = llvm::LLVMBuildCall2(
                    builder,
                    llvm::LLVMGetCalledFunctionType(invoke),
                    llvm::LLVMGetCalledValue(invoke),
                    args.as_mut_ptr(),
                    count,
                    c"".as_ptr(),
                );
                llvm::LLVMSetInstructionCallConv(call, llvm::LLVMGetInstructionCallConv(invoke));
                // Return (0), every parameter (1..), the function (!0).
                let indexes = (0..=count).chain(std::iter::once(u32::MAX));
                for index in indexes {
                    let n = llvm::LLVMGetCallSiteAttributeCount(invoke, index);
                    if n == 0 {
                        continue;
                    }
                    let mut attrs = vec![std::ptr::null_mut(); n as usize];
                    llvm::LLVMGetCallSiteAttributes(invoke, index, attrs.as_mut_ptr());
                    for attr in attrs {
                        llvm::LLVMAddCallSiteAttribute(call, index, attr);
                    }
                }
                // Kind 0 is `dbg`: a call in a function with debug info needs it.
                let location = llvm::LLVMGetMetadata(invoke, 0);
                if !location.is_null() {
                    llvm::LLVMSetMetadata(call, 0, location);
                }
                llvm::LLVMReplaceAllUsesWith(invoke, call);
                llvm::LLVMBuildBr(builder, llvm::LLVMGetNormalDest(invoke));
                llvm::LLVMInstructionEraseFromParent(invoke);
            }
        }
        llvm::LLVMDisposeBuilder(builder);
    }
    module
        .run_passes(
            "unreachableblockelim",
            machine,
            inkwell::passes::PassBuilderOptions::create(),
        )
        .map_err(|error| {
            format!(
                "LLVM could not strip the landing pads: {}",
                error.to_string()
            )
        })?;
    for function in &functions {
        // SAFETY: no landing pad is left to need the personality.
        unsafe {
            llvm::LLVMSetPersonalityFn(function.as_value_ref(), std::ptr::null_mut());
        }
        function.add_attribute(inkwell::attributes::AttributeLoc::Function, nounwind);
    }
    if let Some(personality) = module.get_function(crate::lower::PERSONALITY) {
        // SAFETY: reads its first use; deletes only an unused declaration.
        unsafe {
            if llvm::LLVMGetFirstUse(personality.as_value_ref()).is_null() {
                personality.delete();
            }
        }
    }
    Ok(())
}

/// Give every mangled symbol this module defines internal linkage. The entry
/// point and anything exported under its own name stay visible.
fn internalize(module: &Module<'_>) {
    for function in module.get_functions() {
        if function.count_basic_blocks() > 0 && mangled(function.get_name()) {
            function.set_linkage(Linkage::Internal);
        }
    }
    for global in module.get_globals() {
        if global.get_initializer().is_some() && mangled(global.get_name()) {
            global.set_linkage(Linkage::Internal);
        }
    }
}

/// The name a function is emitted under: the C runtime's entry point for a
/// program's `main`, and the mangled symbol otherwise.
fn entry_name(
    ctxt: &GlobalCtxt<'_>,
    instance: &Instance,
    symbol: &str,
    options: &Options,
) -> String {
    let Instance::Fn { def, .. } = instance else {
        return symbol.to_string();
    };
    // A method named `main`, or a nested module's, is not the entry.
    let is_main = options.is_program
        && ctxt.pkg().is_program_main(*def)
        && matches!(ctxt.fn_sig(*def).map(|sig| sig.inputs.len()), Some(0));
    if is_main {
        ENTRY.to_string()
    } else {
        symbol.to_string()
    }
}

/// How a symbol is linked. Every symbol is `External` because a shiba package
/// is one module: `Linkage::Internal` would make the object's names invisible
/// to the linker, and the runtime calls `_S_shiba_main` by name.
fn linkage() -> Linkage {
    Linkage::External
}

/// Put the named enum attributes on a function. A name the linked LLVM does
/// not know is skipped rather than aborting the process.
pub(crate) fn add_attributes<'ctx>(
    cx: &'ctx Context,
    function: FunctionValue<'ctx>,
    names: &[&str],
) {
    use inkwell::attributes::{Attribute, AttributeLoc};
    for name in names {
        let kind = Attribute::get_named_enum_kind_id(name);
        if kind == 0 {
            continue;
        }
        // `uwtable` takes its kind: 1 is synchronous, which a panic (always a
        // call) needs; asynchronous tables cost an FDE per function on Apple.
        let value = u64::from(*name == "uwtable");
        let attr = cx.create_enum_attribute(kind, value);
        function.add_attribute(AttributeLoc::Function, attr);
    }
}

/// Apple's ABI keeps frame pointers; with them a frame's unwind entry is
/// compact, not an `__eh_frame` FDE.
pub(crate) fn frame_pointer<'ctx>(
    cx: &'ctx Context,
    function: FunctionValue<'ctx>,
    target: &target_lexicon::Triple,
) {
    if target.vendor == target_lexicon::Vendor::Apple {
        let attr = cx.create_string_attribute("frame-pointer", "non-leaf");
        function.add_attribute(inkwell::attributes::AttributeLoc::Function, attr);
    }
}

/// Mark a C function's narrow integer parameters `signext`/`zeroext`.
///
/// The platform ABI passes an `i8` or `i16` in a 32-bit register and leaves
/// the upper bits to the caller; without one of these attributes LLVM may
/// leave them undefined, and a callee compiled from C reads the whole
/// register (`family: u8` became `0x19e04`).
pub(crate) fn extend_narrow_parameters<'ctx>(
    cx: &'ctx Context,
    function: FunctionValue<'ctx>,
    ctxt: &GlobalCtxt<'_>,
    def: shiba_hir::DefId,
) {
    use inkwell::attributes::{Attribute, AttributeLoc};
    let Some(sig) = ctxt.fn_sig(def) else {
        return;
    };
    if sig.abi.is_none() {
        return;
    }
    // An aggregate return is written through a leading pointer.
    let mut index = u32::from(matches!(
        shiba_mono::layout_of(ctxt, sig.output).abi,
        shiba_mono::Abi::Aggregate
    ));
    for &param in &sig.inputs {
        let Some(types) = abi::param_types(cx, ctxt, param) else {
            return;
        };
        if let [BasicTypeEnum::IntType(int)] = types[..] {
            if int.get_bit_width() < 32 {
                let signed = matches!(ctxt.tcx().kind(param), TyKind::Int(IntTy::I8 | IntTy::I16));
                let name = if signed { "signext" } else { "zeroext" };
                let kind = Attribute::get_named_enum_kind_id(name);
                if kind != 0 {
                    let attr = cx.create_enum_attribute(kind, 0);
                    function.add_attribute(AttributeLoc::Param(index), attr);
                }
            }
        }
        index += types.len() as u32;
    }
}

/// Define one body.
///
/// The arguments are the package's LLVM context and its three handles, which
/// a struct cannot bundle without demanding that the locals outlive the
/// context they borrow — `Builder<'ctx>` and `Module<'ctx>` are tied to it.
#[allow(clippy::too_many_arguments)]
fn define_body<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    context: &'ctx Context,
    builder: &inkwell::builder::Builder<'ctx>,
    module: &Module<'ctx>,
    package: &str,
    sources: &shiba_span::SourceMap,
    body: &Body,
    function: FunctionValue<'ctx>,
    track_caller: bool,
    barrier: bool,
    overflow_checks: bool,
    vtable: Option<crate::lower::VtableFn<'_, 'ctx>>,
    unwinds: &shiba_mono::Unwinds,
) -> Result<(), String> {
    let entry = context.append_basic_block(function, "entry");
    builder.position_at_end(entry);
    let blocks: Vec<_> = body
        .blocks
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if index == 0 {
                entry
            } else {
                context.append_basic_block(function, "block")
            }
        })
        .collect();
    let mut lower = BodyLower::new(context, ctxt, builder, module, package, sources, body);
    lower.track_caller = track_caller;
    lower.barrier = barrier;
    lower.overflow_checks = overflow_checks;
    lower.vtable = vtable;
    lower.unwinds = Some(unwinds);
    lower.declare_locals(body, function);
    lower.init_locals(body, function);
    if lower.enter(body).is_none() {
        lower.fail("a body's entry could not be lowered");
    }
    let mut reached = vec![false; body.blocks.len()];
    let flags = lower.flags_on_entry(body);
    // What follows a call returning `!` is never reached (see `diverges`).
    for block in body.reverse_postorder_cut(|block| lower.diverges(body, block)) {
        reached[block.index()] = true;
        builder.position_at_end(blocks[block.index()]);
        lower.enter_block(&flags[block.index()]);
        let count = body.block(block).stmts.len();
        for (index, stmt) in body.block(block).stmts.iter().enumerate() {
            lower.span = body.span_at(block, index);
            if lower.stmt(body, stmt).is_none() {
                lower.fail("a statement could not be lowered");
            }
            lower.track(stmt);
        }
        lower.span = body.span_at(block, count);
        let term = &body.block(block).term;
        if lower.terminator(body, term, &blocks).is_none() {
            lower.fail("a terminator could not be lowered");
        }
    }
    // A block the body cannot reach still has to end in LLVM: `unreachable`
    // says the same thing the SIR does.
    for (index, block) in blocks.iter().enumerate() {
        if reached[index] {
            continue;
        }
        builder.position_at_end(*block);
        let _ = builder.build_unreachable();
    }
    match lower.failed {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// Define the C entry point around a `main` that returns a `Result`.
#[allow(clippy::too_many_arguments)]
fn define_entry<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    context: &'ctx Context,
    builder: &inkwell::builder::Builder<'ctx>,
    module: &Module<'ctx>,
    options: &Options,
    instances: &[Instance],
    def: shiba_hir::DefId,
    main: &str,
) -> Result<(), String> {
    let body = instances
        .iter()
        .find_map(|instance| match instance {
            Instance::Fn { def: at, body, .. } if *at == def => Some(body),
            _ => None,
        })
        .ok_or("`main` has no body")?;
    let target = module.get_function(main).ok_or("`main` is not declared")?;
    let entry = module.add_function(
        ENTRY,
        context.void_type().fn_type(&[], false),
        Some(linkage()),
    );
    let block = context.append_basic_block(entry, "entry");
    builder.position_at_end(block);
    let mut lower = BodyLower::new(
        context,
        ctxt,
        builder,
        module,
        &options.package,
        &options.sources,
        body,
    );
    if lower
        .entry_for(target, body.local(Local::RETURN).ty)
        .is_none()
    {
        lower.fail("the entry point could not be lowered");
    }
    match lower.failed {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// Register the target `triple` names, so LLVM can emit for it.
fn init_target(triple: &target_lexicon::Triple) {
    use target_lexicon::Architecture;
    llvm_options();
    #[cfg(windows)]
    crate::exit::keep();
    let config = InitializationConfig::default();
    match triple.architecture {
        Architecture::Aarch64(_) => Target::initialize_aarch64(&config),
        Architecture::X86_64 => Target::initialize_x86(&config),
        Architecture::Wasm32 => Target::initialize_webassembly(&config),
        Architecture::Riscv64(_) => Target::initialize_riscv(&config),
        Architecture::Arm(_) => Target::initialize_arm(&config),
        // Not `initialize_all`: it names every LLVM target, and the Windows
        // LLVM release archive builds only some (docs/windows.md), so shibac
        // would not link. An unregistered target fails at `machine`.
        _ => {}
    }
}

/// The locations unit: each line base symbol, hidden, holding its line
/// as a word.
pub(crate) fn line_object(options: &Options, bases: &[(String, u32)]) -> Result<Vec<u8>, String> {
    init_target(&options.target);
    let triple = TargetTriple::create(&options.target.to_string());
    let machine = machine(&triple, &options.target, false, None)?;
    let context = Context::create();
    let module = context.create_module("locations");
    module.set_triple(&triple);
    module.set_data_layout(&machine.get_target_data().get_data_layout());
    let word = context.ptr_sized_int_type(&machine.get_target_data(), None);
    for (symbol, line) in bases {
        let global = module.add_global(word, None, symbol);
        global.set_initializer(&word.const_int(u64::from(*line), false));
        global.set_constant(true);
        global.set_visibility(GlobalVisibility::Hidden);
    }
    write_object(&module, &machine)
}

/// The target machine for `triple`.
fn machine(
    triple: &TargetTriple,
    target: &target_lexicon::Triple,
    optimize: bool,
    target_cpu: Option<&str>,
) -> Result<TargetMachine, String> {
    let llvm_target = Target::from_triple(triple)
        .map_err(|error| format!("no LLVM target for `{triple}`: {}", error.to_string()))?;
    let level = if optimize {
        OptimizationLevel::Aggressive
    } else {
        OptimizationLevel::None
    };
    // wasm32-wasip1 links statically (docs/architecture.md, WebAssembly).
    let reloc = if target.architecture == target_lexicon::Architecture::Wasm32 {
        RelocMode::Static
    } else {
        RelocMode::PIC
    };
    // rustc's and clang's baseline for Apple silicon; LLVM's default is generic.
    let cpu = match (target.architecture, target.operating_system) {
        (target_lexicon::Architecture::Aarch64(_), target_lexicon::OperatingSystem::Darwin(_)) => {
            "apple-m1"
        }
        _ => "",
    };
    let (mut cpu, mut features) = (cpu.to_string(), String::new());
    match target_cpu {
        Some("native") => {
            if *target != target_lexicon::Triple::host() {
                return Err(format!(
                    "`target-cpu = \"native\"` needs the host target, not `{triple}`"
                ));
            }
            cpu = TargetMachine::get_host_cpu_name().to_string();
            features = TargetMachine::get_host_cpu_features().to_string();
        }
        Some(name) => cpu = name.to_string(),
        None => {}
    }
    llvm_target
        .create_target_machine(triple, &cpu, &features, level, reloc, CodeModel::Default)
        .ok_or_else(|| format!("LLVM cannot make a target machine for `{triple}`"))
}

/// The integer type `usize` is, which is the target's pointer width.
fn usize_type<'ctx>(cx: &'ctx Context, ctxt: &GlobalCtxt<'_>) -> inkwell::types::IntType<'ctx> {
    match shiba_mono::pointer_size(ctxt) {
        4 => cx.i32_type(),
        _ => cx.i64_type(),
    }
}

/// Process-wide LLVM options, set once. A lower SLP threshold vectorizes
/// nbody's force loop as Rust's does (3 vector `sqrt`s, not 2 + 2 scalar).
fn llvm_options() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let args = [c"shibac".as_ptr(), c"-slp-threshold=-2".as_ptr()];
        // SAFETY: valid C strings that outlive the call; LLVM copies what it keeps.
        unsafe {
            inkwell::llvm_sys::support::LLVMParseCommandLineOptions(
                args.len() as i32,
                args.as_ptr(),
                std::ptr::null(),
            );
        }
    });
}

/// Inline tiny leaf functions before the O3 pipeline, as rustc's MIR inliner
/// does. Otherwise `IPSCCP` pins their internal arguments to the callers'
/// ranges first, and `InstCombine` can turn float math into i64 multiplies
/// that NEON then scalarizes (spectral's `a`: 2.46 → 3.44 G).
fn inline_leaves(module: &Module<'_>, machine: &TargetMachine) -> Result<(), String> {
    let context = module.get_context();
    use inkwell::attributes::AttributeLoc;
    use inkwell::values::InstructionOpcode;
    let run = |passes: &str| {
        module
            .run_passes(
                passes,
                machine,
                inkwell::passes::PassBuilderOptions::create(),
            )
            .map_err(|error| format!("LLVM could not optimize: {}", error.to_string()))
    };
    let kind = |name: &str| inkwell::attributes::Attribute::get_named_enum_kind_id(name);
    let (always, never, cold) = (kind("alwaysinline"), kind("noinline"), kind("cold"));
    let mut marked = false;
    for function in module.get_functions() {
        let Some(block) = function.get_first_basic_block() else {
            continue;
        };
        // Lowering leaves a dead `unreachable` block after a `return`.
        let dead = |b: inkwell::basic_block::BasicBlock<'_>| {
            b.get_first_instruction()
                .is_some_and(|i| i.get_opcode() == InstructionOpcode::Unreachable)
        };
        if function
            .get_basic_blocks()
            .into_iter()
            .skip(1)
            .any(|b| !dead(b))
            || function.get_name().to_bytes() == ENTRY.as_bytes()
            || [never, cold].iter().any(|&k| {
                function
                    .get_enum_attribute(AttributeLoc::Function, k)
                    .is_some()
            })
        {
            continue;
        }
        let mut count = 0;
        let leaf = block.get_instructions().all(|inst| {
            // Unoptimized IR spills every local; only the rest counts.
            if !matches!(
                inst.get_opcode(),
                InstructionOpcode::Alloca | InstructionOpcode::Load | InstructionOpcode::Store
            ) {
                count += 1;
            }
            inst.get_opcode() != InstructionOpcode::Call
                || inst
                    .get_operand(inst.get_num_operands() - 1)
                    .and_then(inkwell::values::Operand::value)
                    .is_some_and(|callee| callee.get_name().to_bytes().starts_with(b"llvm."))
        });
        if leaf && count <= 16 {
            function.add_attribute(
                AttributeLoc::Function,
                context.create_enum_attribute(always, 0),
            );
            marked = true;
        }
    }
    if marked {
        run("always-inline")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hash placement can leave partitions empty; balancing
    /// moves whole units, and a small edit moves none.
    #[test]
    fn partitions_balance_and_stay_put_under_small_edits() {
        let place = |bump: u64| {
            let mut keyed = std::collections::HashMap::new();
            let mut total = 0;
            for index in 0..40u64 {
                let weight =
                    if index % 10 == 0 { 3000 } else { 100 + index } + bump * u64::from(index == 7);
                let unit = format!("_Spdf::m{index}");
                let part = (stable_hash(unit.as_bytes()) % 2) as usize;
                keyed.insert(unit, (weight, part));
                total += weight;
            }
            let load = balance(&mut keyed, 8, total);
            (keyed, load, total)
        };
        let (before, load, total) = place(0);
        assert!(
            load.iter().all(|&l| l <= total / 8 * 3 / 2 + 3000),
            "{load:?}"
        );
        assert!(*load.iter().max().unwrap() < 2 * total / 8, "{load:?}");
        let (after, _, _) = place(5);
        for (unit, (_, part)) in &before {
            assert_eq!(after[unit].1, *part, "{unit} moved");
        }
    }

    /// A partition of many small units carries their weight (each
    /// unit's weight rounded down to the comparison step counted as 0).
    #[test]
    fn small_units_weigh_on_their_partition() {
        let mut keyed = std::collections::HashMap::new();
        let mut total = 0;
        for index in 0..600u64 {
            keyed.insert(format!("_Sp::small{index}"), (10, 0));
            total += 10;
        }
        for part in 1..8usize {
            keyed.insert(format!("_Sp::big{part}"), (1000, part));
            total += 1000;
        }
        let load = balance(&mut keyed, 8, total);
        assert!(load[0] <= total / 8 * 5 / 4 + 10, "{load:?}");
        assert_eq!(load.iter().sum::<u64>(), total);
    }

    /// A chain unit heavier than a mean partition (a test runner
    /// calling each test once) keeps its lightest members up to the mean;
    /// a light one stays whole.
    #[test]
    fn a_heavy_chain_splits_into_its_members() {
        let mut weights = vec![100u64; 10];
        let mut chained = vec!["runner".to_string(); 10];
        weights.extend([50, 50]);
        chained.extend(["light".to_string(), "light".to_string()]);
        weights[0] = 20;
        let units = unchain(&weights, chained, |index| format!("own{index}"), 500);
        assert_eq!(units[0], "runner");
        assert_eq!(units[3], "runner");
        assert_eq!(units[9], "own9");
        assert_eq!(units.iter().filter(|unit| *unit == "runner").count(), 5);
        assert_eq!(units[10], "light");
        assert_eq!(units[11], "light");
    }

    /// A sparse build writes an empty partition list for a promoted
    /// global no emitted partition reached; reading that as one empty name
    /// dropped the whole plan, so the next edit was a whole build.
    #[test]
    fn an_empty_partition_list_is_no_partition() {
        assert_eq!(seen_list("", 4), Some(Vec::new()));
        assert_eq!(seen_list("0,2", 4), Some(vec![0, 2]));
        assert_eq!(seen_list("3", 4), Some(vec![3]));
        assert_eq!(seen_list("4", 4), None, "a partition past the count");
        assert_eq!(seen_list("0,x", 4), None, "not a number");
    }

    const BASE: &str = r#"
@s = private unnamed_addr constant [3 x i8] c"abc", align 1
@t = global { ptr, i64 } { ptr @s, i64 3 }

define i32 @f(i32 %a, ptr %p) #0 {
entry:
  %x = add i32 %a, 1
  %y = load i32, ptr %p, align 4
  %z = call i32 @g(i32 %x)
  %q = getelementptr inbounds i8, ptr @t, i64 8
  %c = icmp slt i32 %z, %y
  br i1 %c, label %t, label %e, !prof !0
t:
  ret i32 %x
e:
  ret i32 %y
}

declare i32 @g(i32)
declare i32 @h(i32)

attributes #0 = { nounwind }
!0 = !{!"branch_weights", i32 1, i32 9}
"#;

    /// Each chunk's full hash by name, `None` where the walk does not know
    /// the IR.
    fn hashes(ir: &str) -> std::collections::HashMap<String, Option<[u8; 32]>> {
        let context = Context::create();
        let buffer = MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "t");
        let module = context.create_module_from_ir(buffer).expect("valid IR");
        let chunks = chunks_of(&module);
        let index = chunks
            .iter()
            .enumerate()
            .map(|(at, chunk)| (chunk.name, at))
            .collect();
        let md = std::sync::Mutex::new(());
        let mut walk = Walk {
            index: &index,
            context: Raw(context.raw()),
            md: &md,
            types: PtrMap::default(),
            printed: PtrMap::default(),
            reach: PtrMap::default(),
            locals: PtrMap::default(),
        };
        chunks
            .iter()
            .map(|chunk| {
                let name = String::from_utf8_lossy(chunk.name).into_owned();
                (name, walk.chunk(chunk).map(|hashed| hashed.full))
            })
            .collect()
    }

    /// A partition built in pieces is named `<key>.s<n>.o`; its
    /// objects are the whole one plus each `<key>.s<n>.<i>.o`, `i` in
    /// `1..n`. A name without the `.s<n>` suffix (or with `n == 1`) is one
    /// object. `piece_files` must see every file a piece build wrote.
    #[test]
    fn piece_files_lists_pieces_only_for_a_piece_name() {
        assert_eq!(piece_files("abc.o"), ["abc.o"]);
        assert_eq!(piece_files("abc.s1.o"), ["abc.s1.o"]);
        assert_eq!(piece_files("abc.s2.o"), ["abc.s2.o", "abc.s2.1.o"]);
        assert_eq!(
            piece_files("abc.s4.o"),
            ["abc.s4.o", "abc.s4.1.o", "abc.s4.2.o", "abc.s4.3.o"]
        );
        // `.s0.o` is not a piece count and `.sx.o` not a number: kept whole.
        assert_eq!(piece_files("abc.s0.o"), ["abc.s0.o"]);
        assert_eq!(piece_files("abc.sx.o"), ["abc.sx.o"]);
        // No `.o` suffix: nothing is interpreted.
        assert_eq!(piece_files("abc.s2"), ["abc.s2"]);
    }

    /// `hex` and `unhex` round-trip every byte value, and unhex rejects
    /// anything that is not 64 hex digits.
    #[test]
    fn hex_round_trips_and_unhex_rejects_bad_input() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        let text = hex(&bytes);
        assert_eq!(text.len(), 512);
        assert!(text.starts_with("000102"));
        assert!(text.ends_with("fdfeff"));
        let mut digest = [0u8; 32];
        for (at, byte) in digest.iter_mut().enumerate() {
            *byte = (at as u8).wrapping_mul(7).wrapping_add(3);
        }
        let round = hex(&digest);
        assert_eq!(round.len(), 64);
        assert_eq!(unhex(&round), Some(digest));
        assert_eq!(unhex(""), None);
        assert_eq!(unhex(&round[..63]), None);
        assert_eq!(unhex(&format!("{round}0")), None);
        let mut bad = round.clone();
        bad.replace_range(0..1, "g");
        assert_eq!(unhex(&bad), None);
    }

    /// `seen_list` reads a comma-joined partition list, an empty one
    /// as no partitions, and rejects a non-number or a partition past the
    /// count, so a shape it does not know never becomes a plan.
    #[test]
    fn seen_list_parses_empty_and_valid_lists_only() {
        assert_eq!(seen_list("", 4), Some(Vec::new()));
        assert_eq!(seen_list("0,2,3", 4), Some(vec![0, 2, 3]));
        assert_eq!(seen_list("4", 4), None);
        assert_eq!(seen_list("0,x", 4), None);
        assert_eq!(seen_list("01", 4), Some(vec![1]));
    }

    /// `group_of` keeps the module path of a symbol and rejects what is not
    /// in a module (drop glue, a bare name).
    #[test]
    fn group_of_strips_the_fn_and_generics() {
        // A free function drops its `::<generics>` then itself.
        assert_eq!(group_of("crate::a::b::f::<ab12>"), Some("crate::a::b"));
        assert_eq!(group_of("crate::a::b::f"), Some("crate::a"));
        // An `impl` function drops from `::{` on.
        assert_eq!(
            group_of("crate::a::b::{impl T}::f::<ab12>"),
            Some("crate::a::b")
        );
        // A bare name, and a path too short to hold a module, are no group.
        assert_eq!(group_of("f"), None);
        assert_eq!(group_of("a::f"), None);
    }

    #[test]
    fn a_chunk_hash_changes_with_anything_that_reaches_the_object() {
        let base = hashes(BASE);
        assert!(base.values().all(Option::is_some), "{base:?}");
        // The same IR in another context, beside another body, hashes alike.
        let beside = format!("{BASE}\ndefine void @other() {{\n  ret void\n}}\n");
        let again = hashes(&beside);
        for (name, hash) in &base {
            assert_eq!(again[name], *hash, "{name}");
        }
        for (from, to, chunk) in [
            ("add i32", "add nsw i32", "f"),
            ("add i32", "add nuw i32", "f"),
            ("%a, 1", "%a, 2", "f"),
            ("align 4", "align 8", "f"),
            ("load i32", "load volatile i32", "f"),
            ("%z = call", "%z = tail call", "f"),
            ("@g(i32 %x)", "@g(i32 signext %x)", "f"),
            ("@g(i32 %x)", "@h(i32 %x)", "f"),
            ("inbounds i8", "i8", "f"),
            ("i64 8", "i64 4", "f"),
            ("slt", "sle", "f"),
            ("label %t, label %e", "label %e, label %t", "f"),
            ("i32 1, i32 9", "i32 1, i32 8", "f"),
            ("define i32 @f(i32 %a", "define i32 @f(i32 noundef %a", "f"),
            ("define i32 @f", "define internal i32 @f", "f"),
            ("{ nounwind }", "{ nounwind cold }", "f"),
            ("declare i32 @g(i32)", "declare i32 @g(i32) nounwind", "g"),
            ("c\"abc\"", "c\"abd\"", "s"),
            ("align 1", "align 2", "s"),
            ("{ ptr @s, i64 3 }", "{ ptr @s, i64 4 }", "t"),
            ("@t = global", "@t = constant", "t"),
        ] {
            assert!(BASE.contains(from), "{from}");
            let changed = hashes(&BASE.replacen(from, to, 1));
            let hash = changed[chunk].unwrap_or_else(|| panic!("{to}: unknown"));
            assert_ne!(Some(hash), base[chunk], "{from} -> {to}");
        }
        // An attribute the walk cannot read leaves the body without a hash.
        let range = BASE.replace("define i32 @f", "define range(i32 0, 9) i32 @f");
        assert_eq!(hashes(&range)["f"], None);
    }

    /// Partition 0's key, `f` its body and `g` partition 1's.
    fn key_of(ir: &str) -> Option<String> {
        let context = Context::create();
        let buffer = MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "t");
        let module = context.create_module_from_ir(buffer).expect("valid IR");
        let placed = |part| Placed {
            part,
            import: false,
            local: false,
            weight: 1,
            home: part,
            home_local: false,
        };
        let plan = Plan {
            count: 2,
            functions: [("f".to_string(), placed(0)), ("g".to_string(), placed(1))]
                .into_iter()
                .collect(),
            load: vec![1, 1],
        };
        let cache = crate::Cache {
            dir: std::path::PathBuf::new(),
            salt: Vec::new(),
            instances: None,
            statics: Vec::new(),
            sparse: None,
            shared: None,
        };
        let options = Options {
            package: String::from("t"),
            target: target_lexicon::Triple::host(),
            is_program: true,
            optimize: true,
            lto: true,
            sources: shiba_span::SourceMap::default(),
            kept_closures: rustc_hash::FxHashSet::default(),
            overflow_checks: true,
            target_cpu: None,
            unwinds: None,
            whole: false,
            cache: None,
            threads: 1,
            budget_percent: 0,
            gate: None,
        };
        partition_keys(&module, &plan, &cache, &options, 1, &[0])
            .remove(0)
            .0
    }

    /// Build `source` as a one-module program package and hand its context and
    /// instances to `f`.
    fn with_instances<R>(source: &str, f: impl FnOnce(&GlobalCtxt<'_>, &[Instance]) -> R) -> R {
        let mut sink = shiba_diag::ErrorSink::new();
        let tokens = shiba_lexer::tokenize(shiba_span::FileId(0), source, &mut sink);
        let file = shiba_parser::parse_file(shiba_span::FileId(0), source, &tokens, &mut sink);
        assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
        let files = vec![(shiba_resolve::ModulePath::root(), file)];
        let (mut package, sink) = shiba_resolve::collect(shiba_hir::PkgId(0), files.clone());
        assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
        let mut sink =
            shiba_resolve::resolve(&mut package, &files, &shiba_resolve::Roots::default());
        let (ctxt, mut global) = GlobalCtxt::build(&package);
        sink.extend(global.take());
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let (instances, sink) = shiba_mono::collect_instances(&ctxt, &shiba_mono::roots(&ctxt));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        f(&ctxt, &instances)
    }

    /// The name every function of `source` is emitted under, in instance
    /// order and without deduplicating: two functions must not claim one name.
    fn emitted_names(source: &str) -> Vec<String> {
        with_instances(source, |ctxt, instances| {
            let options = Options {
                package: String::from("app"),
                target: target_lexicon::Triple::host(),
                is_program: true,
                optimize: false,
                lto: false,
                sources: shiba_span::SourceMap::default(),
                kept_closures: rustc_hash::FxHashSet::default(),
                overflow_checks: true,
                target_cpu: None,
                unwinds: None,
                whole: false,
                cache: None,
                threads: 1,
                budget_percent: 0,
                gate: None,
            };
            instances
                .iter()
                .map(|instance| {
                    let symbol = instance.symbol(ctxt, &options.package);
                    entry_name(ctxt, instance, &symbol, &options)
                })
                .collect()
        })
    }

    /// Only the root module's free `main` becomes `_S_shiba_main`.
    /// If a method of that name claimed it too, LLVM would rename the second
    /// claimant `_S_shiba_main.NN` with a suffix that moves between builds; a
    /// partial plan keyed on the old name is then refused and the release
    /// build runs twice (`llvm partial: retried whole`).
    #[test]
    fn a_method_named_main_is_not_the_entry_point() {
        let names = emitted_names(
            "\
struct Det {
    count: i32
}

impl Det {
    fn main() -> Det {
        Det { count: 3 }
    }
}

fn main() {
    let d = Det::main()
}
",
        );
        assert_eq!(
            names.iter().filter(|name| name.starts_with(ENTRY)).count(),
            1,
            "{names:#?}"
        );
        assert!(names.iter().any(|name| name == ENTRY), "{names:#?}");
        // The method keeps its own mangled name, which no build renumbers.
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("_Sapp::") && name.contains("{impl Det}::main")),
            "{names:#?}"
        );
    }

    /// A nested module's `main` is not the entry point either.
    #[test]
    fn a_nested_module_main_is_not_the_entry_point() {
        let names = emitted_names(
            "\
mod sub {
    pub fn main() -> i32 {
        4
    }
}

fn main() {
    let x = sub::main()
}
",
        );
        assert_eq!(
            names.iter().filter(|name| name.starts_with(ENTRY)).count(),
            1,
            "{names:#?}"
        );
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("_Sapp::") && name.contains("sub::main")),
            "{names:#?}"
        );
    }

    #[test]
    fn a_partition_keys_alike_whether_its_callees_are_defined_or_declared() {
        let f = "define void @f() {\n  call void @g(i32 1)\n  ret void\n}\n";
        let attrs = "attributes #0 = { nounwind }\n";
        // A whole build defines `g`; an edit's partial module declares it as
        // the cut of the whole module would.
        let whole = format!(
            "{f}define internal void @g(i32 %x) #0 personality ptr null {{\n  ret void\n}}\n{attrs}"
        );
        let partial = format!("{f}declare hidden void @g(i32) #0\n{attrs}");
        let key = key_of(&whole);
        assert!(key.is_some());
        assert_eq!(key_of(&partial), key);
        // Its body is not in partition 0's object.
        let body = format!("{f}define internal void @g(i32 %x) #0 {{\n  unreachable\n}}\n{attrs}");
        assert_eq!(key_of(&body), key);
        // What a caller is compiled against is.
        let bare = format!("{f}declare hidden void @g(i32)\n");
        assert_ne!(key_of(&bare), key);
        let exported = whole.replace("define internal", "define");
        assert_ne!(key_of(&exported), key);
        let wide = partial.replace("(i32)", "(i64)").replace("i32 1", "i64 1");
        assert_ne!(key_of(&wide), key);
    }

    /// A child reads only its half: the lazily cut module is the
    /// eagerly parsed one after `keep_only`.
    #[test]
    fn a_lazily_cut_module_is_the_parsed_one_kept_to_its_parts() {
        let ir = "\
define i64 @f0(i64 %x) {\n  %y = call i64 @f2(i64 %x)\n  ret i64 %y\n}\n\
define internal i64 @f1(i64 %x) {\n  %y = call i64 @f0(i64 %x)\n  ret i64 %y\n}\n\
define i64 @f2(i64 %x) {\n  %y = add i64 %x, 1\n  ret i64 %y\n}\n\
define i64 @g(i64 %x) {\n  %y = call i64 @f1(i64 %x)\n  ret i64 %y\n}\n";
        let placed = |part, import| Placed {
            part,
            import,
            local: false,
            weight: 1,
            home: part,
            home_local: false,
        };
        let plan = Plan {
            count: 3,
            functions: [
                ("f0", placed(0, false)),
                ("f1", placed(1, false)),
                ("f2", placed(2, true)),
            ]
            .into_iter()
            .map(|(name, placed)| (name.to_string(), placed))
            .collect(),
            load: vec![1; 3],
        };
        let bitcode = {
            let context = Context::create();
            let buffer = MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "t");
            let module = context.create_module_from_ir(buffer).expect("valid IR");
            module.write_bitcode_to_memory()
        };
        let parts = [1];
        let context = Context::create();
        let eager = context
            .create_module_from_ir(MemoryBuffer::create_from_memory_range_copy(
                bitcode.as_slice(),
                "t",
            ))
            .expect("bitcode");
        keep_only(&eager, &plan, &parts);
        let copy = MemoryBuffer::create_from_memory_range_copy(bitcode.as_slice(), "t");
        let lazy = parse_cut(&context, copy, &plan, &parts).expect("bitcode");
        keep_only(&lazy, &plan, &parts);
        let defined = |module: &Module<'_>, name| {
            module
                .get_function(name)
                .expect("kept")
                .count_basic_blocks()
                > 0
        };
        assert!(!defined(&lazy, "f0"));
        assert!(defined(&lazy, "f1") && defined(&lazy, "f2") && defined(&lazy, "g"));
        assert_eq!(
            lazy.print_to_string().to_string(),
            eager.print_to_string().to_string()
        );
    }

    /// A partition module is parsed only once it holds a permit, so
    /// no more are alive at once than threads build them.
    #[test]
    fn partition_modules_alive_at_once_stay_within_the_threads() {
        let count = 8;
        let ir: String = (0..count)
            .map(|part| {
                format!(
                    "define i64 @f{part}(i64 %x) {{\n  %y = mul i64 %x, {}\n  ret i64 %y\n}}\n",
                    part + 3
                )
            })
            .collect();
        let context = Context::create();
        let buffer = MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "t");
        let module = context.create_module_from_ir(buffer).expect("valid IR");
        let placed = |part| Placed {
            part,
            import: false,
            local: false,
            weight: 1,
            home: part,
            home_local: false,
        };
        let plan = Plan {
            count,
            functions: (0..count)
                .map(|part| (format!("f{part}"), placed(part)))
                .collect(),
            load: vec![1; count],
        };
        let options = Options {
            package: String::from("t"),
            target: target_lexicon::Triple::host(),
            is_program: true,
            optimize: true,
            lto: true,
            sources: shiba_span::SourceMap::default(),
            kept_closures: rustc_hash::FxHashSet::default(),
            overflow_checks: true,
            target_cpu: None,
            unwinds: None,
            whole: false,
            cache: None,
            threads: 2,
            budget_percent: 0,
            gate: None,
        };
        init_target(&options.target);
        let triple = TargetTriple::create(&options.target.to_string());
        let written = write_partitions(&plan, &module, &options, &triple, None)
            .expect("built")
            .expect("a whole module");
        assert_eq!(written.built.len(), count);
        assert!(
            (1..=2).contains(&written.most_live),
            "{} modules alive at once",
            written.most_live
        );
    }
}
