//! Drop glue: the function that releases a value and everything it owns.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    types, AbiParam, Block, InstBuilder, MemFlagsData, Signature, StackSlot, StackSlotData,
    StackSlotKind, Value,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{Linkage, Module};
use shiba_borrowck::{drop_method, needs_drop};
use shiba_hir::DefId;
use shiba_mono::{layout_of, Abi, Variants};
use shiba_typeck::{AdtKind, GlobalCtxt};
use shiba_types::{Substs, Ty, TyKind};

use crate::abi::{scalar_type, signature_of_def};
use crate::ModuleCtx;

/// Field access, which the backend treats as unaligned.
const FLAGS: MemFlagsData = MemFlagsData::new();

/// How deeply drop glue inlines a type before calling the glue of the rest.
const DEPTH_LIMIT: u32 = 12;

/// How many array elements drop glue unrolls before it loops.
const ARRAY_LIMIT: u64 = 8;

/// The symbol of the function that drops a value of `ty`.
pub(crate) fn symbol(ctxt: &GlobalCtxt<'_>, package: &str, ty: Ty) -> String {
    shiba_mono::Instance::DropGlue(ty).symbol(ctxt, package)
}

/// The signature of a drop function: one pointer, no result.
pub(crate) fn signature(m: &ModuleCtx<'_, '_>) -> Signature {
    let mut sig = Signature::new(m.call_conv);
    sig.params.push(AbiParam::new(m.ptr_ty));
    sig
}

/// The signature of the runtime's panic entry point: the code as a C string,
/// then the message, the file and the line.
pub(crate) fn panic_signature(m: &ModuleCtx<'_, '_>) -> Signature {
    let mut sig = Signature::new(m.call_conv);
    for _ in 0..5 {
        sig.params.push(AbiParam::new(m.ptr_ty));
    }
    sig.params.push(AbiParam::new(types::I32));
    sig
}

/// Emit the drop function for `ty`.
pub(crate) fn define(m: &mut ModuleCtx<'_, '_>, ty: Ty) {
    let name = symbol(m.ctxt, &m.package, ty);
    let sig = signature(m);
    let id = m.func_id(&name, &sig, Linkage::Local);
    if m.broken.is_some() {
        return;
    }
    let mut ctx = cranelift_codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = cranelift_codegen::ir::UserFuncName::user(0, id.as_u32());
    let mut holder = FunctionBuilderContext::new();
    let cfg = m.module.target_config();
    let failure = {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut holder);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        let addr = builder.block_params(entry)[0];
        // A table when a panic can find a field still to drop: the
        // value's address in a slot, a flag per such field.
        let held = pending(m, ty, 0).then(|| {
            let word = m.ptr_ty.bytes();
            let shift = word.trailing_zeros() as u8;
            let data = StackSlotData::new(StackSlotKind::ExplicitSlot, word, shift);
            let held = builder.create_sized_stack_slot(data);
            builder.ins().stack_store(m.ptr_ty, addr, held, 0);
            held
        });
        let mut walker = Walker {
            ctxt: m.ctxt,
            ptr_ty: m.ptr_ty,
            call_conv: m.call_conv,
            builder: &mut builder,
            failure: None,
            held,
            entries: Vec::new(),
            order: 0,
            flags: Vec::new(),
        };
        walker.walk(m, ty, addr, 0, Some(0));
        let failure = walker.failure.take();
        let mut entries = std::mem::take(&mut walker.entries);
        let flags = std::mem::take(&mut walker.flags);
        drop(walker);
        // Clear on entry: a nested part's flag is set only once its owner's
        // drop starts, and a panic before must not read a stale one.
        let mut pos = FuncCursor::new(builder.func);
        if let Some(first) = pos.func.layout.first_inst(entry) {
            pos.goto_inst(first);
            for flag in flags {
                let zero = pos.ins().iconst(types::I8, 0);
                pos.ins().stack_store(m.ptr_ty, zero, flag, 0);
            }
        }
        if let Some(held) = held {
            // Dropped in the order the glue reaches them.
            entries.sort_by_key(|(order, _)| *order);
            let entries = entries.into_iter().map(|(_, entry)| entry).collect();
            crate::unwind::anchor(m, builder.func, held, entries);
        }
        builder.ins().return_(&[]);
        builder.finalize(cfg);
        failure
    };
    if let Some(text) = failure {
        m.fail(text);
        return;
    }
    // Held back like any body, so a small glue inlines into its callers.
    if m.optimize {
        m.built.push((id, ctx.func));
        return;
    }
    if let Err(error) = m.module.define_function(id, &mut ctx) {
        let message = format!("cannot define the drop glue of a value: {error}");
        m.fail(message);
        return;
    }
    if let Some(code) = ctx.compiled_code() {
        crate::unwind::record(m, id, code.buffer.data().len(), code.buffer.frame_layout());
    }
}

