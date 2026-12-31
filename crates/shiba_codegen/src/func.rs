//! Translating one SIR body into a Cranelift function.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    types, AbiParam, Block, InstBuilder, InstructionData, MemFlagsData, Opcode, Signature,
    StackSlot, StackSlotData, StackSlotKind, TrapCode, Type, Value,
};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use shiba_borrowck::needs_drop;
use shiba_mono::{layout_of, Abi, Layout, ScalarTy, Variants};
use shiba_sir::{
    AggKind, BinOp, BlockId, Body, CastKind, Const, ConstKind, Local, Operand, Place, Proj, Rvalue,
    Stmt, Terminator, UnOp,
};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{FloatTy, Substs, Ty, TyKind};

use crate::abi::{pair_types, param_types, scalar_type, signature, signature_of_def, tracked};
use crate::glue;
use crate::ModuleCtx;

/// Field access, which the backend treats as unaligned.
const FLAGS: MemFlagsData = MemFlagsData::new();

/// The largest value the backend moves by hand rather than with `memcpy`.
const COPY_LIMIT: u64 = 256;

/// A local at least this large is allocated on the heap, so a function whose
/// frame would overflow the stack still runs.
const HEAP_SLOT: u64 = 1024 * 1024;

/// `shiba_rt_alloc(size, align)`.
const ALLOC: &str = "shiba_rt_alloc";

/// `shiba_rt_free(ptr)`.
const FREE: &str = "shiba_rt_free";

/// The runtime function a panic with a location calls: the code as a C
/// string, the message, the file, the line and the column.
const PANIC_AT: &str = "shiba_rt_panic_at";
const PANIC_INDEX: &str = "shiba_rt_panic_index";

/// The slot a function's result lives in.
const RETURN: Local = Local(0);

/// One value in flight.
#[derive(Clone, Copy)]
enum Val {
    /// A value with no bytes.
    Zero,
    /// One register.
    One(Value),
    /// Two registers.
    Two(Value, Value),
    /// The address of an aggregate.
    Mem(Value),
}

/// Where a call goes.
enum Target {
    /// A function named in this object or imported from another.
    Func(FuncId),
    /// A pointer computed at run time.
    Ptr(Value),
}

/// How a numeric type is compared and divided.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Num {
    Int,
    Uint,
    Float,
}

/// The signature of a function taking `body`'s parameters and returning its
/// result.
pub(crate) fn body_signature(
    m: &ModuleCtx<'_, '_>,
    body: &Body,
    track_caller: bool,
) -> Option<Signature> {
    let params: Vec<Ty> = (1..=body.arg_count)
        .map(|index| body.local(Local(index as u32)).ty)
        .collect();
    let ret = body.local(RETURN).ty;
    let mut sig = signature(m.ctxt, &params, ret, m.ptr_ty, m.call_conv)?;
    // A `#[track_caller]` body takes its caller's location last.
    if track_caller {
        sig.params.push(AbiParam::new(m.ptr_ty));
    }
    Some(sig)
}

/// Translate one body into a function.
pub(crate) fn define(
    m: &mut ModuleCtx<'_, '_>,
    symbol: &str,
    body: &Body,
    track_caller: bool,
    barrier: bool,
) {
    let Some(sig) = body_signature(m, body, track_caller) else {
        let message = format!("`{symbol}` has a signature the backend cannot emit");
        m.fail(message);
        return;
    };
    m.span = body.span;
    let id = m.func_id(symbol, &sig, Linkage::Local);
    if m.broken.is_some() {
        return;
    }
    let mut ctx = cranelift_codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = cranelift_codegen::ir::UserFuncName::user(0, id.as_u32());
    let mut holder = cranelift_frontend::FunctionBuilderContext::new();
    let failure = {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
        let mut func = Func::new(m.ctxt, m.ptr_ty, m.call_conv, body, &mut builder);
        func.track_caller = track_caller;
        func.run(m);
        let failure = func.failure().map(str::to_string);
        if let Some(span) = func.too_large() {
            m.too_large.get_or_insert(span);
        }
        m.span = func.failed_at;
        drop(func);
        builder.finalize(m.module.target_config());
        failure
    };
    if let Some(text) = failure {
        m.fail(format!("`{symbol}`: {text}"));
        return;
    }
    // A panic must not leave a user `extern "c"` function, so it
    // keeps a frame of its own.
    if barrier {
        m.no_inline.insert(id);
        m.unwind_barriers.insert(id);
    }
    // An optimized build compiles every body at the end, once the small ones
    // can be inlined into their callers.
    if m.optimize {
        m.built.push((id, ctx.func));
        return;
    }
    if let Err(error) = m.module.define_function(id, &mut ctx) {
        let message = format!("cannot define `{symbol}`: {error:?}");
        m.fail(message);
        return;
    }
    if let Some(code) = ctx.compiled_code() {
        crate::unwind::record(m, id, code.buffer.data().len(), code.buffer.frame_layout());
    }
}

/// `Some(false)` when `def` is `#[cold]` or `#[inline(never)]`, `Some(true)`
/// when it is `#[inline]`.
pub(crate) fn inline_hint(ctxt: &GlobalCtxt<'_>, def: shiba_hir::DefId) -> Option<bool> {
    shiba_mono::inline_hint(ctxt, def)
}

/// The translation of one body.
pub(crate) struct Func<'a, 'b, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    ptr_ty: Type,
    call_conv: cranelift_codegen::isa::CallConv,
    body: &'a Body,
    builder: &'a mut FunctionBuilder<'b>,
    slots: Vec<Option<StackSlot>>,
    vars: Vec<Option<Variable>>,
    /// A checked operation's `(value, overflow)` result, kept in two
    /// variables rather than in memory.
    pairs: Vec<Option<(Variable, Variable)>>,
    /// The register types of each pair's variables.
    pair_tys: Vec<(Type, Type)>,
    blocks: Vec<Block>,
    sret: Option<Value>,
    failed: Option<String>,
    /// The span of the statement being translated.
    span: Span,
    /// Where the first failure happened.
    failed_at: Span,
    /// Whether the body is `#[track_caller]`: it passes on its caller's
    /// location, the hidden last parameter `caller` holds, not its own.
    track_caller: bool,
    caller: Option<Variable>,
    /// `memcpy`, for values larger than [`COPY_LIMIT`].
    memcpy: Option<(FuncId, Signature)>,
    /// Locals held on the heap, which a return has to free.
    heap: Vec<(Local, Value)>,
    /// Heap blocks of the statement being translated, freed at its end.
    heap_temps: Vec<Value>,
    /// Locals to allocate on the heap, by `(local, size, align)`. The
    /// allocation happens in the entry block, not while declaring locals.
    pending_heap: Vec<(Local, u64, u64)>,
    /// The largest local the body declares, with its span.
    too_large: Option<Span>,
    /// Unwind entries for code that is not SIR — a slice drop's loop,
    /// which would otherwise abandon the elements after a panic. Anchored
    /// once the body is translated, since their slots appear as it goes.
    extra_entries: Vec<(StackSlot, Vec<crate::unwind::Entry>)>,
}

