//! SIR to Cranelift IR to object files.

mod abi;
mod forward;
mod func;
mod glue;
mod inline;
mod parallel;
mod promote;
mod rotate;
#[cfg(test)]
mod tests;
mod times;
mod unwind;

pub use times::{counts_copies, take_times};

use cranelift_codegen::ir::{
    immediates::Imm64, ExtFuncData, ExternalName, FuncRef, Function, GlobalValue, GlobalValueData,
    InstBuilder, Signature, Type, UserExternalName, UserFuncName,
};
use cranelift_codegen::isa::{self, CallConv};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use rustc_hash::{FxHashMap, FxHashSet};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::DefId;
use shiba_mono::{layout_of, vtable_methods, Instance, Reloc, VTABLE_FIRST_METHOD};
use shiba_span::{SourceMap, Span};
use shiba_typeck::{GlobalCtxt, Reader};
use shiba_types::{Substs, TraitRef, Ty};
use std::sync::Arc;
use target_lexicon::Triple;

/// The symbol the C runtime calls to start a shibalang program.
pub const ENTRY: &str = "_S_shiba_main";

/// The runtime function a failed assertion calls: the panic code as a C
/// string, then the message, the file and the line.
pub const PANIC: &str = "shiba_rt_panic";

/// What codegen needs to know about the package it is emitting.
#[derive(Debug, Clone)]
pub struct Options {
    /// The name mangled symbols start with.
    pub package: String,
    /// The target to emit for.
    pub target: Triple,
    /// Whether this package is the program, whose `main` becomes the entry
    /// point.
    pub is_program: bool,
    /// Set if the objects make a static library: whether a panic of the main thread unwinds.
    /// Those that export name the runtime's panic flags, which its archive defines.
    pub static_library: Option<bool>,
    /// Whether to optimize and inline: release, or a dev `opt >= 2`.
    pub optimize: bool,
    /// Cranelift's `opt_level = speed` without the release inlining,
    /// so unit objects stay reusable: a dev profile's `opt >= 1`.
    pub speed: bool,
    /// The sources, which panic locations are read from.
    pub sources: SourceMap,
    /// Closures whose bodies leave their environment to the caller, so a
    /// `dyn FnOnce` call drops it after the body returns.
    pub kept_closures: FxHashSet<DefId>,
    /// The statics a library exports, defined whether or not a body names them.
    pub kept_statics: Vec<DefId>,
    /// The symbols of those that point at code: foreign code may call it, as an
    /// exported function.
    pub calling_statics: Vec<String>,
    /// How many threads an optimized build compiles bodies on.
    pub threads: usize,
    /// Whether `+ - *` panic on overflow (the default). `overflow-checks =
    /// false` lowers them as the wrapping op with a constant `false` flag, so
    /// the assertion after it folds away (SPEC §5.2). Division checks stay.
    pub overflow_checks: bool,
    /// `target-cpu`: `native` or an LLVM CPU name. Only LLVM reads it.
    pub target_cpu: Option<String>,
    /// The top modules (`std`, dependencies; a unit is `pkg::<top>…`) whose units compile at
    /// `deps_opt` instead of the package's own `opt`.
    pub deps_roots: Vec<String>,
    pub deps_opt: u8,
}

impl Options {
    /// Options for the host target.
    #[must_use]
    pub fn host(package: &str) -> Options {
        Options {
            package: package.to_string(),
            target: Triple::host(),
            is_program: true,
            static_library: None,
            optimize: false,
            speed: false,
            sources: SourceMap::new(),
            kept_closures: FxHashSet::default(),
            kept_statics: Vec::new(),
            calling_statics: Vec::new(),
            threads: 1,
            overflow_checks: true,
            target_cpu: None,
            deps_roots: Vec::new(),
            deps_opt: 0,
        }
    }
}

/// One object file, ready to be linked.
#[derive(Debug, Clone)]
pub struct ObjectFile {
    /// The name of the package the object holds.
    pub name: String,
    /// The bytes to write.
    pub bytes: Vec<u8>,
}

/// The codegen unit drop glue, vtables and statics go into.
pub const GLUE_UNIT: &str = "{glue}";

/// One codegen unit of a split build.
#[derive(Debug, Clone)]
pub struct UnitPlan {
    pub name: String,
    /// Indices into the instances.
    pub instances: Vec<usize>,
    /// The statics this unit defines.
    pub statics: Vec<DefId>,
    /// Whether to emit it; a unit not built is only referenced.
    pub build: bool,
}

/// Every static the instances' bodies name, in `DefId` order.
#[must_use]
pub fn statics(instances: &[Instance]) -> Vec<DefId> {
    use shiba_sir::{ConstKind, Operand, Rvalue, Stmt, Terminator};
    let mut found = Vec::new();
    let mut operand = |operand: &Operand| {
        if let Operand::Const(shiba_sir::Const {
            kind: ConstKind::Static(def),
            ..
        }) = operand
        {
            found.push(*def);
        }
    };
    for body in instances.iter().filter_map(Instance::body) {
        for block in &body.blocks {
            for stmt in &block.stmts {
                let Stmt::Assign(_, rvalue) = stmt else {
                    continue;
                };
                match rvalue {
                    Rvalue::Use(value)
                    | Rvalue::Repeat(value, _)
                    | Rvalue::UnOp(_, value)
                    | Rvalue::Cast(_, value, _) => operand(value),
                    Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                        operand(left);
                        operand(right);
                    }
                    Rvalue::Aggregate(_, values) => values.iter().for_each(&mut operand),
                    Rvalue::Ref(..)
                    | Rvalue::AddrOf(..)
                    | Rvalue::Len(_)
                    | Rvalue::Discriminant(_) => {}
                }
            }
            match &block.term {
                Terminator::SwitchInt(value, ..) => operand(value),
                Terminator::Assert { cond, index, .. } => {
                    operand(cond);
                    if let Some((at, len)) = index {
                        operand(at);
                        operand(len);
                    }
                }
                Terminator::Call { func, args, .. } => {
                    operand(func);
                    args.iter().for_each(&mut operand);
                }
                Terminator::Goto(_)
                | Terminator::Return
                | Terminator::Unreachable
                | Terminator::Drop { .. } => {}
            }
        }
    }
    found.sort_by_key(|def| def.index);
    found.dedup();
    found
}

/// The target `options` names, without its optimizer unless `optimize`.
fn target_isa(options: &Options, sink: &mut ErrorSink) -> Option<isa::OwnedTargetIsa> {
    isa_with(options, options.optimize || options.speed, sink)
}

/// [`target_isa`] with `speed` naming whether its optimizer is on.
fn isa_with(options: &Options, speed: bool, sink: &mut ErrorSink) -> Option<isa::OwnedTargetIsa> {
    let mut flags = settings::builder();
    let _ = flags.set("opt_level", if speed { "speed" } else { "none" });
    // The IR verifier is a third of a debug unit's compile: on in a debug
    // `shibac` (the tests) or with `SHIBA_CLIF_VERIFY`, as cg_clif does.
    let verify = cfg!(debug_assertions) || std::env::var_os("SHIBA_CLIF_VERIFY").is_some();
    let _ = flags.set("enable_verifier", if verify { "true" } else { "false" });
    target_flags(options, &mut flags);
    let builder = match isa::lookup(options.target.clone()) {
        Ok(builder) => builder,
        Err(error) => {
            sink.emit(failure(format!(
                "cannot target `{}`: {error}",
                options.target
            )));
            return None;
        }
    };
    match builder.finish(settings::Flags::new(flags)) {
        Ok(isa) => Some(isa),
        Err(error) => {
            sink.emit(failure(format!("the target settings are invalid: {error}")));
            None
        }
    }
}

/// The flags every ISA for `options.target` needs, whatever its optimizer.
fn target_flags(options: &Options, flags: &mut settings::Builder) {
    // A panic walks the frame-pointer chain to find each frame's table.
    let _ = flags.set("preserve_frame_pointers", "true");
    // `i128` arguments and returns as LLVM (and so clang and rustc) pass them,
    // under SysV and Win64 alike; Cranelift panics on them otherwise (x64
    // `abi.rs`). rustc_codegen_cranelift sets it on every target too.
    let _ = flags.set("enable_llvm_abi_extensions", "true");
    // Windows commits a thread's stack one guard page at a time: a frame
    // larger than a page must touch each page in order, or it faults past
    // the guard (what MSVC's `__chkstk` does; inline needs no symbol).
    if options.target.operating_system == target_lexicon::OperatingSystem::Windows {
        let _ = flags.set("enable_probestack", "true");
        let _ = flags.set("probestack_strategy", "inline");
    }
}

/// The target for the dependency units, when they differ from the
/// package's.
fn deps_isa(options: &Options, sink: &mut ErrorSink) -> Option<isa::OwnedTargetIsa> {
    if options.deps_roots.is_empty() || options.optimize {
        return None;
    }
    isa_with(options, options.deps_opt >= 1, sink)
}

fn object_module(
    isa: isa::OwnedTargetIsa,
    options: &Options,
    sink: &mut ErrorSink,
) -> Option<ObjectModule> {
    let libcalls = cranelift_module::default_libcall_names();
    match ObjectBuilder::new(isa, options.package.clone(), libcalls) {
        Ok(object) => Some(ObjectModule::new(object)),
        Err(error) => {
            sink.emit(failure(format!("cannot start an object file: {error}")));
            None
        }
    }
}

