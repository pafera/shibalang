//! Translating one SIR body into an LLVM function.
//!
//! Every local lives in an `alloca` and every place is an address, so
//! projections are byte offsets and no value is ever "in two registers" for
//! the purposes of addressing. A value in flight is a [`Val`], which is what
//! the Cranelift backend uses too — the two differ in how they *store* it,
//! not in what a signature looks like.

use std::hash::{Hash, Hasher};

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::{Linkage, Module};
use inkwell::types::FunctionType;
use inkwell::types::{BasicType, BasicTypeEnum};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, GlobalValue, IntValue,
    PointerValue,
};
use inkwell::AddressSpace;
use shiba_borrowck::needs_drop;
use shiba_mono::{layout_of, Abi, Layout, ScalarTy, Variants};
use shiba_sir::{
    AggKind, BinOp, Body, CastKind, Const, ConstKind, Local, Operand, Place, Proj, Rvalue, Stmt,
    Terminator, UnOp, UnwindDrop,
};
use shiba_typeck::GlobalCtxt;
use shiba_types::{FloatTy, Ty, TyKind};

use crate::abi;

/// The size from which a local lives on the heap, as in the other backend.
const HEAP_SLOT: u64 = 1024 * 1024;
/// `shiba_rt_alloc(size, align)`.
const ALLOC: &str = "shiba_rt_alloc";
/// `shiba_rt_free(addr)`.
const FREE: &str = "shiba_rt_free";
/// The personality of every frame with a landing pad: the C one, whose
/// pads are all cleanups, run by the runtime's forced unwind.
pub(crate) const PERSONALITY: &str = "__gcc_personality_v0";
/// A landing pad of a user `extern "c"` function calls it: abort.
pub(crate) const CANNOT_UNWIND: &str = "shiba_rt_panic_cannot_unwind";

/// Where a call goes.
enum Callee<'ctx> {
    /// A function the module names.
    Direct(FunctionValue<'ctx>),
    /// A pointer computed at run time, with the signature it is called at.
    Indirect(PointerValue<'ctx>, FunctionType<'ctx>),
}

/// One value in flight.
#[derive(Clone, Copy)]
pub(crate) enum Val<'ctx> {
    /// A value with no bytes.
    Zero,
    /// One register.
    One(BasicValueEnum<'ctx>),
    /// The two halves of a `ScalarPair`.
    Two(BasicValueEnum<'ctx>, BasicValueEnum<'ctx>),
    /// The address of an aggregate.
    Mem(PointerValue<'ctx>),
}

/// Emits the vtable a symbol names.
pub(crate) type VtableFn<'a, 'ctx> = &'a dyn Fn(&str) -> Option<GlobalValue<'ctx>>;

/// The translation of one body.
pub(crate) struct BodyLower<'a, 'ctx, 'pkg> {
    pub(crate) cx: &'ctx Context,
    pub(crate) ctxt: &'a GlobalCtxt<'pkg>,
    pub(crate) builder: &'a Builder<'ctx>,
    pub(crate) module: &'a Module<'ctx>,
    /// The package whose symbols the backend mangles, for callee names.
    pub(crate) package: &'a str,
    /// The sources a panic's location is read from.
    pub(crate) sources: &'a shiba_span::SourceMap,
    /// The span of the statement being lowered.
    pub(crate) span: shiba_span::Span,
    /// The address of each local.
    /// The body being lowered.
    pub(crate) body: &'a Body,
    pub(crate) slots: Vec<Option<PointerValue<'ctx>>>,
    pub(crate) failed: Option<String>,
    /// Whether the body is `#[track_caller]`.
    pub(crate) track_caller: bool,
    /// A user `extern "c"` function: its landing pad aborts.
    pub(crate) barrier: bool,
    /// Whether `+ - *` panic on overflow (`Options::overflow_checks`).
    pub(crate) overflow_checks: bool,
    /// The location this `#[track_caller]` body was called from.
    caller: Option<PointerValue<'ctx>>,
    /// The frame's unwind table, less what needs no drop here.
    unwind_drops: Vec<UnwindDrop>,
    /// The flags `unwind_drops` read; `flag_bit` maps a local to
    /// its index, `flag_state` says what each holds here (`None`: unknown).
    tracked: Vec<Local>,
    flag_bit: Vec<usize>,
    flag_state: Vec<Option<bool>>,
    /// The landing pads made so far, by what each drops (per entry:
    /// 0 skip, 1 drop, 2 drop if its flags say so), and the cleanup chains
    /// they share, by entry and the rest of that list.
    pads: rustc_hash::FxHashMap<Vec<u8>, inkwell::basic_block::BasicBlock<'ctx>>,
    chains: rustc_hash::FxHashMap<Vec<u8>, inkwell::basic_block::BasicBlock<'ctx>>,
    /// Where a landing pad keeps the exception for `resume`.
    exn: Option<PointerValue<'ctx>>,
    /// What a panic cannot unwind out of, for what this body declares.
    pub(crate) unwinds: Option<&'a shiba_mono::Unwinds>,
    /// Locals too large for the frame, which a return frees.
    heap: Vec<PointerValue<'ctx>>,
    /// Heap blocks of the statement being translated, freed at its end.
    heap_temps: Vec<PointerValue<'ctx>>,
    /// Emits a vtable the module does not hold yet, by symbol.
    pub(crate) vtable: Option<VtableFn<'a, 'ctx>>,
}