impl<'a, 'b, 'pkg> Func<'a, 'b, 'pkg> {
    /// Prepare to translate `body`.
    pub(crate) fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        ptr_ty: Type,
        call_conv: cranelift_codegen::isa::CallConv,
        body: &'a Body,
        builder: &'a mut FunctionBuilder<'b>,
    ) -> Func<'a, 'b, 'pkg> {
        Func {
            ctxt,
            ptr_ty,
            call_conv,
            body,
            builder,
            slots: vec![None; body.locals.len()],
            vars: vec![None; body.locals.len()],
            pairs: vec![None; body.locals.len()],
            pair_tys: vec![(types::I64, types::I64); body.locals.len()],
            blocks: Vec::new(),
            sret: None,
            failed: None,
            span: body.span,
            failed_at: body.span,
            track_caller: false,
            caller: None,
            memcpy: None,
            heap: Vec::new(),
            heap_temps: Vec::new(),
            pending_heap: Vec::new(),
            too_large: None,
            extra_entries: Vec::new(),
        }
    }

    /// The message the translation failed with, if it did.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// Translate every block of the body.
    fn run(&mut self, m: &mut ModuleCtx<'_, 'pkg>) {
        if self.body.blocks.is_empty() {
            return;
        }
        self.blocks = self
            .body
            .blocks
            .iter()
            .map(|_| self.builder.create_block())
            .collect();
        // The entry block takes the function's parameters, which `init_locals`
        // hands to the locals that hold the arguments.
        let entry = self.blocks[0];
        for param in self.builder.func.signature.params.clone() {
            self.builder.append_block_param(entry, param.value_type);
        }
        self.declare_locals(m);
        let mut sig = Signature::new(self.call_conv);
        sig.params.extend([AbiParam::new(self.ptr_ty); 3]);
        sig.returns.push(AbiParam::new(self.ptr_ty));
        self.memcpy = Some((m.func_id("memcpy", &sig, Linkage::Import), sig));
        // A call returning `!` ends its block with a trap, so what follows it
        // is never emitted and nothing stays live across the call.
        for block in self
            .body
            .reverse_postorder_cut(|block| self.diverges(block))
        {
            let clif = self.blocks[block.index()];
            self.builder.switch_to_block(clif);
            if block.index() == 0 {
                self.init_locals(m);
            }
            let count = self.body.block(block).stmts.len();
            for index in 0..count {
                let stmt = self.body.block(block).stmts[index].clone();
                self.span = self.body.span_at(block, index);
                self.stmt(m, &stmt);
            }
            let term = self.body.block(block).term.clone();
            self.span = self.body.span_at(block, count);
            self.terminator(m, block, &term);
        }
        // A loop's header is a predecessor of blocks that come before it in
        // reverse postorder, so every block is sealed only once the whole body
        // has been translated.
        self.builder.seal_all_blocks();
        // The entries codegen made for itself, now that their slots
        // exist.
        for (slot, items) in std::mem::take(&mut self.extra_entries) {
            crate::unwind::anchor(m, self.builder.func, slot, items);
        }
    }

    /// The location a `#[track_caller]` callee reports: the one this body was
    /// given, when it is tracked and was given one, else this call site's.
    fn caller_location(&mut self, m: &mut ModuleCtx<'_, 'pkg>) -> Value {
        let own = self.location(m, self.span);
        let Some(var) = self.caller else {
            return own;
        };
        let given = self.builder.use_var(var);
        let set = self.builder.ins().icmp_imm_u(IntCC::NotEqual, given, 0);
        self.builder.ins().select(set, given, own)
    }

    /// Whether `block` ends in a call whose result type is `!`.
    fn diverges(&self, block: BlockId) -> bool {
        match &self.body.block(block).term {
            Terminator::Call { dest, .. } => matches!(
                self.ctxt.tcx().kind(dest.ty(self.body, self.ctxt)),
                TyKind::Never
            ),
            _ => false,
        }
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.failed.is_none() {
            self.failed = Some(message.into());
            self.failed_at = self.span;
        }
    }

    // ---------------------------------------------------------------- locals

    fn layout(&self, m: &ModuleCtx<'_, 'pkg>, ty: Ty) -> Layout {
        m.layout(ty)
    }

    fn scalar(&self, kind: ScalarTy) -> Type {
        scalar_type(kind, self.ptr_ty).unwrap_or(self.ptr_ty)
    }

    fn declare_locals(&mut self, m: &ModuleCtx<'_, 'pkg>) {
        let mut slots = needs_slot(self.body);
        // What the unwind table reads has to live in memory.
        let mut forced = vec![false; slots.len()];
        for entry in &self.body.unwind {
            forced[entry.place.local.index()] = true;
            forced[entry.flag.index()] = true;
            for local in entry.unless.into_iter().chain(entry.during) {
                forced[local.index()] = true;
            }
            if let Some(fill) = &entry.fill {
                forced[fill.from.index()] = true;
                for &(flag, _) in &fill.sets {
                    forced[flag.index()] = true;
                }
            }
        }
        for (slot, forced) in slots.iter_mut().zip(&forced) {
            *slot |= forced;
        }
        let pairs = checked_pairs(self.body);
        for index in self.slot_order() {
            let decl = &self.body.locals[index];
            if pairs[index] && !forced[index] {
                if let Some((first, second)) = self.scalar_pair(m, decl.ty) {
                    let value = self.builder.declare_var(first);
                    let flag = self.builder.declare_var(second);
                    self.pairs[index] = Some((value, flag));
                    self.pair_tys[index] = (first, second);
                    continue;
                }
            }
            let layout = self.layout(m, decl.ty);
            if let Abi::Scalar(kind) = layout.abi {
                if !slots[index] {
                    let var = self.builder.declare_var(self.scalar(kind));
                    self.vars[index] = Some(var);
                    continue;
                }
            }
            // A fat pointer or another pair of scalars lives in two variables.
            if matches!(layout.abi, Abi::ScalarPair) && !slots[index] {
                if let Some((first, second, _)) = pair_types(self.ctxt, decl.ty, self.ptr_ty) {
                    let low = self.builder.declare_var(first);
                    let high = self.builder.declare_var(second);
                    self.pairs[index] = Some((low, high));
                    self.pair_tys[index] = (first, second);
                    continue;
                }
            }
            self.declare_local_storage(m, index, &layout);
        }
    }

    /// The locals in the order they get their slots. A frame's record drops what the
    /// later slots hold first, so those of the unwind table swap places among
    /// themselves until their order is the table's, reversed. A local that is in it
    /// twice (mono puts a boxed closure that is called by value at the front, for the
    /// time of the call) has the place of its last entry, its own.
    fn slot_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.body.locals.len()).collect();
        let mut seen = vec![false; order.len()];
        let dropped: Vec<usize> = (self.body.unwind.iter().rev())
            .filter(|entry| entry.during.is_none() && entry.fill.is_none())
            .map(|entry| entry.place.local.index())
            .filter(|&local| !std::mem::replace(&mut seen[local], true))
            .collect();
        let at = (0..order.len()).filter(|&local| seen[local]);
        for (at, local) in at.zip(dropped) {
            order[at] = local;
        }
        order
    }

    /// The register types of a tuple of two scalars.
    fn scalar_pair(&self, m: &ModuleCtx<'_, 'pkg>, ty: Ty) -> Option<(Type, Type)> {
        let TyKind::Tuple(items) = self.ctxt.tcx().kind(ty) else {
            return None;
        };
        let [first, second] = items.as_slice() else {
            return None;
        };
        match (self.layout(m, *first).abi, self.layout(m, *second).abi) {
            (Abi::Scalar(a), Abi::Scalar(b)) => Some((self.scalar(a), self.scalar(b))),
            _ => None,
        }
    }

    /// The address of a temporary of `layout`, on the stack or — when it is
    /// too large for the frame — on the heap, freed once the statement that
    /// built it has stored its value.
    fn temp_addr(&mut self, m: &mut ModuleCtx<'_, 'pkg>, layout: &Layout) -> Value {
        if layout.size < HEAP_SLOT {
            let slot = self.create_slot(layout);
            return self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
        }
        let bytes = self.iconst(self.ptr_ty, u128::from(layout.size));
        let align = self.iconst(self.ptr_ty, u128::from(layout.align.max(1)));
        let addr = self.libcall(m, ALLOC, &[bytes, align], self.ptr_ty);
        self.heap_temps.push(addr);
        addr
    }

    fn create_slot(&mut self, layout: &Layout) -> StackSlot {
        let size = layout.size.max(1) as u32;
        let shift = layout.align.max(1).trailing_zeros() as u8;
        let data = StackSlotData::new(StackSlotKind::ExplicitSlot, size, shift);
        self.builder.create_sized_stack_slot(data)
    }

    /// The frame's unwind table: each value a panic must drop, by the
    /// slot it lives in, with the slots of its flags, and its glue, named by
    /// the slots' keys (`unwind`); no code runs. A heap-held local (over
    /// `HEAP_SLOT`) is left out: it leaks.
    fn setup_cleanup(&mut self, m: &mut ModuleCtx<'_, 'pkg>) {
        let mut anchors: Vec<(StackSlot, Vec<crate::unwind::Entry>)> = Vec::new();
        // The fills and what they replace come first: their own slot,
        // after every local's.
        let front = self
            .body
            .unwind
            .iter()
            .any(|entry| entry.during.is_some() || entry.fill.is_some())
            .then(|| {
                let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 1, 0);
                self.builder.create_sized_stack_slot(data)
            });
        for entry in &self.body.unwind.clone() {
            let ty = entry.ty(self.body, self.ctxt);
            if !needs_drop(self.ctxt, ty) {
                continue;
            }
            let Some((offset, links)) = self.unwind_path(m, &entry.place) else {
                continue;
            };
            let slot = |local: Local| self.slots[local.index()];
            let (Some(place), Some(flag)) = (slot(entry.place.local), slot(entry.flag)) else {
                continue;
            };
            let unless_slot = match entry.unless.or(entry.during).map(slot) {
                Some(None) => continue,
                other => other.flatten(),
            };
            let anchor = match front {
                Some(front) if entry.during.is_some() || entry.fill.is_some() => front,
                _ => place,
            };
            let delta = |other: StackSlot| other.as_u32() as i32 - anchor.as_u32() as i32;
            let mut sets = Vec::new();
            let (kind, glue, size, unless) = if let Some(fill) = &entry.fill {
                let Some(from) = slot(fill.from) else {
                    continue;
                };
                for &(flag, value) in &fill.sets {
                    let Some(at) = slot(flag) else {
                        continue;
                    };
                    crate::unwind::flag(self.builder.func, at);
                    sets.push((delta(at), value));
                }
                let size = self.layout(m, ty).size;
                (crate::unwind::MOVE, None, size, Some(delta(from)))
            } else {
                let symbol = glue::symbol(self.ctxt, &m.package, ty);
                let sig = glue::signature(m);
                let glue = m.func_id(&symbol, &sig, Linkage::Import);
                let kind = if entry.during.is_some() {
                    crate::unwind::NEED
                } else {
                    0
                };
                (kind, Some(glue), 0, unless_slot.map(delta))
            };
            let item = crate::unwind::Entry {
                base: delta(place),
                offset,
                flag: delta(flag),
                unless,
                kind,
                glue,
                size,
                links,
                sets,
                rest: None,
                index: None,
            };
            for slot in std::iter::once(flag).chain(unless_slot) {
                crate::unwind::flag(self.builder.func, slot);
            }
            let place = anchor;
            match anchors.iter_mut().find(|(at, _)| *at == place) {
                Some((_, items)) => items.push(item),
                None => anchors.push((place, vec![item])),
            }
        }
        // A fill's place and source are read by the table alone: a
        // key keeps their stores.
        let read: Vec<Local> = self
            .body
            .unwind
            .iter()
            .filter_map(|entry| Some([entry.place.local, entry.fill.as_ref()?.from]))
            .flatten()
            .collect();
        for local in read {
            let Some(slot) = self.slots[local.index()] else {
                continue;
            };
            if !anchors.iter().any(|(at, _)| *at == slot) {
                anchors.push((slot, Vec::new()));
            }
        }
        for (slot, items) in anchors {
            crate::unwind::anchor(m, self.builder.func, slot, items);
        }
    }

    /// The byte offset of `place` in its local's slot, when it is reached
    /// through fields alone; or through a box's pointer, then each
    /// offset past a load of that pointer (`links`).
    fn unwind_path(&self, m: &ModuleCtx<'_, 'pkg>, place: &Place) -> Option<(u32, Vec<u32>)> {
        let mut at = 0u64;
        let mut links = Vec::new();
        let mut variant: Option<u32> = None;
        for (index, proj) in place.proj.iter().enumerate() {
            let prefix = Place {
                local: place.local,
                proj: place.proj[..index].to_vec(),
            };
            if let Proj::Deref = *proj {
                let ty = prefix.ty(self.body, self.ctxt);
                match self.ctxt.tcx().kind(ty) {
                    TyKind::Adt(def, _) if self.ctxt.lang_item("Box") == Some(def) => {
                        at += self.layout(m, ty).field(0, 0)?;
                    }
                    // A fill writes through a reference.
                    TyKind::Ptr(..) | TyKind::Ref(..) => {}
                    _ => return None,
                }
                links.push(u32::try_from(at).ok()?);
                at = 0;
                continue;
            }
            if let Proj::Downcast(index) = *proj {
                variant = Some(index);
                continue;
            }
            if let Proj::ConstIndex(index) = *proj {
                let (TyKind::Array(inner, _) | TyKind::Slice(inner)) =
                    self.ctxt.tcx().kind(prefix.ty(self.body, self.ctxt))
                else {
                    return None;
                };
                at += index.checked_mul(self.layout(m, inner).size)?;
                continue;
            }
            let Proj::Field(field) = *proj else {
                return None;
            };
            let layout = self.layout(m, prefix.ty(self.body, self.ctxt));
            let slot = variant.take().unwrap_or(0);
            at += layout.field(slot, field as usize)?;
        }
        links.push(u32::try_from(at).ok()?);
        let first = links.remove(0);
        Some((first, links))
    }

    /// The address of a local's storage: its stack slot, or a heap block for a
    /// local too large to sit in the frame.
    fn declare_local_storage(&mut self, m: &ModuleCtx<'_, 'pkg>, index: usize, layout: &Layout) {
        if layout.is_too_big() {
            // Reported once, at the local's own span, before anything is
            // emitted for it.
            self.too_large.get_or_insert(self.body.locals[index].span);
            return;
        }
        if layout.size < HEAP_SLOT {
            let slot = self.create_slot(layout);
            self.slots[index] = Some(slot);
            return;
        }
        // The call belongs to the entry block, which `declare_locals` runs
        // before.
        let _ = m;
        self.pending_heap
            .push((Local(index as u32), layout.size, layout.align.max(1)));
    }

    /// Allocate every local too large for the frame. Runs in the entry block.
    fn alloc_heap_locals(&mut self, m: &mut ModuleCtx<'_, 'pkg>) {
        let pending = std::mem::take(&mut self.pending_heap);
        for (local, size, align) in pending {
            let bytes = self.iconst(self.ptr_ty, u128::from(size));
            let align = self.iconst(self.ptr_ty, u128::from(align));
            let addr = self.libcall(m, ALLOC, &[bytes, align], self.ptr_ty);
            self.heap.push((local, addr));
        }
    }

    fn init_locals(&mut self, m: &mut ModuleCtx<'_, 'pkg>) {
        self.alloc_heap_locals(m);
        for index in 0..self.vars.len() {
            let Some(var) = self.vars[index] else {
                continue;
            };
            let ty = self.body.locals[index].ty;
            let zero = match self.layout(m, ty).abi {
                Abi::Scalar(ScalarTy::Float(FloatTy::F32)) => self.builder.ins().f32const(0.0),
                Abi::Scalar(ScalarTy::Float(FloatTy::F64)) => self.builder.ins().f64const(0.0),
                Abi::Scalar(kind) => {
                    let ty = self.scalar(kind);
                    self.iconst(ty, 0)
                }
                _ => continue,
            };
            self.builder.def_var(var, zero);
        }
        for index in 0..self.pairs.len() {
            if let Some((value, flag)) = self.pairs[index] {
                let (first, second) = self.pair_tys[index];
                for (var, ty) in [(value, first), (flag, second)] {
                    let zero = if ty.is_float() {
                        if ty == types::F32 {
                            self.builder.ins().f32const(0.0)
                        } else {
                            self.builder.ins().f64const(0.0)
                        }
                    } else {
                        self.iconst(ty, 0)
                    };
                    self.builder.def_var(var, zero);
                }
            }
        }
        let mut incoming = self.builder.block_params(self.blocks[0]).to_vec();
        let ret = self.body.local(RETURN).ty;
        let ret_layout = self.layout(m, ret);
        if matches!(ret_layout.abi, Abi::Aggregate) && !incoming.is_empty() {
            self.sret = Some(incoming.remove(0));
        }
        for index in 1..=self.body.arg_count {
            let ty = self.body.local(Local(index as u32)).ty;
            let layout = self.layout(m, ty);
            let words = param_types(self.ctxt, ty, self.ptr_ty).unwrap_or_default();
            let take = words.len().min(incoming.len());
            // An aggregate argument arrives as the address of a copy, which the
            // callee stores into its own slot.
            let value = if matches!(layout.abi, Abi::Aggregate) && !incoming.is_empty() {
                Val::Mem(incoming[0])
            } else {
                match take {
                    0 => Val::Zero,
                    1 => Val::One(incoming[0]),
                    _ => Val::Two(incoming[0], incoming[1]),
                }
            };
            incoming.drain(..take);
            self.write_local(m, Local(index as u32), value);
        }
        // What is left is the hidden location of a `#[track_caller]` body.
        if self.track_caller {
            if let Some(&loc) = incoming.first() {
                let var = self.builder.declare_var(self.ptr_ty);
                self.builder.def_var(var, loc);
                self.caller = Some(var);
            }
        }
        // Last, so every local it names has its storage.
        self.setup_cleanup(m);
    }

    fn local_addr(&mut self, local: Local) -> Option<Value> {
        if local.index() == RETURN.index() {
            if let Some(addr) = self.sret {
                return Some(addr);
            }
        }
        if let Some(&(_, addr)) = self.heap.iter().find(|&&(held, _)| held == local) {
            return Some(addr);
        }
        let slot = self.slots[local.index()]?;
        Some(self.builder.ins().stack_addr(self.ptr_ty, slot, 0))
    }

    fn local_val(&mut self, m: &ModuleCtx<'_, 'pkg>, local: Local) -> Val {
        let index = local.index();
        let ty = self.body.local(local).ty;
        let layout = self.layout(m, ty);
        if let Some(var) = self.vars[index] {
            let word = self.builder.use_var(var);
            return Val::One(word);
        }
        if let Some((low, high)) = self.pairs[index] {
            let low = self.builder.use_var(low);
            let high = self.builder.use_var(high);
            return Val::Two(low, high);
        }
        let Some(addr) = self.local_addr(local) else {
            return Val::Zero;
        };
        self.load(ty, &layout, addr)
    }

    /// The value at `addr`.
    fn load(&mut self, ty: Ty, layout: &Layout, addr: Value) -> Val {
        match layout.abi {
            Abi::Scalar(kind) => {
                let clif = self.scalar(kind);
                Val::One(self.builder.ins().load(clif, FLAGS, addr, 0))
            }
            Abi::ScalarPair => {
                if let Some((first, second, offset)) = pair_types(self.ctxt, ty, self.ptr_ty) {
                    let low = self.builder.ins().load(first, FLAGS, addr, 0);
                    let high = self.builder.ins().load(second, FLAGS, addr, offset as i32);
                    Val::Two(low, high)
                } else {
                    let message = format!(
                        "cannot pass `{}` in two registers",
                        ty.display(self.ctxt.tcx())
                    );
                    self.fail(message);
                    Val::Zero
                }
            }
            Abi::Aggregate => Val::Mem(addr),
            Abi::Zst | Abi::Uninhabited => Val::Zero,
            Abi::Unsized => {
                let message = format!("`{}` has no size", ty.display(self.ctxt.tcx()));
                self.fail(message);
                Val::Zero
            }
        }
    }

    /// Write `value` to `addr`.
    fn store(&mut self, ty: Ty, layout: &Layout, value: Val, addr: Value) {
        match value {
            Val::Zero => {}
            Val::Mem(source) => self.copy(addr, source, layout.size),
            Val::One(word) => {
                self.builder.ins().store(FLAGS, word, addr, 0);
            }
            Val::Two(low, high) => {
                let offset =
                    pair_types(self.ctxt, ty, self.ptr_ty).map_or(8, |(_, _, offset)| offset);
                self.builder.ins().store(FLAGS, low, addr, 0);
                self.builder.ins().store(FLAGS, high, addr, offset as i32);
            }
        }
    }

    /// `word` converted to the type the variable of `local` holds, since an
    /// enum tag is narrower than the integer a `match` reads it into.
    fn fit(&mut self, m: &ModuleCtx<'_, 'pkg>, local: Local, word: Value) -> Value {
        let Abi::Scalar(kind) = self.layout(m, self.body.local(local).ty).abi else {
            return word;
        };
        let target = self.scalar(kind);
        let from = self.builder.func.dfg.value_type(word);
        if from == target || !from.is_int() || !target.is_int() {
            return word;
        }
        if from.bits() > target.bits() {
            self.builder.ins().ireduce(target, word)
        } else {
            self.builder.ins().uextend(target, word)
        }
    }

    fn copy(&mut self, dest: Value, source: Value, size: u64) {
        if size == 0 {
            return;
        }
        if size > COPY_LIMIT {
            let Some((id, sig)) = self.memcpy.clone() else {
                self.fail("`memcpy` is not declared");
                return;
            };
            let fref = crate::import(self.builder.func, id, &sig);
            let len = self.builder.ins().iconst(self.ptr_ty, size as i64);
            self.builder.ins().call(fref, &[dest, source, len]);
            return;
        }
        let mut offset = 0;
        while offset < size {
            let left = size - offset;
            let (width, ty) = if left >= 8 {
                (8, types::I64)
            } else if left >= 4 {
                (4, types::I32)
            } else if left >= 2 {
                (2, types::I16)
            } else {
                (1, types::I8)
            };
            let word = self.builder.ins().load(ty, FLAGS, source, offset as i32);
            self.builder.ins().store(FLAGS, word, dest, offset as i32);
            offset += width;
        }
    }

    fn write_local(&mut self, m: &ModuleCtx<'_, 'pkg>, local: Local, value: Val) {
        let index = local.index();
        if let Some((first, second)) = self.pairs[index] {
            let ty = self.body.local(local).ty;
            let value = match value {
                Val::Mem(addr) => {
                    let layout = self.layout(m, ty);
                    self.load(ty, &layout, addr)
                }
                value => value,
            };
            match value {
                Val::Two(low, high) => {
                    self.builder.def_var(first, low);
                    self.builder.def_var(second, high);
                }
                // The result of a call that never returns.
                Val::Zero => {}
                _ => self.fail("a pair of registers was given another value"),
            }
            return;
        }
        if let Some(var) = self.vars[index] {
            // A local small enough for a register still arrives as the address
            // of a value the aggregate builder made.
            let value = match value {
                Val::Mem(addr) => {
                    let ty = self.body.local(local).ty;
                    let layout = self.layout(m, ty);
                    self.load(ty, &layout, addr)
                }
                other => other,
            };
            if let Val::One(word) = value {
                let word = self.fit(m, local, word);
                self.builder.def_var(var, word);
            }
            return;
        }
        let ty = self.body.local(local).ty;
        let layout = self.layout(m, ty);
        if let Some(addr) = self.local_addr(local) {
            self.store(ty, &layout, value, addr);
        }
    }

    // ---------------------------------------------------------------- places

    fn place_addr(&mut self, m: &mut ModuleCtx<'_, 'pkg>, place: &Place) -> Option<Value> {
        // A pointer held in a variable is dereferenced without a slot.
        let (mut addr, start) = match self.local_addr(place.local) {
            Some(addr) => (addr, 0),
            None if matches!(place.proj.first(), Some(Proj::Deref)) => {
                match self.local_val(m, place.local) {
                    Val::One(pointer) | Val::Two(pointer, _) => (pointer, 1),
                    _ => return None,
                }
            }
            None => return None,
        };
        let mut variant: Option<u32> = None;
        for (index, proj) in place.proj.iter().enumerate().skip(start) {
            let prefix = Place {
                local: place.local,
                proj: place.proj[..index].to_vec(),
            };
            let current = prefix.ty(self.body, self.ctxt);
            match *proj {
                Proj::Deref => {
                    addr = self.builder.ins().load(self.ptr_ty, FLAGS, addr, 0);
                }
                Proj::Field(field) => {
                    let layout = self.layout(m, current);
                    let slot = variant.take().unwrap_or(0);
                    let offset = layout.field(slot, field as usize)?;
                    if offset != 0 {
                        addr = self.builder.ins().iadd_imm_s(addr, offset as i64);
                    }
                }
                Proj::Index(local) => {
                    let element = self.element_size(m, current)?;
                    let value = self.local_val(m, local);
                    let Val::One(index) = value else {
                        self.fail("an index is not a number");
                        return None;
                    };
                    let scaled = self.builder.ins().imul_imm_s(index, element as i64);
                    addr = self.builder.ins().iadd(addr, scaled);
                }
                Proj::ConstIndex(index) => {
                    let element = self.element_size(m, current)?;
                    let offset = index * element;
                    if offset != 0 {
                        addr = self.builder.ins().iadd_imm_s(addr, offset as i64);
                    }
                }
                Proj::Downcast(index) => variant = Some(index),
            }
        }
        Some(addr)
    }

    fn element_size(&mut self, m: &ModuleCtx<'_, 'pkg>, ty: Ty) -> Option<u64> {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Array(inner, _) | TyKind::Slice(inner) => Some(self.layout(m, inner).size),
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => self.element_size(m, inner),
            _ => {
                self.fail("indexing a value that is not an array");
                None
            }
        }
    }

    fn place_val(&mut self, m: &mut ModuleCtx<'_, 'pkg>, place: &Place) -> Val {
        if place.proj.is_empty() {
            return self.local_val(m, place.local);
        }
        if let (Some((value, flag)), [Proj::Field(field)]) =
            (self.pairs[place.local.index()], place.proj.as_slice())
        {
            let var = if *field == 0 { value } else { flag };
            return Val::One(self.builder.use_var(var));
        }
        let ty = place.ty(self.body, self.ctxt);
        let layout = self.layout(m, ty);
        match self.place_addr(m, place) {
            Some(addr) => self.load(ty, &layout, addr),
            None => Val::Zero,
        }
    }

    fn write_place(&mut self, m: &mut ModuleCtx<'_, 'pkg>, place: &Place, value: Val) {
        if place.proj.is_empty() {
            self.write_local(m, place.local, value);
            return;
        }
        let ty = place.ty(self.body, self.ctxt);
        let layout = self.layout(m, ty);
        if let Some(addr) = self.place_addr(m, place) {
            self.store(ty, &layout, value, addr);
        }
    }

    /// The length of a slice or array place.
    fn place_len(&mut self, m: &mut ModuleCtx<'_, 'pkg>, place: &Place) -> Option<Value> {
        let ty = place.ty(self.body, self.ctxt);
        if let TyKind::Array(_, len) = self.ctxt.tcx().kind(ty) {
            let len = self.ctxt.tcx().len_of(len);
            return Some(self.builder.ins().iconst(self.ptr_ty, len as i64));
        }
        // A slice or a `str` behind a pointer carries its length beside it.
        if let TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) = self.ctxt.tcx().kind(ty) {
            if matches!(self.ctxt.tcx().kind(inner), TyKind::Slice(_) | TyKind::Str) {
                if let (true, Val::Two(_, len)) =
                    (place.proj.is_empty(), self.local_val(m, place.local))
                {
                    return Some(len);
                }
                let addr = self.place_addr(m, place)?;
                return Some(self.builder.ins().load(self.ptr_ty, FLAGS, addr, 8));
            }
        }
        let (last, prefix) = place.proj.split_last()?;
        if !matches!(last, Proj::Deref) {
            return None;
        }
        let base = Place {
            local: place.local,
            proj: prefix.to_vec(),
        };
        if base.proj.is_empty() {
            if let Val::Two(_, len) = self.local_val(m, base.local) {
                return Some(len);
            }
        }
        let addr = self.place_addr(m, &base)?;
        Some(self.builder.ins().load(self.ptr_ty, FLAGS, addr, 8))
    }

    fn operand_ty(&self, operand: &Operand) -> Ty {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => place.ty(self.body, self.ctxt),
            Operand::Const(value) => value.ty,
        }
    }

    // ------------------------------------------------------------- statements

    fn stmt(&mut self, m: &mut ModuleCtx<'_, 'pkg>, stmt: &Stmt) {
        match stmt {
            Stmt::Assign(place, rvalue) => {
                if place.proj.is_empty() {
                    if let Rvalue::Use(Operand::Const(constant)) = rvalue {
                        // A function a body only ever calls needs no address, and
                        // taking one leaves a text relocation behind.
                        if matches!(constant.kind, ConstKind::FnItem(..))
                            && self.only_called(place.local)
                        {
                            return;
                        }
                    }
                }
                let ty = place.ty(self.body, self.ctxt);
                let layout = self.layout(m, ty);
                let value = self.rvalue(m, rvalue, ty, &layout);
                self.write_place(m, place, value);
                for addr in std::mem::take(&mut self.heap_temps) {
                    self.libcall(m, FREE, &[addr], types::I8);
                }
            }
            Stmt::StorageLive(_)
            | Stmt::StorageDead(_)
            | Stmt::Mention(_)
            | Stmt::FakeRead(_)
            | Stmt::Ascribe(..)
            | Stmt::Nop => {}
        }
    }

    /// Whether `local` holds a function that is only ever called, never used as
    /// a value.
    fn only_called(&self, local: Local) -> bool {
        let mut mentions = 0;
        let mut callees = 0;
        for block in &self.body.blocks {
            for stmt in &block.stmts {
                let Stmt::Assign(place, rvalue) = stmt else {
                    continue;
                };
                if place.local == local {
                    mentions += 1;
                }
                match rvalue {
                    Rvalue::Use(value)
                    | Rvalue::Repeat(value, _)
                    | Rvalue::UnOp(_, value)
                    | Rvalue::Cast(_, value, _) => {
                        mentions += usize::from(mentions_local(value, local));
                    }
                    Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                        mentions += usize::from(mentions_local(left, local));
                        mentions += usize::from(mentions_local(right, local));
                    }
                    Rvalue::Ref(_, place)
                    | Rvalue::AddrOf(_, place)
                    | Rvalue::Len(place)
                    | Rvalue::Discriminant(place) => {
                        mentions += usize::from(place.local == local);
                    }
                    Rvalue::Aggregate(_, operands) => {
                        for value in operands {
                            mentions += usize::from(mentions_local(value, local));
                        }
                    }
                }
            }
            match &block.term {
                Terminator::Call {
                    func, args, dest, ..
                } => {
                    if mentions_local(func, local) {
                        callees += 1;
                    }
                    for arg in args {
                        mentions += usize::from(mentions_local(arg, local));
                    }
                    mentions += usize::from(dest.local == local);
                }
                Terminator::SwitchInt(value, ..) => {
                    mentions += usize::from(mentions_local(value, local));
                }
                Terminator::Assert { cond, index, .. } => {
                    mentions += usize::from(mentions_local(cond, local));
                    if let Some((at, len)) = index {
                        mentions += usize::from(mentions_local(at, local));
                        mentions += usize::from(mentions_local(len, local));
                    }
                }
                Terminator::Drop { place, .. } => {
                    mentions += usize::from(place.local == local);
                }
                _ => {}
            }
        }
        mentions == 1 && callees > 0
    }

    fn rvalue(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        rvalue: &Rvalue,
        ty: Ty,
        layout: &Layout,
    ) -> Val {
        match rvalue {
            Rvalue::Use(operand) => self.operand(m, operand),
            Rvalue::Ref(_, place) | Rvalue::AddrOf(_, place) => {
                let referent = place.ty(self.body, self.ctxt);
                let referent_layout = self.layout(m, referent);
                let Some(addr) = self.place_addr(m, place) else {
                    return Val::Zero;
                };
                if matches!(referent_layout.abi, Abi::Unsized) {
                    let Some(len) = self.place_len(m, place) else {
                        self.fail("cannot take a reference to an unsized value");
                        return Val::Zero;
                    };
                    Val::Two(addr, len)
                } else {
                    Val::One(addr)
                }
            }
            Rvalue::BinOp(op, left, right) => self.binop(m, *op, left, right, ty),
            Rvalue::CheckedBinOp(op, left, right) => self.checked(m, *op, left, right, ty),
            Rvalue::UnOp(op, operand) => self.unop(m, *op, operand, ty),
            Rvalue::Cast(kind, operand, to) => {
                let from = self.operand_ty(operand);
                let value = self.operand(m, operand);
                self.cast(m, *kind, from, *to, value)
            }
            Rvalue::Aggregate(kind, operands) => self.aggregate(m, kind, operands, layout),
            Rvalue::Repeat(operand, count) => {
                let count = self.ctxt.tcx().len_of(*count);
                self.repeat(m, operand, count, layout)
            }
            Rvalue::Len(place) => {
                if let Some(len) = self.place_len(m, place) {
                    Val::One(len)
                } else {
                    self.fail("cannot compute the length of this value");
                    Val::Zero
                }
            }
            Rvalue::Discriminant(place) => {
                // The tag belongs to the value being matched, not to the
                // integer the tag is read into.
                let ty = place.ty(self.body, self.ctxt);
                let layout = self.layout(m, ty);
                self.discriminant(m, place, &layout)
            }
        }
    }

    fn aggregate(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        kind: &AggKind,
        operands: &[Operand],
        layout: &Layout,
    ) -> Val {
        let addr = self.temp_addr(m, layout);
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
                let tag_layout = layout_of(self.ctxt, *tag_ty);
                if let Abi::Scalar(tag_kind) = tag_layout.abi {
                    let ty = self.scalar(tag_kind);
                    let tag = adt.map_or(0, |adt| self.ctxt.tag(adt, variant as usize));
                    let tag = self.iconst(ty, tag);
                    self.builder
                        .ins()
                        .store(FLAGS, tag, addr, *tag_offset as i32);
                }
            }
            Variants::NullNiche { some_variant } => {
                if operands.is_empty() && *some_variant != variant {
                    let null = self.builder.ins().iconst(self.ptr_ty, 0);
                    self.builder.ins().store(FLAGS, null, addr, 0);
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
                _ => layout.field(variant, index),
            };
            let Some(offset) = offset else {
                self.fail("an aggregate has more fields than its layout");
                return Val::Zero;
            };
            let field_ty = self.operand_ty(operand);
            let field_layout = self.layout(m, field_ty);
            let value = self.operand(m, operand);
            let field_addr = if offset == 0 {
                addr
            } else {
                self.builder.ins().iadd_imm_s(addr, offset as i64)
            };
            self.store(field_ty, &field_layout, value, field_addr);
        }
        Val::Mem(addr)
    }

    /// An array of `count` copies of `operand`: stores for a few, `memset`
    /// for a constant whose bytes are all alike, and a loop otherwise.
    fn repeat(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        operand: &Operand,
        count: u64,
        layout: &Layout,
    ) -> Val {
        const UNROLL: u64 = 8;
        let addr = self.temp_addr(m, layout);
        let ty = self.operand_ty(operand);
        let element = self.layout(m, ty);
        let size = element.size;
        if size == 0 || count == 0 {
            return Val::Mem(addr);
        }
        if let Some(byte) = self.uniform_byte(operand, size) {
            let mut sig = Signature::new(self.call_conv);
            sig.params.extend([
                AbiParam::new(self.ptr_ty),
                AbiParam::new(types::I32),
                AbiParam::new(self.ptr_ty),
            ]);
            sig.returns.push(AbiParam::new(self.ptr_ty));
            let id = m.func_id("memset", &sig, Linkage::Import);
            let fref = crate::import(self.builder.func, id, &sig);
            let fill = self.builder.ins().iconst(types::I32, i64::from(byte));
            let len = self
                .builder
                .ins()
                .iconst(self.ptr_ty, (size * count) as i64);
            self.builder.ins().call(fref, &[addr, fill, len]);
            return Val::Mem(addr);
        }
        let value = self.operand(m, operand);
        if count <= UNROLL {
            for index in 0..count {
                let at = self.builder.ins().iadd_imm_s(addr, (index * size) as i64);
                self.store(ty, &element, value, at);
            }
            return Val::Mem(addr);
        }
        let header = self.builder.create_block();
        let body = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.append_block_param(header, self.ptr_ty);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        self.builder.ins().jump(header, &[zero.into()]);
        self.builder.switch_to_block(header);
        let index = self.builder.block_params(header)[0];
        let more = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, index, count as i64);
        self.builder.ins().brif(more, body, &[], after, &[]);
        self.builder.switch_to_block(body);
        self.builder.seal_block(body);
        let offset = self.builder.ins().imul_imm_s(index, size as i64);
        let at = self.builder.ins().iadd(addr, offset);
        self.store(ty, &element, value, at);
        let next = self.builder.ins().iadd_imm_s(index, 1);
        self.builder.ins().jump(header, &[next.into()]);
        self.builder.seal_block(header);
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
        Val::Mem(addr)
    }

    /// The byte every byte of the constant `operand` (`size` bytes) equals.
    fn uniform_byte(&self, operand: &Operand, size: u64) -> Option<u8> {
        let Operand::Const(constant) = operand else {
            return None;
        };
        let bits: u128 = match &constant.kind {
            ConstKind::Int(bits) => *bits,
            ConstKind::Bool(bit) => u128::from(*bit),
            ConstKind::Char(c) => *c as u128,
            ConstKind::Float(bits)
                if f64::from_bits(*bits) == 0.0 && !f64::from_bits(*bits).is_sign_negative() =>
            {
                0
            }
            _ => return None,
        };
        let size = size.min(16) as u32;
        let mask = if size == 16 {
            u128::MAX
        } else {
            (1u128 << (size * 8)) - 1
        };
        let bits = bits & mask;
        let byte = (bits & 0xff) as u8;
        let pattern = u128::from(byte) * (mask / 0xff);
        (bits == pattern).then_some(byte)
    }

    fn discriminant(&mut self, m: &mut ModuleCtx<'_, 'pkg>, place: &Place, layout: &Layout) -> Val {
        let Some(addr) = self.place_addr(m, place) else {
            return Val::Zero;
        };
        self.discriminant_at(addr, layout)
    }

    /// The tag of the value at `addr`.
    fn discriminant_at(&mut self, addr: Value, layout: &Layout) -> Val {
        match &layout.variants {
            Variants::Single => Val::One(self.builder.ins().iconst(types::I8, 0)),
            Variants::Tagged {
                tag_ty, tag_offset, ..
            } => {
                let tag_layout = layout_of(self.ctxt, *tag_ty);
                let Abi::Scalar(kind) = tag_layout.abi else {
                    self.fail("an enum tag is not a scalar");
                    return Val::Zero;
                };
                let ty = self.scalar(kind);
                Val::One(self.builder.ins().load(ty, FLAGS, addr, *tag_offset as i32))
            }
            Variants::NullNiche { some_variant } => {
                let word = self.builder.ins().load(self.ptr_ty, FLAGS, addr, 0);
                let zero = self.builder.ins().iconst(self.ptr_ty, 0);
                let is_null = self.builder.ins().icmp(IntCC::Equal, word, zero);
                let none = i64::from(*some_variant == 0);
                let empty = self.builder.ins().iconst(types::I8, none);
                let some = self
                    .builder
                    .ins()
                    .iconst(types::I8, i64::from(*some_variant));
                Val::One(self.builder.ins().select(is_null, empty, some))
            }
        }
    }

    fn operand(&mut self, m: &mut ModuleCtx<'_, 'pkg>, operand: &Operand) -> Val {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.place_val(m, place),
            Operand::Const(value) => self.constant(m, value),
        }
    }

    fn constant(&mut self, m: &mut ModuleCtx<'_, 'pkg>, value: &Const) -> Val {
        match &value.kind {
            ConstKind::Int(bits) => {
                let layout = self.layout(m, value.ty);
                let Abi::Scalar(kind) = layout.abi else {
                    self.fail("an integer constant is not a scalar");
                    return Val::Zero;
                };
                let ty = self.scalar(kind);
                Val::One(self.iconst(ty, *bits))
            }
            ConstKind::Float(bits) => {
                let layout = self.layout(m, value.ty);
                let Abi::Scalar(ScalarTy::Float(kind)) = layout.abi else {
                    self.fail("a float constant is not a float");
                    return Val::Zero;
                };
                Val::One(match kind {
                    // The bits are an `f64`'s, whatever the type.
                    FloatTy::F32 => self.builder.ins().f32const(f64::from_bits(*bits) as f32),
                    FloatTy::F64 => self.builder.ins().f64const(f64::from_bits(*bits)),
                })
            }
            ConstKind::Bool(bit) => {
                let word = self.builder.ins().iconst(types::I8, i64::from(*bit));
                Val::One(word)
            }
            ConstKind::Char(c) => {
                let word = self.builder.ins().iconst(types::I32, *c as i64);
                Val::One(word)
            }
            ConstKind::Str(text) => {
                let len = text.as_str().len() as i64;
                let id = m.string_id(text.as_str());
                let addr = self.data_addr(m, id);
                let len = self.builder.ins().iconst(self.ptr_ty, len);
                Val::Two(addr, len)
            }
            ConstKind::Bytes(bytes) => {
                let len = bytes.len() as i64;
                let id = m.blob_id(bytes);
                let addr = self.data_addr(m, id);
                let len = self.builder.ins().iconst(self.ptr_ty, len);
                Val::Two(addr, len)
            }
            ConstKind::Unit | ConstKind::ZeroSized => Val::Zero,
            ConstKind::Param(_) => {
                self.fail("a const parameter reached codegen");
                Val::Zero
            }
            ConstKind::AssocConst(..) => {
                self.fail("an unresolved trait const reached codegen");
                Val::Zero
            }
            ConstKind::FnItem(def, substs) => {
                if self.is_intrinsic(*def) {
                    // An intrinsic has no address to take: a call to it is
                    // lowered in place, and nothing else can use it.
                    return Val::One(self.builder.ins().iconst(self.ptr_ty, 0));
                }
                let symbol = shiba_mono::symbol(self.ctxt, &m.package, *def, substs);
                // A closure body has no declared signature: the constant's type
                // is the `fn` pointer it was coerced to, which is what a call
                // through it uses.
                let sig = if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::Closure {
                    match self.ctxt.tcx().kind(value.ty) {
                        TyKind::FnPtr(inputs, output) => {
                            signature(self.ctxt, &inputs, output, self.ptr_ty, self.call_conv)
                        }
                        _ => None,
                    }
                } else {
                    signature_of_def(self.ctxt, *def, substs, self.ptr_ty, self.call_conv)
                };
                let Some(sig) = sig else {
                    let message = format!("`{symbol}` has no signature");
                    self.fail(message);
                    return Val::Zero;
                };
                // A pointer to a `#[track_caller]` fn has the plain signature.
                if tracked(self.ctxt, *def) {
                    let (id, sig) = m.untracked_shim(*def, substs);
                    let fref = m.func_ref(id, &sig, self.builder.func);
                    return Val::One(self.builder.ins().func_addr(self.ptr_ty, fref));
                }
                let id = m.func_id(&symbol, &sig, Linkage::Import);
                let foreign = self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::ExternFn;
                if let Some(id) = m.func_ptr_id(&symbol, id, foreign) {
                    let pointer = self.data_addr(m, id);
                    return Val::One(self.builder.ins().load(self.ptr_ty, FLAGS, pointer, 0));
                }
                let fref = m.func_ref(id, &sig, self.builder.func);
                Val::One(self.builder.ins().func_addr(self.ptr_ty, fref))
            }
            ConstKind::VtableMethod(..) => {
                self.fail("a vtable method can only be called");
                Val::Zero
            }
            ConstKind::Static(def) => {
                if self.ctxt.pkg().def(*def).kind == shiba_hir::DefKind::ExternStatic {
                    let id = m.foreign_ptr_id(*def);
                    let pointer = self.data_addr(m, id);
                    return Val::One(self.builder.ins().load(self.ptr_ty, FLAGS, pointer, 0));
                }
                let id = m.static_id(*def);
                if let Some(id) = m.static_ptr_id(*def, id) {
                    let pointer = self.data_addr(m, id);
                    return Val::One(self.builder.ins().load(self.ptr_ty, FLAGS, pointer, 0));
                }
                Val::One(self.data_addr(m, id))
            }
            ConstKind::ConstData(def, _) => {
                let id = m.const_data_id(*def);
                Val::One(self.data_addr(m, id))
            }
            // A temporary promoted to `'static` lives in a read-only
            // object of its own.
            ConstKind::Promoted(index) => {
                let Some(promoted) = self.body.promoted.get(*index as usize) else {
                    self.fail("a promoted temporary is missing");
                    return Val::Zero;
                };
                let id = m.promoted_id(promoted.ty, &promoted.value);
                Val::One(self.data_addr(m, id))
            }
        }
    }

    /// An integer constant of type `ty`; `iconst` stops at 64 bits.
    fn iconst(&mut self, ty: Type, bits: u128) -> Value {
        int_const(self.builder, ty, bits)
    }

    fn data_addr(&mut self, _m: &ModuleCtx<'_, 'pkg>, id: DataId) -> Value {
        let global = crate::import_data(self.builder.func, id);
        self.builder.ins().symbol_value(self.ptr_ty, global)
    }

    // -------------------------------------------------------------- operators

    fn num(&self, ty: Ty) -> Num {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Int(_) => Num::Int,
            TyKind::Float(_) => Num::Float,
            _ => Num::Uint,
        }
    }

    fn binop(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        op: BinOp,
        left: &Operand,
        right: &Operand,
        ty: Ty,
    ) -> Val {
        let operand_ty = self.operand_ty(left);
        let num = self.num(operand_ty);
        let a = self.operand(m, left);
        let b = self.operand(m, right);
        let (Val::One(a), Val::One(b)) = (a, b) else {
            self.fail("an operator needs one register per operand");
            return Val::Zero;
        };
        if op == BinOp::Offset {
            let element = match self.ctxt.tcx().kind(ty) {
                TyKind::Ptr(_, inner) | TyKind::Ref(_, _, inner) => self.layout(m, inner).size,
                _ => 0,
            };
            let scaled = self.builder.ins().imul_imm_s(b, element as i64);
            return Val::One(self.builder.ins().iadd(a, scaled));
        }
        if op.is_comparison() {
            let flag = if num == Num::Float {
                let cc = float_cc(op);
                self.builder.ins().fcmp(cc, a, b)
            } else {
                let cc = int_cc(op, num);
                self.builder.ins().icmp(cc, a, b)
            };
            return Val::One(flag);
        }
        let word = match (num, op) {
            (Num::Float, BinOp::Add) => self.builder.ins().fadd(a, b),
            (Num::Float, BinOp::Sub) => self.builder.ins().fsub(a, b),
            (Num::Float, BinOp::Mul) => self.builder.ins().fmul(a, b),
            (Num::Float, BinOp::Div) => self.builder.ins().fdiv(a, b),
            // C `fmod`: the result has the dividend's sign.
            (Num::Float, BinOp::Rem) => {
                let clif = self.builder.func.dfg.value_type(a);
                let name = if clif == types::F32 { "fmodf" } else { "fmod" };
                self.libcall(m, name, &[a, b], clif)
            }
            (Num::Float, _) => {
                // Every float operator is an arm above: `Offset`, the bitwise
                // operators and the comparisons return before this match.
                self.fail("a float has no bitwise operator");
                return Val::Zero;
            }
            (_, BinOp::Add) => self.builder.ins().iadd(a, b),
            (_, BinOp::Sub) => self.builder.ins().isub(a, b),
            (_, BinOp::Mul) => self.builder.ins().imul(a, b),
            (_, BinOp::BitAnd) => self.builder.ins().band(a, b),
            (_, BinOp::BitOr) => self.builder.ins().bor(a, b),
            (_, BinOp::BitXor) => self.builder.ins().bxor(a, b),
            (_, BinOp::Shl) => self.builder.ins().ishl(a, b),
            (Num::Int, BinOp::Shr) => self.builder.ins().sshr(a, b),
            (_, BinOp::Shr) => self.builder.ins().ushr(a, b),
            // The backend has no 128-bit division: compiler-rt/libgcc does.
            (num, BinOp::Div | BinOp::Rem) if self.is_wide(a) => {
                let name = match (num, op) {
                    (Num::Uint, BinOp::Div) => "__udivti3",
                    (Num::Uint, _) => "__umodti3",
                    (_, BinOp::Div) => "__divti3",
                    _ => "__modti3",
                };
                self.libcall(m, name, &[a, b], types::I128)
            }
            (Num::Uint, BinOp::Div) => self.builder.ins().udiv(a, b),
            (Num::Uint, BinOp::Rem) => self.builder.ins().urem(a, b),
            (_, BinOp::Div) => self.builder.ins().sdiv(a, b),
            (_, BinOp::Rem) => self.builder.ins().srem(a, b),
            (_, _) => unreachable!("an operator `binop` has no lowering for"),
        };
        Val::One(word)
    }

    /// An operation whose overflow the caller asserts away, which yields the
    /// result in one register and the overflow flag in another.
    fn checked(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        op: BinOp,
        left: &Operand,
        right: &Operand,
        ty: Ty,
    ) -> Val {
        let operand_ty = self.operand_ty(left);
        let num = self.num(operand_ty);
        let a = self.operand(m, left);
        let b = self.operand(m, right);
        let (Val::One(a), Val::One(b)) = (a, b) else {
            self.fail("a checked operation needs one register per operand");
            return Val::Zero;
        };
        // `overflow-checks = false`: the wrapping op, with a flag that is
        // always false, so the `Assert` after it folds away.
        if !m.overflow_checks {
            let value = match op {
                BinOp::Add => self.builder.ins().iadd(a, b),
                BinOp::Sub => self.builder.ins().isub(a, b),
                BinOp::Mul => self.builder.ins().imul(a, b),
                _ => {
                    self.fail("only `+`, `-` and `*` are checked");
                    return Val::Zero;
                }
            };
            return Val::Two(value, self.iconst(types::I8, 0));
        }
        if self.is_wide(a) {
            return self.checked_wide(num, op, a, b);
        }
        // An unsigned overflow is a comparison, which a branch on it fuses
        // with. A sum wraps iff it is below either operand; testing `b`
        // leaves `a`, often the accumulator, dead after the add.
        let (value, overflow) = match (num, op) {
            (Num::Uint, BinOp::Add) => {
                let sum = self.builder.ins().iadd(a, b);
                (
                    sum,
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, sum, b),
                )
            }
            (Num::Uint, BinOp::Sub) => {
                let difference = self.builder.ins().isub(a, b);
                (
                    difference,
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, a, b),
                )
            }
            // By a constant `c`: overflowed iff `a > MAX / c`, one comparison.
            (Num::Uint, BinOp::Mul) if self.nonzero_constant(b).is_some() => {
                let bits = self.builder.func.dfg.value_type(a).bits();
                let mask = u64::MAX >> (64 - bits);
                let c = self.nonzero_constant(b).map_or(1, |c| c as u64 & mask);
                let product = self.builder.ins().imul(a, b);
                let over =
                    self.builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedGreaterThan, a, (mask / c) as i64);
                (product, over)
            }
            (Num::Uint, BinOp::Mul) => self.builder.ins().umul_overflow(a, b),
            // A nonzero constant step overflows iff the result moves the
            // wrong way, a comparison a branch fuses with.
            (_, BinOp::Add | BinOp::Sub) if self.nonzero_constant(b).is_some() => {
                let up = (self.nonzero_constant(b) > Some(0)) == (op == BinOp::Add);
                let value = if op == BinOp::Add {
                    self.builder.ins().iadd(a, b)
                } else {
                    self.builder.ins().isub(a, b)
                };
                let cc = if up {
                    IntCC::SignedLessThan
                } else {
                    IntCC::SignedGreaterThan
                };
                (value, self.builder.ins().icmp(cc, value, a))
            }
            // Narrower than 64 bits: exact in 64, overflowed iff the result
            // does not sign-extend back, a comparison a branch fuses with.
            (_, BinOp::Add | BinOp::Sub | BinOp::Mul)
                if self.builder.func.dfg.value_type(a).bits() < 64 =>
            {
                let narrow = self.builder.func.dfg.value_type(a);
                let wide_a = self.builder.ins().sextend(types::I64, a);
                let wide_b = self.builder.ins().sextend(types::I64, b);
                let wide = match op {
                    BinOp::Add => self.builder.ins().iadd(wide_a, wide_b),
                    BinOp::Sub => self.builder.ins().isub(wide_a, wide_b),
                    _ => self.builder.ins().imul(wide_a, wide_b),
                };
                let value = self.builder.ins().ireduce(narrow, wide);
                let back = self.builder.ins().sextend(types::I64, value);
                (value, self.builder.ins().icmp(IntCC::NotEqual, wide, back))
            }
            // The high word of a product that fits is the low word's sign.
            (_, BinOp::Mul) => {
                let low = self.builder.ins().imul(a, b);
                let high = self.builder.ins().smulhi(a, b);
                let sign = self.builder.ins().sshr_imm_u(low, 63);
                (low, self.builder.ins().icmp(IntCC::NotEqual, high, sign))
            }
            (_, BinOp::Add) => self.builder.ins().sadd_overflow(a, b),
            (_, BinOp::Sub) => self.builder.ins().ssub_overflow(a, b),
            _ => {
                let _ = ty;
                self.fail("only `+`, `-` and `*` are checked");
                return Val::Zero;
            }
        };
        Val::Two(value, overflow)
    }

    /// `value`'s sign-extended constant when it is a nonzero `iconst`.
    fn nonzero_constant(&self, value: Value) -> Option<i64> {
        let dfg = &self.builder.func.dfg;
        let inst = dfg.value_def(value).inst()?;
        let InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } = dfg.insts[inst]
        else {
            return None;
        };
        let bits = dfg.value_type(value).bits();
        let raw = imm.bits();
        let signed = if bits < 64 {
            (raw << (64 - bits)) >> (64 - bits)
        } else {
            raw
        };
        (signed != 0).then_some(signed)
    }

    fn is_wide(&self, value: Value) -> bool {
        self.builder.func.dfg.value_type(value) == types::I128
    }

    /// Call the compiler-rt/libgcc helper `name`.
    fn libcall(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        name: &str,
        args: &[Value],
        ret: Type,
    ) -> Value {
        if self.call_conv == cranelift_codegen::isa::CallConv::WindowsFastcall {
            return self.libcall_win64(m, name, args, ret);
        }
        let mut sig = Signature::new(self.call_conv);
        for &arg in args {
            let ty = self.builder.func.dfg.value_type(arg);
            sig.params.push(AbiParam::new(ty));
        }
        sig.returns.push(AbiParam::new(ret));
        let id = m.func_id(name, &sig, Linkage::Import);
        let fref = m.func_ref(id, &sig, self.builder.func);
        let call = self.builder.ins().call(fref, args);
        self.builder.inst_results(call)[0]
    }

    /// [`Self::libcall`] under the Win64 convention compiler-rt's helpers use
    /// (as clang and rustc call them): an `i128` argument is passed by
    /// pointer to a copy, and an `i128` result comes back in `xmm0`.
    fn libcall_win64(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        name: &str,
        args: &[Value],
        ret: Type,
    ) -> Value {
        let mut sig = Signature::new(self.call_conv);
        let mut passed = Vec::with_capacity(args.len());
        for &arg in args {
            let ty = self.builder.func.dfg.value_type(arg);
            if ty == types::I128 {
                let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    16,
                    4,
                ));
                self.builder.ins().stack_store(self.ptr_ty, arg, slot, 0);
                passed.push(self.builder.ins().stack_addr(self.ptr_ty, slot, 0));
                sig.params.push(AbiParam::new(self.ptr_ty));
            } else {
                passed.push(arg);
                sig.params.push(AbiParam::new(ty));
            }
        }
        let wide = ret == types::I128;
        sig.returns
            .push(AbiParam::new(if wide { types::I64X2 } else { ret }));
        let id = m.func_id(name, &sig, Linkage::Import);
        let fref = m.func_ref(id, &sig, self.builder.func);
        let call = self.builder.ins().call(fref, &passed);
        let result = self.builder.inst_results(call)[0];
        if wide {
            let flags =
                MemFlagsData::new().with_endianness(cranelift_codegen::ir::Endianness::Little);
            self.builder.ins().bitcast(types::I128, flags, result)
        } else {
            result
        }
    }

    /// A checked `+`, `-` or `*` of 128-bit integers, from operations every
    /// backend supports at that width.
    fn checked_wide(&mut self, num: Num, op: BinOp, a: Value, b: Value) -> Val {
        let zero = self.iconst(types::I128, 0);
        let (value, overflow) = match (num, op) {
            (Num::Uint, BinOp::Add) => {
                let sum = self.builder.ins().iadd(a, b);
                (
                    sum,
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, sum, a),
                )
            }
            (Num::Uint, BinOp::Sub) => {
                let difference = self.builder.ins().isub(a, b);
                (
                    difference,
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, a, b),
                )
            }
            // Signed: the result's sign differs from both operands' (`+`), or
            // from `a`'s when theirs differ (`-`).
            (_, BinOp::Add) => {
                let sum = self.builder.ins().iadd(a, b);
                let x = self.builder.ins().bxor(a, sum);
                let y = self.builder.ins().bxor(b, sum);
                let both = self.builder.ins().band(x, y);
                (
                    sum,
                    self.builder.ins().icmp(IntCC::SignedLessThan, both, zero),
                )
            }
            (_, BinOp::Sub) => {
                let difference = self.builder.ins().isub(a, b);
                let x = self.builder.ins().bxor(a, b);
                let y = self.builder.ins().bxor(a, difference);
                let both = self.builder.ins().band(x, y);
                (
                    difference,
                    self.builder.ins().icmp(IntCC::SignedLessThan, both, zero),
                )
            }
            (Num::Uint, BinOp::Mul) => self.umul_wide(a, b),
            (_, BinOp::Mul) => {
                // The magnitudes' product must stay below 2^127, or reach it
                // exactly for a negative result.
                let neg_a = self.builder.ins().icmp(IntCC::SignedLessThan, a, zero);
                let neg_b = self.builder.ins().icmp(IntCC::SignedLessThan, b, zero);
                let minus_a = self.builder.ins().ineg(a);
                let minus_b = self.builder.ins().ineg(b);
                let abs_a = self.builder.ins().select(neg_a, minus_a, a);
                let abs_b = self.builder.ins().select(neg_b, minus_b, b);
                let (product, over) = self.umul_wide(abs_a, abs_b);
                let negative = self.builder.ins().bxor(neg_a, neg_b);
                let max = self.iconst(types::I128, (1u128 << 127) - 1);
                let min = self.iconst(types::I128, 1u128 << 127);
                let limit = self.builder.ins().select(negative, min, max);
                let past = self
                    .builder
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThan, product, limit);
                let overflow = self.builder.ins().bor(over, past);
                (self.builder.ins().imul(a, b), overflow)
            }
            _ => {
                self.fail("only `+`, `-` and `*` are checked");
                return Val::Zero;
            }
        };
        Val::Two(value, overflow)
    }

    /// The 128-bit product of `a` and `b` and whether it overflowed, from
    /// 64-bit halves.
    fn umul_wide(&mut self, a: Value, b: Value) -> (Value, Value) {
        let (a_low, a_high) = self.builder.ins().isplit(a);
        let (b_low, b_high) = self.builder.ins().isplit(b);
        let a_big = self.builder.ins().icmp_imm_u(IntCC::NotEqual, a_high, 0);
        let b_big = self.builder.ins().icmp_imm_u(IntCC::NotEqual, b_high, 0);
        let both = self.builder.ins().band(a_big, b_big);
        let (one, one_over) = self.builder.ins().umul_overflow(a_high, b_low);
        let (two, two_over) = self.builder.ins().umul_overflow(a_low, b_high);
        let cross = self.builder.ins().iadd(one, two);
        let cross_over = self.builder.ins().icmp(IntCC::UnsignedLessThan, cross, one);
        let low = self.builder.ins().imul(a_low, b_low);
        let carry = self.builder.ins().umulhi(a_low, b_low);
        let high = self.builder.ins().iadd(carry, cross);
        let high_over = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, high, carry);
        let mut overflow = both;
        for flag in [one_over, two_over, cross_over, high_over] {
            overflow = self.builder.ins().bor(overflow, flag);
        }
        (self.builder.ins().iconcat(low, high), overflow)
    }

    fn unop(&mut self, m: &mut ModuleCtx<'_, 'pkg>, op: UnOp, operand: &Operand, ty: Ty) -> Val {
        let num = self.num(ty);
        let value = self.operand(m, operand);
        let Val::One(word) = value else {
            self.fail("an operator needs one register");
            return Val::Zero;
        };
        Val::One(match (op, num) {
            (UnOp::Neg, Num::Float) => self.builder.ins().fneg(word),
            (UnOp::Neg, _) => self.builder.ins().ineg(word),
            (UnOp::Not, Num::Float) => {
                self.fail("`!` does not apply to floats");
                return Val::Zero;
            }
            (UnOp::Not, _) => {
                if matches!(self.ctxt.tcx().kind(ty), TyKind::Bool) {
                    let one = self.builder.ins().iconst(types::I8, 1);
                    self.builder.ins().bxor(word, one)
                } else {
                    self.builder.ins().bnot(word)
                }
            }
        })
    }

    fn cast(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        kind: CastKind,
        from: Ty,
        to: Ty,
        value: Val,
    ) -> Val {
        if kind == CastKind::Unsize {
            return self.unsize(m, from, to, value);
        }
        // A fat pointer cast to a thin one keeps its data word.
        let value = match value {
            Val::Two(data, _)
                if matches!(kind, CastKind::PtrToPtr | CastKind::PtrToInt)
                    && matches!(self.layout(m, to).abi, Abi::Scalar(_)) =>
            {
                Val::One(data)
            }
            value => value,
        };
        let Val::One(word) = value else {
            return value;
        };
        let target = match self.layout(m, to).abi {
            Abi::Scalar(scalar) => self.scalar(scalar),
            _ => self.ptr_ty,
        };
        let source = match self.layout(m, from).abi {
            Abi::Scalar(scalar) => self.scalar(scalar),
            _ => self.ptr_ty,
        };
        let num = self.num(from);
        let word = match kind {
            CastKind::IntToInt => {
                let (from_bits, to_bits) = (source.bits(), target.bits());
                if from_bits == to_bits {
                    word
                } else if from_bits > to_bits {
                    self.builder.ins().ireduce(target, word)
                } else if num == Num::Int {
                    self.builder.ins().sextend(target, word)
                } else {
                    self.builder.ins().uextend(target, word)
                }
            }
            CastKind::IntToFloat if source == types::I128 => {
                let name = match (num, target == types::F32) {
                    (Num::Int, true) => "__floattisf",
                    (Num::Int, false) => "__floattidf",
                    (_, true) => "__floatuntisf",
                    (_, false) => "__floatuntidf",
                };
                self.libcall(m, name, &[word], target)
            }
            CastKind::FloatToInt if target == types::I128 => {
                let signed = self.num(to) == Num::Int;
                self.float_to_wide(m, word, signed)
            }
            CastKind::IntToFloat => {
                if num == Num::Int {
                    self.builder.ins().fcvt_from_sint(target, word)
                } else {
                    self.builder.ins().fcvt_from_uint(target, word)
                }
            }
            // Saturating, as in Rust: NaN is 0, out of range clamps. Cranelift's
            // x64 backend has no 8/16-bit saturating conversion (it hits an
            // `unreachable!`), so those go through i32 and clamp: every u8, u16,
            // i8 and i16 bound fits an i32.
            CastKind::FloatToInt if target.bits() < 32 => {
                let wide = self.builder.ins().fcvt_to_sint_sat(types::I32, word);
                let (lo, hi) = if self.num(to) == Num::Int {
                    (
                        -(1i64 << (target.bits() - 1)),
                        (1i64 << (target.bits() - 1)) - 1,
                    )
                } else {
                    (0, (1i64 << target.bits()) - 1)
                };
                let lo = self.builder.ins().iconst(types::I32, lo);
                let hi = self.builder.ins().iconst(types::I32, hi);
                let clamped = self.builder.ins().smax(wide, lo);
                let clamped = self.builder.ins().smin(clamped, hi);
                self.builder.ins().ireduce(target, clamped)
            }
            CastKind::FloatToInt => {
                if self.num(to) == Num::Int {
                    self.builder.ins().fcvt_to_sint_sat(target, word)
                } else {
                    self.builder.ins().fcvt_to_uint_sat(target, word)
                }
            }
            CastKind::FloatToFloat => {
                if source.bits() == target.bits() {
                    word
                } else if source.bits() > target.bits() {
                    self.builder.ins().fdemote(target, word)
                } else {
                    self.builder.ins().fpromote(target, word)
                }
            }
            CastKind::PtrToInt | CastKind::IntToPtr if source.bits() > target.bits() => {
                self.builder.ins().ireduce(target, word)
            }
            CastKind::PtrToInt | CastKind::IntToPtr if source.bits() < target.bits() => {
                self.builder.ins().uextend(target, word)
            }
            CastKind::PtrToPtr | CastKind::PtrToInt | CastKind::IntToPtr | CastKind::FnToPtr => {
                word
            }
            CastKind::Unsize => word,
        };
        Val::One(word)
    }

    /// A float converted to a 128-bit integer, saturating as in Rust: NaN
    /// is 0 and out-of-range values clamp.
    fn float_to_wide(&mut self, m: &mut ModuleCtx<'_, 'pkg>, word: Value, signed: bool) -> Value {
        let float = if self.builder.func.dfg.value_type(word) == types::F32 {
            self.builder.ins().fpromote(types::F64, word)
        } else {
            word
        };
        // [low, high) converts; 2^127 and 2^128 are exact in an `f64`.
        let (low, high, min, max, name) = if signed {
            let max = (1u128 << 127) - 1;
            (
                -1.701_411_834_604_692_3e38,
                1.701_411_834_604_692_3e38,
                1u128 << 127,
                max,
                "__fixdfti",
            )
        } else {
            (0.0, 3.402_823_669_209_385e38, 0, u128::MAX, "__fixunsdfti")
        };
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I128);
        let zero = self.iconst(types::I128, 0);
        let min = self.iconst(types::I128, min);
        let max = self.iconst(types::I128, max);
        let tests = [
            (FloatCC::Unordered, high, zero),
            (FloatCC::LessThan, low, min),
            (FloatCC::GreaterThanOrEqual, high, max),
        ];
        for (cc, bound, value) in tests {
            let next = self.builder.create_block();
            let bound = self.builder.ins().f64const(bound);
            let hit = self.builder.ins().fcmp(cc, float, bound);
            self.builder
                .ins()
                .brif(hit, done, &[value.into()], next, &[]);
            self.builder.switch_to_block(next);
            self.builder.seal_block(next);
        }
        let converted = self.libcall(m, name, &[float], types::I128);
        self.builder.ins().jump(done, &[converted.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    fn unsize(&mut self, m: &mut ModuleCtx<'_, 'pkg>, from: Ty, to: Ty, value: Val) -> Val {
        let inner = |ctxt: &GlobalCtxt<'_>, ty: Ty| match ctxt.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => Some(inner),
            TyKind::Adt(_, substs) if shiba_mono::is_unsize_ptr(ctxt.tcx(), ty) => substs.ty(0),
            _ => None,
        };
        let (Some(source), Some(target)) = (inner(self.ctxt, from), inner(self.ctxt, to)) else {
            self.fail("an unsizing cast needs a pointer");
            return value;
        };
        // A `dyn` to its supertrait's `dyn`: the data word stays, the
        // vtable word is the slot that holds the supertrait's vtable.
        if let (TyKind::Dyn(have, ..), TyKind::Dyn(want, ..)) =
            (self.ctxt.tcx().kind(source), self.ctxt.tcx().kind(target))
        {
            let (data, table) = match value {
                Val::Mem(addr) => (
                    self.builder.ins().load(self.ptr_ty, FLAGS, addr, 0),
                    self.builder.ins().load(self.ptr_ty, FLAGS, addr, 8),
                ),
                Val::Two(data, table) => (data, table),
                value => return value,
            };
            let Some(slot) = shiba_mono::dyn_cast_slot(self.ctxt, &have, &want) else {
                self.fail("a `dyn` upcast to a trait that is no supertrait");
                return Val::Zero;
            };
            let table = match slot {
                Some(slot) => self
                    .builder
                    .ins()
                    .load(self.ptr_ty, FLAGS, table, (slot * 8) as i32),
                None => table,
            };
            let to_layout = self.layout(m, to);
            if matches!(to_layout.abi, Abi::Aggregate) {
                let at = self.temp_addr(m, &to_layout);
                self.builder.ins().store(FLAGS, data, at, 0);
                self.builder.ins().store(FLAGS, table, at, 8);
                return Val::Mem(at);
            }
            return Val::Two(data, table);
        }
        // A `Box` is a struct around its pointer, passed in memory.
        let value = match value {
            Val::Mem(addr) => Val::One(self.builder.ins().load(self.ptr_ty, FLAGS, addr, 0)),
            value => value,
        };
        let Val::One(addr) = value else {
            return value;
        };
        let to_layout = self.layout(m, to);
        if matches!(to_layout.abi, Abi::Aggregate) {
            let Val::Two(data, meta) = self.unsize_words(m, source, target, addr) else {
                return Val::Zero;
            };
            let at = self.temp_addr(m, &to_layout);
            self.builder.ins().store(FLAGS, data, at, 0);
            self.builder.ins().store(FLAGS, meta, at, 8);
            return Val::Mem(at);
        }
        self.unsize_words(m, source, target, addr)
    }

    /// The fat pointer to `source` at `addr`, viewed as `target`.
    fn unsize_words(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        source: Ty,
        target: Ty,
        addr: Value,
    ) -> Val {
        match (self.ctxt.tcx().kind(source), self.ctxt.tcx().kind(target)) {
            (TyKind::Array(_, len), TyKind::Slice(_)) => {
                let len = self.ctxt.tcx().len_of(len);
                let len = self.builder.ins().iconst(self.ptr_ty, len as i64);
                Val::Two(addr, len)
            }
            (_, TyKind::Dyn(bounds, ..)) => {
                if let Some(reference) = bounds.first() {
                    let symbol = shiba_mono::Instance::Vtable(source, reference.clone())
                        .symbol(self.ctxt, &m.package);
                    let id = m.vtable_id(&symbol);
                    if m.broken.is_some() {
                        return Val::Zero;
                    }
                    let table = self.data_addr(m, id);
                    Val::Two(addr, table)
                } else {
                    self.fail("a `dyn` type without a trait");
                    Val::Zero
                }
            }
            _ => {
                // Typeck creates no other unsizing cast: `&[T; N]` to `&[T]`,
                // and `&T` or `&Box<T>` to `&dyn Trait`.
                let tcx = self.ctxt.tcx();
                let (source, target) = (source.display(tcx), target.display(tcx));
                unreachable!("an unsizing cast `codegen` has no lowering for: {source} to {target}")
            }
        }
    }

    // ------------------------------------------------------------ terminators

    fn block(&self, block: BlockId) -> Block {
        self.blocks[block.index()]
    }

    fn terminator(&mut self, m: &mut ModuleCtx<'_, 'pkg>, block: BlockId, term: &Terminator) {
        match term {
            Terminator::Goto(next) => {
                let next = self.block(*next);
                self.builder.ins().jump(next, &[]);
            }
            Terminator::SwitchInt(operand, arms, otherwise) => {
                self.switch(m, operand, arms, *otherwise);
            }
            Terminator::Return => self.emit_return(m),
            Terminator::Unreachable => {
                self.builder.ins().trap(TrapCode::unwrap_user(1));
            }
            Terminator::Call {
                func,
                args,
                dest,
                next,
            } => {
                self.call(m, func, args, dest);
                if self.diverges(block) {
                    self.builder.ins().trap(TrapCode::unwrap_user(1));
                } else {
                    let next = self.block(*next);
                    self.builder.ins().jump(next, &[]);
                }
            }
            Terminator::Drop { place, next, .. } => {
                let ty = place.ty(self.body, self.ctxt);
                // A generic body's drop may be of a type that, substituted, has
                // nothing to drop and so no glue.
                if needs_drop(self.ctxt, ty) {
                    let symbol = glue::symbol(self.ctxt, &m.package, ty);
                    let sig = glue::signature(m);
                    let id = m.func_id(&symbol, &sig, Linkage::Import);
                    let fref = m.func_ref(id, &sig, self.builder.func);
                    if let Some(addr) = self.place_addr(m, place) {
                        self.builder.ins().call(fref, &[addr]);
                    }
                }
                let next = self.block(*next);
                self.builder.ins().jump(next, &[]);
            }
            Terminator::Assert {
                cond,
                expected,
                code,
                index,
                next,
            } => {
                let value = self.operand(m, cond);
                let Val::One(word) = value else {
                    self.fail("an assertion needs one register");
                    return;
                };
                // `brif` tests for non-zero, so the flag branches directly.
                let pass = self.block(*next);
                let fail = self.builder.create_block();
                if *expected {
                    self.builder.ins().brif(word, pass, &[], fail, &[]);
                } else {
                    self.builder.ins().brif(word, fail, &[], pass, &[]);
                }
                self.builder.switch_to_block(fail);
                self.builder.set_cold_block(fail);
                self.builder.seal_block(fail);
                let report = index.as_ref().and_then(|(at, len)| {
                    match (self.operand(m, at), self.operand(m, len)) {
                        (Val::One(at), Val::One(len)) => Some((at, len)),
                        _ => None,
                    }
                });
                self.panic(m, code, report);
            }
        }
    }

    fn switch(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        operand: &Operand,
        arms: &[(u128, BlockId)],
        otherwise: BlockId,
    ) {
        let value = self.operand(m, operand);
        let Val::One(word) = value else {
            self.fail("a switch needs one register");
            return;
        };
        let ty = self.builder.func.dfg.value_type(word);
        let fallback = self.block(otherwise);
        if arms.is_empty() {
            self.builder.ins().jump(fallback, &[]);
            return;
        }
        // Cranelift lays a branch's second target right after it, so the arm
        // (a loop body, an `if`'s `then`) falls through.
        if let [(test, target)] = arms {
            let target = self.block(*target);
            let constant = self.iconst(ty, *test);
            let flag = self.builder.ins().icmp(IntCC::NotEqual, word, constant);
            self.builder.ins().brif(flag, fallback, &[], target, &[]);
            return;
        }
        for (index, (test, target)) in arms.iter().enumerate() {
            let target = self.block(*target);
            let last = index + 1 == arms.len();
            let next = if last {
                fallback
            } else {
                self.builder.create_block()
            };
            let constant = self.iconst(ty, *test);
            let flag = self.builder.ins().icmp(IntCC::Equal, word, constant);
            self.builder.ins().brif(flag, target, &[], next, &[]);
            if !last {
                self.builder.switch_to_block(next);
                self.builder.seal_block(next);
            }
        }
    }

    /// The largest local the body declares, when one is too big to hold.
    pub(crate) fn too_large(&self) -> Option<Span> {
        self.too_large
    }

    fn emit_return(&mut self, m: &mut ModuleCtx<'_, 'pkg>) {
        // A heap-allocated local is freed before the frame goes away.
        let heap = self.heap.clone();
        for (_, addr) in heap {
            self.libcall(m, FREE, &[addr], types::I8);
        }
        let ret = self.body.local(RETURN).ty;
        let layout = self.layout(m, ret);
        if matches!(layout.abi, Abi::Aggregate) && self.sret.is_some() {
            // The caller passed the address to write the result into.
            self.builder.ins().return_(&[]);
            return;
        }
        let value = self.local_val(m, RETURN);
        let words: Vec<Value> = match value {
            Val::Zero => Vec::new(),
            Val::One(word) => vec![word],
            Val::Two(low, high) => vec![low, high],
            Val::Mem(addr) => vec![addr],
        };
        self.builder.ins().return_(&words);
    }

    /// Abort with `code` at the location being translated.
    fn panic(&mut self, m: &mut ModuleCtx<'_, 'pkg>, code: &str, report: Option<(Value, Value)>) {
        let id = m.cstr_id(code);
        let code_ptr = self.data_addr(m, id);
        let id = m.cstr_id("");
        let empty = self.data_addr(m, id);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let (file_ptr, file_len, line, col) = if let Some(var) = self.caller {
            // A `#[track_caller]` body reports its caller's location.
            let own = self.location(m, self.span);
            let caller = self.builder.use_var(var);
            let set = self.builder.ins().icmp_imm_u(IntCC::NotEqual, caller, 0);
            let at = self.builder.ins().select(set, caller, own);
            let file_ptr = self.builder.ins().load(self.ptr_ty, FLAGS, at, 0);
            let file_len = self.builder.ins().load(self.ptr_ty, FLAGS, at, 8);
            let line = self.builder.ins().load(types::I64, FLAGS, at, 16);
            // Plus the word the record's base points at.
            let base = self.builder.ins().load(self.ptr_ty, FLAGS, at, 32);
            let start = self.builder.ins().load(types::I64, FLAGS, base, 0);
            let line = self.builder.ins().iadd(line, start);
            let line = self.builder.ins().ireduce(types::I32, line);
            let col = self.builder.ins().load(types::I64, FLAGS, at, 24);
            let col = self.builder.ins().ireduce(types::I32, col);
            (file_ptr, file_len, line, col)
        } else {
            let (file, line, col, base) = locate(m, self.span);
            let id = m.string_id(&file);
            let file_ptr = self.data_addr(m, id);
            let file_len = self.builder.ins().iconst(self.ptr_ty, file.len() as i64);
            let mut line = self.builder.ins().iconst(types::I32, i64::from(line));
            if let Some(base) = base {
                // The line within the owner, past its base.
                let id = m.line_base_id(Some(&base));
                let at = self.data_addr(m, id);
                let start = self.builder.ins().load(types::I64, FLAGS, at, 0);
                let start = self.builder.ins().ireduce(types::I32, start);
                line = self.builder.ins().iadd(line, start);
            }
            let col = self.builder.ins().iconst(types::I32, i64::from(col));
            (file_ptr, file_len, line, col)
        };
        if let Some((at, len)) = report {
            // Index and length, then the location.
            let mut sig = Signature::new(m.call_conv);
            for _ in 0..4 {
                sig.params.push(AbiParam::new(self.ptr_ty));
            }
            sig.params.push(AbiParam::new(types::I32));
            sig.params.push(AbiParam::new(types::I32));
            let callee = m.func_id(PANIC_INDEX, &sig, Linkage::Import);
            let fref = m.func_ref(callee, &sig, self.builder.func);
            self.builder
                .ins()
                .call(fref, &[at, len, file_ptr, file_len, line, col]);
            self.builder.ins().trap(TrapCode::unwrap_user(1));
            return;
        }
        // `shiba_rt_panic`'s parameters, then the column.
        let mut sig = glue::panic_signature(m);
        sig.params.push(AbiParam::new(types::I32));
        let callee = m.func_id(PANIC_AT, &sig, Linkage::Import);
        let fref = m.func_ref(callee, &sig, self.builder.func);
        let args = [code_ptr, empty, zero, file_ptr, file_len, line, col];
        self.builder.ins().call(fref, &args);
        self.builder.ins().trap(TrapCode::unwrap_user(1));
    }

    /// The address of a `std::panic::Location` record for `span`: the file
    /// as a string, then the line, the column and the address of the word
    /// the line is relative to, each a word.
    fn location(&mut self, m: &mut ModuleCtx<'_, 'pkg>, span: Span) -> Value {
        let (file, line, col, base) = locate(m, span);
        let text = m.string_id(&file);
        let name = format!(
            "_S{}::{{loc}}{}:{line}:{col}{}",
            m.package,
            text.as_u32(),
            base.as_deref().unwrap_or_default()
        );
        let id = if let Some(&id) = m.data.get(&name) {
            id
        } else {
            let id = m.data_id(&name, false);
            let base = m.line_base_id(base.as_deref());
            if m.broken.is_none() {
                let mut bytes = vec![0u8; 40];
                bytes[8..16].copy_from_slice(&(file.len() as u64).to_le_bytes());
                bytes[16..24].copy_from_slice(&u64::from(line).to_le_bytes());
                bytes[24..32].copy_from_slice(&u64::from(col).to_le_bytes());
                let mut desc = DataDescription::new();
                desc.define(bytes.into_boxed_slice());
                desc.set_align(8);
                let target = m.module.declare_data_in_data(text, &mut desc);
                desc.write_data_addr(0, target, 0);
                let base = m.module.declare_data_in_data(base, &mut desc);
                desc.write_data_addr(32, base, 0);
                if let Err(error) = m.module.define_data(id, &desc) {
                    m.fail(format!("cannot write a location: {error}"));
                }
            }
            id
        };
        self.data_addr(m, id)
    }

    /// The constant a callee names, looking through the local that holds it.
    fn callee<'c>(&'c self, func: &'c Operand) -> Option<&'c Const> {
        let place = match func {
            Operand::Const(constant) => return Some(constant),
            Operand::Copy(place) | Operand::Move(place) => place,
        };
        self.body
            .blocks
            .iter()
            .flat_map(|block| &block.stmts)
            .find_map(|stmt| match stmt {
                Stmt::Assign(target, Rvalue::Use(Operand::Const(constant))) => {
                    (target == place).then_some(constant)
                }
                _ => None,
            })
    }

    /// Whether `def` is a `shiba-intrinsic` function the backend lowers.
    fn is_intrinsic(&self, def: shiba_hir::DefId) -> bool {
        self.ctxt
            .fn_sig(def)
            .and_then(|sig| sig.abi)
            .is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
    }

    fn call(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        func: &Operand,
        args: &[Operand],
        dest: &Place,
    ) {
        let ret_ty = dest.ty(self.body, self.ctxt);
        let ret_layout = self.layout(m, ret_ty);
        let mut thin = false;
        let callee = self.callee(func).cloned();
        if let Some(Const {
            kind: ConstKind::FnItem(def, substs),
            ..
        }) = &callee
        {
            let abi = self.ctxt.fn_sig(*def).and_then(|sig| sig.abi);
            if abi.is_some_and(|abi| abi.as_str() == "shiba-intrinsic") {
                let name = self.ctxt.pkg().def(*def).name.as_str().to_string();
                if !self.intrinsic(m, &name, substs, args, dest) {
                    self.fail(format!("the intrinsic `{name}` has no lowering"));
                }
                return;
            }
        }
        // The path to a `#[cold]` call is laid out after the hot code. The
        // entry block cannot be cold (Cranelift rejects it), and a function
        // whose first block reaches a `#[cold]` call is entirely cold anyway.
        if let Some(Const {
            kind: ConstKind::FnItem(def, _),
            ..
        }) = &callee
        {
            if shiba_mono::has_attr(self.ctxt, *def, "cold") {
                if let Some(block) = self.builder.current_block() {
                    if Some(block) != self.blocks.first().copied() {
                        self.builder.set_cold_block(block);
                    }
                }
            }
        }
        let tracked = matches!(
            &callee,
            Some(Const { kind: ConstKind::FnItem(def, _), .. }) if tracked(self.ctxt, *def)
        );
        let (target, sig) = match callee {
            Some(Const {
                kind: ConstKind::FnItem(def, substs),
                ..
            }) => {
                let symbol = shiba_mono::symbol(self.ctxt, &m.package, def, &substs);
                // A closure body has no declared signature: its environment
                // and parameters are the call's arguments.
                let sig = if self.ctxt.pkg().def(def).kind == shiba_hir::DefKind::Closure {
                    let types: Vec<Ty> = args.iter().map(|arg| self.operand_ty(arg)).collect();
                    signature(self.ctxt, &types, ret_ty, self.ptr_ty, self.call_conv)
                } else {
                    signature_of_def(self.ctxt, def, &substs, self.ptr_ty, self.call_conv)
                };
                let Some(sig) = sig else {
                    self.fail(format!("`{symbol}` has no signature"));
                    return;
                };
                let id = m.func_id(&symbol, &sig, Linkage::Import);
                (Target::Func(id), sig)
            }
            Some(Const {
                kind: ConstKind::VtableMethod(_, slot),
                ..
            }) => {
                let Some(receiver) = args.first() else {
                    self.fail("a method call has no receiver");
                    return;
                };
                let value = self.operand(m, receiver);
                let Val::Two(_, table) = value else {
                    self.fail("a `dyn` method needs a fat pointer");
                    return;
                };
                let entry = self
                    .builder
                    .ins()
                    .load(self.ptr_ty, FLAGS, table, (slot * 8) as i32);
                let rest: Vec<Ty> = args
                    .iter()
                    .skip(1)
                    .map(|arg| self.operand_ty(arg))
                    .collect();
                let Some(mut sig) =
                    signature(self.ctxt, &rest, ret_ty, self.ptr_ty, self.call_conv)
                else {
                    self.fail("a method has no signature");
                    return;
                };
                let at = usize::from(matches!(ret_layout.abi, Abi::Aggregate));
                sig.params.insert(at, AbiParam::new(self.ptr_ty));
                thin = true;
                (Target::Ptr(entry), sig)
            }
            _ => {
                let value = self.operand(m, func);
                let Val::One(pointer) = value else {
                    self.fail("the callee is not a pointer");
                    return;
                };
                let types: Vec<Ty> = args.iter().map(|arg| self.operand_ty(arg)).collect();
                let Some(sig) = signature(self.ctxt, &types, ret_ty, self.ptr_ty, self.call_conv)
                else {
                    self.fail("the callee has no signature");
                    return;
                };
                (Target::Ptr(pointer), sig)
            }
        };

        let mut values: Vec<Value> = Vec::new();
        let mut in_place = false;
        if matches!(ret_layout.abi, Abi::Aggregate) {
            let addr = if dest.proj.is_empty() {
                self.local_addr(dest.local)
            } else {
                self.place_addr(m, dest)
            };
            let addr = if let Some(addr) = addr {
                addr
            } else {
                let slot = self.create_slot(&ret_layout);
                self.builder.ins().stack_addr(self.ptr_ty, slot, 0)
            };
            values.push(addr);
            in_place = true;
        }
        for (index, arg) in args.iter().enumerate() {
            let value = self.operand(m, arg);
            if thin && index == 0 {
                match value {
                    Val::Two(data, _) | Val::One(data) | Val::Mem(data) => values.push(data),
                    Val::Zero => {}
                }
                continue;
            }
            match value {
                Val::Zero => {}
                Val::One(word) => values.push(word),
                Val::Two(low, high) => {
                    values.push(low);
                    values.push(high);
                }
                Val::Mem(addr) => values.push(addr),
            }
        }
        if tracked {
            let loc = self.caller_location(m);
            values.push(loc);
        }
        // A mismatch would trip cranelift's own assertion; say where.
        if values.len() != sig.params.len() {
            self.fail(format!(
                "a call passes {} value(s) to a signature of {}",
                values.len(),
                sig.params.len()
            ));
            return;
        }
        let sig_ref = self.builder.func.import_signature(sig.clone());
        let inst = match target {
            Target::Func(id) => {
                let fref = m.func_ref(id, &sig, self.builder.func);
                self.builder.ins().call(fref, &values)
            }
            Target::Ptr(pointer) => self.builder.ins().call_indirect(sig_ref, pointer, &values),
        };
        if in_place {
            return;
        }
        let results = self.builder.inst_results(inst).to_vec();
        let value = match results.len() {
            0 => Val::Zero,
            1 => Val::One(results[0]),
            _ => Val::Two(results[0], results[1]),
        };
        self.write_place(m, dest, value);
    }

    /// A `usize` constant.
    fn usize(&mut self, value: u64) -> Val {
        Val::One(self.builder.ins().iconst(self.ptr_ty, value as i64))
    }

    /// Argument `index` of a call, if it has one.
    fn argument(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        args: &[Operand],
        index: usize,
    ) -> Option<Val> {
        let operand = args.get(index)?;
        Some(self.operand(m, operand))
    }

    /// Call the drop glue in `table`'s drop slot on `data`, unless it is null.
    fn drop_dyn(&mut self, m: &mut ModuleCtx<'_, 'pkg>, data: Value, table: Value) {
        let offset = (shiba_mono::VTABLE_DROP * 8) as i32;
        let glue = self.builder.ins().load(self.ptr_ty, FLAGS, table, offset);
        let call = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.ins().brif(glue, call, &[], after, &[]);
        self.builder.switch_to_block(call);
        self.builder.seal_block(call);
        let sig = self.builder.func.import_signature(glue::signature(m));
        self.builder.ins().call_indirect(sig, glue, &[data]);
        self.builder.ins().jump(after, &[]);
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
    }

    /// Drop the `len` elements of `inner` at `data`, in order.
    /// A panic in one element's glue must still drop the elements
    /// after it. The loop is codegen, not SIR, so it gets its own `REST`
    /// entry, whose state lives in the frame: the data pointer (reached
    /// indirectly), the length, and the next index.
    fn drop_slice(&mut self, m: &mut ModuleCtx<'_, 'pkg>, inner: Ty, data: Value, len: Value) {
        if !needs_drop(self.ctxt, inner) {
            return;
        }
        let size = self.layout(m, inner).size.max(1);
        let symbol = glue::symbol(self.ctxt, &m.package, inner);
        let sig = glue::signature(m);
        let id = m.func_id(&symbol, &sig, Linkage::Import);
        let fref = m.func_ref(id, &sig, self.builder.func);
        let word = self.ptr_ty.bytes();
        let shift = word.trailing_zeros() as u8;
        let sized =
            |size: u32, shift: u8| StackSlotData::new(StackSlotKind::ExplicitSlot, size, shift);
        let data_slot = self.builder.create_sized_stack_slot(sized(word, shift));
        let len_slot = self.builder.create_sized_stack_slot(sized(word, shift));
        let index_slot = self.builder.create_sized_stack_slot(sized(word, shift));
        let flag_slot = self.builder.create_sized_stack_slot(sized(word, shift));
        crate::unwind::flag(self.builder.func, flag_slot);
        // The entry reads these three by frame offset, so promotion
        // must not delete their stores (release builds promote otherwise).
        for slot in [data_slot, len_slot, index_slot] {
            crate::unwind::keep(self.builder.func, slot);
        }
        let delta = |other: StackSlot| other.as_u32() as i32 - data_slot.as_u32() as i32;
        self.extra_entries.push((
            data_slot,
            vec![crate::unwind::Entry {
                base: 0,
                offset: 0,
                flag: delta(flag_slot),
                unless: None,
                kind: crate::unwind::REST | crate::unwind::INDIRECT,
                glue: Some(id),
                size: 0,
                links: Vec::new(),
                sets: Vec::new(),
                rest: Some((size, crate::unwind::Len::Slot(delta(len_slot)))),
                index: Some(delta(index_slot)),
            }],
        ));
        self.builder
            .ins()
            .stack_store(self.ptr_ty, data, data_slot, 0);
        self.builder
            .ins()
            .stack_store(self.ptr_ty, len, len_slot, 0);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        self.builder
            .ins()
            .stack_store(self.ptr_ty, zero, index_slot, 0);
        let one = self.builder.ins().iconst(self.ptr_ty, 1);
        self.builder
            .ins()
            .stack_store(self.ptr_ty, one, flag_slot, 0);
        let header = self.builder.create_block();
        let body = self.builder.create_block();
        let after = self.builder.create_block();
        self.builder.append_block_param(header, self.ptr_ty);
        self.builder.ins().jump(header, &[zero.into()]);
        self.builder.switch_to_block(header);
        let index = self.builder.block_params(header)[0];
        let more = self.builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
        self.builder.ins().brif(more, body, &[], after, &[]);
        self.builder.switch_to_block(body);
        self.builder.seal_block(body);
        let offset = self.builder.ins().imul_imm_s(index, size as i64);
        let at = self.builder.ins().iadd(data, offset);
        // Before the call: a panic in this element's glue leaves the slot
        // naming the next one, which is the first still to drop.
        let next = self.builder.ins().iadd_imm_s(index, 1);
        self.builder
            .ins()
            .stack_store(self.ptr_ty, next, index_slot, 0);
        self.builder.ins().call(fref, &[at]);
        self.builder.ins().jump(header, &[next.into()]);
        self.builder.seal_block(header);
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
        let done = self.builder.ins().iconst(self.ptr_ty, 0);
        self.builder
            .ins()
            .stack_store(self.ptr_ty, done, flag_slot, 0);
    }

    /// Lower a call to a `std::intrinsics` declaration, whose ABI is
    /// `shiba-intrinsic` and whose name picks the operation. Returns `false`
    /// for one this backend does not implement.
    fn intrinsic(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        name: &str,
        substs: &Substs,
        args: &[Operand],
        dest: &Place,
    ) -> bool {
        let tcx = self.ctxt.tcx();
        let argument_ty = |index: usize| substs.tys().nth(index).unwrap_or_else(|| tcx.error());
        let value = match name {
            "size_of" => self.usize(self.layout(m, argument_ty(0)).size),
            "caller_location" => Val::One(self.caller_location(m)),
            "align_of" => self.usize(self.layout(m, argument_ty(0)).align),
            "needs_drop" => {
                let bit = needs_drop(self.ctxt, argument_ty(0));
                Val::One(self.builder.ins().iconst(types::I8, i64::from(bit)))
            }
            "ptr_offset" => {
                let (Some(Val::One(addr)), Some(Val::One(offset))) =
                    (self.argument(m, args, 0), self.argument(m, args, 1))
                else {
                    return false;
                };
                let size = self.layout(m, argument_ty(0)).size;
                let scaled = if size == 1 {
                    offset
                } else {
                    self.builder.ins().imul_imm_s(offset, size as i64)
                };
                Val::One(self.builder.ins().iadd(addr, scaled))
            }
            "ptr_read" => {
                let Some(Val::One(addr)) = self.argument(m, args, 0) else {
                    return false;
                };
                let ty = argument_ty(0);
                let layout = self.layout(m, ty);
                self.load(ty, &layout, addr)
            }
            "ptr_write" => {
                let Some(Val::One(addr)) = self.argument(m, args, 0) else {
                    return false;
                };
                let Some(value) = self.argument(m, args, 1) else {
                    return false;
                };
                let ty = argument_ty(0);
                let layout = self.layout(m, ty);
                self.store(ty, &layout, value, addr);
                Val::Zero
            }
            "slice_len" => match self.argument(m, args, 0) {
                Some(Val::Two(_, len)) => Val::One(len),
                _ => return false,
            },
            "slice_ptr" | "slice_ptr_mut" => match self.argument(m, args, 0) {
                Some(Val::Two(addr, _)) => Val::One(addr),
                _ => return false,
            },
            // A `&str` and a `&[u8]` are the same two words.
            "str_bytes" | "str_from_utf8_unchecked" => match self.argument(m, args, 0) {
                Some(value) => value,
                None => return false,
            },
            "slice_from_raw_parts" | "slice_from_raw_parts_mut" => {
                let (Some(Val::One(addr)), Some(Val::One(len))) =
                    (self.argument(m, args, 0), self.argument(m, args, 1))
                else {
                    return false;
                };
                Val::Two(addr, len)
            }
            "slice_range" | "slice_range_mut" | "str_slice" => {
                let (Some(Val::Two(addr, _)), Some(Val::One(start)), Some(Val::One(end))) = (
                    self.argument(m, args, 0),
                    self.argument(m, args, 1),
                    self.argument(m, args, 2),
                ) else {
                    return false;
                };
                let size = if name == "str_slice" {
                    1
                } else {
                    self.layout(m, argument_ty(0)).size
                };
                let at = if size == 1 {
                    self.builder.ins().iadd(addr, start)
                } else {
                    let offset = self.builder.ins().imul_imm_s(start, size as i64);
                    self.builder.ins().iadd(addr, offset)
                };
                let len = self.builder.ins().isub(end, start);
                Val::Two(at, len)
            }
            "drop_in_place" => {
                match self.argument(m, args, 0) {
                    Some(Val::One(addr)) => {
                        if needs_drop(self.ctxt, argument_ty(0)) {
                            let symbol = glue::symbol(self.ctxt, &m.package, argument_ty(0));
                            let sig = glue::signature(m);
                            let id = m.func_id(&symbol, &sig, Linkage::Import);
                            let fref = m.func_ref(id, &sig, self.builder.func);
                            self.builder.ins().call(fref, &[addr]);
                        }
                    }
                    // A slice drops its elements, a `str` has none.
                    Some(Val::Two(data, len)) => match tcx.kind(argument_ty(0)) {
                        TyKind::Slice(inner) => self.drop_slice(m, inner, data, len),
                        TyKind::Str => {}
                        // A `dyn` value drops through its vtable's glue slot.
                        _ => self.drop_dyn(m, data, len),
                    },
                    _ => return false,
                }
                Val::Zero
            }
            "abort" => {
                let unit = tcx.unit();
                let Some(sig) = signature(self.ctxt, &[], unit, self.ptr_ty, self.call_conv) else {
                    return false;
                };
                let id = m.func_id("abort", &sig, Linkage::Import);
                let fref = m.func_ref(id, &sig, self.builder.func);
                self.builder.ins().call(fref, &[]);
                Val::Zero
            }
            "transmute" => {
                let from = argument_ty(0);
                let to = argument_ty(1);
                let from_layout = self.layout(m, from);
                let to_layout = self.layout(m, to);
                let slot = self.create_slot(&to_layout);
                let addr = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
                let Some(value) = self.argument(m, args, 0) else {
                    return false;
                };
                self.store(from, &from_layout, value, addr);
                self.load(to, &to_layout, addr)
            }
            "discriminant_value" => {
                let Some(Val::One(addr)) = self.argument(m, args, 0) else {
                    return false;
                };
                let layout = self.layout(m, argument_ty(0));
                match self.discriminant_at(addr, &layout) {
                    Val::One(word) => {
                        let signed = matches!(layout.variants, Variants::Tagged { tag_ty, .. }
                            if matches!(tcx.kind(tag_ty), TyKind::Int(_)));
                        Val::One(if self.builder.func.dfg.value_type(word) == types::I128 {
                            word
                        } else if signed {
                            self.builder.ins().sextend(types::I128, word)
                        } else {
                            self.builder.ins().uextend(types::I128, word)
                        })
                    }
                    other => other,
                }
            }
            "type_name" | "type_key" => {
                let text = match name {
                    "type_key" => shiba_mono::type_key(self.ctxt, argument_ty(0)),
                    _ => shiba_types::erase_regions(tcx, argument_ty(0))
                        .display(tcx)
                        .to_string(),
                };
                let id = m.string_id(&text);
                let addr = self.data_addr(m, id);
                let len = self.builder.ins().iconst(self.ptr_ty, text.len() as i64);
                Val::Two(addr, len)
            }
            _ => return self.math_intrinsic(m, name, argument_ty(0), args, dest),
        };
        self.write_place(m, dest, value);
        true
    }
}