/// The locations unit: each line base symbol, `Hidden`, holding its
/// line as a little-endian word.
pub fn line_object(options: &Options, bases: &[(String, u32)]) -> Result<Vec<u8>, String> {
    let mut sink = ErrorSink::new();
    let isa = target_isa(options, &mut sink);
    let mut module = isa
        .and_then(|isa| object_module(isa, options, &mut sink))
        .ok_or_else(|| "cannot start the locations unit".to_string())?;
    for (symbol, line) in bases {
        let id = module
            .declare_data(symbol, Linkage::Hidden, false, false)
            .map_err(|error| format!("cannot declare `{symbol}`: {error}"))?;
        let mut desc = DataDescription::new();
        desc.define(u64::from(*line).to_le_bytes().to_vec().into_boxed_slice());
        desc.set_align(8);
        module
            .define_data(id, &desc)
            .map_err(|error| format!("cannot write `{symbol}`: {error}"))?;
    }
    module
        .finish()
        .emit()
        .map_err(|error| format!("cannot write the locations unit: {error}"))
}

/// The object `m` built, or the diagnostic that says why there is none.
fn finish(mut m: ModuleCtx<'_, '_>, sink: &mut ErrorSink) -> Option<Vec<u8>> {
    unwind::emit(&mut m);
    if let Some(unwinds) = m.static_library {
        unwind::name_panic_flags(&mut m, unwinds);
    }
    if let Some(span) = m.too_large.take() {
        sink.emit(Diagnostic::error(codes::E1021, span, TOO_LARGE));
        return None;
    }
    if let Some(message) = m.broken.take() {
        sink.emit(Diagnostic::error(codes::E1009, m.broken_at, message));
        return None;
    }
    match m.module.finish().emit() {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            sink.emit(failure(format!("cannot write the object file: {error}")));
            None
        }
    }
}

/// Emit every instance of a package into one object file.
///
/// A program whose `main` the backend could not represent yields no object and
/// the diagnostics that say why, so a caller never links a half-built program.
pub fn codegen_package(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> (Option<ObjectFile>, ErrorSink) {
    let mut sink = ErrorSink::new();
    let Some(isa) = target_isa(options, &mut sink) else {
        return (None, sink);
    };
    let Some(module) = object_module(isa, options, &mut sink) else {
        return (None, sink);
    };
    let mut m = ModuleCtx::new(ctxt, options, module);
    if options.optimize {
        m.lower_isa = no_opt_isa(options);
    }
    let instances: Vec<&Instance> = instances.iter().collect();
    m.declare(&instances);
    for &def in &options.kept_statics {
        m.static_id(def);
    }
    m.define_all(&instances);
    let object = finish(m, &mut sink).map(|bytes| ObjectFile {
        name: options.package.clone(),
        bytes,
    });
    (object, sink)
}

/// The target without its optimizer, which lowers bodies optimized already.
fn no_opt_isa(options: &Options) -> Option<isa::OwnedTargetIsa> {
    let mut flags = settings::builder();
    let _ = flags.set("opt_level", "none");
    target_flags(options, &mut flags);
    isa::lookup(options.target.clone())
        .ok()
        .and_then(|builder| builder.finish(settings::Flags::new(flags)).ok())
}

/// Emit the units marked `build`, one object each, in `units` order.
/// Any failure yields no objects at all. [`Units`] emits them one at a time,
/// so a caller can spread them over threads.
pub fn codegen_units(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
    units: &[UnitPlan],
) -> (Vec<ObjectFile>, ErrorSink) {
    let split = match Units::new(ctxt, instances, options, units) {
        Ok(split) => split,
        Err(sink) => return (Vec::new(), sink),
    };
    let mut objects = Vec::new();
    for (unit, plan) in units.iter().enumerate() {
        if !plan.build {
            continue;
        }
        match split.emit(unit) {
            (Some(object), _) => objects.push(object),
            (None, sink) => return (Vec::new(), sink),
        }
    }
    (objects, ErrorSink::new())
}

/// The instance that becomes the entry point, and its symbol when it returns
/// nothing and so is emitted under [`ENTRY`].
#[must_use]
pub fn entry(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> (Option<usize>, Option<String>) {
    // The first instance `declare` would take for the entry point.
    let main = instances.iter().position(|instance| match instance {
        Instance::Fn { def, .. } => {
            options.is_program
                && ctxt.pkg().is_program_main(*def)
                && matches!(ctxt.fn_sig(*def).map(|sig| sig.inputs.len()), Some(0))
        }
        _ => false,
    });
    let renamed = main.and_then(|index| {
        let body = instances[index].body()?;
        let ret = body.local(shiba_sir::Local::RETURN).ty;
        matches!(layout_of(ctxt, ret).abi, shiba_mono::Abi::Zst)
            .then(|| instances[index].symbol(ctxt, &options.package))
    });
    (main, renamed)
}

/// A package split into codegen units. Every instance and static
/// belongs to exactly one unit. A package symbol is `Hidden` in its unit
/// and an import in the others; strings, locations and the drop glue no
/// instance defines stay local to each unit. The entry point goes with
/// `main`.
pub struct Units<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    instances: &'a [Instance],
    options: &'a Options,
    plans: &'a [UnitPlan],
    isa: isa::OwnedTargetIsa,
    /// The unit defining each package symbol.
    defined: FxHashMap<String, usize>,
    /// The instance that becomes the entry point.
    main: Option<usize>,
    /// `main`'s symbol, when it returns nothing and so is emitted under
    /// [`ENTRY`], which other units then call it by.
    renamed: Option<String>,
    /// The target for `std`'s and the dependencies' units.
    deps_isa: Option<isa::OwnedTargetIsa>,
}

impl<'a, 'pkg> Units<'a, 'pkg> {
    /// The split of `instances` that `plans` describes.
    ///
    /// # Errors
    ///
    /// The diagnostic saying why the target cannot be emitted for.
    pub fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        instances: &'a [Instance],
        options: &'a Options,
        plans: &'a [UnitPlan],
    ) -> Result<Units<'a, 'pkg>, ErrorSink> {
        let mut sink = ErrorSink::new();
        let Some(isa) = target_isa(options, &mut sink) else {
            return Err(sink);
        };
        let deps_isa = deps_isa(options, &mut sink);
        let package = &options.package;
        let mut defined: FxHashMap<String, usize> = FxHashMap::default();
        for (unit, plan) in plans.iter().enumerate() {
            for &index in &plan.instances {
                defined.insert(instances[index].symbol(ctxt, package), unit);
            }
            for &def in &plan.statics {
                defined.insert(
                    shiba_mono::symbol(ctxt, package, def, &Substs::empty()),
                    unit,
                );
            }
        }
        let (main, renamed) = entry(ctxt, instances, options);
        Ok(Units {
            ctxt,
            instances,
            options,
            plans,
            isa,
            defined,
            main,
            renamed,
            deps_isa,
        })
    }

    /// A split of which only the units to build have their
    /// instances: `defined` says which unit defines each package symbol, `main`
    /// is the entry point's instance when its unit is built, and `renamed`
    /// its symbol when it is emitted under [`ENTRY`].
    ///
    /// # Errors
    ///
    /// The diagnostic saying why the target cannot be emitted for.
    pub fn partial(
        ctxt: &'a GlobalCtxt<'pkg>,
        instances: &'a [Instance],
        options: &'a Options,
        plans: &'a [UnitPlan],
        defined: FxHashMap<String, usize>,
        main: Option<usize>,
        renamed: Option<String>,
    ) -> Result<Units<'a, 'pkg>, ErrorSink> {
        let mut sink = ErrorSink::new();
        let Some(isa) = target_isa(options, &mut sink) else {
            return Err(sink);
        };
        let deps_isa = deps_isa(options, &mut sink);
        Ok(Units {
            ctxt,
            instances,
            options,
            plans,
            isa,
            defined,
            main,
            renamed,
            deps_isa,
        })
    }

    /// The instance that becomes the entry point.
    #[must_use]
    pub fn main(&self) -> Option<usize> {
        self.main
    }

    /// Whether the entry point is emitted under [`ENTRY`].
    #[must_use]
    pub fn renamed(&self) -> bool {
        self.renamed.is_some()
    }

    /// The object of unit `unit`, or the diagnostics that say why there is
    /// none.
    #[must_use]
    pub fn emit(&self, unit: usize) -> (Option<ObjectFile>, ErrorSink) {
        let mut sink = ErrorSink::new();
        let plan = &self.plans[unit];
        let deps = self.deps_isa.is_some()
            && plan
                .name
                .strip_prefix("pkg::")
                .and_then(|path| path.split("::").next())
                .is_some_and(|top| self.options.deps_roots.iter().any(|root| root == top));
        let isa = match &self.deps_isa {
            Some(isa) if deps => isa.clone(),
            _ => self.isa.clone(),
        };
        let Some(module) = object_module(isa, self.options, &mut sink) else {
            return (None, sink);
        };
        let mut m = ModuleCtx::new(self.ctxt, self.options, module);
        if deps && self.options.deps_opt >= 2 {
            m.optimize = true;
            m.lower_isa = no_opt_isa(self.options);
        }
        m.split = Some((&self.defined, unit));
        m.program = self
            .main
            .is_some_and(|index| plan.instances.contains(&index));
        if let Some(symbol) = self.renamed.as_ref().filter(|_| !m.program) {
            m.names.insert(symbol.clone(), ENTRY.to_string());
        }
        let own: Vec<&Instance> = plan.instances.iter().map(|&i| &self.instances[i]).collect();
        if own
            .iter()
            .any(|instance| matches!(instance, Instance::Vtable(..)))
        {
            m.know_closures(self.instances);
        }
        m.declare(&own);
        for &def in &plan.statics {
            if self.ctxt.pkg().def(def).kind != shiba_hir::DefKind::ExternStatic {
                m.static_id(def);
            }
        }
        m.define_all(&own);
        let object = finish(m, &mut sink).map(|bytes| ObjectFile {
            name: plan.name.clone(),
            bytes,
        });
        (object, sink)
    }
}