/// The droppable parts glue drops one by one, by offset: a struct's
/// or tuple's fields, an unrolled array's elements, a closure's captures.
fn parts(m: &mut ModuleCtx<'_, '_>, ty: Ty) -> Vec<(Ty, u64)> {
    let tcx = m.ctxt.tcx();
    let layout = m.layout(ty);
    let items: Vec<(Ty, Option<u64>)> = match tcx.kind(ty) {
        TyKind::Adt(def, substs) => match m.ctxt.adt_def(def) {
            Some(adt) if matches!(adt.kind, AdtKind::Struct(_)) => adt
                .variants
                .first()
                .map(|variant| {
                    variant
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(index, field)| {
                            (m.ctxt.field_ty(field, &substs), layout.field(0, index))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        TyKind::Tuple(items) => items
            .iter()
            .enumerate()
            .map(|(index, &item)| (item, layout.field(0, index)))
            .collect(),
        TyKind::Array(inner, len) => {
            let size = m.layout(inner).size;
            let len = tcx.len_of(len);
            if len <= ARRAY_LIMIT {
                (0..len).map(|index| (inner, Some(index * size))).collect()
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|(item, offset)| Some((item, offset?)))
        .filter(|&(item, _)| needs_drop(m.ctxt, item))
        .collect()
}

/// The droppable fields of one variant, by offset.
fn payload(
    m: &mut ModuleCtx<'_, '_>,
    layout: &shiba_mono::Layout,
    variant: &shiba_typeck::VariantDef,
    index: u32,
    substs: &Substs,
) -> Vec<(Ty, u64)> {
    variant
        .fields
        .iter()
        .enumerate()
        .filter_map(|(at, field)| Some((m.ctxt.field_ty(field, substs), layout.field(index, at)?)))
        .filter(|&(field, _)| needs_drop(m.ctxt, field))
        .collect()
}

/// Whether glue calls the glue of `ty`, `depth` levels in, not inlines it.
fn calls(ctxt: &GlobalCtxt<'_>, ty: Ty, depth: u32) -> bool {
    depth > DEPTH_LIMIT || depth > 0 && !shiba_mono::glue_inlines(ctxt, ty)
}

/// Whether a panic in `ty`'s glue can find a part still to drop: one
/// after another droppable part, or after the type's own `Drop::drop`.
fn pending(m: &mut ModuleCtx<'_, '_>, ty: Ty, depth: u32) -> bool {
    if calls(m.ctxt, ty, depth) || !needs_drop(m.ctxt, ty) {
        return false;
    }
    let tcx = m.ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Adt(def, substs) => {
            let Some(adt) = m.ctxt.adt_def(def) else {
                return false;
            };
            if matches!(adt.kind, AdtKind::Enum) {
                let layout = m.layout(ty);
                let first = usize::from(drop_method(m.ctxt, def).is_none());
                return adt.variants.iter().enumerate().any(|(index, variant)| {
                    let fields: Vec<Ty> = variant
                        .fields
                        .iter()
                        .enumerate()
                        .filter(|(at, _)| layout.field(index as u32, *at).is_some())
                        .map(|(_, field)| m.ctxt.field_ty(field, &substs))
                        .filter(|&field| needs_drop(m.ctxt, field))
                        .collect();
                    fields.len() > first
                        || fields.into_iter().any(|field| pending(m, field, depth + 1))
                });
            }
            let parts = parts(m, ty);
            let first = usize::from(drop_method(m.ctxt, def).is_none());
            parts.len() > first
                || parts
                    .into_iter()
                    .any(|(part, _)| pending(m, part, depth + 1))
        }
        TyKind::Closure(_, substs) => substs.ty(0).is_some_and(|env| pending(m, env, depth + 1)),
        TyKind::Array(inner, len) => {
            let len = tcx.len_of(len);
            if len > ARRAY_LIMIT {
                // The loop's entry drops the elements after the one
                // that panics.
                needs_drop(m.ctxt, inner)
            } else {
                let parts = parts(m, ty);
                parts.len() > 1
                    || parts
                        .into_iter()
                        .any(|(part, _)| pending(m, part, depth + 1))
            }
        }
        _ => {
            let parts = parts(m, ty);
            parts.len() > 1
                || parts
                    .into_iter()
                    .any(|(part, _)| pending(m, part, depth + 1))
        }
    }
}

/// The state of one drop function under construction.
struct Walker<'a, 'b, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    ptr_ty: cranelift_codegen::ir::Type,
    call_conv: cranelift_codegen::isa::CallConv,
    builder: &'a mut FunctionBuilder<'b>,
    failure: Option<String>,
    /// The slot holding the value's address, when glue has a table.
    held: Option<StackSlot>,
    /// Its entries, by the order the glue reaches each part.
    entries: Vec<(usize, crate::unwind::Entry)>,
    order: usize,
    /// Every flag slot, cleared on entry.
    flags: Vec<StackSlot>,
}

impl<'pkg> Walker<'_, '_, 'pkg> {
    /// Drop the value of `ty` at `addr`, `at` bytes into the glue's value
    /// when that is known (not in a loop).
    fn walk(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        ty: Ty,
        addr: Value,
        depth: u32,
        at: Option<u64>,
    ) {
        if !needs_drop(self.ctxt, ty) {
            return;
        }
        if calls(self.ctxt, ty, depth) {
            let name = symbol(self.ctxt, &m.package, ty);
            let sig = signature(m);
            let id = m.func_id(&name, &sig, Linkage::Local);
            if m.glues.insert(name) {
                m.extra_glues.push(ty);
            }
            let fref = m.func_ref(id, &sig, self.builder.func);
            self.builder.ins().call(fref, &[addr]);
            return;
        }
        let tcx = m.ctxt.tcx();
        match tcx.kind(ty) {
            TyKind::Adt(def, substs) => {
                let Some(adt) = m.ctxt.adt_def(def) else {
                    if let Some(method) = drop_method(m.ctxt, def) {
                        self.call(m, method, &substs, addr);
                    }
                    return;
                };
                match adt.kind {
                    AdtKind::Struct(_) => {
                        let fields = parts(m, ty);
                        // A panic in `Drop::drop` drops every field.
                        let method = drop_method(m.ctxt, def);
                        let flags = self.pend(m, &fields, usize::from(method.is_none()), at);
                        // `Drop::drop` first, then the fields (SPEC §4.4).
                        if let Some(method) = method {
                            self.call(m, method, &substs, addr);
                        }
                        self.parts(m, &fields, &flags, addr, depth, at);
                    }
                    AdtKind::Enum => {
                        // The variant is read before `Drop::drop` runs,
                        // so a panic in it still drops the live payload.
                        let method = drop_method(m.ctxt, def);
                        self.enumeration(m, def, &substs, ty, addr, depth, at, method);
                    }
                }
            }
            TyKind::Tuple(_) => {
                let fields = parts(m, ty);
                let flags = self.pend(m, &fields, 1, at);
                self.parts(m, &fields, &flags, addr, depth, at);
            }
            TyKind::Array(inner, len) => {
                let size = m.layout(inner).size;
                let len = m.ctxt.tcx().len_of(len);
                if len <= ARRAY_LIMIT {
                    let fields = parts(m, ty);
                    let flags = self.pend(m, &fields, 1, at);
                    self.parts(m, &fields, &flags, addr, depth, at);
                } else {
                    self.each(m, inner, size, len, addr, depth, at);
                }
            }
            TyKind::Closure(_, substs) => {
                if let Some(env) = substs.ty(0) {
                    self.walk(m, env, addr, depth + 1, at);
                }
            }
            _ => {}
        }
    }

    /// Set a flag for each of `fields` from `from` on, a table entry
    /// dropping it from the glue's value, when its place is known there.
    fn pend(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        fields: &[(Ty, u64)],
        from: usize,
        at: Option<u64>,
    ) -> Vec<Option<(StackSlot, usize)>> {
        let mut flags = vec![None; fields.len()];
        let (Some(held), Some(at)) = (self.held, at) else {
            return flags;
        };
        for (index, &(field, offset)) in fields.iter().enumerate().skip(from) {
            let Ok(link) = u32::try_from(at + offset) else {
                continue;
            };
            let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 1, 0);
            let flag = self.builder.create_sized_stack_slot(data);
            crate::unwind::flag(self.builder.func, flag);
            self.flags.push(flag);
            let one = self.builder.ins().iconst(types::I8, 1);
            self.builder.ins().stack_store(self.ptr_ty, one, flag, 0);
            let name = symbol(self.ctxt, &m.package, field);
            let sig = signature(m);
            let glue = m.func_id(&name, &sig, Linkage::Local);
            if m.glues.insert(name) {
                m.extra_glues.push(field);
            }
            let entry = crate::unwind::Entry {
                base: 0,
                offset: 0,
                flag: flag.as_u32() as i32 - held.as_u32() as i32,
                unless: None,
                kind: 0,
                glue: Some(glue),
                size: 0,
                links: vec![link],
                sets: Vec::new(),
                rest: None,
                index: None,
            };
            flags[index] = Some((flag, self.entries.len()));
            self.entries.push((usize::MAX, entry));
        }
        flags
    }

    /// Drop `fields` in order, each clearing its flag as its drop starts.
    fn parts(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        fields: &[(Ty, u64)],
        flags: &[Option<(StackSlot, usize)>],
        addr: Value,
        depth: u32,
        at: Option<u64>,
    ) {
        for (&(field, offset), flag) in fields.iter().zip(flags) {
            if let Some((flag, entry)) = *flag {
                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().stack_store(self.ptr_ty, zero, flag, 0);
                self.entries[entry].0 = self.order;
            }
            self.order += 1;
            let place = self.offset(addr, offset);
            self.walk(m, field, place, depth + 1, at.map(|at| at + offset));
        }
    }

    /// The entry that drops an array's elements from the live index on
    /// when one of them panics: its flag, the slot holding that index, and
    /// where the entry sits in `self.entries`.
    fn rest(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        inner: Ty,
        size: u64,
        len: u64,
        at: Option<u64>,
    ) -> Option<(StackSlot, StackSlot, usize)> {
        let held = self.held?;
        let link = u32::try_from(at?).ok()?;
        let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 1, 0);
        let flag = self.builder.create_sized_stack_slot(data);
        crate::unwind::flag(self.builder.func, flag);
        self.flags.push(flag);
        let word = self.ptr_ty.bytes();
        let data = StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            word,
            word.trailing_zeros() as u8,
        );
        let index = self.builder.create_sized_stack_slot(data);
        let name = symbol(self.ctxt, &m.package, inner);
        let sig = signature(m);
        let glue = m.func_id(&name, &sig, Linkage::Local);
        if m.glues.insert(name) {
            m.extra_glues.push(inner);
        }
        let entry = crate::unwind::Entry {
            base: 0,
            offset: 0,
            flag: flag.as_u32() as i32 - held.as_u32() as i32,
            unless: None,
            kind: crate::unwind::REST,
            glue: Some(glue),
            size: 0,
            links: vec![link],
            sets: Vec::new(),
            rest: Some((size, crate::unwind::Len::Const(len))),
            index: Some(index.as_u32() as i32 - held.as_u32() as i32),
        };
        let place = self.entries.len();
        self.entries.push((usize::MAX, entry));
        Some((flag, index, place))
    }

    /// Drop `len` elements of `inner` from `addr` in a loop.
    #[allow(clippy::too_many_arguments)]
    fn each(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        inner: Ty,
        size: u64,
        len: u64,
        addr: Value,
        depth: u32,
        at: Option<u64>,
    ) {
        // A panic in element `i` drops the elements after it, so the
        // loop keeps the next index in a slot its entry reads.
        let rest = self.rest(m, inner, size, len, at);
        if let Some((flag, _, entry)) = rest {
            let one = self.builder.ins().iconst(types::I8, 1);
            self.builder.ins().stack_store(self.ptr_ty, one, flag, 0);
            self.entries[entry].0 = self.order;
            self.order += 1;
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
            .icmp_imm_u(IntCC::UnsignedLessThan, index, len as i64);
        self.builder.ins().brif(more, body, &[], after, &[]);
        self.builder.switch_to_block(body);
        self.builder.seal_block(body);
        let offset = self.builder.ins().imul_imm_s(index, size as i64);
        let at = self.builder.ins().iadd(addr, offset);
        let next = self.builder.ins().iadd_imm_s(index, 1);
        if let Some((_, slot, _)) = rest {
            self.builder.ins().stack_store(self.ptr_ty, next, slot, 0);
        }
        self.walk(m, inner, at, depth + 1, None);
        self.builder.ins().jump(header, &[next.into()]);
        self.builder.seal_block(header);
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
        if let Some((flag, _, _)) = rest {
            let zero = self.builder.ins().iconst(types::I8, 0);
            self.builder.ins().stack_store(self.ptr_ty, zero, flag, 0);
        }
    }

    /// Drop an enum's payload, which the tag selects.
    ///
    /// The type's own `drop` runs here, per variant, so the tag is read
    /// first and a panic in it still drops the live payload.
    #[allow(clippy::too_many_arguments)]
    fn enumeration(
        &mut self,
        m: &mut ModuleCtx<'_, 'pkg>,
        def: DefId,
        substs: &Substs,
        ty: Ty,
        addr: Value,
        depth: u32,
        at: Option<u64>,
        method: Option<DefId>,
    ) {
        let Some(adt) = m.ctxt.adt_def(def) else {
            return;
        };
        if adt.variants.is_empty() {
            return;
        }
        let layout = m.layout(ty);
        let after = self.builder.create_block();
        match &layout.variants {
            Variants::Tagged {
                tag_ty, tag_offset, ..
            } => {
                let tag_layout = layout_of(m.ctxt, *tag_ty);
                let Abi::Scalar(kind) = tag_layout.abi else {
                    return;
                };
                let Some(tag_ty) = scalar_type(kind, self.ptr_ty) else {
                    return;
                };
                let tag = self
                    .builder
                    .ins()
                    .load(tag_ty, FLAGS, addr, *tag_offset as i32);
                let blocks: Vec<Block> = adt
                    .variants
                    .iter()
                    .map(|_| self.builder.create_block())
                    .collect();
                for (index, block) in blocks.iter().enumerate() {
                    let last = index + 1 == blocks.len();
                    let next = if last {
                        after
                    } else {
                        self.builder.create_block()
                    };
                    let value =
                        crate::func::int_const(self.builder, tag_ty, m.ctxt.tag(adt, index));
                    let flag = self.builder.ins().icmp(IntCC::Equal, tag, value);
                    self.builder.ins().brif(flag, *block, &[], next, &[]);
                    if !last {
                        self.builder.switch_to_block(next);
                        self.builder.seal_block(next);
                    }
                }
                for (index, block) in blocks.iter().enumerate() {
                    self.builder.switch_to_block(*block);
                    self.builder.seal_block(*block);
                    if let Some(variant) = adt.variants.get(index) {
                        let fields = payload(m, &layout, variant, index as u32, substs);
                        let flags = self.pend(m, &fields, 0, at);
                        if let Some(method) = method {
                            self.call(m, method, substs, addr);
                        }
                        self.parts(m, &fields, &flags, addr, depth, at);
                    }
                    self.builder.ins().jump(after, &[]);
                }
            }
            Variants::NullNiche { some_variant } => {
                let word = self.builder.ins().load(self.ptr_ty, FLAGS, addr, 0);
                let zero = self.builder.ins().iconst(self.ptr_ty, 0);
                let present = self.builder.ins().icmp(IntCC::NotEqual, word, zero);
                let some = self.builder.create_block();
                let none = self.builder.create_block();
                self.builder.ins().brif(present, some, &[], none, &[]);
                // The null variant has no payload, but the type's own `drop`
                // still runs.
                self.builder.switch_to_block(none);
                self.builder.seal_block(none);
                if let Some(method) = method {
                    self.call(m, method, substs, addr);
                }
                self.builder.ins().jump(after, &[]);
                self.builder.switch_to_block(some);
                self.builder.seal_block(some);
                if let Some(variant) = adt.variants.get(*some_variant as usize) {
                    let fields = payload(m, &layout, variant, *some_variant, substs);
                    let flags = self.pend(m, &fields, 0, at);
                    if let Some(method) = method {
                        self.call(m, method, substs, addr);
                    }
                    self.parts(m, &fields, &flags, addr, depth, at);
                } else if let Some(method) = method {
                    self.call(m, method, substs, addr);
                }
                self.builder.ins().jump(after, &[]);
            }
            Variants::Single => {
                // An enum is never laid out this way, but its own `drop` still
                // runs if it ever is.
                if let Some(method) = method {
                    self.call(m, method, substs, addr);
                }
                return;
            }
        }
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
    }

    fn call(&mut self, m: &mut ModuleCtx<'_, 'pkg>, method: DefId, substs: &Substs, addr: Value) {
        let symbol = shiba_mono::symbol(self.ctxt, &m.package, method, substs);
        let Some(sig) = signature_of_def(self.ctxt, method, substs, self.ptr_ty, self.call_conv)
        else {
            self.failure = Some("a `Drop` method has no signature".to_string());
            return;
        };
        let id = m.func_id(&symbol, &sig, Linkage::Import);
        let fref = m.func_ref(id, &sig, self.builder.func);
        // A `#[track_caller]` `drop` gets no location.
        let mut args = vec![addr];
        if crate::abi::tracked(self.ctxt, method) {
            args.push(self.builder.ins().iconst(self.ptr_ty, 0));
        }
        self.builder.ins().call(fref, &args);
    }

    fn offset(&mut self, addr: Value, offset: u64) -> Value {
        if offset == 0 {
            addr
        } else {
            self.builder.ins().iadd_imm_s(addr, offset as i64)
        }
    }
}