impl<'pkg> Func<'_, '_, 'pkg> {
    /// The bit, wrapping, overflow and float intrinsics, generic over the
    /// operand type `ty`.
    fn math_intrinsic(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        name: &str,
        ty: Ty,
        args: &[Operand],
        dest: &Place,
    ) -> bool {
        let num = self.num(ty);
        let Some(Val::One(a)) = self.argument(m, args, 0) else {
            return false;
        };
        let b = match self.argument(m, args, 1) {
            Some(Val::One(word)) => word,
            _ => a,
        };
        let count = |this: &mut Self, word: Value| {
            if this.builder.func.dfg.value_type(word).bits() < 32 {
                this.builder.ins().uextend(types::I32, word)
            } else if this.builder.func.dfg.value_type(word).bits() > 32 {
                this.builder.ins().ireduce(types::I32, word)
            } else {
                word
            }
        };
        let word = match name {
            "int_bitand" => self.builder.ins().band(a, b),
            "int_bitor" => self.builder.ins().bor(a, b),
            "int_bitxor" => self.builder.ins().bxor(a, b),
            "int_bitnot" => self.builder.ins().bnot(a),
            "int_shl" => self.builder.ins().ishl(a, b),
            "int_shr" if num == Num::Int => self.builder.ins().sshr(a, b),
            "int_shr" => self.builder.ins().ushr(a, b),
            "int_wrapping_add" => self.builder.ins().iadd(a, b),
            "int_wrapping_sub" => self.builder.ins().isub(a, b),
            "int_wrapping_mul" => self.builder.ins().imul(a, b),
            "int_count_ones" => {
                let ones = self.builder.ins().popcnt(a);
                count(self, ones)
            }
            "int_leading_zeros" => {
                let zeros = self.builder.ins().clz(a);
                count(self, zeros)
            }
            "int_trailing_zeros" => {
                let zeros = self.builder.ins().ctz(a);
                count(self, zeros)
            }
            "int_add_overflows" if num == Num::Uint => self.builder.ins().uadd_overflow(a, b).1,
            "int_add_overflows" => self.builder.ins().sadd_overflow(a, b).1,
            "int_sub_overflows" if num == Num::Uint => self.builder.ins().usub_overflow(a, b).1,
            "int_sub_overflows" => self.builder.ins().ssub_overflow(a, b).1,
            "int_mul_overflows" if num == Num::Uint => self.builder.ins().umul_overflow(a, b).1,
            "int_mul_overflows" => self.builder.ins().smul_overflow(a, b).1,
            "float_sqrt" => self.builder.ins().sqrt(a),
            "float_floor" => self.builder.ins().floor(a),
            "float_ceil" => self.builder.ins().ceil(a),
            "float_trunc" => self.builder.ins().trunc(a),
            "float_abs" => self.builder.ins().fabs(a),
            _ => return false,
        };
        self.write_place(m, dest, Val::One(word));
        true
    }
}