/// A body's machine code, compiled off the module.
enum Code {
    Bytes {
        alignment: u64,
        bytes: Vec<u8>,
        relocs: Vec<cranelift_module::ModuleReloc>,
        /// Where its slots ended up, for its unwind table.
        frame: Option<cranelift_codegen::MachBufferFrameLayout>,
    },
    /// Not optimized: the module compiles it.
    Plain(Box<Context>),
    Failed(String),
}

/// What compiling one held-back body needs, shared by the threads.
struct Job<'a> {
    isa: &'a dyn isa::TargetIsa,
    /// The target without its optimizer.
    lower: Option<&'a dyn isa::TargetIsa>,
    no_inline: &'a FxHashSet<FuncId>,
    hinted: &'a FxHashSet<FuncId>,
}

impl Job<'_> {
    /// Inline `small` callees into `func`, optimize and lower it: its
    /// inlinable form, if small, and its code.
    fn run<'s>(
        &self,
        id: FuncId,
        mut func: Function,
        small: &dyn Fn(FuncId) -> Option<&'s Function>,
    ) -> (Option<Function>, Code) {
        let mut inliner = inline::Inliner::new(&mut func, id, small);
        let own = func.sized_stack_slots.len();
        let mut ctx = Context::for_function(func);
        let inlined = ctx.inline(&mut inliner).is_ok();
        unwind::clear_inlined(&mut ctx.func, own);
        promote::run(&mut ctx.func);
        if inlined {
            inliner.share_slots(&mut ctx.func);
        }
        simplify(self.isa, &mut ctx);
        // Optimized here rather than when compiled, so the passes after
        // the e-graph see its result; compiling then lowers as is.
        let mut plane = cranelift_codegen::control::ControlPlane::default();
        let lower = self.lower.filter(|_| {
            ctx.optimize(self.isa, &mut plane).is_ok() && after_egraph(self.isa, &mut ctx)
        });
        let Some(lower) = lower else {
            return (None, Code::Plain(Box::new(ctx)));
        };
        let limit = if self.hinted.contains(&id) {
            inline::HINTED
        } else {
            inline::SMALL
        };
        let small = (!self.no_inline.contains(&id) && inline::small(&ctx.func, limit)).then(|| {
            let mut copy = ctx.func.clone();
            unwind::clear_on_return(&mut copy);
            copy
        });
        (small, lower_code(id, &mut ctx, lower))
    }
}

/// Lower `ctx`, optimized already.
fn lower_code(id: FuncId, ctx: &mut Context, lower: &dyn isa::TargetIsa) -> Code {
    let mut plane = cranelift_codegen::control::ControlPlane::default();
    if let Err(error) = ctx.compile(lower, &mut plane) {
        return Code::Failed(format!("{:?}", error.inner));
    }
    let Some(compiled) = ctx.compiled_code() else {
        return Code::Failed("no code was compiled".to_string());
    };
    Code::Bytes {
        alignment: u64::from(compiled.buffer.min_alignment),
        bytes: compiled.buffer.data().to_vec(),
        relocs: compiled
            .buffer
            .relocs()
            .iter()
            .map(|reloc| cranelift_module::ModuleReloc::from_mach_reloc(reloc, &ctx.func, id))
            .collect(),
        frame: compiled.buffer.frame_layout().cloned(),
    }
}

/// The clean-ups before the e-graph: constant phis and branches, values
/// forwarded through memory, branches a dominating one decided.
fn simplify(isa: &dyn isa::TargetIsa, ctx: &mut Context) {
    forward::merge_blocks(&mut ctx.func);
    // Inlined returns pass through block parameters; the passes below
    // need them gone to see that two values are the same.
    // `remove_constant_phis` skips unreachable blocks, so their jumps would
    // keep arguments it removed (`promote` gives them zeros).
    let mut ready = remove_unreachable(isa, ctx) && ctx.remove_constant_phis(isa).is_ok();
    // A branch on a constant leaves dead paths whose removal can make
    // more phis, and so more branches, constant.
    for _ in 0..4 {
        if !ready {
            break;
        }
        let folded = forward::fold_constant_branches(&mut ctx.func);
        if !forward::thread_jumps(&mut ctx.func) && !folded {
            break;
        }
        forward::merge_blocks(&mut ctx.func);
        ready = remove_unreachable(isa, ctx) && ctx.remove_constant_phis(isa).is_ok();
    }
    if ready {
        promote::remove_trivial_params(&mut ctx.func);
        promote::remove_dead_params(&mut ctx.func);
        forward::fold_branches(&mut ctx.func, &ctx.domtree);
        forward::run(&mut ctx.func);
        rotate::run(&mut ctx.func);
    }
    // Compiling recomputes them; stale ones would fail verification.
    ctx.cfg.clear();
    ctx.domtree.clear();
}

/// Drop the blocks no longer reachable, leaving a fresh CFG and dominator
/// tree.
fn remove_unreachable(isa: &dyn isa::TargetIsa, ctx: &mut Context) -> bool {
    ctx.compute_cfg();
    ctx.compute_domtree();
    let ok = ctx.eliminate_unreachable_code(isa).is_ok();
    ctx.compute_cfg();
    ctx.compute_domtree();
    ok
}

/// The clean-ups after the e-graph, which folds comparisons of constants but
/// keeps their branches and rematerializes constants in loops.
fn after_egraph(isa: &dyn isa::TargetIsa, ctx: &mut Context) -> bool {
    forward::blank_detached_branches(&mut ctx.func);
    forward::merge_blocks(&mut ctx.func);
    let folded = forward::fold_constant_branches(&mut ctx.func);
    let changed = forward::thread_jumps(&mut ctx.func) || folded;
    if changed {
        forward::merge_blocks(&mut ctx.func);
    }
    let ok = remove_unreachable(isa, ctx);
    if ok {
        if changed {
            promote::remove_trivial_params(&mut ctx.func);
            promote::remove_dead_params(&mut ctx.func);
        }
        // The egraph merges tests, exposing loops to rotate.
        if rotate::run(&mut ctx.func) {
            remove_unreachable(isa, ctx);
        }
        ctx.compute_loop_analysis();
        forward::hoist_constants(&mut ctx.func, &ctx.domtree, &ctx.loop_analysis);
    }
    ctx.cfg.clear();
    ctx.domtree.clear();
    ctx.loop_analysis.clear();
    ok
}

/// A colocated reference to `id` from `func` (see [`ModuleCtx::func_ref`]).
pub(crate) fn import(func: &mut Function, id: FuncId, sig: &Signature) -> FuncRef {
    let signature = func.import_signature(sig.clone());
    let name = func.declare_imported_user_function(UserExternalName {
        namespace: 0,
        index: id.as_u32(),
    });
    func.import_function(ExtFuncData {
        name: ExternalName::user(name),
        signature,
        colocated: true,
        patchable: false,
    })
}

/// A colocated reference to the data object `id` from `func`. An imported
/// one, in another unit of a split build, would otherwise be addressed
/// through a literal pool on aarch64: an illegal text relocation in Mach-O.
pub(crate) fn import_data(func: &mut Function, id: DataId) -> GlobalValue {
    let name = func.declare_imported_user_function(UserExternalName {
        namespace: 1,
        index: id.as_u32(),
    });
    func.create_global_value(GlobalValueData::Symbol {
        name: ExternalName::user(name),
        offset: Imm64::new(0),
        colocated: true,
        tls: false,
    })
}

fn failure(message: String) -> Diagnostic {
    Diagnostic::error(codes::E1009, Span::dummy(), message)
}

/// The message `E1021` carries here; mono's names the type.
const TOO_LARGE: &str = "this value is too big for the target architecture";