impl<'a, 'ctx, 'pkg> BodyLower<'a, 'ctx, 'pkg> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: &'ctx Context,
        ctxt: &'a GlobalCtxt<'pkg>,
        builder: &'a Builder<'ctx>,
        module: &'a Module<'ctx>,
        package: &'a str,
        sources: &'a shiba_span::SourceMap,
        body: &'a Body,
    ) -> Self {
        BodyLower {
            cx,
            ctxt,
            builder,
            module,
            package,
            sources,
            span: body.span,
            body,
            slots: vec![None; body.locals.len()],
            failed: None,
            track_caller: false,
            barrier: false,
            overflow_checks: true,
            caller: None,
            unwind_drops: Vec::new(),
            tracked: Vec::new(),
            flag_bit: Vec::new(),
            flag_state: Vec::new(),
            pads: rustc_hash::FxHashMap::default(),
            chains: rustc_hash::FxHashMap::default(),
            exn: None,
            unwinds: None,
            heap: Vec::new(),
            heap_temps: Vec::new(),
            vtable: None,
        }
    }

    pub(crate) fn fail(&mut self, message: impl Into<String>) {
        if self.failed.is_none() {
            self.failed = Some(message.into());
        }
    }

    fn layout(&self, ty: Ty) -> Layout {
        layout_of(self.ctxt, ty)
    }

    /// The LLVM type a local of `ty` is stored as.
    fn storage(&mut self, ty: Ty) -> Option<BasicTypeEnum<'ctx>> {
        let lowered = abi::storage_type(self.cx, self.ctxt, ty);
        if lowered.is_none() {
            self.fail(format!(
                "no LLVM type for `{}`",
                ty.display(self.ctxt.tcx())
            ));
        }
        lowered
    }

    /// Give every local an alloca in the entry block.
    ///
    /// The return slot of a function whose result is an aggregate is the
    /// *caller's* pointer, which `abi::signature` passed as the first
    /// parameter: allocating a local instead would leave the caller reading
    /// uninitialised memory, which is what a `String::new()` returned as
    /// garbage and then crashed on.
    pub(crate) fn declare_locals(&mut self, body: &Body, function: FunctionValue<'ctx>) {
        let ret = body.local(Local::RETURN).ty;
        let sret = matches!(self.layout(ret).abi, Abi::Aggregate);
        for (index, decl) in body.locals.iter().enumerate() {
            if index == Local::RETURN.index() && sret {
                if let Some(value) = function.get_nth_param(0) {
                    self.slots[index] = Some(value.into_pointer_value());
                }
                continue;
            }
            // A local too large for the frame lives on the heap.
            let layout = self.layout(decl.ty);
            if layout.size >= HEAP_SLOT && !matches!(layout.abi, Abi::Unsized) {
                let Some(addr) = self.heap_alloc(layout.size, layout.align) else {
                    continue;
                };
                self.heap.push(addr);
                self.slots[index] = Some(addr);
                continue;
            }
            let Some(ty) = self.storage(decl.ty) else {
                continue;
            };
            let slot = self.builder.build_alloca(ty, "local").expect("an alloca");
            self.align(slot, self.layout(decl.ty).align);
            self.slots[index] = Some(slot);
        }
    }

    /// `size` bytes from the runtime's allocator.
    fn heap_alloc(&mut self, size: u64, align: u64) -> Option<PointerValue<'ctx>> {
        let word = self.usize_ty();
        let sig = self.ptr_ty().fn_type(&[word.into(), word.into()], false);
        let alloc = self.declare(ALLOC, sig);
        let args = [self.ptr_int(size).into(), self.ptr_int(align.max(1)).into()];
        let site = self.builder.build_call(alloc, &args, "heap").ok()?;
        Some(site.try_as_basic_value().basic()?.into_pointer_value())
    }

    /// What every body does on entry, once its parameters are in place: fetch
    /// the caller's location and push the frame's cleanup record.
    pub(crate) fn enter(&mut self, body: &Body) -> Option<()> {
        // A `#[track_caller]` body's caller location is its last parameter.
        if self.track_caller {
            let function = self.builder.get_insert_block()?.get_parent()?;
            self.caller = Some(function.get_last_param()?.into_pointer_value());
        }
        self.setup_cleanup(body)
    }

    /// What a panic drops here: the table, less what needs no drop
    /// once monomorphized. No record is registered: calls a panic may leave
    /// through `invoke` into one landing pad that drops the live entries.
    fn setup_cleanup(&mut self, body: &Body) -> Option<()> {
        self.unwind_drops = body
            .unwind
            .iter()
            .filter(|entry| needs_drop(self.ctxt, entry.place.ty(body, self.ctxt)))
            .cloned()
            .collect();
        for entry in &self.unwind_drops {
            let sets = entry
                .fill
                .iter()
                .flat_map(|fill| fill.sets.iter().map(|set| set.0));
            for flag in std::iter::once(entry.flag)
                .chain(entry.unless)
                .chain(entry.during)
                .chain(sets)
            {
                if !self.tracked.contains(&flag) {
                    self.tracked.push(flag);
                }
            }
        }
        Some(())
    }

    /// Per block, what each tracked flag holds on entry: a forward
    /// constant propagation over the flag stores (`None` in a state:
    /// unknown; a block not reached yet has no state).
    pub(crate) fn flags_on_entry(&mut self, body: &Body) -> Vec<Vec<Option<bool>>> {
        self.flag_bit = vec![usize::MAX; body.locals.len()];
        for (bit, flag) in self.tracked.iter().enumerate() {
            self.flag_bit[flag.index()] = bit;
        }
        let count = self.tracked.len();
        let mut entry: Vec<Option<Vec<Option<bool>>>> = vec![None; body.blocks.len()];
        if count == 0 || body.blocks.is_empty() {
            return vec![Vec::new(); body.blocks.len()];
        }
        entry[0] = Some(vec![None; count]);
        let order = body.reverse_postorder();
        let mut changed = true;
        while changed {
            changed = false;
            for &block in &order {
                let Some(mut state) = entry[block.index()].clone() else {
                    continue;
                };
                for stmt in &body.block(block).stmts {
                    Self::flag_store(&self.flag_bit, &mut state, stmt);
                }
                for next in body.successors(block) {
                    match &mut entry[next.index()] {
                        slot @ None => {
                            *slot = Some(state.clone());
                            changed = true;
                        }
                        Some(into) => {
                            for (have, new) in into.iter_mut().zip(&state) {
                                if have.is_some() && *have != *new {
                                    *have = None;
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        entry
            .into_iter()
            .map(|state| state.unwrap_or_else(|| vec![None; count]))
            .collect()
    }

    /// What `stmt` does to the flags `state` tracks.
    fn flag_store(bits: &[usize], state: &mut [Option<bool>], stmt: &Stmt) {
        let Stmt::Assign(place, value) = stmt else {
            return;
        };
        let Some(&bit) = bits
            .get(place.local.index())
            .filter(|bit| **bit != usize::MAX)
        else {
            return;
        };
        let known = |operand: &Operand| match operand {
            Operand::Copy(place) if place.proj.is_empty() => bits
                .get(place.local.index())
                .and_then(|&bit| state.get(bit).copied().flatten()),
            _ => None,
        };
        state[bit] = match value {
            // How a flag for what is left of an enum is set (`shiba_borrowck::drops`).
            Rvalue::BinOp(BinOp::BitOr, a, b) if place.proj.is_empty() => {
                match (known(a), known(b)) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                }
            }
            Rvalue::Use(Operand::Const(Const {
                kind: ConstKind::Bool(value),
                ..
            })) if place.proj.is_empty() => Some(*value),
            _ => None,
        };
    }

    /// Track `stmt`'s flag stores, as it is lowered.
    pub(crate) fn track(&mut self, stmt: &Stmt) {
        Self::flag_store(&self.flag_bit, &mut self.flag_state, stmt);
    }

    /// Set the tracked flags to a block's entry state.
    pub(crate) fn enter_block(&mut self, state: &[Option<bool>]) {
        self.flag_state.clear();
        self.flag_state.extend_from_slice(state);
    }

    /// Per entry of `unwind_drops`, what a panic here does with it:
    /// 0 nothing, 1 drop it, 2 drop it if its flags say so.
    fn cleanup_plan(&self) -> Vec<u8> {
        // A fill's writes hold for the entries after it.
        let mut state = self.flag_state.clone();
        let bit = |flag: Local| self.flag_bit.get(flag.index()).copied();
        let mut plan = Vec::with_capacity(self.unwind_drops.len());
        for entry in &self.unwind_drops {
            let known = |flag: Local| bit(flag).and_then(|bit| state.get(bit)).copied().flatten();
            let live = known(entry.flag);
            let held = entry.unless.map_or(Some(false), known);
            let need = entry.during.map_or(Some(true), known);
            let step = match (live, held, need) {
                (Some(false), _, _) | (_, Some(true), _) | (_, _, Some(false)) => 0,
                (Some(true), Some(false), Some(true)) => 1,
                _ => 2,
            };
            if let (Some(fill), true) = (&entry.fill, step != 0) {
                for &(flag, value) in &fill.sets {
                    if let Some(at) = bit(flag).filter(|bit| *bit < state.len()) {
                        state[at] = (step == 1).then_some(value);
                    }
                }
            }
            plan.push(step);
        }
        plan
    }

    /// A slot in the entry block, for state a landing pad reads.
    fn entry_alloca(
        &mut self,
        ty: inkwell::types::BasicTypeEnum<'ctx>,
        name: &str,
    ) -> Option<PointerValue<'ctx>> {
        let function = self.current_function()?;
        let here = self.builder.get_insert_block()?;
        let entry = function.get_first_basic_block()?;
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let slot = self.builder.build_alloca(ty, name).ok()?;
        self.builder.position_at_end(here);
        Some(slot)
    }

    /// The `{ ptr, i32 }` a landing pad yields, and the slot it is kept
    /// in, made on first use; also gives the function its personality.
    fn pad_slot(&mut self) -> Option<(inkwell::types::StructType<'ctx>, PointerValue<'ctx>)> {
        let function = self.current_function()?;
        let personality = self.declare(PERSONALITY, self.cx.i32_type().fn_type(&[], true));
        function.set_personality_function(personality);
        let ptr = self.ptr_ty();
        let caught = self
            .cx
            .struct_type(&[ptr.into(), self.cx.i32_type().into()], false);
        if let Some(exn) = self.exn {
            return Some((caught, exn));
        }
        let slot = self.entry_alloca(caught.into(), "exn")?;
        self.exn = Some(slot);
        Some((caught, slot))
    }

    /// The landing pad of a call here, made on first use; `None` when a
    /// panic has nothing to do here. It drops each live entry (a panic in
    /// one of those drops aborts, in the runtime) and resumes the unwind; a
    /// user `extern "c"` function's then aborts instead. A pad tests only
    /// the flags not known here, and pads share the tail of their drops.
    fn landing_pad(&mut self) -> Option<inkwell::basic_block::BasicBlock<'ctx>> {
        let plan = self.cleanup_plan();
        if !self.barrier && plan.iter().all(|step| *step == 0) {
            return None;
        }
        if let Some(pad) = self.pads.get(&plan) {
            return Some(*pad);
        }
        let (caught, exn) = self.pad_slot()?;
        let function = self.current_function()?;
        let here = self.builder.get_insert_block()?;
        let personality = self.declare(PERSONALITY, self.cx.i32_type().fn_type(&[], true));
        let pad = self.cx.append_basic_block(function, "unwind");
        self.pads.insert(plan.clone(), pad);
        self.builder.position_at_end(pad);
        let lp = self
            .builder
            .build_landing_pad(caught, personality, &[], true, "lp")
            .ok()?;
        self.builder.build_store(exn, lp).ok()?;
        let chain = self.chain(&plan, 0, caught)?;
        self.builder.position_at_end(pad);
        self.builder.build_unconditional_branch(chain).ok()?;
        self.builder.position_at_end(here);
        Some(pad)
    }

    /// The block dropping what `plan[from..]` says, then resuming, or aborting
    /// in a user `extern "c"` function; one per distinct rest of a plan.
    fn chain(
        &mut self,
        plan: &[u8],
        from: usize,
        caught: inkwell::types::StructType<'ctx>,
    ) -> Option<inkwell::basic_block::BasicBlock<'ctx>> {
        let from = from + plan[from..].iter().take_while(|step| **step == 0).count();
        let mut key = Vec::with_capacity(plan.len() - from + 1);
        key.push(u8::try_from(from.min(255)).ok()?);
        key.extend_from_slice(&plan[from..]);
        if from < 255 {
            if let Some(block) = self.chains.get(&key) {
                return Some(*block);
            }
        }
        let function = self.current_function()?;
        let block = self.cx.append_basic_block(function, "cleanup");
        if from < 255 {
            self.chains.insert(key, block);
        }
        if from == plan.len() {
            self.builder.position_at_end(block);
            if self.barrier {
                let abort = self.declare(CANNOT_UNWIND, self.cx.void_type().fn_type(&[], false));
                self.builder.build_call(abort, &[], "").ok()?;
                self.builder.build_unreachable().ok()?;
                return Some(block);
            }
            let exn = self.exn?;
            let lp = self.builder.build_load(caught, exn, "exn").ok()?;
            self.builder.build_resume(lp).ok()?;
            return Some(block);
        }
        let next = self.chain(plan, from + 1, caught)?;
        let body = self.body;
        let entry = self.unwind_drops[from].clone();
        self.builder.position_at_end(block);
        if plan[from] == 2 {
            let live = self.flag_set(body, entry.flag)?;
            let live = match entry.unless {
                Some(unless) => {
                    let held = self.flag_set(body, unless)?;
                    let not = self.builder.build_not(held, "not").ok()?;
                    self.builder.build_and(live, not, "live").ok()?
                }
                None => live,
            };
            let live = match entry.during {
                Some(during) => {
                    let need = self.flag_set(body, during)?;
                    self.builder.build_and(live, need, "live").ok()?
                }
                None => live,
            };
            let drop = self.cx.append_basic_block(function, "unwind_drop");
            self.builder
                .build_conditional_branch(live, drop, next)
                .ok()?;
            self.builder.position_at_end(drop);
        }
        let ty = entry.ty(body, self.ctxt);
        let addr = self.place_addr(body, &entry.place)?;
        // A fill: the new value, then the flags the assignment writes.
        if let Some(fill) = &entry.fill {
            let from = self.slot(fill.from)?;
            let size = self.ptr_int(self.layout(ty).size);
            self.builder.build_memmove(addr, 1, from, 1, size).ok()?;
            for &(flag, value) in &fill.sets {
                let value = Const::bool(self.ctxt.tcx().bool(), value);
                let stmt = Stmt::Assign(Place::new(flag), Rvalue::Use(Operand::Const(value)));
                self.stmt(body, &stmt)?;
            }
            self.builder.build_unconditional_branch(next).ok()?;
            return Some(block);
        }
        let symbol = shiba_mono::Instance::DropGlue(ty).symbol(self.ctxt, self.package);
        let ptr = self.ptr_ty();
        let glue = self.declare(&symbol, self.cx.void_type().fn_type(&[ptr.into()], false));
        let addr: BasicValueEnum<'ctx> = addr.into();
        self.builder.build_call(glue, &[addr.into()], "").ok()?;
        self.builder.build_unconditional_branch(next).ok()?;
        Some(block)
    }

    /// Whether the drop flag `flag` is set, as an `i1`.
    fn flag_set(&mut self, body: &Body, flag: Local) -> Option<IntValue<'ctx>> {
        let Some(Val::One(BasicValueEnum::IntValue(value))) =
            self.operand(body, &Operand::Copy(Place::new(flag)))
        else {
            self.fail("a drop flag that is not one integer");
            return None;
        };
        let zero = value.get_type().const_zero();
        self.builder
            .build_int_compare(inkwell::IntPredicate::NE, value, zero, "set")
            .ok()
    }

    /// A call a panic may leave through: an `invoke` into the landing
    /// pad when the frame has one, continuing in a fresh block.
    fn unwinding_call(
        &mut self,
        callee: Callee<'ctx>,
        args: &[BasicMetadataValueEnum<'ctx>],
        name: &str,
    ) -> Option<inkwell::values::CallSiteValue<'ctx>> {
        let nounwind = match callee {
            Callee::Direct(function) => {
                let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("nounwind");
                function
                    .get_enum_attribute(inkwell::attributes::AttributeLoc::Function, kind)
                    .is_some()
            }
            Callee::Indirect(..) => false,
        };
        let pad = if nounwind { None } else { self.landing_pad() };
        let Some(pad) = pad else {
            let site = match callee {
                Callee::Direct(function) => self.builder.build_call(function, args, name),
                Callee::Indirect(pointer, sig) => {
                    self.builder.build_indirect_call(sig, pointer, args, name)
                }
            };
            return site.ok();
        };
        let values: Vec<BasicValueEnum<'ctx>> = args
            .iter()
            .map(|arg| BasicValueEnum::try_from(*arg).ok())
            .collect::<Option<_>>()?;
        let function = self.current_function()?;
        let then = self.cx.append_basic_block(function, "returned");
        let site = match callee {
            Callee::Direct(callee) => self
                .builder
                .build_direct_invoke(callee, &values, then, pad, name),
            Callee::Indirect(pointer, sig) => self
                .builder
                .build_indirect_invoke(sig, pointer, &values, then, pad, name),
        }
        .ok()?;
        self.builder.position_at_end(then);
        Some(site)
    }

    /// The body of an entry point whose `main` returns a `Result`: run it,
    /// and exit with 1 unless it returned the first variant.
    pub(crate) fn entry_for(&mut self, main: FunctionValue<'ctx>, ret: Ty) -> Option<()> {
        let slot = self.temp(ret)?;
        let aggregate = matches!(self.layout(ret).abi, Abi::Aggregate);
        let args: Vec<BasicMetadataValueEnum<'ctx>> = if aggregate {
            vec![slot.into()]
        } else {
            Vec::new()
        };
        let site = self.builder.build_call(main, &args, "main").ok()?;
        if !aggregate {
            match site.try_as_basic_value().basic() {
                Some(BasicValueEnum::StructValue(pair)) => {
                    let low = self.builder.build_extract_value(pair, 0, "low").ok()?;
                    let high = self.builder.build_extract_value(pair, 1, "high").ok()?;
                    self.store(ret, Val::Two(low, high), slot)?;
                }
                Some(one) => self.store(ret, Val::One(one), slot)?,
                None => {}
            }
        }
        let Val::One(BasicValueEnum::IntValue(tag)) = self.discriminant_at(slot, ret)? else {
            self.fail("a `main` result with no tag");
            return None;
        };
        let function = self.current_function()?;
        let failed = self.cx.append_basic_block(function, "failed");
        let done = self.cx.append_basic_block(function, "done");
        let zero = tag.get_type().const_zero();
        self.builder
            .build_switch(tag, failed, &[(zero, done)])
            .ok()?;
        self.builder.position_at_end(failed);
        let code = self.cx.i32_type();
        let exit = self.declare(
            "shiba_rt_exit",
            self.cx.void_type().fn_type(&[code.into()], false),
        );
        let one = code.const_int(1, false);
        self.builder.build_call(exit, &[one.into()], "").ok()?;
        self.builder.build_unreachable().ok()?;
        self.builder.position_at_end(done);
        self.builder.build_return(None).ok()?;
        Some(())
    }

    /// What a reference parameter promises LLVM: it points at a live, aligned
    /// value, and, per `abi::noalias`, at memory nothing else writes.
    fn reference_attrs(&self, function: FunctionValue<'ctx>, param: u32, ty: Ty) {
        use inkwell::attributes::{Attribute, AttributeLoc};
        let TyKind::Ref(_, _, inner) = self.ctxt.tcx().kind(ty) else {
            return;
        };
        let layout = self.layout(inner);
        let mut attrs = vec![("nonnull", 0)];
        if !matches!(layout.abi, Abi::Unsized) {
            attrs.push(("align", layout.align.max(1)));
            if layout.size > 0 {
                attrs.push(("dereferenceable", layout.size));
            }
        }
        if abi::noalias(self.ctxt, ty) {
            attrs.push(("noalias", 0));
        }
        for (name, value) in attrs {
            let kind = Attribute::get_named_enum_kind_id(name);
            let attr = self.cx.create_enum_attribute(kind, value);
            function.add_attribute(AttributeLoc::Param(param), attr);
        }
    }

    /// The parameter attributes `init_locals` gives `function`, for a body
    /// the module only declares.
    pub(crate) fn param_attrs(&self, body: &Body, function: FunctionValue<'ctx>) {
        let ret = body.local(Local::RETURN).ty;
        let mut param = u32::from(matches!(self.layout(ret).abi, Abi::Aggregate));
        for index in 1..=body.arg_count {
            let ty = body.local(Local(index as u32)).ty;
            let layout = self.layout(ty);
            if matches!(layout.abi, Abi::Zst | Abi::Uninhabited) {
                continue;
            }
            let Some(value) = function.get_nth_param(param) else {
                return;
            };
            if value.is_pointer_value() {
                self.reference_attrs(function, param, ty);
            }
            param += if matches!(layout.abi, Abi::ScalarPair) {
                2
            } else {
                1
            };
        }
    }

    /// Store the function's parameters into the locals that hold them.
    ///
    /// Local 0 is the return slot and locals `1..=arg_count` are the
    /// parameters, in the order `abi::signature` passed them — an aggregate
    /// return is not a parameter but a leading pointer, which
    /// `declare_locals` already gave to local 0. Without this every function
    /// read whatever happened to be on the stack.
    pub(crate) fn init_locals(&mut self, body: &Body, function: FunctionValue<'ctx>) {
        let ret = body.local(Local::RETURN).ty;
        let sret = usize::from(matches!(self.layout(ret).abi, Abi::Aggregate));
        let mut param = u32::try_from(sret).unwrap_or(0);
        for index in 1..=body.arg_count {
            let ty = body.local(Local(index as u32)).ty;
            let Some(slot) = self.slots[index] else {
                continue;
            };
            // A value with no bytes is not passed at all.
            let layout = self.layout(ty);
            if matches!(layout.abi, Abi::Zst | Abi::Uninhabited) {
                continue;
            }
            let Some(value) = function.get_nth_param(param) else {
                self.fail("a parameter the signature did not pass");
                return;
            };
            if value.is_pointer_value() {
                self.reference_attrs(function, param, ty);
            }
            param += 1;
            // A `ScalarPair` travels in two registers, so the second word of
            // the local has to be filled from the next parameter.
            match layout.abi {
                Abi::Scalar(_) => {
                    let _ = self.builder.build_store(slot, value);
                }
                Abi::ScalarPair => {
                    let Some((_, _, offset)) = abi::pair_types(self.ctxt, ty) else {
                        self.fail("a pair with no halves");
                        return;
                    };
                    let _ = self.builder.build_store(slot, value);
                    let Some(high) = function.get_nth_param(param) else {
                        self.fail("the second half of a pair was not passed");
                        return;
                    };
                    param += 1;
                    let at = self.offset(slot, offset);
                    let _ = self.builder.build_store(at, high);
                }
                Abi::Zst | Abi::Uninhabited => {}
                // An aggregate is passed by pointer and the callee copies it,
                // so passing it by value keeps the caller's copy intact.
                Abi::Aggregate => {
                    let Some(Val::One(BasicValueEnum::PointerValue(source))) =
                        Some(Val::One(value))
                    else {
                        self.fail("an aggregate parameter that is not a pointer");
                        return;
                    };
                    let size = self.ptr_int(layout.size.max(1));
                    let _ = self.builder.build_memcpy(slot, 1, source, 1, size);
                }
                Abi::Unsized => {
                    self.fail("an unsized parameter");
                    return;
                }
            }
        }
    }

    /// The address of a local, if it has one.
    fn slot(&mut self, local: Local) -> Option<PointerValue<'ctx>> {
        let slot = self.slots[local.index()];
        if slot.is_none() {
            self.fail("a local has no storage");
        }
        slot
    }

    /// The address `place` names: its local's alloca plus every projection.
    pub(crate) fn place_addr(&mut self, body: &Body, place: &Place) -> Option<PointerValue<'ctx>> {
        let mut addr = self.slot(place.local)?;
        let mut variant: Option<u32> = None;
        for (index, proj) in place.proj.iter().enumerate() {
            let prefix = Place {
                local: place.local,
                proj: place.proj[..index].to_vec(),
            };
            let current = prefix.ty(body, self.ctxt);
            match *proj {
                // A pointer, a fat pointer and a `Box` all start with the address.
                Proj::Deref => {
                    let word = self.builder.build_load(self.ptr_ty(), addr, "deref").ok()?;
                    addr = word.into_pointer_value();
                }
                Proj::Field(field) => {
                    let layout = self.layout(current);
                    let slot = variant.take().unwrap_or(0);
                    // A transparent wrapper of a scalar lists no fields.
                    let transparent = field == 0 && layout.fields.is_empty();
                    let Some(offset) = layout
                        .field(slot, field as usize)
                        .or(transparent.then_some(0))
                    else {
                        self.fail("a field its layout does not have");
                        return None;
                    };
                    addr = self.offset(addr, offset);
                }
                Proj::Index(local) => {
                    let size = self.element_size(current)?;
                    let Some(Val::One(BasicValueEnum::IntValue(at))) = self.local_val(body, local)
                    else {
                        self.fail("an index that is not an integer");
                        return None;
                    };
                    let scaled = self
                        .builder
                        .build_int_mul(at, self.ptr_int(size), "step")
                        .ok()?;
                    addr = self.byte_gep(addr, scaled)?;
                }
                Proj::ConstIndex(at) => {
                    let size = self.element_size(current)?;
                    addr = self.offset(addr, at * size);
                }
                Proj::Downcast(at) => variant = Some(at),
            }
        }
        Some(addr)
    }

    fn element_size(&mut self, ty: Ty) -> Option<u64> {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Array(inner, _) | TyKind::Slice(inner) => Some(self.layout(inner).size),
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => self.element_size(inner),
            _ => {
                self.fail("an index into a value that is not an array");
                None
            }
        }
    }

    /// `addr + by`, for a byte count known only at run time.
    fn byte_gep(&self, addr: PointerValue<'ctx>, by: IntValue<'ctx>) -> Option<PointerValue<'ctx>> {
        unsafe {
            self.builder
                .build_gep(self.cx.i8_type(), addr, &[by], "element")
        }
        .ok()
    }

    /// Give `slot` the alignment its type needs.
    fn align(&self, slot: PointerValue<'ctx>, align: u64) {
        if let Some(inst) = slot.as_instruction() {
            let _ = inst.set_alignment(u32::try_from(align.max(1)).unwrap_or(1));
        }
    }

    /// Storage for a temporary of `ty`, in the entry block so a loop does not
    /// grow the stack.
    fn temp(&mut self, ty: Ty) -> Option<PointerValue<'ctx>> {
        let layout = self.layout(ty);
        if layout.size >= HEAP_SLOT {
            let addr = self.heap_alloc(layout.size, layout.align)?;
            self.heap_temps.push(addr);
            return Some(addr);
        }
        let storage = self.storage(ty)?;
        let here = self.builder.get_insert_block()?;
        let entry = here.get_parent()?.get_first_basic_block()?;
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let slot = self.builder.build_alloca(storage, "temp").ok();
        self.builder.position_at_end(here);
        let slot = slot?;
        self.align(slot, self.layout(ty).align);
        Some(slot)
    }

    /// `value` as a `want`, for two scalars that are the same bits to the
    /// other backend: a bool's `i1`, a pointer in an integer's register.
    fn fit(
        &self,
        value: BasicValueEnum<'ctx>,
        want: BasicTypeEnum<'ctx>,
    ) -> Option<BasicValueEnum<'ctx>> {
        if value.get_type() == want {
            return Some(value);
        }
        Some(match (value, want) {
            (BasicValueEnum::IntValue(word), BasicTypeEnum::IntType(int)) => {
                let from = word.get_type().get_bit_width();
                if from > int.get_bit_width() {
                    self.builder.build_int_truncate(word, int, "fit").ok()?
                } else {
                    self.builder.build_int_z_extend(word, int, "fit").ok()?
                }
                .into()
            }
            (BasicValueEnum::PointerValue(word), BasicTypeEnum::IntType(int)) => {
                self.builder.build_ptr_to_int(word, int, "fit").ok()?.into()
            }
            (BasicValueEnum::IntValue(word), BasicTypeEnum::PointerType(ptr)) => {
                self.builder.build_int_to_ptr(word, ptr, "fit").ok()?.into()
            }
            (BasicValueEnum::FloatValue(_) | BasicValueEnum::IntValue(_), _) => {
                self.builder.build_bit_cast(value, want, "fit").ok()?
            }
            _ => return Some(value),
        })
    }

    fn ptr_ty(&self) -> inkwell::types::PointerType<'ctx> {
        self.cx.ptr_type(AddressSpace::default())
    }

    /// A `usize` holding `value`.
    fn ptr_int(&self, value: u64) -> IntValue<'ctx> {
        self.usize_ty().const_int(value, false)
    }

    /// The integer type of the target pointer width.
    fn usize_ty(&self) -> inkwell::types::IntType<'ctx> {
        match shiba_mono::pointer_size(self.ctxt) {
            4 => self.cx.i32_type(),
            _ => self.cx.i64_type(),
        }
    }

    /// `addr + offset`, as a byte offset.
    fn offset(&self, addr: PointerValue<'ctx>, offset: u64) -> PointerValue<'ctx> {
        if offset == 0 {
            return addr;
        }
        let at = self.ptr_int(offset);
        unsafe {
            self.builder
                .build_gep(self.cx.i8_type(), addr, &[at], "field")
        }
        .expect("an in-bounds field offset")
    }

    /// The value a local holds.
    fn local_val(&mut self, body: &Body, local: Local) -> Option<Val<'ctx>> {
        let ty = body.local(local).ty;
        let addr = self.slot(local)?;
        self.load(ty, addr)
    }

    /// Read a value of `ty` from `addr`.
    fn load(&mut self, ty: Ty, addr: PointerValue<'ctx>) -> Option<Val<'ctx>> {
        let layout = self.layout(ty);
        Some(match layout.abi {
            Abi::Scalar(kind) => {
                let llvm_ty = abi::scalar_type(self.cx, self.ctxt, kind)?;
                Val::One(self.unaligned(self.builder.build_load(llvm_ty, addr, "load").ok()?))
            }
            Abi::ScalarPair => {
                let (first, second, offset) = abi::pair_types(self.ctxt, ty)?;
                let one = abi::scalar_type(self.cx, self.ctxt, first)?;
                let two = abi::scalar_type(self.cx, self.ctxt, second)?;
                let low = self.unaligned(self.builder.build_load(one, addr, "low").ok()?);
                let high_addr = self.offset(addr, offset);
                let high = self.unaligned(self.builder.build_load(two, high_addr, "high").ok()?);
                Val::Two(low, high)
            }
            Abi::Aggregate => Val::Mem(addr),
            Abi::Zst | Abi::Uninhabited => Val::Zero,
            Abi::Unsized => {
                self.fail("an unsized value in a local");
                return None;
            }
        })
    }

    /// Mark a load as possibly misaligned: a field of a packed type is, and
    /// the optimizer would otherwise be entitled to assume it is not.
    fn unaligned(&self, value: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        if let Some(inst) = value.as_instruction_value() {
            let _ = inst.set_alignment(1);
        }
        value
    }

    /// Write `one` to `addr`, which may be misaligned.
    fn put(&self, addr: PointerValue<'ctx>, one: BasicValueEnum<'ctx>) -> Option<()> {
        let inst = self.builder.build_store(addr, one).ok()?;
        let _ = inst.set_alignment(1);
        Some(())
    }

    /// Write `value` of `ty` to `addr`.
    fn store(&mut self, ty: Ty, value: Val<'ctx>, addr: PointerValue<'ctx>) -> Option<()> {
        let layout = self.layout(ty);
        match (layout.abi, value) {
            // `Val::Zero` is also a value of `!`, which no path reaches.
            (Abi::Zst | Abi::Uninhabited, _) | (_, Val::Zero) => {}
            (_, Val::Mem(source)) => {
                let size = self.ptr_int(layout.size);
                self.builder.build_memcpy(addr, 1, source, 1, size).ok()?;
            }
            (Abi::Scalar(kind), Val::One(one)) => {
                let want = abi::scalar_type(self.cx, self.ctxt, kind)?;
                let one = self.fit(one, want)?;
                self.put(addr, one)?;
            }
            (Abi::ScalarPair, Val::Two(low, high)) => {
                let (first, second, offset) = abi::pair_types(self.ctxt, ty)?;
                let low = self.fit(low, abi::scalar_type(self.cx, self.ctxt, first)?)?;
                let high = self.fit(high, abi::scalar_type(self.cx, self.ctxt, second)?)?;
                self.put(addr, low)?;
                let high_addr = self.offset(addr, offset);
                self.put(high_addr, high)?;
            }
            // A `(i128, bool)` result or a `Box<dyn Trait>`: two words in memory.
            (Abi::Aggregate, Val::Two(low, high)) => {
                let at = layout.field(0, 0).unwrap_or(0);
                let next = layout
                    .field(0, 1)
                    .unwrap_or(shiba_mono::pointer_size(self.ctxt));
                let low_addr = self.offset(addr, at);
                self.put(low_addr, low)?;
                let high_addr = self.offset(addr, next);
                self.put(high_addr, high)?;
            }
            (Abi::Aggregate, Val::One(one)) => {
                self.put(addr, one)?;
            }
            (abi, _) => {
                self.fail(format!(
                    "storing a {abi:?} value of `{}` from the wrong shape",
                    ty.display(self.ctxt.tcx())
                ));
                return None;
            }
        }
        Some(())
    }

    /// Translate `stmt`.
    pub(crate) fn stmt(&mut self, body: &Body, stmt: &Stmt) -> Option<()> {
        match stmt {
            Stmt::Assign(place, rvalue) => {
                let ty = place.ty(body, self.ctxt);
                let value = self.rvalue(body, rvalue, ty)?;
                let addr = self.place_addr(body, place)?;
                let stored = self.store(ty, value, addr);
                // A temporary too large for the frame has been copied out.
                for addr in std::mem::take(&mut self.heap_temps) {
                    let sig = self.cx.void_type().fn_type(&[self.ptr_ty().into()], false);
                    let free = self.declare(FREE, sig);
                    self.builder.build_call(free, &[addr.into()], "").ok()?;
                }
                stored
            }
            Stmt::StorageLive(_)
            | Stmt::StorageDead(_)
            | Stmt::Mention(_)
            | Stmt::FakeRead(_)
            | Stmt::Ascribe(..)
            | Stmt::Nop => Some(()),
        }
    }

    fn rvalue(&mut self, body: &Body, rvalue: &Rvalue, ty: Ty) -> Option<Val<'ctx>> {
        Some(match rvalue {
            Rvalue::Use(operand) => self.operand(body, operand)?,
            Rvalue::Ref(_, place) | Rvalue::AddrOf(_, place) => {
                let referent = place.ty(body, self.ctxt);
                let addr = self.place_addr(body, place)?;
                if matches!(self.layout(referent).abi, Abi::Unsized) {
                    let Some(len) = self.place_len(body, place) else {
                        self.fail("a reference to an unsized value with no length");
                        return None;
                    };
                    Val::Two(addr.into(), len)
                } else {
                    Val::One(addr.into())
                }
            }
            Rvalue::BinOp(op, left, right) => {
                let operand = self.operand_ty(left);
                let (a, b) = (self.operand(body, left)?, self.operand(body, right)?);
                self.binop(*op, operand, ty, a, b)?
            }
            Rvalue::CheckedBinOp(op, left, right) => {
                // The destination is the `(value, overflow)` pair the
                // following `Assert` tests, so both halves are produced.
                let operand = self.operand_ty(left);
                let (a, b) = (self.operand(body, left)?, self.operand(body, right)?);
                self.checked(*op, operand, a, b)?
            }
            Rvalue::UnOp(op, operand) => {
                let value = self.operand(body, operand)?;
                self.unop(*op, ty, value)?
            }
            Rvalue::Cast(kind, operand, to) => {
                let from = self.operand_ty(operand);
                let value = self.operand(body, operand)?;
                self.cast(*kind, from, *to, value)?
            }
            Rvalue::Aggregate(kind, operands) => self.aggregate(body, kind, operands, ty)?,
            Rvalue::Repeat(operand, count) => {
                let value = self.operand(body, operand)?;
                self.repeat(value, self.ctxt.tcx().len_of(*count), ty)?
            }
            Rvalue::Len(place) => {
                let Some(len) = self.place_len(body, place) else {
                    self.fail("a length of something with no length");
                    return None;
                };
                Val::One(len)
            }
            Rvalue::Discriminant(place) => {
                let base = place.ty(body, self.ctxt);
                let addr = self.place_addr(body, place)?;
                self.discriminant_at(addr, base)?
            }
        })
    }

    /// An array of `count` copies of `value`.
    fn repeat(&mut self, value: Val<'ctx>, count: u64, ty: Ty) -> Option<Val<'ctx>> {
        const UNROLL: u64 = 8;
        let TyKind::Array(element, _) = self.ctxt.tcx().kind(ty) else {
            self.fail("a repeat of something that is not an array");
            return None;
        };
        let slot = self.temp(ty)?;
        let size = self.layout(element).size;
        if count <= UNROLL {
            for index in 0..count {
                let at = self.offset(slot, index * size);
                self.store(element, value, at)?;
            }
            return self.load(ty, slot);
        }
        let function = self.current_function()?;
        let before = self.builder.get_insert_block()?;
        let header = self.cx.append_basic_block(function, "repeat");
        let after = self.cx.append_basic_block(function, "repeat_after");
        self.builder.build_unconditional_branch(header).ok()?;
        self.builder.position_at_end(header);
        let phi = self.builder.build_phi(self.usize_ty(), "i").ok()?;
        let current = phi.as_basic_value().into_int_value();
        let scaled = self
            .builder
            .build_int_mul(current, self.ptr_int(size), "step")
            .ok()?;
        let at = self.byte_gep(slot, scaled)?;
        self.store(element, value, at)?;
        let next = self
            .builder
            .build_int_add(current, self.ptr_int(1), "next")
            .ok()?;
        let more = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::ULT,
                next,
                self.ptr_int(count),
                "more",
            )
            .ok()?;
        let end = self.builder.get_insert_block()?;
        self.builder
            .build_conditional_branch(more, header, after)
            .ok()?;
        phi.add_incoming(&[(&self.ptr_int(0), before), (&next, end)]);
        self.builder.position_at_end(after);
        self.load(ty, slot)
    }

    /// The length of the array, slice or `str` `place` names.
    fn place_len(&mut self, body: &Body, place: &Place) -> Option<BasicValueEnum<'ctx>> {
        let ty = place.ty(body, self.ctxt);
        if let TyKind::Array(_, len) = self.ctxt.tcx().kind(ty) {
            return Some(self.ptr_int(self.ctxt.tcx().len_of(len)).into());
        }
        let base =
            if let TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) = self.ctxt.tcx().kind(ty) {
                if matches!(self.ctxt.tcx().kind(inner), TyKind::Slice(_) | TyKind::Str) {
                    place.clone()
                } else {
                    return None;
                }
            } else {
                let (last, prefix) = place.proj.split_last()?;
                if !matches!(last, Proj::Deref) {
                    return None;
                }
                Place {
                    local: place.local,
                    proj: prefix.to_vec(),
                }
            };
        let addr = self.place_addr(body, &base)?;
        let at = self.offset(addr, shiba_mono::pointer_size(self.ctxt));
        self.builder.build_load(self.usize_ty(), at, "len").ok()
    }

    /// The variant of the `ty` at `addr`.
    fn discriminant_at(&mut self, addr: PointerValue<'ctx>, ty: Ty) -> Option<Val<'ctx>> {
        let byte = self.cx.i8_type();
        Some(match self.layout(ty).variants {
            Variants::Single => Val::One(byte.const_zero().into()),
            Variants::Tagged {
                tag_ty, tag_offset, ..
            } => {
                let Abi::Scalar(kind) = self.layout(tag_ty).abi else {
                    self.fail("a tag that is not a scalar");
                    return None;
                };
                let word = abi::scalar_type(self.cx, self.ctxt, kind)?;
                let at = self.offset(addr, tag_offset);
                Val::One(self.builder.build_load(word, at, "tag").ok()?)
            }
            Variants::NullNiche { some_variant } => {
                let word = self
                    .builder
                    .build_load(self.ptr_ty(), addr, "word")
                    .ok()?
                    .into_pointer_value();
                let null = self.builder.build_is_null(word, "null").ok()?;
                let none = byte.const_int(u64::from(some_variant == 0), false);
                let some = byte.const_int(u64::from(some_variant), false);
                Val::One(self.builder.build_select(null, none, some, "tag").ok()?)
            }
        })
    }

    fn operand(&mut self, body: &Body, operand: &Operand) -> Option<Val<'ctx>> {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => {
                let ty = place.ty(body, self.ctxt);
                let addr = self.place_addr(body, place)?;
                self.load(ty, addr)
            }
            Operand::Const(value) => self.constant(value),
        }
    }

    fn constant(&mut self, value: &Const) -> Option<Val<'ctx>> {
        let layout = self.layout(value.ty);
        Some(match &value.kind {
            ConstKind::Int(bits) => {
                let Abi::Scalar(kind) = layout.abi else {
                    self.fail("an integer constant with no scalar layout");
                    return None;
                };
                let Some(ty) = abi::scalar_type(self.cx, self.ctxt, kind) else {
                    self.fail("an integer constant with no LLVM type");
                    return None;
                };
                match ty {
                    BasicTypeEnum::IntType(int) => Val::One(self.int_const(int, *bits).into()),
                    // `const P: *const u8 = 0 as *const u8`.
                    BasicTypeEnum::PointerType(ptr) => {
                        let address = self.int_const(self.usize_ty(), *bits);
                        Val::One(address.const_to_pointer(ptr).into())
                    }
                    _ => {
                        self.fail("an integer constant of a non-integer type");
                        return None;
                    }
                }
            }
            ConstKind::Float(bits) => {
                let Abi::Scalar(kind) = layout.abi else {
                    self.fail("a float constant with no scalar layout");
                    return None;
                };
                match kind {
                    ScalarTy::Float(FloatTy::F32) => {
                        // The bits are an `f64`'s, whatever the type.
                        let word = f64::from_bits(*bits) as f32;
                        Val::One(self.cx.f32_type().const_float(f64::from(word)).into())
                    }
                    ScalarTy::Float(FloatTy::F64) => {
                        Val::One(self.cx.f64_type().const_float(f64::from_bits(*bits)).into())
                    }
                    _ => {
                        self.fail("a float constant of a non-float type");
                        return None;
                    }
                }
            }
            ConstKind::Bool(bit) => {
                Val::One(self.cx.i8_type().const_int(u64::from(*bit), false).into())
            }
            ConstKind::Char(ch) => Val::One(
                self.cx
                    .i32_type()
                    .const_int(u64::from(*ch as u32), false)
                    .into(),
            ),
            ConstKind::Unit | ConstKind::ZeroSized => Val::Zero,
            ConstKind::Param(_) => {
                self.fail("a const parameter reached codegen");
                return None;
            }
            ConstKind::AssocConst(..) => {
                self.fail("an unresolved trait const reached codegen");
                return None;
            }
            ConstKind::Str(text) => {
                // A `&str` is (pointer, length).
                let bytes = text.as_str().as_bytes();
                let global: BasicValueEnum<'ctx> = self.str_global(bytes).into();
                let len: BasicValueEnum<'ctx> = self.ptr_int(bytes.len() as u64).into();
                Val::Two(global, len)
            }
            ConstKind::Bytes(bytes) => {
                // A `&[u8]` is (pointer, length) too.
                let global: BasicValueEnum<'ctx> = self.str_global(bytes).into();
                let len: BasicValueEnum<'ctx> = self.ptr_int(bytes.len() as u64).into();
                Val::Two(global, len)
            }
            ConstKind::FnItem(def, substs) => {
                // An intrinsic has no address: a call to it is lowered in place.
                if self.is_intrinsic(*def) {
                    return Some(Val::One(self.ptr_ty().const_null().into()));
                }
                let symbol = shiba_mono::symbol(self.ctxt, self.package, *def, substs);
                // A closure body has no declared signature: the constant's type
                // is the `fn` pointer it was coerced to.
                let sig = if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::Closure {
                    match self.ctxt.tcx().kind(value.ty) {
                        TyKind::FnPtr(inputs, output) => {
                            abi::signature(self.cx, self.ctxt, &inputs, output)
                        }
                        _ => None,
                    }
                } else {
                    abi::signature_of_def(self.cx, self.ctxt, *def, substs)
                };
                let Some(sig) = sig else {
                    self.fail(format!("`{symbol}` has no signature"));
                    return None;
                };
                let function = self.declare(&symbol, sig);
                // A pointer to a `#[track_caller]` fn has the plain signature.
                let function = if abi::tracked(self.ctxt, *def) {
                    abi::untracked_shim(self.cx, self.module, &symbol, sig)?
                } else {
                    function
                };
                Val::One(function.as_global_value().as_pointer_value().into())
            }
            ConstKind::VtableMethod(..) => {
                self.fail("a vtable method can only be called");
                return None;
            }
            ConstKind::Static(def) => Val::One(self.static_addr(*def)?.into()),
            ConstKind::ConstData(def, _) => Val::One(self.const_data_addr(*def)?.into()),
            // A temporary promoted to `'static`.
            ConstKind::Promoted(index) => {
                let Some(promoted) = self.body.promoted.get(*index as usize) else {
                    self.fail("a promoted temporary is missing");
                    return None;
                };
                Val::One(self.promoted_global(promoted)?.into())
            }
        })
    }

    /// The private constant global holding a promoted temporary, named
    /// by its content so every use of it shares one object.
    fn promoted_global(&mut self, promoted: &shiba_sir::Promoted) -> Option<PointerValue<'ctx>> {
        let data = shiba_mono::const_bytes(self.ctxt, promoted.ty, Some(&promoted.value));
        let hash = shiba_mono::const_data_hash(self.ctxt, promoted.ty, &data);
        let name = format!("promoted.{hash:016x}");
        if let Some(global) = self.module.get_global(&name) {
            return Some(global.as_pointer_value());
        }
        let align = data.align;
        let init = self.const_init(data)?;
        let global = self.module.add_global(init.get_type(), None, &name);
        global.set_initializer(&init);
        global.set_alignment(u32::try_from(align.max(1)).unwrap_or(1));
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.set_unnamed_addr(true);
        Some(global.as_pointer_value())
    }

    /// An integer of type `int` holding `bits`.
    fn int_const(&self, int: inkwell::types::IntType<'ctx>, bits: u128) -> IntValue<'ctx> {
        if int.get_bit_width() <= 64 {
            int.const_int(bits as u64, false)
        } else {
            int.const_int_arbitrary_precision(&[bits as u64, (bits >> 64) as u64])
        }
    }

    /// A private constant global holding `bytes`, one per module for each
    /// content: it is named by the bytes' hash, and the bytes are compared
    /// on a hit.
    fn str_global(&mut self, bytes: &[u8]) -> PointerValue<'ctx> {
        let mut hasher = rustc_hash::FxHasher::default();
        bytes.hash(&mut hasher);
        let hash = hasher.finish();
        let mut index = 0;
        let name = loop {
            let name = format!("str.{hash:016x}.{index}");
            let Some(global) = self.module.get_global(&name) else {
                break name;
            };
            // Only a `ConstantDataSequential` has bytes to read: LLVM makes
            // an empty or all-zero string a `ConstantAggregateZero`, which
            // `LLVMGetAsString` misreads as a pointer and a length (an access
            // violation on Windows). That one holds `len` zero bytes.
            let same = global
                .get_initializer()
                .filter(|data| data.is_array_value())
                .is_some_and(|data| {
                    let array = data.into_array_value();
                    // SAFETY: type tests of a live constant.
                    let (bytes_kind, zero) = unsafe {
                        use inkwell::llvm_sys::core as llvm;
                        use inkwell::values::AsValueRef;
                        (
                            !llvm::LLVMIsAConstantDataSequential(array.as_value_ref()).is_null(),
                            !llvm::LLVMIsAConstantAggregateZero(array.as_value_ref()).is_null(),
                        )
                    };
                    if bytes_kind {
                        array.as_const_string() == Some(bytes)
                    } else {
                        zero && u64::from(array.get_type().len()) == bytes.len() as u64
                            && bytes.iter().all(|byte| *byte == 0)
                    }
                });
            if same {
                return global.as_pointer_value();
            }
            index += 1;
        };
        let data = self.cx.const_string(bytes, false);
        let value = self.module.add_global(data.get_type(), None, &name);
        value.set_initializer(&data);
        value.set_constant(true);
        value.set_linkage(Linkage::Private);
        value.set_unnamed_addr(true);
        value.as_pointer_value()
    }

    /// The global holding the static `def`, defining it the first time.
    pub(crate) fn static_addr(&mut self, def: shiba_hir::DefId) -> Option<PointerValue<'ctx>> {
        let symbol =
            shiba_mono::symbol(self.ctxt, self.package, def, &shiba_types::Substs::empty());
        if let Some(global) = self.module.get_global(&symbol) {
            return Some(global.as_pointer_value());
        }
        // A foreign static is only declared.
        if self.ctxt.pkg().def(def).kind == shiba_hir::DefKind::ExternStatic {
            let global = self.module.add_global(self.cx.i8_type(), None, &symbol);
            global.set_linkage(Linkage::External);
            return Some(global.as_pointer_value());
        }
        let global = self.const_global(def, &symbol)?;
        global.set_constant(!shiba_mono::static_writable(self.ctxt, def));
        Some(global.as_pointer_value())
    }

    /// The private constant global holding the `const` array `def`, one per
    /// module.
    fn const_data_addr(&mut self, def: shiba_hir::DefId) -> Option<PointerValue<'ctx>> {
        let symbol =
            shiba_mono::symbol(self.ctxt, self.package, def, &shiba_types::Substs::empty());
        let symbol = format!("{symbol}.const");
        if let Some(global) = self.module.get_global(&symbol) {
            return Some(global.as_pointer_value());
        }
        let global = self.const_global(def, &symbol)?;
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.set_unnamed_addr(true);
        Some(global.as_pointer_value())
    }

    /// A global named `symbol` initialized from `def`'s constant value.
    fn const_global(
        &mut self,
        def: shiba_hir::DefId,
        symbol: &str,
    ) -> Option<inkwell::values::GlobalValue<'ctx>> {
        let ty = self.ctxt.type_of(def)?;
        let value = shiba_typeck::eval_const(self.ctxt, def).ok();
        let data = shiba_mono::const_bytes(self.ctxt, ty, value.as_ref());
        let align = data.align;
        let data = self.const_init(data)?;
        let global = self.module.add_global(data.get_type(), None, symbol);
        global.set_initializer(&data);
        global.set_alignment(u32::try_from(align.max(1)).unwrap_or(1));
        Some(global)
    }

    /// The initializer of `data`: its bytes interleaved with the addresses
    /// its pointers hold.
    fn const_init(&mut self, data: shiba_mono::ConstData) -> Option<BasicValueEnum<'ctx>> {
        if data.relocs.is_empty() {
            return Some(self.cx.const_string(&data.bytes, false).into());
        }
        let pointer = shiba_mono::pointer_size(self.ctxt) as usize;
        let mut parts: Vec<BasicValueEnum<'ctx>> = Vec::new();
        let mut at = 0;
        for (offset, reloc) in data.relocs {
            if offset > at {
                parts.push(self.cx.const_string(&data.bytes[at..offset], false).into());
            }
            let address = match reloc {
                shiba_mono::Reloc::Bytes(text) => self.str_global(&text),
                shiba_mono::Reloc::Data(inner) => {
                    let align = inner.align;
                    let init = self.const_init(*inner)?;
                    let global = self.module.add_global(init.get_type(), None, "cdata");
                    global.set_initializer(&init);
                    global.set_alignment(u32::try_from(align.max(1)).unwrap_or(1));
                    global.set_constant(true);
                    global.set_linkage(Linkage::Private);
                    global.set_unnamed_addr(true);
                    global.as_pointer_value()
                }
                shiba_mono::Reloc::Vtable(ty, reference) => {
                    let symbol =
                        shiba_mono::Instance::Vtable(ty, reference).symbol(self.ctxt, self.package);
                    let Some(global) = self.vtable_named(&symbol) else {
                        self.fail(format!("the vtable `{symbol}` was never emitted"));
                        return None;
                    };
                    global.as_pointer_value()
                }
                shiba_mono::Reloc::Fn(def) => {
                    let substs = shiba_types::Substs::empty();
                    let symbol = shiba_mono::symbol(self.ctxt, self.package, def, &substs);
                    // A closure in a constant is its body as a `fn`.
                    let sig = if self.ctxt.pkg().def(def).kind == shiba_hir::DefKind::Closure {
                        shiba_typeck::closure_info_checked(self.ctxt, def).and_then(
                            |(_, inputs, output)| {
                                abi::signature(self.cx, self.ctxt, &inputs, output)
                            },
                        )
                    } else {
                        abi::signature_of_def(self.cx, self.ctxt, def, &substs)
                    };
                    // A sparse build's declaration, its owner unchecked.
                    let sig = sig.or_else(|| Some(self.module.get_function(&symbol)?.get_type()));
                    let Some(sig) = sig else {
                        self.fail(format!("`{symbol}` has no signature"));
                        return None;
                    };
                    self.declare(&symbol, sig)
                        .as_global_value()
                        .as_pointer_value()
                }
            };
            parts.push(address.into());
            at = offset + pointer;
        }
        if at < data.bytes.len() {
            parts.push(self.cx.const_string(&data.bytes[at..], false).into());
        }
        Some(self.cx.const_struct(&parts, true).into())
    }

    fn aggregate(
        &mut self,
        body: &Body,
        kind: &AggKind,
        operands: &[Operand],
        ty: Ty,
    ) -> Option<Val<'ctx>> {
        let slot = self.temp(ty)?;
        let layout = self.layout(ty);
        let variant = match kind {
            AggKind::Adt(_, variant, _) => *variant,
            _ => 0,
        };
        let adt = match kind {
            AggKind::Adt(def, ..) => self.ctxt.adt_def(*def),
            _ => None,
        };
        match &layout.variants {
            Variants::Tagged {
                tag_ty, tag_offset, ..
            } => {
                let Abi::Scalar(tag) = self.layout(*tag_ty).abi else {
                    self.fail("a tag that is not a scalar");
                    return None;
                };
                let BasicTypeEnum::IntType(int) = abi::scalar_type(self.cx, self.ctxt, tag)? else {
                    self.fail("a tag that is not an integer");
                    return None;
                };
                let at = self.offset(slot, *tag_offset);
                let tag = adt.map_or(0, |adt| self.ctxt.tag(adt, variant as usize));
                let tag = self.int_const(int, tag);
                self.builder.build_store(at, tag).ok()?;
            }
            Variants::NullNiche { some_variant } => {
                if operands.is_empty() && *some_variant != variant {
                    self.builder
                        .build_store(slot, self.ptr_ty().const_null())
                        .ok()?;
                }
            }
            Variants::Single => {}
        }
        for (index, operand) in operands.iter().enumerate() {
            let offset = match kind {
                AggKind::Array => layout
                    .size
                    .checked_div(operands.len() as u64)
                    .map(|size| size * index as u64),
                // A transparent wrapper of a scalar lists no fields.
                _ => layout
                    .field(variant, index)
                    .or((index == 0 && layout.fields.is_empty()).then_some(0)),
            };
            let Some(offset) = offset else {
                self.fail("an aggregate has more fields than its layout");
                return None;
            };
            let field = self.operand_ty(operand);
            let value = self.operand(body, operand)?;
            let at = self.offset(slot, offset);
            self.store(field, value, at)?;
        }
        // A `ScalarPair` tuple comes back as two registers, not an address.
        self.load(ty, slot)
    }

    /// An array reference to a slice, or a concrete reference to a `dyn` one.
    fn unsize(&mut self, from: Ty, to: Ty, value: Val<'ctx>) -> Option<Val<'ctx>> {
        let tcx = self.ctxt.tcx();
        let inner = |ty: Ty| match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => Some(inner),
            TyKind::Adt(_, substs) if shiba_mono::is_unsize_ptr(tcx, ty) => substs.ty(0),
            _ => None,
        };
        let (Some(source), Some(target)) = (inner(from), inner(to)) else {
            self.fail("an unsizing cast needs a pointer");
            return None;
        };
        // A `dyn` to its supertrait's `dyn`: the data word stays, the
        // vtable word is the slot that holds the supertrait's vtable.
        if let (TyKind::Dyn(have, ..), TyKind::Dyn(want, ..)) = (tcx.kind(source), tcx.kind(target))
        {
            let (data, table) = match value {
                Val::Mem(addr) => {
                    let data = self.builder.build_load(self.ptr_ty(), addr, "data").ok()?;
                    let next =
                        self.byte_gep(addr, self.ptr_int(shiba_mono::pointer_size(self.ctxt)))?;
                    let table = self.builder.build_load(self.ptr_ty(), next, "table").ok()?;
                    (data, table)
                }
                Val::Two(data, table) => (data, table),
                other => return Some(other),
            };
            let Some(slot) = shiba_mono::dyn_cast_slot(self.ctxt, &have, &want) else {
                self.fail("a `dyn` upcast to a trait that is no supertrait");
                return None;
            };
            let table = match slot {
                Some(slot) => {
                    let table = self.fit(table, self.ptr_ty().into())?.into_pointer_value();
                    let word = shiba_mono::pointer_size(self.ctxt);
                    let at = self.byte_gep(table, self.ptr_int(u64::from(slot) * word))?;
                    self.builder.build_load(self.ptr_ty(), at, "super").ok()?
                }
                None => table,
            };
            return Some(Val::Two(data, table));
        }
        // A `Box` is a struct around its pointer, passed in memory.
        let pointer = match value {
            Val::Mem(addr) => self.builder.build_load(self.ptr_ty(), addr, "box").ok()?,
            Val::One(one) => one,
            _ => {
                self.fail("an unsizing cast of something that is not a pointer");
                return None;
            }
        };
        match (tcx.kind(source), tcx.kind(target)) {
            // `&[T; N]` -> `&[T]`: the length is known.
            (TyKind::Array(_, len), TyKind::Slice(_)) => {
                Some(Val::Two(pointer, self.ptr_int(tcx.len_of(len)).into()))
            }
            // `&T` -> `&dyn Trait`: the second word is the vtable, a
            // read-only array the module declared for this (type, trait).
            (_, TyKind::Dyn(bounds, ..)) => {
                let reference = bounds.first()?;
                let symbol = shiba_mono::Instance::Vtable(source, reference.clone())
                    .symbol(self.ctxt, self.package);
                let Some(global) = self.vtable_named(&symbol) else {
                    self.fail(format!("the vtable `{symbol}` was never emitted"));
                    return None;
                };
                Some(Val::Two(pointer, global.as_pointer_value().into()))
            }
            _ => {
                self.fail("an unsizing cast the backend does not recognise");
                None
            }
        }
    }

    fn binop(
        &mut self,
        op: BinOp,
        operand: Ty,
        dest: Ty,
        a: Val<'ctx>,
        b: Val<'ctx>,
    ) -> Option<Val<'ctx>> {
        let (Val::One(a), Val::One(b)) = (a, b) else {
            self.fail("a binary operation on an aggregate");
            return None;
        };
        if op == BinOp::Offset {
            let element = match self.ctxt.tcx().kind(dest) {
                TyKind::Ptr(_, inner) | TyKind::Ref(_, _, inner) => self.layout(inner).size,
                _ => 0,
            };
            let (BasicValueEnum::PointerValue(base), BasicValueEnum::IntValue(count)) = (a, b)
            else {
                self.fail("an offset of something that is not a pointer");
                return None;
            };
            let scaled = self
                .builder
                .build_int_mul(count, self.ptr_int(element), "scaled")
                .ok()?;
            return Some(Val::One(self.byte_gep(base, scaled)?.into()));
        }
        let signed = matches!(self.ctxt.tcx().kind(operand), TyKind::Int(_));
        let (a, b) = match (a, b) {
            // Pointers compare as addresses.
            (BasicValueEnum::PointerValue(_), _) | (_, BasicValueEnum::PointerValue(_)) => {
                let word = self.usize_ty().into();
                (self.fit(a, word)?, self.fit(b, word)?)
            }
            other => other,
        };
        Some(match (a, b) {
            (BasicValueEnum::IntValue(a), BasicValueEnum::IntValue(b)) => {
                let result = match op {
                    BinOp::Add => self.builder.build_int_add(a, b, "add"),
                    BinOp::Sub => self.builder.build_int_sub(a, b, "sub"),
                    BinOp::Mul => self.builder.build_int_mul(a, b, "mul"),
                    BinOp::Div if signed => self.builder.build_int_signed_div(a, b, "div"),
                    BinOp::Div => self.builder.build_int_unsigned_div(a, b, "div"),
                    BinOp::Rem if signed => self.builder.build_int_signed_rem(a, b, "rem"),
                    BinOp::Rem => self.builder.build_int_unsigned_rem(a, b, "rem"),
                    BinOp::BitAnd => self.builder.build_and(a, b, "and"),
                    BinOp::BitOr => self.builder.build_or(a, b, "or"),
                    BinOp::BitXor => self.builder.build_xor(a, b, "xor"),
                    BinOp::Shl => {
                        let by = self.mask_shift(a, b)?;
                        self.builder.build_left_shift(a, by, "shl")
                    }
                    BinOp::Shr => {
                        let by = self.mask_shift(a, b)?;
                        self.builder.build_right_shift(a, by, signed, "shr")
                    }
                    other => {
                        let predicate = int_cc(other, signed);
                        let flag = self
                            .builder
                            .build_int_compare(predicate, a, b, "cmp")
                            .ok()?;
                        return Some(Val::One(self.fit(flag.into(), self.cx.i8_type().into())?));
                    }
                };
                Val::One(result.ok()?.into())
            }
            (BasicValueEnum::FloatValue(a), BasicValueEnum::FloatValue(b)) => {
                let result = match op {
                    BinOp::Add => self.builder.build_float_add(a, b, "add"),
                    BinOp::Sub => self.builder.build_float_sub(a, b, "sub"),
                    BinOp::Mul => self.builder.build_float_mul(a, b, "mul"),
                    BinOp::Div => self.builder.build_float_div(a, b, "div"),
                    BinOp::Rem => self.builder.build_float_rem(a, b, "rem"),
                    other => {
                        let predicate = float_cc(other);
                        let flag = self
                            .builder
                            .build_float_compare(predicate, a, b, "cmp")
                            .ok()?;
                        return Some(Val::One(self.fit(flag.into(), self.cx.i8_type().into())?));
                    }
                };
                Val::One(result.ok()?.into())
            }
            _ => {
                self.fail("a binary operation on two different kinds");
                return None;
            }
        })
    }

    /// A shift count masked to the operand's width. Cranelift masks a shift
    /// by the width and LLVM calls an out-of-range count poison.
    fn mask_shift(
        &mut self,
        value: IntValue<'ctx>,
        count: IntValue<'ctx>,
    ) -> Option<IntValue<'ctx>> {
        let count = self
            .fit(count.into(), value.get_type().into())?
            .into_int_value();
        let width = value.get_type().get_bit_width();
        let amount = value.get_type().const_int(u64::from(width - 1), false);
        self.builder.build_and(count, amount, "by").ok()
    }

    /// A `+`, `-` or `*` that yields `(value, overflow)`.
    fn checked(&mut self, op: BinOp, ty: Ty, a: Val<'ctx>, b: Val<'ctx>) -> Option<Val<'ctx>> {
        let (Val::One(a), Val::One(b)) = (a, b) else {
            self.fail("a checked operation on an aggregate");
            return None;
        };
        let (BasicValueEnum::IntValue(a), BasicValueEnum::IntValue(b)) = (a, b) else {
            self.fail("a checked operation on something that is not an integer");
            return None;
        };
        let signed = matches!(self.ctxt.tcx().kind(ty), TyKind::Int(_));
        // `overflow-checks = false`: the wrapping op, with a flag that is
        // always `false`, so the `Assert` after it folds away.
        if !self.overflow_checks {
            let value = self.wrapping(op, a, b)?;
            let flag = self.cx.i8_type().const_zero();
            return Some(Val::Two(value, flag.into()));
        }
        let (value, flag) = self.with_overflow(op, signed, a, b)?;
        Some(Val::Two(value, flag))
    }

    /// `a op b`, wrapping on overflow.
    fn wrapping(
        &mut self,
        op: BinOp,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Option<BasicValueEnum<'ctx>> {
        let builder = self.builder;
        Some(match op {
            BinOp::Add => builder.build_int_add(a, b, "wrapped").ok()?.into(),
            BinOp::Sub => builder.build_int_sub(a, b, "wrapped").ok()?.into(),
            BinOp::Mul => builder.build_int_mul(a, b, "wrapped").ok()?.into(),
            _ => {
                self.fail("only `+`, `-` and `*` are checked");
                return None;
            }
        })
    }

    /// `a op b` and whether it overflowed, as a byte.
    fn with_overflow(
        &mut self,
        op: BinOp,
        signed: bool,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Option<(BasicValueEnum<'ctx>, BasicValueEnum<'ctx>)> {
        let intrinsic = match (op, signed) {
            (BinOp::Add, true) => "sadd",
            (BinOp::Add, false) => "uadd",
            (BinOp::Sub, true) => "ssub",
            (BinOp::Sub, false) => "usub",
            (BinOp::Mul, true) => "smul",
            (BinOp::Mul, false) => "umul",
            _ => {
                self.fail("only `+`, `-` and `*` are checked");
                return None;
            }
        };
        // `llvm.<op>.with.overflow.iN` returns `{ iN, i1 }`.
        let width = a.get_type().get_bit_width();
        let symbol = format!("llvm.{intrinsic}.with.overflow.i{width}");
        let pair = self
            .cx
            .struct_type(&[a.get_type().into(), self.cx.bool_type().into()], false);
        let function = match self.module.get_function(&symbol) {
            Some(function) => function,
            None => self.module.add_function(
                &symbol,
                pair.fn_type(&[a.get_type().into(), a.get_type().into()], false),
                Some(Linkage::External),
            ),
        };
        let site = self
            .builder
            .build_call(function, &[a.into(), b.into()], "checked")
            .ok()?;
        let Some(BasicValueEnum::StructValue(result)) = site.try_as_basic_value().basic() else {
            self.fail("an overflow intrinsic that did not return a pair");
            return None;
        };
        let value = self.builder.build_extract_value(result, 0, "value").ok()?;
        let flag = self
            .builder
            .build_extract_value(result, 1, "overflow")
            .ok()?;
        Some((value, self.fit(flag, self.cx.i8_type().into())?))
    }

    fn unop(&mut self, op: UnOp, ty: Ty, value: Val<'ctx>) -> Option<Val<'ctx>> {
        let Val::One(value) = value else {
            self.fail("a unary operation on an aggregate");
            return None;
        };
        Some(match (op, value) {
            (UnOp::Neg, BasicValueEnum::IntValue(word)) => {
                Val::One(self.builder.build_int_neg(word, "neg").ok()?.into())
            }
            (UnOp::Neg, BasicValueEnum::FloatValue(word)) => {
                Val::One(self.builder.build_float_neg(word, "neg").ok()?.into())
            }
            // A `bool` is a byte holding 0 or 1, so `!` flips only the low bit.
            (UnOp::Not, BasicValueEnum::IntValue(word))
                if matches!(self.ctxt.tcx().kind(ty), TyKind::Bool) =>
            {
                let one = word.get_type().const_int(1, false);
                Val::One(self.builder.build_xor(word, one, "not").ok()?.into())
            }
            (UnOp::Not, BasicValueEnum::IntValue(word)) => {
                Val::One(self.builder.build_not(word, "not").ok()?.into())
            }
            _ => {
                let _ = ty;
                self.fail("a unary operation on the wrong kind");
                return None;
            }
        })
    }

    fn cast(&mut self, kind: CastKind, from: Ty, to: Ty, value: Val<'ctx>) -> Option<Val<'ctx>> {
        if kind == CastKind::Unsize {
            return self.unsize(from, to, value);
        }
        // A fat pointer cast to a thin one keeps its data word.
        let value = match value {
            Val::Two(data, _)
                if matches!(kind, CastKind::PtrToPtr | CastKind::PtrToInt)
                    && matches!(self.layout(to).abi, Abi::Scalar(_)) =>
            {
                Val::One(data)
            }
            value => value,
        };
        let Val::One(value) = value else {
            return Some(value);
        };
        let target = abi::storage_type(self.cx, self.ctxt, to)?;
        Some(match kind {
            // A reference to a raw pointer is the same word.
            CastKind::IntToInt if target.is_pointer_type() => Val::One(self.fit(value, target)?),
            CastKind::IntToInt => {
                let value = match value {
                    BasicValueEnum::PointerValue(_) => self.fit(value, self.usize_ty().into())?,
                    other => other,
                };
                let (BasicValueEnum::IntValue(word), BasicTypeEnum::IntType(int)) = (value, target)
                else {
                    self.fail(format!(
                        "an integer cast between non-integers: {} to {}",
                        from.display(self.ctxt.tcx()),
                        to.display(self.ctxt.tcx())
                    ));
                    return None;
                };
                let signed = matches!(self.ctxt.tcx().kind(from), TyKind::Int(_));
                let result = self
                    .builder
                    .build_int_cast_sign_flag(word, int, signed, "cast");
                Val::One(result.ok()?.into())
            }
            CastKind::IntToFloat => {
                let (BasicValueEnum::IntValue(word), BasicTypeEnum::FloatType(float)) =
                    (value, target)
                else {
                    self.fail("an int-to-float cast between the wrong kinds");
                    return None;
                };
                let signed = matches!(self.ctxt.tcx().kind(from), TyKind::Int(_));
                let result = if signed {
                    self.builder.build_signed_int_to_float(word, float, "itof")
                } else {
                    self.builder
                        .build_unsigned_int_to_float(word, float, "itof")
                };
                Val::One(result.ok()?.into())
            }
            // Saturating, as in Rust: NaN is 0, out of range clamps.
            CastKind::FloatToInt => {
                let (BasicValueEnum::FloatValue(word), BasicTypeEnum::IntType(int)) =
                    (value, target)
                else {
                    self.fail("a float-to-int cast between the wrong kinds");
                    return None;
                };
                let signed = matches!(self.ctxt.tcx().kind(to), TyKind::Int(_));
                let float = if word.get_type() == self.cx.f32_type() {
                    "f32"
                } else {
                    "f64"
                };
                let symbol = format!(
                    "llvm.{}.sat.i{}.{float}",
                    if signed { "fptosi" } else { "fptoui" },
                    int.get_bit_width()
                );
                let function = match self.module.get_function(&symbol) {
                    Some(function) => function,
                    None => self.module.add_function(
                        &symbol,
                        int.fn_type(&[word.get_type().into()], false),
                        Some(Linkage::External),
                    ),
                };
                let site = self
                    .builder
                    .build_call(function, &[word.into()], "ftoi")
                    .ok()?;
                Val::One(site.try_as_basic_value().basic()?)
            }
            CastKind::FloatToFloat => {
                let (BasicValueEnum::FloatValue(word), BasicTypeEnum::FloatType(float)) =
                    (value, target)
                else {
                    self.fail("a float cast between the wrong kinds");
                    return None;
                };
                if word.get_type() == float {
                    return Some(Val::One(word.into()));
                }
                let result = if self.layout(to).size < self.layout(from).size {
                    self.builder.build_float_trunc(word, float, "fptrunc")
                } else {
                    self.builder.build_float_ext(word, float, "fpext")
                };
                Val::One(result.ok()?.into())
            }
            CastKind::PtrToPtr | CastKind::FnToPtr => {
                // LLVM 15+ has one pointer type, so this is a no-op.
                Val::One(value)
            }
            CastKind::PtrToInt | CastKind::IntToPtr => Val::One(self.fit(value, target)?),
            CastKind::Unsize => unreachable!("handled above"),
        })
    }

    /// Translate `term`.
    pub(crate) fn terminator(
        &mut self,
        body: &Body,
        term: &Terminator,
        blocks: &[inkwell::basic_block::BasicBlock<'ctx>],
    ) -> Option<()> {
        match term {
            Terminator::Goto(next) => {
                self.builder
                    .build_unconditional_branch(blocks[next.index()])
                    .ok()?;
            }
            Terminator::SwitchInt(operand, arms, otherwise) => {
                let Some(Val::One(value)) = self.operand(body, operand) else {
                    self.fail("a switch on something that is not one register");
                    return None;
                };
                let BasicValueEnum::IntValue(value) = value else {
                    self.fail("a switch on something that is not an integer");
                    return None;
                };
                let cases: Vec<(IntValue<'ctx>, _)> = arms
                    .iter()
                    .map(|(test, block)| {
                        (
                            self.int_const(value.get_type(), *test),
                            blocks[block.index()],
                        )
                    })
                    .collect();
                self.builder
                    .build_switch(value, blocks[otherwise.index()], &cases)
                    .ok()?;
            }
            Terminator::Return => {
                for index in 0..self.heap.len() {
                    let sig = self.cx.void_type().fn_type(&[self.ptr_ty().into()], false);
                    let free = self.declare(FREE, sig);
                    let addr: BasicValueEnum<'ctx> = self.heap[index].into();
                    self.builder.build_call(free, &[addr.into()], "").ok()?;
                }
                let ret = body.local(Local::RETURN).ty;
                let value = self.local_val(body, Local::RETURN)?;
                let layout = self.layout(ret);
                match (layout.abi, value) {
                    (Abi::Zst | Abi::Uninhabited, _) => {
                        self.builder.build_return(None).ok()?;
                    }
                    (Abi::Aggregate, Val::Mem(_)) => {
                        // The caller's pointer is the first parameter, and
                        // the aggregate is already in the return slot.
                        self.builder.build_return(None).ok()?;
                    }
                    (_, Val::One(one)) => {
                        let want = self.current_function()?.get_type().get_return_type()?;
                        let one = self.fit(one, want)?;
                        self.builder.build_return(Some(&one)).ok()?;
                    }
                    (_, Val::Two(low, high)) => {
                        let want = self.current_function()?.get_type().get_return_type()?;
                        let BasicTypeEnum::StructType(pair) = want else {
                            self.fail("a pair returned as something other than a struct");
                            return None;
                        };
                        let low = self.fit(low, pair.get_field_type_at_index(0)?)?;
                        let high = self.fit(high, pair.get_field_type_at_index(1)?)?;
                        let value = pair.const_zero();
                        let value = self.builder.build_insert_value(value, low, 0, "low").ok()?;
                        let value = self
                            .builder
                            .build_insert_value(value, high, 1, "high")
                            .ok()?;
                        let value = value.into_struct_value();
                        self.builder.build_return(Some(&value)).ok()?;
                    }
                    _ => {
                        self.fail("a return of the wrong shape");
                        return None;
                    }
                }
            }
            Terminator::Unreachable => {
                self.builder.build_unreachable().ok()?;
            }
            Terminator::Call {
                func,
                args,
                dest,
                next,
            } => {
                self.call(body, func, args, dest)?;
                if matches!(
                    self.ctxt.tcx().kind(dest.ty(body, self.ctxt)),
                    TyKind::Never
                ) {
                    self.builder.build_unreachable().ok()?;
                } else {
                    self.builder
                        .build_unconditional_branch(blocks[next.index()])
                        .ok()?;
                }
            }
            Terminator::Assert {
                cond,
                expected,
                code,
                index,
                next,
            } => {
                let Some(Val::One(value)) = self.operand(body, cond) else {
                    self.fail("an assertion on something that is not one register");
                    return None;
                };
                let BasicValueEnum::IntValue(value) = value else {
                    self.fail("an assertion on something that is not an integer");
                    return None;
                };
                let one = value.get_type().const_int(1, false);
                let holds = self
                    .builder
                    .build_int_compare(inkwell::IntPredicate::EQ, value, one, "holds")
                    .ok()?;
                let fail = self
                    .cx
                    .append_basic_block(self.current_function()?, "assert_fail");
                let pass = blocks[next.index()];
                let (yes, no) = if *expected {
                    (pass, fail)
                } else {
                    (fail, pass)
                };
                self.builder.build_conditional_branch(holds, yes, no).ok()?;
                // An overflow is not the expected path, so say so: LLVM then
                // lays the panic out of line and weights the loop for the
                // case that keeps going. `1:2000` is Rust's own ratio. A
                // division check gets no weight: it sits in integer loops
                // whose trip count LLVM cannot bound, and forcing it out of
                // line made `vm` 5.9% slower.
                if !*expected {
                    self.add_branch_weights(1, 2000)?;
                }
                self.builder.position_at_end(fail);
                let report = match index {
                    Some((at, len)) => match (self.operand(body, at), self.operand(body, len)) {
                        (Some(Val::One(at)), Some(Val::One(len))) => Some((at, len)),
                        _ => None,
                    },
                    None => None,
                };
                self.panic(code, report)?;
            }
            Terminator::Drop { place, next, .. } => {
                let ty = place.ty(body, self.ctxt);
                // A generic body's drop may be of a type with nothing to drop.
                if needs_drop(self.ctxt, ty) {
                    let addr = self.place_addr(body, place)?;
                    let symbol = shiba_mono::Instance::DropGlue(ty).symbol(self.ctxt, self.package);
                    let void = self.cx.void_type();
                    let sig = void.fn_type(&[self.ptr_ty().into()], false);
                    let glue = self.declare(&symbol, sig);
                    let addr: BasicValueEnum<'ctx> = addr.into();
                    self.unwinding_call(Callee::Direct(glue), &[addr.into()], "")?;
                }
                self.builder
                    .build_unconditional_branch(blocks[next.index()])
                    .ok()?;
            }
        }
        Some(())
    }
    /// The function being lowered.
    fn current_function(&mut self) -> Option<FunctionValue<'ctx>> {
        let block = self.builder.get_insert_block()?;
        block.get_parent()
    }

    /// The vtable `symbol` names, emitted now if the module asks for it.
    fn vtable_named(&self, symbol: &str) -> Option<GlobalValue<'ctx>> {
        self.module
            .get_global(symbol)
            .or_else(|| self.vtable.and_then(|emit| emit(symbol)))
    }

    /// The function a symbol names, declaring it the first time it is seen.
    fn declare(&mut self, symbol: &str, sig: FunctionType<'ctx>) -> FunctionValue<'ctx> {
        if let Some(function) = self.module.get_function(symbol) {
            return function;
        }
        let function = self
            .module
            .add_function(symbol, sig, Some(Linkage::External));
        // A C runtime function carries the attributes the backend knows of:
        // its own body is not here, so nothing else would set them.
        if symbol.starts_with("shiba_rt_") {
            let cx = self.cx;
            let attrs = crate::attributes::runtime_attrs(symbol);
            crate::emit::add_attributes(cx, function, &attrs);
        }
        if self
            .unwinds
            .is_some_and(|unwinds| unwinds.knows(symbol) && !unwinds.may(symbol))
        {
            crate::emit::add_attributes(self.cx, function, &["nounwind"]);
        }
        function
    }

    /// The constant a callee names, looking through the local that holds it.
    fn callee<'c>(&self, body: &'c Body, func: &'c Operand) -> Option<&'c Const> {
        let place = match func {
            Operand::Const(constant) => return Some(constant),
            Operand::Copy(place) | Operand::Move(place) => place,
        };
        body.blocks
            .iter()
            .flat_map(|block| &block.stmts)
            .find_map(|stmt| match stmt {
                Stmt::Assign(target, Rvalue::Use(Operand::Const(constant))) => {
                    (target == place).then_some(constant)
                }
                _ => None,
            })
    }

    /// Lower a call: evaluate the arguments, call, and write the result.
    fn call(&mut self, body: &Body, func: &Operand, args: &[Operand], dest: &Place) -> Option<()> {
        let ret = dest.ty(body, self.ctxt);
        let ret_layout = self.layout(ret);
        let mut thin = false;
        // A callee named by a `FnItem` is called directly; a `dyn` method goes
        // through its vtable; anything else through the pointer the operand holds.
        let callee = match self.callee(body, func) {
            Some(Const {
                kind: ConstKind::FnItem(def, substs),
                ..
            }) => {
                if self.is_intrinsic(*def) {
                    let name = self.ctxt.pkg().def(*def).name.as_str().to_string();
                    return self.intrinsic(&name, substs, args, dest);
                }
                let symbol = shiba_mono::symbol(self.ctxt, self.package, *def, substs);
                // A closure body has no declared signature: its environment
                // and parameters are the call's arguments.
                let sig = if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::Closure {
                    let types: Vec<Ty> = args.iter().map(|arg| self.operand_ty(arg)).collect();
                    abi::signature(self.cx, self.ctxt, &types, ret)
                } else {
                    abi::signature_of_def(self.cx, self.ctxt, *def, substs)
                };
                let Some(sig) = sig else {
                    self.fail(format!("`{symbol}` has a signature LLVM cannot emit"));
                    return None;
                };
                let function = self.declare(&symbol, sig);
                // A C function does not unwind into its caller.
                if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::ExternFn
                    && !crate::attributes::may_unwind(&symbol)
                {
                    crate::emit::add_attributes(self.cx, function, &["nounwind"]);
                }
                // A C function's narrow integer parameters need the ABI's
                // extension, which only the declaration can say.
                crate::emit::extend_narrow_parameters(self.cx, function, self.ctxt, *def);
                // Two `extern` blocks may declare one symbol differently, as
                // `io` and `fs` do `shiba_rt_write`: each call uses its own.
                if function.get_type() == sig {
                    Callee::Direct(function)
                } else {
                    Callee::Indirect(function.as_global_value().as_pointer_value(), sig)
                }
            }
            Some(Const {
                kind: ConstKind::VtableMethod(_, slot),
                ..
            }) => {
                let Some(receiver) = args.first() else {
                    self.fail("a method call has no receiver");
                    return None;
                };
                let Val::Two(_, table) = self.operand(body, receiver)? else {
                    self.fail("a `dyn` method needs a fat pointer");
                    return None;
                };
                let table = self.fit(table, self.ptr_ty().into())?.into_pointer_value();
                let at = self.offset(
                    table,
                    u64::from(*slot) * shiba_mono::pointer_size(self.ctxt),
                );
                let entry = self
                    .builder
                    .build_load(self.ptr_ty(), at, "method")
                    .ok()?
                    .into_pointer_value();
                let rest: Vec<Ty> = args
                    .iter()
                    .skip(1)
                    .map(|arg| self.operand_ty(arg))
                    .collect();
                let Some(sig) = abi::signature(self.cx, self.ctxt, &rest, ret) else {
                    self.fail("a method has no signature");
                    return None;
                };
                let mut params = sig.get_param_types();
                let at = usize::from(matches!(ret_layout.abi, Abi::Aggregate));
                params.insert(at, self.ptr_ty().into());
                let sig = match sig.get_return_type() {
                    Some(result) => result.fn_type(&params, false),
                    None => self.cx.void_type().fn_type(&params, false),
                };
                thin = true;
                Callee::Indirect(entry, sig)
            }
            _ => {
                let value = self.operand(body, func)?;
                let Val::One(BasicValueEnum::PointerValue(pointer)) = value else {
                    self.fail("an indirect call through something that is not a pointer");
                    return None;
                };
                let types: Vec<Ty> = args.iter().map(|arg| self.operand_ty(arg)).collect();
                let Some(sig) = abi::signature(self.cx, self.ctxt, &types, ret) else {
                    self.fail("an indirect call with a signature LLVM cannot emit");
                    return None;
                };
                Callee::Indirect(pointer, sig)
            }
        };
        // The arguments, in the callee's order. An aggregate return is
        // written through a leading pointer, so the destination goes first —
        // `abi::signature` put it there when the function was declared.
        let dest_addr = self.place_addr(body, dest)?;
        let mut values: Vec<BasicValueEnum<'ctx>> = Vec::new();
        if matches!(ret_layout.abi, Abi::Aggregate) {
            values.push(dest_addr.into());
        }
        for (index, arg) in args.iter().enumerate() {
            let value = self.operand(body, arg)?;
            match value {
                // A `dyn` method takes only the data word of its receiver.
                Val::Two(data, _) if thin && index == 0 => values.push(data),
                Val::Zero => {}
                Val::One(one) => values.push(one),
                Val::Two(low, high) => {
                    values.push(low);
                    values.push(high);
                }
                Val::Mem(addr) => values.push(addr.into()),
            }
        }
        let params = match &callee {
            Callee::Direct(function) => function.get_type().get_param_types(),
            Callee::Indirect(_, sig) => sig.get_param_types(),
        };
        let mut fitted: Vec<BasicMetadataValueEnum<'ctx>> = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            let want = params
                .get(index)
                .and_then(|param| BasicTypeEnum::try_from(*param).ok());
            let value = match want {
                Some(want) => self.fit(value, want)?,
                None => value,
            };
            fitted.push(value.into());
        }
        if let Some(Const {
            kind: ConstKind::FnItem(def, _),
            ..
        }) = self.callee(body, func)
        {
            if abi::tracked(self.ctxt, *def) {
                let loc = self.caller_location()?;
                fitted.push(loc.into());
            }
        }
        let site = self.unwinding_call(callee, &fitted, "call")?;
        match ret_layout.abi {
            Abi::Zst | Abi::Uninhabited => {}
            Abi::Aggregate => {
                // The result is written through the destination pointer the
                // caller passed as the first argument, so nothing to copy.
            }
            Abi::Scalar(_) => {
                let Some(value) = site.try_as_basic_value().basic() else {
                    self.fail("a call that returned nothing");
                    return None;
                };
                self.store(ret, Val::One(value), dest_addr)?;
            }
            Abi::ScalarPair => {
                let Some(value) = site.try_as_basic_value().basic() else {
                    self.fail("a call that returned nothing");
                    return None;
                };
                let BasicValueEnum::StructValue(pair) = value else {
                    self.fail("a pair returned as something other than a struct");
                    return None;
                };
                let low = self.builder.build_extract_value(pair, 0, "low").ok()?;
                let high = self.builder.build_extract_value(pair, 1, "high").ok()?;
                self.store(ret, Val::Two(low, high), dest_addr)?;
            }
            Abi::Unsized => {
                self.fail("a call returning an unsized value");
                return None;
            }
        }
        Some(())
    }

    /// Whether `def` is a `shiba-intrinsic`.
    fn is_intrinsic(&self, def: shiba_hir::DefId) -> bool {
        self.ctxt
            .fn_sig(def)
            .and_then(|sig| sig.abi)
            .is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
    }

    /// Lower the intrinsics that need no code: sizes, bit tricks and the
    /// wrapping integer and float operators.
    fn intrinsic(
        &mut self,
        name: &str,
        substs: &shiba_types::Substs,
        args: &[Operand],
        dest: &Place,
    ) -> Option<()> {
        let body = self.body_of(dest);
        let ty = dest.ty(body, self.ctxt);
        let argument_ty = |index: usize| {
            substs
                .tys()
                .nth(index)
                .unwrap_or_else(|| self.ctxt.tcx().error())
        };
        let value = match name {
            "size_of" => Val::One(self.ptr_int(self.layout(substs.ty(0)?).size).into()),
            "caller_location" => {
                let loc = self.caller_location()?;
                let word = self
                    .builder
                    .build_ptr_to_int(loc, self.usize_ty(), "loc")
                    .ok()?;
                Val::One(word.into())
            }
            "align_of" => Val::One(self.ptr_int(self.layout(substs.ty(0)?).align).into()),
            "needs_drop" => {
                let bit = needs_drop(self.ctxt, substs.ty(0)?);
                Val::One(self.cx.i8_type().const_int(u64::from(bit), false).into())
            }
            "ptr_offset" => {
                let (
                    Some(Val::One(BasicValueEnum::PointerValue(addr))),
                    Some(Val::One(BasicValueEnum::IntValue(offset))),
                ) = (self.argument(body, args, 0), self.argument(body, args, 1))
                else {
                    self.fail("`ptr_offset` needs a pointer and a count");
                    return None;
                };
                // The count is in elements of the type pointed at.
                let pointee = argument_ty(0);
                let size = self.layout(pointee).size;
                let step = self.usize_ty().const_int(size, false);
                let scaled = self.builder.build_int_mul(offset, step, "scaled").ok()?;
                // A GEP, not `inttoptr`: LLVM cannot analyze the latter.
                Val::One(self.byte_gep(addr, scaled)?.into())
            }
            "ptr_read" => {
                let Some(Val::One(BasicValueEnum::PointerValue(addr))) =
                    self.argument(body, args, 0)
                else {
                    self.fail("`ptr_read` needs a pointer");
                    return None;
                };
                self.load(argument_ty(0), addr)?
            }
            "ptr_write" => {
                let Some(Val::One(BasicValueEnum::PointerValue(addr))) =
                    self.argument(body, args, 0)
                else {
                    self.fail("`ptr_write` needs a pointer");
                    return None;
                };
                let Some(value) = self.argument(body, args, 1) else {
                    self.fail("`ptr_write` needs a value");
                    return None;
                };
                self.store(argument_ty(0), value, addr)?;
                Val::Zero
            }
            "slice_len" => {
                let Some(Val::Two(_, len)) = self.argument(body, args, 0) else {
                    self.fail("`slice_len` on something that is not a fat pointer");
                    return None;
                };
                Val::One(len)
            }
            "slice_ptr" | "slice_ptr_mut" => {
                let Some(Val::Two(addr, _)) = self.argument(body, args, 0) else {
                    self.fail("`slice_ptr` on something that is not a fat pointer");
                    return None;
                };
                Val::One(addr)
            }
            // A `&str` and a `&[u8]` are the same two words.
            "str_bytes" | "str_from_utf8_unchecked" => {
                let Some(value) = self.argument(body, args, 0) else {
                    self.fail(format!("`{name}` needs an argument"));
                    return None;
                };
                value
            }
            "slice_from_raw_parts" | "slice_from_raw_parts_mut" => {
                let (Some(Val::One(addr)), Some(Val::One(len))) =
                    (self.argument(body, args, 0), self.argument(body, args, 1))
                else {
                    self.fail("`slice_from_raw_parts` needs a pointer and a length");
                    return None;
                };
                Val::Two(addr, len)
            }
            "slice_range" | "slice_range_mut" | "str_slice" => {
                let (
                    Some(Val::Two(addr, _)),
                    Some(Val::One(BasicValueEnum::IntValue(start))),
                    Some(Val::One(BasicValueEnum::IntValue(end))),
                ) = (
                    self.argument(body, args, 0),
                    self.argument(body, args, 1),
                    self.argument(body, args, 2),
                )
                else {
                    self.fail(format!("`{name}` needs a fat pointer and two indices"));
                    return None;
                };
                let size = if name == "str_slice" {
                    1
                } else {
                    self.layout(argument_ty(0)).size
                };
                let BasicValueEnum::PointerValue(base) = addr else {
                    self.fail(format!("`{name}` on a pointer that is not one"));
                    return None;
                };
                let step = self.usize_ty().const_int(size, false);
                let scaled = self.builder.build_int_mul(start, step, "scaled").ok()?;
                let at = self.byte_gep(base, scaled)?;
                let len = self.builder.build_int_sub(end, start, "len").ok()?;
                Val::Two(at.into(), len.into())
            }
            "drop_in_place" => {
                match self.argument(body, args, 0) {
                    Some(Val::One(BasicValueEnum::PointerValue(addr))) => {
                        if needs_drop(self.ctxt, argument_ty(0)) {
                            let symbol = shiba_mono::Instance::DropGlue(argument_ty(0))
                                .symbol(self.ctxt, self.package);
                            let sig = self.cx.void_type().fn_type(&[self.ptr_ty().into()], false);
                            let glue = self.declare(&symbol, sig);
                            let addr: BasicValueEnum<'ctx> = addr.into();
                            self.unwinding_call(Callee::Direct(glue), &[addr.into()], "")?;
                        }
                    }
                    // A slice drops its elements, a `str` has none.
                    Some(Val::Two(data, len)) => match self.ctxt.tcx().kind(argument_ty(0)) {
                        TyKind::Slice(inner) => self.drop_slice(inner, data, len)?,
                        TyKind::Str => {}
                        // A `dyn` value drops through its vtable's glue slot.
                        _ => self.drop_dyn(data, len)?,
                    },
                    _ => {
                        self.fail("`drop_in_place` on something that is not a pointer");
                        return None;
                    }
                }
                Val::Zero
            }
            "abort" => {
                let sig = self.cx.void_type().fn_type(&[], false);
                let function = self.declare("abort", sig);
                self.builder.build_call(function, &[], "").ok()?;
                Val::Zero
            }
            "transmute" => {
                let from = argument_ty(0);
                let to = argument_ty(1);
                let Some(value) = self.argument(body, args, 0) else {
                    self.fail("`transmute` needs an argument");
                    return None;
                };
                let slot = self.temp(to)?;
                self.store(from, value, slot)?;
                self.load(to, slot)?
            }
            "discriminant_value" => {
                let Some(Val::One(BasicValueEnum::PointerValue(addr))) =
                    self.argument(body, args, 0)
                else {
                    self.fail("`discriminant_value` needs a reference");
                    return None;
                };
                let signed = matches!(self.layout(argument_ty(0)).variants, Variants::Tagged { tag_ty, .. }
                    if matches!(self.ctxt.tcx().kind(tag_ty), TyKind::Int(_)));
                match self.discriminant_at(addr, argument_ty(0))? {
                    Val::One(BasicValueEnum::IntValue(word)) => {
                        let wide = self.cx.i128_type();
                        let builder = &self.builder;
                        Val::One(if word.get_type() == wide {
                            word.into()
                        } else if signed {
                            builder.build_int_s_extend(word, wide, "discr").ok()?.into()
                        } else {
                            builder.build_int_z_extend(word, wide, "discr").ok()?.into()
                        })
                    }
                    other => other,
                }
            }
            "type_name" | "type_key" => {
                let text = match name {
                    "type_key" => shiba_mono::type_key(self.ctxt, argument_ty(0)),
                    _ => shiba_types::erase_regions(self.ctxt.tcx(), argument_ty(0))
                        .display(self.ctxt.tcx())
                        .to_string(),
                };
                let addr = self.c_string(&text)?;
                let len: BasicValueEnum<'ctx> = self.ptr_int(text.len() as u64).into();
                Val::Two(addr.into(), len)
            }
            _ => return self.math_intrinsic(name, argument_ty(0), args, dest),
        };
        let addr = self.place_addr(body, dest)?;
        self.store(ty, value, addr)
    }

    /// The body a destination belongs to.
    fn body_of(&self, _dest: &Place) -> &'a Body {
        self.body
    }

    fn argument(&mut self, body: &Body, args: &[Operand], index: usize) -> Option<Val<'ctx>> {
        args.get(index).and_then(|arg| self.operand(body, arg))
    }

    /// Drop the `len` elements of `inner` at `data`, in order.
    /// A panic in one element's glue must still drop the elements
    /// after it. The loop keeps the next index in a slot and invokes the
    /// glue, so its landing pad can finish the loop and then resume.
    fn drop_slice(
        &mut self,
        inner: Ty,
        data: BasicValueEnum<'ctx>,
        len: BasicValueEnum<'ctx>,
    ) -> Option<()> {
        if !needs_drop(self.ctxt, inner) {
            return Some(());
        }
        let usize_ty = self.usize_ty();
        let data = self.fit(data, self.ptr_ty().into())?.into_pointer_value();
        let len = self.fit(len, usize_ty.into())?.into_int_value();
        let size = usize_ty.const_int(self.layout(inner).size.max(1), false);
        let symbol = shiba_mono::Instance::DropGlue(inner).symbol(self.ctxt, self.package);
        let sig = self.cx.void_type().fn_type(&[self.ptr_ty().into()], false);
        let glue = self.declare(&symbol, sig);
        let (caught, exn) = self.pad_slot()?;
        let personality = self.declare(PERSONALITY, self.cx.i32_type().fn_type(&[], true));
        let counter = self.entry_alloca(usize_ty.into(), "drop_slice_i")?;
        self.builder
            .build_store(counter, usize_ty.const_zero())
            .ok()?;
        let function = self.current_function()?;
        let header = self.cx.append_basic_block(function, "drop_slice");
        let body = self.cx.append_basic_block(function, "drop_slice_body");
        let then = self.cx.append_basic_block(function, "drop_slice_next");
        let pad = self.cx.append_basic_block(function, "drop_slice_unwind");
        let cleanup = self.cx.append_basic_block(function, "drop_slice_cleanup");
        let cleanup_body = self
            .cx
            .append_basic_block(function, "drop_slice_cleanup_body");
        let resume = self.cx.append_basic_block(function, "drop_slice_resume");
        let after = self.cx.append_basic_block(function, "drop_slice_after");
        self.builder.build_unconditional_branch(header).ok()?;
        self.builder.position_at_end(header);
        let current = self
            .builder
            .build_load(usize_ty, counter, "i")
            .ok()?
            .into_int_value();
        let more = self
            .builder
            .build_int_compare(inkwell::IntPredicate::ULT, current, len, "more")
            .ok()?;
        self.builder
            .build_conditional_branch(more, body, after)
            .ok()?;
        self.builder.position_at_end(body);
        let scaled = self.builder.build_int_mul(current, size, "scaled").ok()?;
        let at = self.byte_gep(data, scaled)?;
        let next = self
            .builder
            .build_int_add(current, usize_ty.const_int(1, false), "next")
            .ok()?;
        // Before the call: a panic in this element's glue leaves the slot
        // naming the first element still to drop.
        self.builder.build_store(counter, next).ok()?;
        self.builder
            .build_direct_invoke(glue, &[at.into()], then, pad, "")
            .ok()?;
        self.builder.position_at_end(then);
        self.builder.build_unconditional_branch(header).ok()?;
        // The pad finishes the loop, then lets the unwind continue.
        // The slot already names the first element still to drop.
        self.builder.position_at_end(pad);
        let lp = self
            .builder
            .build_landing_pad(caught, personality, &[], true, "lp")
            .ok()?;
        self.builder.build_store(exn, lp).ok()?;
        self.builder.build_unconditional_branch(cleanup).ok()?;
        self.builder.position_at_end(cleanup);
        let left = self
            .builder
            .build_load(usize_ty, counter, "i")
            .ok()?
            .into_int_value();
        let more = self
            .builder
            .build_int_compare(inkwell::IntPredicate::ULT, left, len, "more")
            .ok()?;
        self.builder
            .build_conditional_branch(more, cleanup_body, resume)
            .ok()?;
        // A plain call: a panic in a drop that is itself unwinding aborts in
        // the runtime, so this path never needs a pad of its own.
        self.builder.position_at_end(cleanup_body);
        let scaled = self.builder.build_int_mul(left, size, "scaled").ok()?;
        let at = self.byte_gep(data, scaled)?;
        let next = self
            .builder
            .build_int_add(left, usize_ty.const_int(1, false), "next")
            .ok()?;
        self.builder.build_store(counter, next).ok()?;
        self.builder.build_call(glue, &[at.into()], "").ok()?;
        self.builder.build_unconditional_branch(cleanup).ok()?;
        // The rest of the slice dropped, the unwind continues
        // through this frame's own cleanups — a local still live here must
        // drop too — so branch into the shared chain rather than resuming.
        // `chain` moves the cursor, so the branch is built after it returns.
        self.builder.position_at_end(resume);
        let plan = self.cleanup_plan();
        let chain = self.chain(&plan, 0, caught)?;
        self.builder.position_at_end(resume);
        self.builder.build_unconditional_branch(chain).ok()?;
        self.builder.position_at_end(after);
        Some(())
    }

    /// Call the drop glue in `table`'s drop slot on `data`, unless it is null.
    fn drop_dyn(&mut self, data: BasicValueEnum<'ctx>, table: BasicValueEnum<'ctx>) -> Option<()> {
        let table = self.fit(table, self.ptr_ty().into())?.into_pointer_value();
        let at = self.offset(
            table,
            u64::from(shiba_mono::VTABLE_DROP) * shiba_mono::pointer_size(self.ctxt),
        );
        let glue = self
            .builder
            .build_load(self.ptr_ty(), at, "glue")
            .ok()?
            .into_pointer_value();
        let function = self.current_function()?;
        let call = self.cx.append_basic_block(function, "drop_dyn");
        let after = self.cx.append_basic_block(function, "drop_dyn_after");
        let null = self.builder.build_is_null(glue, "null").ok()?;
        self.builder
            .build_conditional_branch(null, after, call)
            .ok()?;
        self.builder.position_at_end(call);
        let sig = self.cx.void_type().fn_type(&[self.ptr_ty().into()], false);
        self.unwinding_call(Callee::Indirect(glue, sig), &[data.into()], "")?;
        self.builder.build_unconditional_branch(after).ok()?;
        self.builder.position_at_end(after);
        Some(())
    }

    /// The function `symbol` names, with `sig` when it is first declared.
    fn llvm_fn(&mut self, symbol: &str, sig: FunctionType<'ctx>) -> FunctionValue<'ctx> {
        self.declare(symbol, sig)
    }

    /// The bit, wrapping, overflow and float intrinsics, generic over `ty`.
    fn math_intrinsic(&mut self, name: &str, ty: Ty, args: &[Operand], dest: &Place) -> Option<()> {
        let body = self.body_of(dest);
        let signed = matches!(self.ctxt.tcx().kind(ty), TyKind::Int(_));
        let Some(Val::One(a)) = self.argument(body, args, 0) else {
            self.fail(format!("the intrinsic `{name}` needs a register"));
            return None;
        };
        let b = match self.argument(body, args, 1) {
            Some(Val::One(word)) => word,
            _ => a,
        };
        let value: BasicValueEnum<'ctx> = match a {
            BasicValueEnum::IntValue(a) => {
                let b = self.fit(b, a.get_type().into())?.into_int_value();
                let width = a.get_type().get_bit_width();
                // Cranelift masks a shift by the width; LLVM calls it poison.
                let amount = a.get_type().const_int(u64::from(width - 1), false);
                match name {
                    "int_bitand" => self.builder.build_and(a, b, "and").ok()?.into(),
                    "int_bitor" => self.builder.build_or(a, b, "or").ok()?.into(),
                    "int_bitxor" => self.builder.build_xor(a, b, "xor").ok()?.into(),
                    "int_bitnot" => self.builder.build_not(a, "not").ok()?.into(),
                    "int_shl" => {
                        let by = self.builder.build_and(b, amount, "by").ok()?;
                        self.builder.build_left_shift(a, by, "shl").ok()?.into()
                    }
                    "int_shr" => {
                        let by = self.builder.build_and(b, amount, "by").ok()?;
                        self.builder
                            .build_right_shift(a, by, signed, "shr")
                            .ok()?
                            .into()
                    }
                    "int_wrapping_add" => self.builder.build_int_add(a, b, "add").ok()?.into(),
                    "int_wrapping_sub" => self.builder.build_int_sub(a, b, "sub").ok()?.into(),
                    "int_wrapping_mul" => self.builder.build_int_mul(a, b, "mul").ok()?.into(),
                    "int_add_overflows" => self.with_overflow(BinOp::Add, signed, a, b)?.1,
                    "int_sub_overflows" => self.with_overflow(BinOp::Sub, signed, a, b)?.1,
                    "int_mul_overflows" => self.with_overflow(BinOp::Mul, signed, a, b)?.1,
                    "int_count_ones" | "int_leading_zeros" | "int_trailing_zeros" => {
                        let (intrinsic, poison) = match name {
                            "int_count_ones" => ("ctpop", false),
                            "int_leading_zeros" => ("ctlz", true),
                            _ => ("cttz", true),
                        };
                        let symbol = format!("llvm.{intrinsic}.i{width}");
                        let int = a.get_type();
                        let site = if poison {
                            let flag = self.cx.bool_type();
                            let sig = int.fn_type(&[int.into(), flag.into()], false);
                            let function = self.llvm_fn(&symbol, sig);
                            let no = flag.const_zero();
                            self.builder
                                .build_call(function, &[a.into(), no.into()], "bits")
                        } else {
                            let sig = int.fn_type(&[int.into()], false);
                            let function = self.llvm_fn(&symbol, sig);
                            self.builder.build_call(function, &[a.into()], "bits")
                        };
                        site.ok()?.try_as_basic_value().basic()?
                    }
                    other => {
                        self.fail(format!("the intrinsic `{other}` has no LLVM lowering"));
                        return None;
                    }
                }
            }
            BasicValueEnum::FloatValue(a) => {
                let intrinsic = match name {
                    "float_sqrt" => "sqrt",
                    "float_floor" => "floor",
                    "float_ceil" => "ceil",
                    "float_trunc" => "trunc",
                    "float_abs" => "fabs",
                    other => {
                        self.fail(format!("the intrinsic `{other}` has no LLVM lowering"));
                        return None;
                    }
                };
                let function = self.math(intrinsic, a.get_type());
                self.builder
                    .build_call(function, &[a.into()], "math")
                    .ok()?
                    .try_as_basic_value()
                    .basic()?
            }
            _ => {
                self.fail(format!("the intrinsic `{name}` on the wrong kind"));
                return None;
            }
        };
        let ty = dest.ty(body, self.ctxt);
        let addr = self.place_addr(body, dest)?;
        self.store(ty, Val::One(value), addr)
    }

    /// Attach `!prof` branch weights to the conditional branch just built,
    /// saying how many times each side is taken.
    fn add_branch_weights(&mut self, yes: u32, no: u32) -> Option<()> {
        let cx = self.cx;
        let node = cx.metadata_node(&[
            cx.metadata_string("branch_weights").into(),
            cx.i32_type().const_int(u64::from(yes), false).into(),
            cx.i32_type().const_int(u64::from(no), false).into(),
        ]);
        let kind = cx.get_kind_id("prof");
        let _set = self
            .builder
            .get_insert_block()?
            .get_terminator()?
            .set_metadata(node, kind);
        Some(())
    }

    /// The LLVM math intrinsic `name` for `ty`, named by width.
    fn math(&mut self, name: &str, ty: inkwell::types::FloatType<'ctx>) -> FunctionValue<'ctx> {
        let width = if ty == self.cx.f32_type() { 32 } else { 64 };
        let symbol = format!("llvm.{name}.f{width}");
        if let Some(function) = self.module.get_function(&symbol) {
            return function;
        }
        let sig = ty.fn_type(&[ty.into()], false);
        self.module
            .add_function(&symbol, sig, Some(Linkage::External))
    }

    /// Emit a panic: the code as a C string, then the message, file, line and
    /// column, exactly as `shiba_rt_panic_at` takes them.
    fn panic(
        &mut self,
        code: &str,
        report: Option<(BasicValueEnum<'ctx>, BasicValueEnum<'ctx>)>,
    ) -> Option<()> {
        let ptr = self.ptr_ty();
        let i32_ty = self.cx.i32_type();
        let sig = self.cx.void_type().fn_type(
            &[
                ptr.into(),
                ptr.into(),
                self.usize_ty().into(),
                ptr.into(),
                self.usize_ty().into(),
                i32_ty.into(),
                i32_ty.into(),
            ],
            false,
        );
        let function = self.declare("shiba_rt_panic_at", sig);
        let index_sig = self.cx.void_type().fn_type(
            &[
                self.usize_ty().into(),
                self.usize_ty().into(),
                ptr.into(),
                self.usize_ty().into(),
                i32_ty.into(),
                i32_ty.into(),
            ],
            false,
        );
        let code = self.c_string(code)?;
        let empty = self.c_string("")?;
        let zero = self.usize_ty().const_zero();
        let args: [BasicMetadataValueEnum<'ctx>; 7] = if let Some(caller) = self.caller {
            // A `#[track_caller]` body reports its caller's location.
            let own = self.location()?;
            let set = self.builder.build_is_not_null(caller, "set").ok()?;
            let at = self
                .builder
                .build_select(set, caller, own, "at")
                .ok()?
                .into_pointer_value();
            let word = shiba_mono::pointer_size(self.ctxt);
            let file = self.builder.build_load(ptr, at, "file").ok()?;
            let usize_ty = self.usize_ty();
            let field = self.offset(at, word);
            let file_len = self.builder.build_load(usize_ty, field, "len").ok()?;
            let field = self.offset(at, 2 * word);
            let line = self.builder.build_load(usize_ty, field, "line").ok()?;
            // Plus the word the record's base points at.
            let field = self.offset(at, 4 * word);
            let base = self.builder.build_load(ptr, field, "base").ok()?;
            let start = self
                .builder
                .build_load(usize_ty, base.into_pointer_value(), "start")
                .ok()?;
            let line = self
                .builder
                .build_int_add(line.into_int_value(), start.into_int_value(), "line")
                .ok()?;
            let line = self.fit(line.into(), i32_ty.into())?;
            let field = self.offset(at, 3 * word);
            let col = self.builder.build_load(usize_ty, field, "col").ok()?;
            let col = self.fit(col, i32_ty.into())?;
            [
                code.into(),
                empty.into(),
                zero.into(),
                file.into(),
                file_len.into(),
                line.into(),
                col.into(),
            ]
        } else {
            let (name, line, col, base) = self.locate();
            let file = self.c_string(&name)?;
            let file_len = self.usize_ty().const_int(name.len() as u64, false);
            let mut line = i32_ty.const_int(u64::from(line), false);
            if let Some(base) = base {
                // The line within the owner, past its base.
                let base = self.line_base(Some(&base)).as_pointer_value();
                let start = self
                    .builder
                    .build_load(self.usize_ty(), base, "start")
                    .ok()?;
                let start = self.fit(start, i32_ty.into())?.into_int_value();
                line = self.builder.build_int_add(line, start, "line").ok()?;
            }
            let col = i32_ty.const_int(u64::from(col), false);
            [
                code.into(),
                empty.into(),
                zero.into(),
                file.into(),
                file_len.into(),
                line.into(),
                col.into(),
            ]
        };
        if let Some((at, len)) = report {
            // Index and length, then the location.
            let function = self.declare("shiba_rt_panic_index", index_sig);
            let args: [BasicMetadataValueEnum<'ctx>; 6] =
                [at.into(), len.into(), args[3], args[4], args[5], args[6]];
            self.unwinding_call(Callee::Direct(function), &args, "")?;
        } else {
            self.unwinding_call(Callee::Direct(function), &args, "")?;
        }
        self.builder.build_unreachable().ok()?;
        Some(())
    }

    /// The location a `#[track_caller]` callee reports: the one this body was
    /// given, when it is tracked and was given one, else this call site's.
    fn caller_location(&mut self) -> Option<PointerValue<'ctx>> {
        let own = self.location()?;
        let Some(given) = self.caller else {
            return Some(own);
        };
        let set = self.builder.build_is_not_null(given, "given").ok()?;
        let at = self.builder.build_select(set, given, own, "loc").ok()?;
        Some(at.into_pointer_value())
    }

    /// Whether `block` ends in a call whose result type is `!`.
    pub(crate) fn diverges(&self, body: &Body, block: shiba_sir::BlockId) -> bool {
        match &body.block(block).term {
            Terminator::Call { dest, .. } => {
                matches!(
                    self.ctxt.tcx().kind(dest.ty(body, self.ctxt)),
                    TyKind::Never
                )
            }
            _ => false,
        }
    }

    /// The address of a `std::panic::Location` record for the current span:
    /// the file as a string, then the line, the column and the address of
    /// the word the line is relative to, each a word.
    fn location(&mut self) -> Option<PointerValue<'ctx>> {
        let (file, line, col, base) = self.locate();
        let name = format!(
            "loc.{file}:{line}:{col}{}",
            base.as_deref().unwrap_or_default()
        );
        if let Some(global) = self.module.get_global(&name) {
            return Some(global.as_pointer_value());
        }
        let text = self.c_string(&file)?;
        let word = self.usize_ty();
        let base = self.line_base(base.as_deref());
        let record = self.cx.const_struct(
            &[
                text.into(),
                word.const_int(file.len() as u64, false).into(),
                word.const_int(u64::from(line), false).into(),
                word.const_int(u64::from(col), false).into(),
                base.as_pointer_value().into(),
            ],
            false,
        );
        let global = self.module.add_global(record.get_type(), None, &name);
        global.set_initializer(&record);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        Some(global.as_pointer_value())
    }

    /// The file, line and column of the statement being lowered; under a
    /// line base, the line is relative to the base the symbol names.
    fn locate(&self) -> (String, u32, u32, Option<String>) {
        if self.span.is_dummy() || self.span.file.0 as usize >= self.sources.files().len() {
            return (String::new(), 0, 0, None);
        }
        let loc = self.sources.lookup(self.span);
        let file = self.sources.panic_path(self.span.file);
        match self.sources.line_base(self.span) {
            Some(base) => (
                file,
                loc.line.saturating_sub(base.line),
                loc.col,
                Some(base.symbol.clone()),
            ),
            None => (file, loc.line, loc.col, None),
        }
    }

    /// The word a location's line is relative to: the line base
    /// `symbol` the locations unit defines, or a private zero.
    fn line_base(&self, symbol: Option<&str>) -> GlobalValue<'ctx> {
        let name = symbol.unwrap_or("line.0");
        if let Some(global) = self.module.get_global(name) {
            return global;
        }
        let global = self.module.add_global(self.usize_ty(), None, name);
        if symbol.is_some() {
            global.set_visibility(inkwell::GlobalVisibility::Hidden);
        } else {
            global.set_initializer(&self.usize_ty().const_zero());
            global.set_constant(true);
            global.set_linkage(Linkage::Private);
        }
        global
    }

    /// A NUL-terminated global holding `text`.
    fn c_string(&mut self, text: &str) -> Option<PointerValue<'ctx>> {
        let data = self.cx.const_string(text.as_bytes(), true);
        // Named by content: equal lengths must not share a global.
        let name = format!("cstr.{text}");
        let global = if let Some(global) = self.module.get_global(&name) {
            global
        } else {
            let global = self.module.add_global(data.get_type(), None, &name);
            global.set_initializer(&data);
            global.set_constant(true);
            global.set_linkage(Linkage::Private);
            global
        };
        Some(global.as_pointer_value())
    }

    /// The type of an operand, for a signature built from a call's arguments.
    fn operand_ty(&self, operand: &Operand) -> Ty {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => place.ty(self.body, self.ctxt),
            Operand::Const(value) => value.ty,
        }
    }
}