fn int_cc(op: BinOp, num: Num) -> IntCC {
    match op {
        BinOp::Eq => IntCC::Equal,
        BinOp::Ne => IntCC::NotEqual,
        BinOp::Lt if num == Num::Int => IntCC::SignedLessThan,
        BinOp::Le if num == Num::Int => IntCC::SignedLessThanOrEqual,
        BinOp::Gt if num == Num::Int => IntCC::SignedGreaterThan,
        BinOp::Ge if num == Num::Int => IntCC::SignedGreaterThanOrEqual,
        BinOp::Lt => IntCC::UnsignedLessThan,
        BinOp::Le => IntCC::UnsignedLessThanOrEqual,
        BinOp::Gt => IntCC::UnsignedGreaterThan,
        BinOp::Ge => IntCC::UnsignedGreaterThanOrEqual,
        _ => IntCC::Equal,
    }
}

fn float_cc(op: BinOp) -> cranelift_codegen::ir::condcodes::FloatCC {
    use cranelift_codegen::ir::condcodes::FloatCC;
    match op {
        BinOp::Ne => FloatCC::NotEqual,
        BinOp::Lt => FloatCC::LessThan,
        BinOp::Le => FloatCC::LessThanOrEqual,
        BinOp::Gt => FloatCC::GreaterThan,
        BinOp::Ge => FloatCC::GreaterThanOrEqual,
        _ => FloatCC::Equal,
    }
}