/// Everything one package's object file is built through.
pub(crate) struct ModuleCtx<'a, 'pkg> {
    /// [`Options::static_library`].
    static_library: Option<bool>,
    /// [`Options::calling_statics`].
    calling_statics: &'a [String],
    pub ctxt: &'a GlobalCtxt<'pkg>,
    pub package: String,
    pub module: ObjectModule,
    pub sources: &'a SourceMap,
    kept_closures: &'a FxHashSet<DefId>,
    pub ptr_ty: Type,
    pub call_conv: CallConv,
    strings: FxHashMap<String, DataId>,
    /// The data objects holding byte strings, which need not be text, keyed
    /// by the shared bytes themselves.
    blobs: FxHashMap<Arc<[u8]>, DataId>,
    /// The C strings panic codes are passed as, and how many exist.
    cstrs: FxHashMap<String, DataId>,
    next_cstr: usize,
    /// How many nameless `&[T]` constants exist.
    next_cdata: usize,
    funcs: FxHashMap<String, FuncId>,
    /// The `dyn Fn*` call slot of each vtable that has one: a `Box<F>` needs `F`'s too.
    slots: FxHashMap<String, (FuncId, usize)>,
    data: FxHashMap<String, DataId>,
    /// The name a symbol is emitted under, when it is not the symbol itself.
    names: FxHashMap<String, String>,
    /// The drop glue that exists, so a vtable never names one that does not.
    pub glues: FxHashSet<String>,
    /// Types whose drop glue a deep drop calls but no instance defines.
    pub extra_glues: Vec<Ty>,
    /// The symbol of the program's `main`, when this package is the program.
    entry: Option<String>,
    /// Each closure body's return type, by symbol, for `dyn Fn` shims.
    closure_rets: FxHashMap<String, Ty>,
    /// A `main` returning a value: its def and return type, wrapped by an
    /// entry point that exits 1 on a non-zero variant (`Err`).
    main_result: Option<(DefId, Ty)>,
    /// Whether this package is the program, whose `main` is the entry point.
    program: bool,
    /// A placeholder for a symbol that could not be declared, made the first
    /// time one is needed.
    dummy: Option<FuncId>,
    broken: Option<String>,
    /// The span of the first local too large to allocate, once one is seen.
    too_large: Option<Span>,
    /// Whether to optimize, which inlines small functions.
    pub(crate) optimize: bool,
    /// Whether `+ - *` panic on overflow (`Options::overflow_checks`).
    pub(crate) overflow_checks: bool,
    /// The target without its optimizer, which lowers bodies optimized
    /// already.
    lower_isa: Option<isa::OwnedTargetIsa>,
    /// The bodies translated but not yet compiled, when optimizing.
    pub(crate) built: Vec<(FuncId, Function)>,
    /// How many threads held-back bodies compile on.
    threads: usize,
    /// The bodies never inlined: `#[cold]` and `#[inline(never)]`, and
    /// user `extern "c"` functions.
    pub(crate) no_inline: FxHashSet<FuncId>,
    /// The unwind descriptors slot keys name.
    pub(crate) unwind_descs: Vec<Vec<unwind::Entry>>,
    /// The user `extern "c"` functions, whose records are barriers.
    pub(crate) unwind_barriers: FxHashSet<FuncId>,
    /// The laid-out unwind tables, emitted with the module.
    pub(crate) unwind_records: Vec<unwind::Record>,
    /// Functions marked `#[inline]`, inlined up to a larger size.
    hinted: FxHashSet<FuncId>,
    /// The span being translated, and the one the first failure happened at.
    pub span: Span,
    broken_at: Span,
    /// In a split build: the unit defining each package symbol, and this
    /// unit's index.
    split: Option<(&'a FxHashMap<String, usize>, usize)>,
    /// Closure bodies' signatures by symbol, for shims of closures in other
    /// units.
    closure_sigs: FxHashMap<String, Signature>,
}

impl<'a, 'pkg> ModuleCtx<'a, 'pkg> {
    fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        options: &'a Options,
        module: ObjectModule,
    ) -> ModuleCtx<'a, 'pkg> {
        let config = module.target_config();
        let ptr_ty = config.pointer_type();
        debug_assert_eq!(u64::from(ptr_ty.bytes()), ctxt.pointer_size());
        let call_conv = config.default_call_conv;
        ModuleCtx {
            static_library: options.static_library,
            calling_statics: &options.calling_statics,
            ctxt,
            package: options.package.clone(),
            module,
            sources: &options.sources,
            kept_closures: &options.kept_closures,
            ptr_ty,
            call_conv,
            strings: FxHashMap::default(),
            blobs: FxHashMap::default(),
            cstrs: FxHashMap::default(),
            next_cstr: 0,
            next_cdata: 0,
            funcs: FxHashMap::default(),
            slots: FxHashMap::default(),
            data: FxHashMap::default(),
            names: FxHashMap::default(),
            glues: FxHashSet::default(),
            extra_glues: Vec::new(),
            entry: None,
            closure_rets: FxHashMap::default(),
            main_result: None,
            program: options.is_program,
            dummy: None,
            broken: None,
            optimize: options.optimize,
            overflow_checks: options.overflow_checks,
            lower_isa: None,
            built: Vec::new(),
            threads: options.threads,
            no_inline: FxHashSet::default(),
            unwind_descs: Vec::new(),
            unwind_barriers: FxHashSet::default(),
            unwind_records: Vec::new(),
            hinted: FxHashSet::default(),
            span: Span::dummy(),
            broken_at: Span::dummy(),
            too_large: None,
            split: None,
            closure_sigs: FxHashMap::default(),
        }
    }

    /// The linkage a split build gives `symbol` when `linkage` is asked
    /// for: a package symbol is `Hidden` in its own unit and imported in the
    /// others; anything else is as asked.
    fn split_linkage(&self, symbol: &str, linkage: Linkage) -> Linkage {
        let Some((defined, unit)) = self.split else {
            return linkage;
        };
        match (linkage, defined.get(symbol)) {
            (Linkage::Local | Linkage::Import, Some(&owner)) if owner == unit => Linkage::Hidden,
            (Linkage::Local | Linkage::Import, Some(_)) => Linkage::Import,
            _ => linkage,
        }
    }

    /// Whether another unit of a split build defines `symbol`.
    fn foreign(&self, symbol: &str) -> bool {
        self.split
            .is_some_and(|(defined, unit)| defined.get(symbol).is_some_and(|&at| at != unit))
    }

    /// Records every closure body's return type and signature, which the
    /// vtables of a split build's glue unit call through shims.
    fn know_closures(&mut self, instances: &[Instance]) {
        for instance in instances {
            let Instance::Fn { def, body, .. } = instance else {
                continue;
            };
            if self.ctxt.pkg().def(*def).kind != shiba_hir::DefKind::Closure {
                continue;
            }
            let symbol = instance.symbol(self.ctxt, &self.package);
            if let Some(sig) = func::body_signature(self, body, false) {
                self.closure_sigs.insert(symbol.clone(), sig);
            }
            let ret = body.local(shiba_sir::Local::RETURN).ty;
            self.closure_rets.insert(symbol, ret);
        }
    }

    pub(crate) fn layout(&self, ty: Ty) -> shiba_mono::Layout {
        layout_of(self.ctxt, ty)
    }

    pub(crate) fn fail(&mut self, message: impl Into<String>) {
        if self.broken.is_none() {
            self.broken = Some(message.into());
            self.broken_at = self.span;
        }
    }