/// The integer predicate a comparison uses.
fn int_cc(op: BinOp, signed: bool) -> inkwell::IntPredicate {
    use inkwell::IntPredicate::{EQ, NE, SGE, SGT, SLE, SLT, UGE, UGT, ULE, ULT};
    match (op, signed) {
        (BinOp::Eq, _) => EQ,
        (BinOp::Ne, _) => NE,
        (BinOp::Lt, true) => SLT,
        (BinOp::Le, true) => SLE,
        (BinOp::Gt, true) => SGT,
        (BinOp::Ge, true) => SGE,
        (BinOp::Lt, false) => ULT,
        (BinOp::Le, false) => ULE,
        (BinOp::Gt, false) => UGT,
        (BinOp::Ge, false) => UGE,
        _ => NE,
    }
}

/// The float predicate a comparison uses; `OEQ`/`ONE` keep NaN unordered, as
/// IEEE comparison does.
fn float_cc(op: BinOp) -> inkwell::FloatPredicate {
    use inkwell::FloatPredicate::{OEQ, OGE, OGT, OLE, OLT, UNE};
    match op {
        BinOp::Eq => OEQ,
        BinOp::Ne => UNE,
        BinOp::Lt => OLT,
        BinOp::Le => OLE,
        BinOp::Gt => OGT,
        BinOp::Ge => OGE,
        _ => OEQ,
    }
}