/// Which locals must live in memory rather than a virtual register.
fn needs_slot(body: &Body) -> Vec<bool> {
    let mut slot = vec![false; body.locals.len()];
    for block in &body.blocks {
        for stmt in &block.stmts {
            let Stmt::Assign(dest, rvalue) = stmt else {
                continue;
            };
            mark_place(dest, &mut slot);
            match rvalue {
                Rvalue::Ref(_, place) | Rvalue::AddrOf(_, place) => mark_borrow(place, &mut slot),
                Rvalue::Len(place) => mark_place(place, &mut slot),
                // The tag is read from memory, even when no field is projected.
                Rvalue::Discriminant(place) => mark_whole(place, &mut slot),
                Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                    mark_operand(left, &mut slot);
                    mark_operand(right, &mut slot);
                }
                Rvalue::UnOp(_, value)
                | Rvalue::Cast(_, value, _)
                | Rvalue::Use(value)
                | Rvalue::Repeat(value, _) => {
                    mark_operand(value, &mut slot);
                }
                Rvalue::Aggregate(_, operands) => {
                    for value in operands {
                        mark_operand(value, &mut slot);
                    }
                }
            }
        }
        match &block.term {
            Terminator::SwitchInt(value, ..) => mark_operand(value, &mut slot),
            Terminator::Assert { cond, index, .. } => {
                mark_operand(cond, &mut slot);
                if let Some((at, len)) = index {
                    mark_operand(at, &mut slot);
                    mark_operand(len, &mut slot);
                }
            }
            Terminator::Call {
                func, args, dest, ..
            } => {
                mark_operand(func, &mut slot);
                for arg in args {
                    mark_operand(arg, &mut slot);
                }
                mark_place(dest, &mut slot);
            }
            Terminator::Drop { place, .. } => mark_whole(place, &mut slot),
            _ => {}
        }
    }
    slot
}