    fn name_of(&self, symbol: &str) -> String {
        self.names
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| symbol.to_string())
    }

    /// The function a symbol names, declaring it the first time it is seen.
    pub(crate) fn func_id(&mut self, symbol: &str, sig: &Signature, linkage: Linkage) -> FuncId {
        if let Some(&id) = self.funcs.get(symbol) {
            return id;
        }
        // A hidden symbol is still resolved by the linker, and unlike an
        // imported one it counts as colocated: the aarch64 backend calls an
        // import through a literal pool, which is an illegal text relocation
        // in a Mach-O object.
        let name = self.name_of(symbol);
        let linkage = self.split_linkage(symbol, linkage);
        match self.module.declare_function(&name, linkage, sig) {
            Ok(id) => {
                self.funcs.insert(symbol.to_string(), id);
                id
            }
            Err(error) => {
                let message = format!("cannot declare `{name}`: {error}");
                self.fail(message);
                self.dummy()
            }
        }
    }

    /// The reference to a function, which the backend calls directly.
    ///
    /// A function this object does not define is declared `Import`, and the
    /// aarch64 backend calls an import through a literal pool — an illegal
    /// text relocation in a Mach-O object. The reference is built here with
    /// `colocated` set instead, which the linker still resolves by name.
    pub(crate) fn func_ref(&mut self, id: FuncId, sig: &Signature, func: &mut Function) -> FuncRef {
        import(func, id, sig)
    }

    /// The data object a symbol names, private to the package's objects, declaring it the
    /// first time it is seen.
    fn data_id(&mut self, symbol: &str, writable: bool) -> DataId {
        self.data_id_linked(symbol, writable, Linkage::Local)
    }

    /// [`Self::data_id`] with a linkage of its own.
    fn data_id_linked(&mut self, symbol: &str, writable: bool, linkage: Linkage) -> DataId {
        if let Some(&id) = self.data.get(symbol) {
            return id;
        }
        let name = self.name_of(symbol);
        let linkage = self.split_linkage(symbol, linkage);
        match self.module.declare_data(&name, linkage, writable, false) {
            Ok(id) => {
                self.data.insert(symbol.to_string(), id);
                id
            }
            Err(error) => {
                let message = format!("cannot declare `{name}`: {error}");
                self.fail(message);
                self.dummy_data()
            }
        }
    }

    /// A pointer to the foreign static `def`, which may be in a shared
    /// library: the loader fills it in.
    pub(crate) fn foreign_ptr_id(&mut self, def: DefId) -> DataId {
        let symbol = shiba_mono::symbol(self.ctxt, &self.package, def, &Substs::empty());
        let pointer = format!("{symbol}::{{address}}");
        if let Some(&id) = self.data.get(&pointer) {
            return id;
        }
        let text = |error: cranelift_module::ModuleError| error.to_string();
        let made = (|| {
            let target = self
                .module
                .declare_data(&symbol, Linkage::Import, true, false)
                .map_err(text)?;
            let id = self
                .module
                .declare_data(&pointer, Linkage::Local, true, false)
                .map_err(text)?;
            let mut desc = DataDescription::new();
            desc.set_align(8);
            desc.define(vec![0; 8].into_boxed_slice());
            let global = self.module.declare_data_in_data(target, &mut desc);
            desc.write_data_addr(0, global, 0);
            self.module.define_data(id, &desc).map_err(text)?;
            Ok::<_, String>(id)
        })();
        match made {
            Ok(id) => {
                self.data.insert(pointer, id);
                id
            }
            Err(error) => {
                let message = format!("cannot declare `{symbol}`: {error}");
                self.fail(message);
                self.dummy_data()
            }
        }
    }

    /// A pointer to the function `id`, if `symbol` needs one ([`Self::address_cell`]).
    pub(crate) fn func_ptr_id(&mut self, symbol: &str, id: FuncId) -> Option<DataId> {
        self.address_cell(symbol, |module, desc| {
            let func = module.declare_func_in_data(id, desc);
            desc.write_function_addr(0, func);
        })
    }

    /// A pointer to the static `def` at `id`, if it needs one ([`Self::address_cell`]).
    pub(crate) fn static_ptr_id(&mut self, def: DefId, id: DataId) -> Option<DataId> {
        let symbol = shiba_mono::symbol(self.ctxt, &self.package, def, &Substs::empty());
        self.address_cell(&symbol, |module, desc| {
            let global = module.declare_data_in_data(id, desc);
            desc.write_data_addr(0, global, 0);
        })
    }

    /// A cell holding the address `write` puts there, when other objects can define or see
    /// `symbol`: ELF allows no address relative to the code for it in a shared library, and
    /// the address the loader fills in is the one the rest of the program has.
    fn address_cell(
        &mut self,
        symbol: &str,
        write: impl FnOnce(&mut ObjectModule, &mut DataDescription),
    ) -> Option<DataId> {
        let elf = self.module.isa().triple().binary_format == target_lexicon::BinaryFormat::Elf;
        if !elf || linkage(symbol) != Linkage::Export || self.broken.is_some() {
            return None;
        }
        let pointer = format!("{symbol}::{{address}}");
        if let Some(&id) = self.data.get(&pointer) {
            return Some(id);
        }
        let mut desc = DataDescription::new();
        desc.set_align(8);
        desc.define(vec![0; 8].into_boxed_slice());
        write(&mut self.module, &mut desc);
        let cell = (self.module).declare_data(&pointer, Linkage::Local, false, false);
        let made = match cell {
            Ok(id) => self.module.define_data(id, &desc).map(|()| id),
            Err(error) => Err(error),
        };
        match made {
            Ok(id) => {
                self.data.insert(pointer, id);
                Some(id)
            }
            Err(error) => {
                self.fail(format!("cannot take the address of `{symbol}`: {error}"));
                None
            }
        }
    }

    fn dummy_data(&self) -> DataId {
        DataId::from_u32(u32::MAX)
    }

    /// An empty function standing in for a symbol that could not be declared,
    /// so a failed translation never names a function that does not exist.
    fn dummy(&mut self) -> FuncId {
        if let Some(id) = self.dummy {
            return id;
        }
        let sig = Signature::new(self.call_conv);
        let id = self
            .module
            .declare_anonymous_function(&sig)
            .expect("a cranelift module declares an anonymous function");
        let mut ctx = Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.switch_to_block(block);
            builder.seal_block(block);
            builder.ins().return_(&[]);
            builder.finalize(self.module.target_config());
        }
        let _ = self.module.define_function(id, &mut ctx);
        self.dummy = Some(id);
        id
    }

    /// The data object holding `text`, shared by every use of it.
    pub(crate) fn string_id(&mut self, text: &str) -> DataId {
        if let Some(&id) = self.strings.get(text) {
            return id;
        }
        let name = format!("_S{}::{{str}}{}", self.package, self.strings.len());
        let id = self.data_id(&name, false);
        if self.broken.is_some() {
            return id;
        }
        let mut desc = DataDescription::new();
        desc.define(text.as_bytes().to_vec().into_boxed_slice());
        if let Err(error) = self.module.define_data(id, &desc) {
            let message = format!("cannot write a string: {error}");
            self.fail(message);
        }
        self.strings.insert(text.to_string(), id);
        id
    }

    /// The word a location record's line is relative to: the line
    /// base `symbol` the locations unit defines, or a local zero.
    pub(crate) fn line_base_id(&mut self, symbol: Option<&str>) -> DataId {
        let Some(symbol) = symbol else {
            let name = format!("_S{}::{{line0}}", self.package);
            if let Some(&id) = self.data.get(&name) {
                return id;
            }
            let id = self.data_id(&name, false);
            if self.broken.is_none() {
                let mut desc = DataDescription::new();
                desc.define_zeroinit(8);
                desc.set_align(8);
                if let Err(error) = self.module.define_data(id, &desc) {
                    self.fail(format!("cannot write a line base: {error}"));
                }
            }
            return id;
        };
        if let Some(&id) = self.data.get(symbol) {
            return id;
        }
        match self
            .module
            .declare_data(symbol, Linkage::Import, false, false)
        {
            Ok(id) => {
                self.data.insert(symbol.to_string(), id);
                id
            }
            Err(error) => {
                self.fail(format!("cannot declare `{symbol}`: {error}"));
                self.dummy_data()
            }
        }
    }

    /// The read-only data object holding `bytes`, shared by every use of it.
    pub(crate) fn blob_id(&mut self, bytes: &Arc<[u8]>) -> DataId {
        if let Some(&id) = self.blobs.get(&**bytes) {
            return id;
        }
        let name = format!("_S{}::{{blob}}{}", self.package, self.blobs.len());
        let id = self.data_id(&name, false);
        if self.broken.is_some() {
            return id;
        }
        let mut desc = DataDescription::new();
        desc.define(bytes.to_vec().into_boxed_slice());
        if let Err(error) = self.module.define_data(id, &desc) {
            let message = format!("cannot write a byte string: {error}");
            self.fail(message);
        }
        self.blobs.insert(bytes.clone(), id);
        id
    }

    /// The writable data object holding a `static`, defined on first use
    /// from its constant initializer (zeroed otherwise).
    pub(crate) fn static_id(&mut self, def: DefId) -> DataId {
        let symbol = shiba_mono::symbol(self.ctxt, &self.package, def, &Substs::empty());
        if let Some(&id) = self.data.get(&symbol) {
            return id;
        }
        let writable = shiba_mono::static_writable(self.ctxt, def);
        let linkage = if self.foreign(&symbol) {
            Linkage::Import
        } else {
            linkage(&symbol)
        };
        let id = self.data_id_linked(&symbol, writable, linkage);
        if self.broken.is_some() || self.foreign(&symbol) {
            return id;
        }
        self.define_const_data(id, def);
        id
    }

    /// The read-only data object holding a `const` array, local to this
    /// object and defined on first use.
    pub(crate) fn const_data_id(&mut self, def: DefId) -> DataId {
        let symbol = shiba_mono::symbol(self.ctxt, &self.package, def, &Substs::empty());
        let symbol = format!("{symbol}::{{const}}");
        if let Some(&id) = self.data.get(&symbol) {
            return id;
        }
        let id = self.data_id(&symbol, false);
        if self.broken.is_none() {
            self.define_const_data(id, def);
        }
        id
    }

    /// The read-only data object holding a promoted temporary, named by
    /// its content so every use of one value shares it.
    pub(crate) fn promoted_id(&mut self, ty: Ty, value: &shiba_typeck::ConstValue) -> DataId {
        let data = shiba_mono::const_bytes(self.ctxt, ty, Some(value));
        let hash = shiba_mono::const_data_hash(self.ctxt, ty, &data);
        let name = format!("_S{}::{{promoted}}{hash:016x}", self.package);
        if let Some(&id) = self.data.get(&name) {
            return id;
        }
        let id = self.data_id(&name, false);
        if self.broken.is_none() {
            self.define_data_from(id, data);
        }
        id
    }

    /// Defines `id` as the bytes of `def`'s constant value (zeroed without one).
    fn define_const_data(&mut self, id: DataId, def: DefId) {
        let ty = self
            .ctxt
            .type_of(def)
            .unwrap_or_else(|| self.ctxt.tcx().error());
        let value = shiba_typeck::eval_const(self.ctxt, def).ok();
        let data = shiba_mono::const_bytes(self.ctxt, ty, value.as_ref());
        self.define_data_from(id, data);
    }

    /// Defines `id` as `data`, with what its pointers point to.
    fn define_data_from(&mut self, id: DataId, data: shiba_mono::ConstData) {
        enum Target {
            Data(DataId),
            Func(FuncId),
        }
        let mut targets = Vec::with_capacity(data.relocs.len());
        for (offset, reloc) in data.relocs {
            let target = match reloc {
                Reloc::Bytes(text) => Target::Data(match std::str::from_utf8(&text) {
                    Ok(text) if text.len() <= shiba_typeck::LONG_STR => self.string_id(text),
                    _ => self.blob_id(&text),
                }),
                Reloc::Data(inner) => {
                    let name = format!("_S{}::{{cdata}}{}", self.package, self.next_cdata);
                    self.next_cdata += 1;
                    let inner_id = self.data_id(&name, false);
                    if self.broken.is_none() {
                        self.define_data_from(inner_id, *inner);
                    }
                    Target::Data(inner_id)
                }
                Reloc::Vtable(ty, reference) => {
                    let symbol = Instance::Vtable(ty, reference).symbol(self.ctxt, &self.package);
                    Target::Data(self.vtable_id(&symbol))
                }
                Reloc::Fn(def) => {
                    let substs = Substs::empty();
                    let symbol = shiba_mono::symbol(self.ctxt, &self.package, def, &substs);
                    // A closure in a constant is its body, called as a
                    // `fn` pointer: no environment.
                    let sig = if self.ctxt.pkg().def(def).kind == shiba_hir::DefKind::Closure {
                        shiba_typeck::closure_info_checked(self.ctxt, def).and_then(
                            |(_, inputs, output)| {
                                abi::signature(
                                    self.ctxt,
                                    &inputs,
                                    output,
                                    self.ptr_ty,
                                    self.call_conv,
                                )
                            },
                        )
                    } else {
                        abi::signature_of_def(self.ctxt, def, &substs, self.ptr_ty, self.call_conv)
                    };
                    let Some(sig) = sig else {
                        self.fail(format!("`{symbol}` has no signature"));
                        continue;
                    };
                    Target::Func(self.func_id(&symbol, &sig, Linkage::Import))
                }
            };
            targets.push((u32::try_from(offset).unwrap_or(u32::MAX), target));
        }
        let mut desc = DataDescription::new();
        desc.set_align(data.align.max(1));
        desc.define(data.bytes.into_boxed_slice());
        for (offset, target) in targets {
            match target {
                Target::Data(data) => {
                    let global = self.module.declare_data_in_data(data, &mut desc);
                    desc.write_data_addr(offset, global, 0);
                }
                Target::Func(func) => {
                    let func = self.module.declare_func_in_data(func, &mut desc);
                    desc.write_function_addr(offset, func);
                }
            }
        }
        if let Err(error) = self.module.define_data(id, &desc) {
            let message = format!("cannot write a static: {error}");
            self.fail(message);
        }
    }

    /// The data object holding `text` and a terminating NUL, for C.
    pub(crate) fn cstr_id(&mut self, text: &str) -> DataId {
        if let Some(&id) = self.cstrs.get(text) {
            return id;
        }
        let name = format!("_S{}::{{cstr}}{}", self.package, self.next_cstr);
        self.next_cstr += 1;
        let id = self.data_id(&name, false);
        if self.broken.is_some() {
            return id;
        }
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        let mut desc = DataDescription::new();
        desc.define(bytes.into_boxed_slice());
        if let Err(error) = self.module.define_data(id, &desc) {
            let message = format!("cannot write a string: {error}");
            self.fail(message);
        }
        self.cstrs.insert(text.to_string(), id);
        id
    }

    /// The data object holding a vtable, declared when it is first needed.
    pub(crate) fn vtable_id(&mut self, symbol: &str) -> DataId {
        self.data_id(symbol, false)
    }

    // ------------------------------------------------------------ declaring

    fn declare(&mut self, instances: &[&Instance]) {
        for &instance in instances {
            let symbol = instance.symbol(self.ctxt, &self.package);
            match instance {
                Instance::Fn { def, body, .. } => {
                    if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::Closure {
                        let ret = body.local(shiba_sir::Local::RETURN).ty;
                        self.closure_rets.insert(symbol.clone(), ret);
                    }
                    if self.is_program_main(*def) {
                        let ret = body.local(shiba_sir::Local::RETURN).ty;
                        if matches!(self.layout(ret).abi, shiba_mono::Abi::Zst) {
                            self.entry = Some(symbol.clone());
                            self.names.insert(symbol.clone(), ENTRY.to_string());
                        } else {
                            self.entry = Some(ENTRY.to_string());
                            self.main_result = Some((*def, ret));
                            let sig = Signature::new(self.call_conv);
                            self.func_id(ENTRY, &sig, Linkage::Export);
                        }
                    }
                    let Some(sig) = func::body_signature(self, body, abi::tracked(self.ctxt, *def))
                    else {
                        let message = format!("`{symbol}` has a signature the backend cannot emit");
                        self.fail(message);
                        continue;
                    };
                    let linkage = if self.entry.as_deref() == Some(symbol.as_str()) {
                        Linkage::Export
                    } else {
                        linkage(&symbol)
                    };
                    self.func_id(&symbol, &sig, linkage);
                }
                Instance::DropGlue(ty) => {
                    self.glues.insert(symbol.clone());
                    let sig = glue::signature(self);
                    self.func_id(&symbol, &sig, Linkage::Local);
                    let _ = ty;
                }
                Instance::Vtable(..) => {}
            }
        }
    }

    fn is_program_main(&self, def: DefId) -> bool {
        self.program
            && self.entry.is_none()
            && self.names.is_empty()
            && self.ctxt.pkg().is_program_main(def)
            && matches!(self.ctxt.fn_sig(def).map(|sig| sig.inputs.len()), Some(0))
    }

    // ------------------------------------------------------------- defining

    fn define_all(&mut self, instances: &[&Instance]) {
        if let Some((main, ret)) = self.main_result {
            let body = self.entry_body(main, ret);
            func::define(self, ENTRY, &body, false, false);
        }
        for &instance in instances {
            if self.broken.is_some() {
                return;
            }
            let symbol = instance.symbol(self.ctxt, &self.package);
            let _reading = shiba_typeck::reading(Reader::Code(symbol.as_str().into()));
            let start = times::start();
            match instance {
                Instance::Fn { def, body, .. } => {
                    let track = shiba_mono::has_attr(self.ctxt, *def, "track_caller");
                    let barrier = shiba_mono::cannot_unwind(self.ctxt, *def);
                    func::define(self, &symbol, body, track, barrier);
                    if let Some(&id) = self.funcs.get(&symbol) {
                        match func::inline_hint(self.ctxt, *def) {
                            Some(false) => {
                                self.no_inline.insert(id);
                            }
                            Some(true) => {
                                self.hinted.insert(id);
                            }
                            None => {}
                        }
                    }
                }
                Instance::DropGlue(ty) => glue::define(self, *ty),
                Instance::Vtable(ty, reference) => self.define_vtable(*ty, reference),
            }
            if let Some(start) = start {
                times::add(&symbol, times::nanos(start));
            }
        }
        while let Some(ty) = self.extra_glues.pop() {
            if self.broken.is_some() {
                return;
            }
            glue::define(self, ty);
        }
        self.compile_built();
    }

    /// Compile the bodies an optimized build held back, callees before
    /// callers, inlining every small one (with its own inlined callees) into
    /// its callers first. Bodies compile in parallel, each once the
    /// earlier bodies it calls are done, so each sees the same callees as a
    /// serial build; they are defined serially in the same order.
    fn compile_built(&mut self) {
        let built = inline::bottom_up(std::mem::take(&mut self.built));
        let job = Job {
            isa: self.module.isa(),
            lower: self.lower_isa.as_deref(),
            no_inline: &self.no_inline,
            hinted: &self.hinted,
        };
        let took = std::sync::Mutex::new(Vec::new());
        let compiled = parallel::bottom_up_map(built, self.threads, |id, func, small| {
            let start = times::start();
            let done = job.run(id, func, small);
            if let (Some(start), Ok(mut took)) = (start, took.lock()) {
                took.push((id, times::nanos(start)));
            }
            done
        });
        let took = took.into_inner().unwrap_or_default();
        if !took.is_empty() {
            let took: FxHashMap<FuncId, u64> = took.into_iter().collect();
            for (symbol, id) in &self.funcs {
                if let Some(&nanos) = took.get(id) {
                    times::add(symbol, nanos);
                }
            }
        }
        for (id, code) in compiled {
            if self.broken.is_some() {
                return;
            }
            let result = match code {
                Code::Bytes {
                    alignment,
                    bytes,
                    relocs,
                    frame,
                } => {
                    unwind::record(self, id, bytes.len(), frame.as_ref());
                    self.module
                        .define_function_bytes(id, alignment, &bytes, &relocs)
                        .map_err(|error| format!("{error:?}"))
                }
                Code::Plain(mut ctx) => {
                    let defined = self
                        .module
                        .define_function(id, &mut ctx)
                        .map_err(|error| format!("{error:?}"));
                    if let Some(code) = ctx.compiled_code() {
                        unwind::record(
                            self,
                            id,
                            code.buffer.data().len(),
                            code.buffer.frame_layout(),
                        );
                    }
                    defined
                }
                Code::Failed(error) => Err(error),
            };
            if let Err(error) = result {
                let name = self
                    .module
                    .declarations()
                    .get_function_decl(id)
                    .name
                    .clone();
                self.fail(format!("cannot define `{name:?}`: {error}"));
            }
        }
    }

    /// The function a `dyn Fn` vtable calls a closure through: it takes the
    /// data pointer where the closure body takes its environment by value,
    /// loads the environment and forwards every other argument.
    fn closure_shim(
        &mut self,
        ty: Ty,
        def: DefId,
        substs: &Substs,
        vtable: &str,
        once: bool,
    ) -> (FuncId, usize) {
        use cranelift_codegen::ir::{AbiParam, MemFlagsData, StackSlotData, StackSlotKind};
        let body_substs = shiba_mono::closure_body_substs(substs);
        let target = shiba_mono::symbol(self.ctxt, &self.package, def, &body_substs);
        let Some(ret) = self.closure_rets.get(&target).copied() else {
            self.fail(format!("`{target}` has no body for its vtable"));
            return (self.dummy(), 0);
        };
        let target_id = if let Some(&id) = self.funcs.get(&target) {
            id
        } else {
            // Defined in another unit of a split build.
            let Some(sig) = self.closure_sigs.get(&target).cloned() else {
                self.fail(format!("`{target}` is not declared"));
                return (self.dummy(), 0);
            };
            self.func_id(&target, &sig, Linkage::Import)
        };
        let target_sig = self
            .module
            .declarations()
            .get_function_decl(target_id)
            .signature
            .clone();
        let sret = usize::from(matches!(self.layout(ret).abi, shiba_mono::Abi::Aggregate));
        let env = self.layout(ty);
        let words = abi::param_types(self.ctxt, ty, self.ptr_ty).unwrap_or_default();
        // An `Fn` or `FnMut` body already takes its environment as one pointer.
        let by_ref = shiba_mono::env_reference(self.ctxt, def, substs).is_some();
        let env_words = if by_ref { 1 } else { words.len() };
        let mut sig = target_sig.clone();
        sig.params
            .splice(sret..sret + env_words, [AbiParam::new(self.ptr_ty)]);
        let symbol = format!("{vtable}::call");
        let id = self.func_id(&symbol, &sig, Linkage::Local);
        // `call_once` on a closure whose body keeps its environment drops it.
        let glue_symbol = glue::symbol(self.ctxt, &self.package, ty);
        let drop_env = (once
            && self.kept_closures.contains(&def)
            && self.glues.contains(&glue_symbol))
        .then(|| {
            let glue_sig = glue::signature(self);
            (
                self.func_id(&glue_symbol, &glue_sig, Linkage::Local),
                glue_sig,
            )
        });
        if self.broken.is_some() {
            return (id, sret);
        }
        let mut ctx = Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            builder.seal_block(block);
            let params = builder.block_params(block).to_vec();
            let data = params[sret];
            let flags = MemFlagsData::new();
            // An `Fn` or `FnMut` body takes a reference to its environment, and
            // the data pointer is already that: pass it, do not load from it.
            let env_args: Vec<cranelift_codegen::ir::Value> = if by_ref {
                vec![data]
            } else {
                match env.abi {
                    shiba_mono::Abi::Aggregate => vec![data],
                    shiba_mono::Abi::Scalar(_) | shiba_mono::Abi::ScalarPair => {
                        let offsets = match abi::pair_types(self.ctxt, ty, self.ptr_ty) {
                            Some((_, _, offset)) if words.len() == 2 => vec![0, offset as i32],
                            _ => vec![0],
                        };
                        words
                            .iter()
                            .zip(offsets)
                            .map(|(&word, offset)| builder.ins().load(word, flags, data, offset))
                            .collect()
                    }
                    _ => Vec::new(),
                }
            };
            let mut args = params[..sret].to_vec();
            args.extend(env_args);
            args.extend_from_slice(&params[sret + 1..]);
            // A kept environment is dropped if the body panics too: the
            // shim's unwind table names it, through a slot holding `data`,
            // under a flag set across the call.
            let glue = drop_env.as_ref().map(|(glue_id, glue_sig)| {
                let glue = self.func_ref(*glue_id, glue_sig, builder.func);
                let word = self.ptr_ty.bytes();
                let held = builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    word,
                    3,
                ));
                let live = builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    1,
                    0,
                ));
                builder.ins().stack_store(self.ptr_ty, data, held, 0);
                let one = builder.ins().iconst(cranelift_codegen::ir::types::I8, 1);
                builder.ins().stack_store(self.ptr_ty, one, live, 0);
                let entry = unwind::Entry {
                    base: 0,
                    offset: 0,
                    flag: live.as_u32() as i32 - held.as_u32() as i32,
                    unless: None,
                    kind: unwind::INDIRECT,
                    glue: Some(*glue_id),
                    size: 0,
                    links: Vec::new(),
                    sets: Vec::new(),
                    rest: None,
                    index: None,
                };
                unwind::flag(builder.func, live);
                unwind::anchor(self, builder.func, held, vec![entry]);
                (glue, live)
            });
            let fref = self.func_ref(target_id, &target_sig, builder.func);
            let call = builder.ins().call(fref, &args);
            let results = builder.inst_results(call).to_vec();
            if let Some((glue, live)) = glue {
                let zero = builder.ins().iconst(cranelift_codegen::ir::types::I8, 0);
                builder.ins().stack_store(self.ptr_ty, zero, live, 0);
                builder.ins().call(glue, &[data]);
            }
            builder.ins().return_(&results);
            builder.finalize(self.module.target_config());
        }
        if let Err(error) = self.module.define_function(id, &mut ctx) {
            self.fail(format!("cannot define `{symbol}`: {error:?}"));
            return (id, sret);
        }
        if let Some(code) = ctx.compiled_code() {
            unwind::record(
                self,
                id,
                code.buffer.data().len(),
                code.buffer.frame_layout(),
            );
        }
        (id, sret)
    }

    /// A `fn` item behind `dyn Fn`: the vtable slot takes a data pointer the
    /// item does not have, so the shim drops it and calls the function.
    fn fn_item_shim(&mut self, def: DefId, substs: &Substs, vtable: &str) -> (FuncId, usize) {
        use cranelift_codegen::ir::AbiParam;
        let target = shiba_mono::symbol(self.ctxt, &self.package, def, substs);
        let Some(target_sig) =
            abi::signature_of_def(self.ctxt, def, substs, self.ptr_ty, self.call_conv)
        else {
            self.fail(format!("`{target}` has no signature"));
            return (self.dummy(), 0);
        };
        let tcx = self.ctxt.tcx();
        let ret = match self.ctxt.fn_sig(def) {
            Some(sig) => shiba_mono::normalize(self.ctxt, substs.subst(tcx, sig.output)),
            None => tcx.unit(),
        };
        let sret = usize::from(matches!(self.layout(ret).abi, shiba_mono::Abi::Aggregate));
        let mut sig = target_sig.clone();
        // The slot has the plain signature, without a caller's location.
        let tracked = shiba_mono::has_attr(self.ctxt, def, "track_caller");
        if tracked {
            sig.params.pop();
        }
        sig.params.insert(sret, AbiParam::new(self.ptr_ty));
        let symbol = format!("{vtable}::call");
        let id = self.func_id(&symbol, &sig, Linkage::Local);
        let target_id = if let Some(&id) = self.funcs.get(&target) {
            id
        } else {
            self.func_id(&target, &target_sig, Linkage::Import)
        };
        if self.broken.is_some() {
            return (id, sret);
        }
        let mut ctx = Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            builder.seal_block(block);
            let params = builder.block_params(block).to_vec();
            let mut args = params[..sret].to_vec();
            args.extend_from_slice(&params[sret + 1..]);
            if tracked {
                args.push(builder.ins().iconst(self.ptr_ty, 0));
            }
            let fref = self.func_ref(target_id, &target_sig, builder.func);
            let call = builder.ins().call(fref, &args);
            let results = builder.inst_results(call).to_vec();
            builder.ins().return_(&results);
            builder.finalize(self.module.target_config());
        }
        if let Err(error) = self.module.define_function(id, &mut ctx) {
            self.fail(format!("cannot define `{symbol}`: {error:?}"));
        }
        (id, sret)
    }

    /// A `fn` pointer behind `dyn Fn`: the vtable slot's data pointer
    /// *is* the code pointer, so the shim calls through it.
    fn fn_ptr_shim(&mut self, ty: Ty, vtable: &str) -> (FuncId, usize) {
        use cranelift_codegen::ir::AbiParam;
        let tcx = self.ctxt.tcx();
        let shiba_types::TyKind::FnPtr(inputs, output) = tcx.kind(ty) else {
            self.fail("a `dyn Fn*` vtable for a non-pointer".to_string());
            return (self.dummy(), 0);
        };
        let Some(plain) = abi::signature(self.ctxt, &inputs, output, self.ptr_ty, self.call_conv)
        else {
            self.fail("a `fn` pointer with no signature".to_string());
            return (self.dummy(), 0);
        };
        let sret = usize::from(matches!(
            self.layout(output).abi,
            shiba_mono::Abi::Aggregate
        ));
        let mut sig = plain.clone();
        sig.params.insert(sret, AbiParam::new(self.ptr_ty));
        let symbol = format!("{vtable}::call");
        let id = self.func_id(&symbol, &sig, Linkage::Local);
        if self.broken.is_some() {
            return (id, sret);
        }
        let mut ctx = Context::new();
        ctx.func.signature = sig.clone();
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            builder.seal_block(block);
            let params = builder.block_params(block).to_vec();
            // The vtable's data pointer points at the `fn` pointer the box
            // holds, so the code pointer is the word it names.
            let data = params[sret];
            let code = builder.ins().load(
                self.ptr_ty,
                cranelift_codegen::ir::MemFlagsData::new(),
                data,
                0,
            );
            let mut args = params[..sret].to_vec();
            args.extend_from_slice(&params[sret + 1..]);
            // The call through the pointer uses the plain signature.
            let sig_ref = builder.func.import_signature(plain);
            let call = builder.ins().call_indirect(sig_ref, code, &args);
            let results = builder.inst_results(call).to_vec();
            builder.ins().return_(&results);
            builder.finalize(self.module.target_config());
        }
        if let Err(error) = self.module.define_function(id, &mut ctx) {
            self.fail(format!("cannot define `{symbol}`: {error:?}"));
        }
        (id, sret)
    }

    /// The vtable call slot a `dyn Fn*` needs for `ty`, if `ty` has
    /// one. `Box<F>` has `F`'s, as Rust's blanket
    /// `impl<F: Fn<A> + ?Sized> Fn<A> for Box<F>` does.
    fn fn_trait_shim(
        &mut self,
        ty: Ty,
        reference: &TraitRef,
        vtable: &str,
    ) -> Option<(FuncId, usize)> {
        let tcx = self.ctxt.tcx();
        if !shiba_mono::is_fn_trait(self.ctxt, reference.trait_) {
            return None;
        }
        if let Some(&slot) = self.slots.get(vtable) {
            return Some(slot);
        }
        let slot = match tcx.kind(ty) {
            shiba_types::TyKind::Closure(def, substs) => {
                let once = tcx.def_name(reference.trait_).as_str() == "FnOnce";
                Some(self.closure_shim(ty, def, &substs, vtable, once))
            }
            shiba_types::TyKind::FnDef(def, substs) => {
                Some(self.fn_item_shim(def, &substs, vtable))
            }
            shiba_types::TyKind::FnPtr(..) => Some(self.fn_ptr_shim(ty, vtable)),
            // `Box<F>` is `F` behind it, as Rust's blanket
            // `impl<F: Fn<A> + ?Sized> Fn<A> for Box<F>`.
            shiba_types::TyKind::Adt(id, substs) if tcx.def_name(id).as_str() == "Box" => {
                let inner = substs.ty(0)?;
                Some(self.box_fn_shim(id, inner, reference, vtable))
            }
            _ => None,
        }?;
        self.slots.insert(vtable.to_string(), slot);
        Some(slot)
    }

    /// A `Box<F>` behind `dyn Fn` is `F` behind it. The vtable's data
    /// pointer is the box, whose one word is `F`'s address, so the shim loads
    /// that and calls `F`'s own slot with it — the same signature, since the
    /// slot takes a data pointer either way.
    fn box_fn_shim(
        &mut self,
        box_def: DefId,
        inner: Ty,
        reference: &TraitRef,
        vtable: &str,
    ) -> (FuncId, usize) {
        let tcx = self.ctxt.tcx();
        let inner_vtable =
            Instance::Vtable(inner, reference.clone()).symbol(self.ctxt, &self.package);
        let Some((target_id, sret)) = self.fn_trait_shim(inner, reference, &inner_vtable) else {
            self.fail(format!(
                "`{}` has no `dyn Fn*` call slot",
                tcx.def_name(box_def)
            ));
            return (self.dummy(), 0);
        };
        let target_sig = self
            .module
            .declarations()
            .get_function_decl(target_id)
            .signature
            .clone();
        let symbol = format!("{vtable}::call");
        let id = self.func_id(&symbol, &target_sig, Linkage::Local);
        if self.broken.is_some() {
            return (id, sret);
        }
        let mut ctx = Context::new();
        ctx.func.signature = target_sig.clone();
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            builder.seal_block(block);
            let params = builder.block_params(block).to_vec();
            // The box's word is `F`'s address; the inner slot wants that.
            // The data pointer sits where the inner slot put it, which an
            // aggregate return pushes past the return buffer.
            let data = params[sret];
            let value = builder.ins().load(
                self.ptr_ty,
                cranelift_codegen::ir::MemFlagsData::new(),
                data,
                0,
            );
            let mut args = params[..sret].to_vec();
            args.push(value);
            args.extend_from_slice(&params[sret + 1..]);
            let fref = self.func_ref(target_id, &target_sig, builder.func);
            let call = builder.ins().call(fref, &args);
            let results = builder.inst_results(call).to_vec();
            builder.ins().return_(&results);
            builder.finalize(self.module.target_config());
        }
        if let Err(error) = self.module.define_function(id, &mut ctx) {
            self.fail(format!("cannot define `{symbol}`: {error:?}"));
        }
        (id, sret)
    }

    /// A function with the plain signature of the `#[track_caller]` `def`,
    /// calling it with no location (0), for a pointer or a vtable slot.
    pub(crate) fn untracked_shim(&mut self, def: DefId, substs: &Substs) -> (FuncId, Signature) {
        let target = shiba_mono::symbol(self.ctxt, &self.package, def, substs);
        let Some(target_sig) =
            abi::signature_of_def(self.ctxt, def, substs, self.ptr_ty, self.call_conv)
        else {
            self.fail(format!("`{target}` has no signature"));
            let id = self.dummy();
            return (id, Signature::new(self.call_conv));
        };
        let mut sig = target_sig.clone();
        sig.params.pop();
        let symbol = format!("{target}::{{untracked}}");
        if let Some(&id) = self.funcs.get(&symbol) {
            return (id, sig);
        }
        let id = self.func_id(&symbol, &sig, Linkage::Local);
        let target_id = self.func_id(&target, &target_sig, Linkage::Import);
        if self.broken.is_some() {
            return (id, sig);
        }
        let mut ctx = Context::new();
        ctx.func.signature = sig.clone();
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        let mut holder = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            builder.seal_block(block);
            let mut args = builder.block_params(block).to_vec();
            args.push(builder.ins().iconst(self.ptr_ty, 0));
            let fref = self.func_ref(target_id, &target_sig, builder.func);
            let call = builder.ins().call(fref, &args);
            let results = builder.inst_results(call).to_vec();
            builder.ins().return_(&results);
            builder.finalize(self.module.target_config());
        }
        if let Err(error) = self.module.define_function(id, &mut ctx) {
            self.fail(format!("cannot define `{symbol}`: {error:?}"));
        }
        (id, sig)
    }

    /// `ENTRY` for a `main` returning `ret`: call it, and exit 1 unless its
    /// discriminant is 0 (`Ok`).
    fn entry_body(&self, main: DefId, ret: Ty) -> shiba_sir::Body {
        use shiba_sir::{
            BasicBlock, BlockId, Body, Const, ConstKind, Local, LocalDecl, Operand, Place, Rvalue,
            Stmt, Terminator,
        };
        let tcx = self.ctxt.tcx();
        let span = self.ctxt.pkg().def(main).span;
        let decl = |ty| LocalDecl {
            ty,
            mutable: true,
            name: None,
            span,
        };
        let usize_ty = tcx.uint(shiba_types::UintTy::Usize);
        let i32_ty = tcx.int(shiba_types::IntTy::I32);
        let fn_item = |def| {
            let substs = Substs::empty();
            Operand::Const(Const {
                ty: tcx.intern(shiba_types::TyKind::FnDef(def, substs.clone())),
                kind: ConstKind::FnItem(def, substs),
                written: None,
            })
        };
        let exit = self.ctxt.pkg().iter_defs().find(|(_, data)| {
            data.kind == shiba_hir::DefKind::ExternFn && data.name.as_str() == "shiba_rt_exit"
        });
        let mut blocks = vec![BasicBlock::new(); 4];
        blocks[0].term = Terminator::Call {
            func: fn_item(main),
            args: Vec::new(),
            dest: Place::new(Local(1)),
            next: BlockId(1),
        };
        blocks[1].push(
            Stmt::Assign(
                Place::new(Local(2)),
                Rvalue::Discriminant(Place::new(Local(1))),
            ),
            span,
        );
        blocks[1].term = Terminator::SwitchInt(
            Operand::Move(Place::new(Local(2))),
            vec![(0, BlockId(2))],
            BlockId(3),
        );
        blocks[2].term = Terminator::Return;
        if let Some((exit, _)) = exit {
            let one = Operand::Const(Const {
                ty: i32_ty,
                kind: ConstKind::Int(1),
                written: None,
            });
            blocks[3].term = Terminator::Call {
                func: fn_item(exit),
                args: vec![one],
                dest: Place::new(Local(3)),
                next: BlockId(2),
            };
        }
        Body {
            locals: vec![
                decl(tcx.unit()),
                decl(ret),
                decl(usize_ty),
                decl(tcx.never()),
            ],
            blocks,
            arg_count: 0,
            span,
            guard_views: Box::default(),
            fake_borrows: Box::default(),
            annotated: Vec::new(),
            unwind: Vec::new(),
            promoted: Vec::new(),
            written: None,
            deaths: Box::default(),
        }
    }

    /// Emit a vtable: the drop glue, the size and alignment, then one slot per
    /// method of the trait, in declaration order.
    fn define_vtable(&mut self, ty: Ty, reference: &TraitRef) {
        let symbol = Instance::Vtable(ty, reference.clone()).symbol(self.ctxt, &self.package);
        let methods = vtable_methods(self.ctxt, ty, reference);
        let layout = layout_of(self.ctxt, ty);
        // A closure behind `dyn Fn` is called through the first method slot.
        let shim = self.fn_trait_shim(ty, reference, &symbol).map(|(id, _)| id);
        if self.broken.is_some() {
            return;
        }
        // Then one slot per supertrait, holding its vtable for `ty`.
        let concrete = TraitRef {
            trait_: reference.trait_,
            self_ty: ty,
            substs: reference.substs.clone(),
        };
        let supers = shiba_mono::upcast_vtable_refs(self.ctxt, reference, &concrete);
        let slots = shiba_typeck::object_methods(self.ctxt, &concrete).len();
        let size = (VTABLE_FIRST_METHOD as usize
            + methods.len().max(slots)
            + usize::from(shim.is_some())
            + supers.len())
            * 8;
        let mut bytes = vec![0u8; size];
        bytes[8..16].copy_from_slice(&layout.size.to_le_bytes());
        bytes[16..24].copy_from_slice(&layout.align.to_le_bytes());
        let mut desc = DataDescription::new();
        desc.define(bytes.into_boxed_slice());
        desc.set_align(u64::from(self.ptr_ty.bytes()));
        let glue_symbol = glue::symbol(self.ctxt, &self.package, ty);
        if self.glues.contains(&glue_symbol) {
            let sig = glue::signature(self);
            let id = self.func_id(&glue_symbol, &sig, Linkage::Local);
            if self.broken.is_some() {
                return;
            }
            let address = self.module.declare_func_in_data(id, &mut desc);
            desc.write_function_addr(0, address);
        }
        if let Some(id) = shim {
            let address = self.module.declare_func_in_data(id, &mut desc);
            desc.write_function_addr(VTABLE_FIRST_METHOD * 8, address);
        }
        for (index, (method, substs)) in methods.iter().enumerate() {
            let name = shiba_mono::symbol(self.ctxt, &self.package, *method, substs);
            let Some(sig) =
                abi::signature_of_def(self.ctxt, *method, substs, self.ptr_ty, self.call_conv)
            else {
                continue;
            };
            // A `dyn` call passes no location: a tracked method goes through a shim.
            let id = if abi::tracked(self.ctxt, *method) {
                self.untracked_shim(*method, substs).0
            } else {
                self.func_id(&name, &sig, Linkage::Local)
            };
            if self.broken.is_some() {
                return;
            }
            let address = self.module.declare_func_in_data(id, &mut desc);
            let slot = (VTABLE_FIRST_METHOD as usize + index) * 8;
            desc.write_function_addr(slot as u32, address);
        }
        for (index, up) in supers.into_iter().enumerate() {
            let up_symbol = Instance::Vtable(ty, up).symbol(self.ctxt, &self.package);
            let up_id = self.vtable_id(&up_symbol);
            if self.broken.is_some() {
                return;
            }
            let value = self.module.declare_data_in_data(up_id, &mut desc);
            let slot = (VTABLE_FIRST_METHOD as usize + slots + index) * 8;
            desc.write_data_addr(slot as u32, value, 0);
        }
        let id = self.data_id(&symbol, false);
        if self.broken.is_some() {
            return;
        }
        if let Err(error) = self.module.define_data(id, &desc) {
            let message = format!("cannot write a vtable: {error}");
            self.fail(message);
        }
    }
}

/// How a symbol is linked: a mangled name stays private to its object, a raw
/// name is the name the outside world calls.
fn linkage(symbol: &str) -> Linkage {
    if shiba_mono::is_mangled(symbol) {
        Linkage::Local
    } else {
        Linkage::Export
    }
}