/// The locals that only ever hold a checked operation's result and are only
/// read field by field, which can live in two variables.
fn checked_pairs(body: &Body) -> Vec<bool> {
    let mut pair = vec![false; body.locals.len()];
    for block in &body.blocks {
        for stmt in &block.stmts {
            if let Stmt::Assign(dest, Rvalue::CheckedBinOp(..)) = stmt {
                if dest.proj.is_empty() {
                    pair[dest.local.index()] = true;
                }
            }
        }
    }
    // Any other use of the local disqualifies it.
    let mut bad = vec![false; body.locals.len()];
    let field = |place: &Place| matches!(place.proj.as_slice(), [Proj::Field(0 | 1)]);
    let operand = |value: &Operand, bad: &mut Vec<bool>| {
        if let Operand::Copy(place) | Operand::Move(place) = value {
            if !field(place) {
                bad[place.local.index()] = true;
            }
        }
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            let Stmt::Assign(dest, rvalue) = stmt else {
                continue;
            };
            if !matches!(rvalue, Rvalue::CheckedBinOp(..)) || !dest.proj.is_empty() {
                bad[dest.local.index()] = true;
            }
            match rvalue {
                Rvalue::Use(value)
                | Rvalue::Repeat(value, _)
                | Rvalue::UnOp(_, value)
                | Rvalue::Cast(_, value, _) => {
                    operand(value, &mut bad);
                }
                Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                    operand(left, &mut bad);
                    operand(right, &mut bad);
                }
                Rvalue::Aggregate(_, values) => {
                    for value in values {
                        operand(value, &mut bad);
                    }
                }
                Rvalue::Ref(_, place)
                | Rvalue::AddrOf(_, place)
                | Rvalue::Len(place)
                | Rvalue::Discriminant(place) => bad[place.local.index()] = true,
            }
        }
        match &block.term {
            Terminator::SwitchInt(value, ..) => operand(value, &mut bad),
            Terminator::Assert { cond, index, .. } => {
                operand(cond, &mut bad);
                if let Some((at, len)) = index {
                    operand(at, &mut bad);
                    operand(len, &mut bad);
                }
            }
            Terminator::Call {
                func, args, dest, ..
            } => {
                operand(func, &mut bad);
                for arg in args {
                    operand(arg, &mut bad);
                }
                bad[dest.local.index()] = true;
            }
            Terminator::Drop { place, .. } => bad[place.local.index()] = true,
            _ => {}
        }
    }
    pair.iter()
        .zip(bad)
        .map(|(&pair, bad)| pair && !bad)
        .collect()
}

fn mentions_local(operand: &Operand, local: Local) -> bool {
    match operand {
        Operand::Copy(place) | Operand::Move(place) => place.local == local,
        Operand::Const(_) => false,
    }
}

/// A projection needs the local's address, unless it starts by following the
/// pointer the local holds.
fn mark_place(place: &Place, slot: &mut [bool]) {
    if !place.proj.is_empty() && !matches!(place.proj[0], Proj::Deref) {
        slot[place.local.index()] = true;
    }
}

/// Borrowing through the pointer a local holds needs no slot for the local.
fn mark_borrow(place: &Place, slot: &mut [bool]) {
    if !matches!(place.proj.first(), Some(Proj::Deref)) {
        slot[place.local.index()] = true;
    }
}

fn mark_whole(place: &Place, slot: &mut [bool]) {
    slot[place.local.index()] = true;
}

fn mark_operand(operand: &Operand, slot: &mut [bool]) {
    if let Operand::Copy(place) | Operand::Move(place) = operand {
        mark_place(place, slot);
    }
}

/// The file ([`SourceMap::panic_path`]), line and column `span` starts at,
/// or nothing for a span with no source. Under a line base, the line
/// is relative to the base the symbol names.
fn locate(m: &ModuleCtx<'_, '_>, span: Span) -> (String, u32, u32, Option<String>) {
    if span.is_dummy() || span.file.0 as usize >= m.sources.files().len() {
        return (String::new(), 0, 0, None);
    }
    let loc = m.sources.lookup(span);
    let file = m.sources.panic_path(span.file);
    match m.sources.line_base(span) {
        Some(base) => (
            file,
            loc.line.saturating_sub(base.line),
            loc.col,
            Some(base.symbol.clone()),
        ),
        None => (file, loc.line, loc.col, None),
    }
}

/// The integer constant `bits` of type `ty`.
pub(crate) fn int_const(builder: &mut FunctionBuilder<'_>, ty: Type, bits: u128) -> Value {
    if ty.bits() <= 64 {
        return builder.ins().iconst(ty, bits as u64 as i64);
    }
    let low = builder.ins().iconst(types::I64, bits as u64 as i64);
    let high = builder.ins().iconst(types::I64, (bits >> 64) as u64 as i64);
    builder.ins().iconcat(low, high)
}
