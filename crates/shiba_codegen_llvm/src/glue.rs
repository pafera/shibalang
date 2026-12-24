//! Drop glue: the function that releases a value and everything it owns.
//!
//! The shape mirrors `shiba_codegen::glue`, because both backends have to
//! agree on what "dropping a value" means: the fields of a struct in
//! declaration order, the payload of an enum's live variant, the elements of
//! an array, and a type's own `Drop::drop` when it has one.

use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::{Linkage, Module};
use inkwell::types::{BasicTypeEnum, StructType};
use inkwell::values::{BasicValueEnum, FunctionValue, PointerValue};
use inkwell::AddressSpace;
use shiba_borrowck::{drop_method, needs_drop};
use shiba_mono::{layout_of, Abi, Variants};
use shiba_typeck::{AdtKind, GlobalCtxt};
use shiba_types::{Substs, Ty, TyKind};

/// How deeply glue inlines a type before calling the glue of the rest.
const DEPTH_LIMIT: u32 = 12;

/// How many array elements glue unrolls before it loops.
const ARRAY_LIMIT: u64 = 8;

/// The symbol of the function that drops a value of `ty`.
pub(super) fn symbol(ctxt: &GlobalCtxt<'_>, package: &str, ty: Ty) -> String {
    shiba_mono::Instance::DropGlue(ty).symbol(ctxt, package)
}

/// The signature every drop function has: one pointer, no result.
pub(super) fn signature(cx: &Context) -> inkwell::types::FunctionType<'_> {
    let ptr = cx.ptr_type(AddressSpace::default());
    cx.void_type().fn_type(&[ptr.into()], false)
}

/// What glue needs from the package around it.
///
/// These are separate arguments rather than a struct because inkwell's
/// `Context`, `Builder` and `Module` all carry the *same* lifetime: a struct
/// with one `&'a` per field cannot express that, and every attempt to try
/// makes the borrow checker demand the locals outlive the context.
pub(super) struct Emit<'ctx, 'a> {
    pub cx: &'ctx Context,
    pub builder: &'a Builder<'ctx>,
    pub module: &'a Module<'ctx>,
    pub package: &'a str,
}

/// Emit the drop function for `ty` into `function`.
pub(super) fn define<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    ty: Ty,
    function: FunctionValue<'ctx>,
) {
    let entry = emit.cx.append_basic_block(function, "entry");
    emit.builder.position_at_end(entry);
    let addr = function
        .get_nth_param(0)
        .expect("drop glue takes one pointer")
        .into_pointer_value();
    let ptr = emit.cx.ptr_type(AddressSpace::default());
    let caught = emit
        .cx
        .struct_type(&[ptr.into(), emit.cx.i32_type().into()], false);
    let Ok(exn) = emit.builder.build_alloca(caught, "exn") else {
        return;
    };
    let pads = Pads {
        function,
        exn,
        caught,
        resume: std::cell::Cell::new(None),
    };
    walk(ctxt, emit, &pads, ty, addr, 0, None);
    let _ = emit.builder.build_return(None);
}

/// What glue's landing pads share: where each keeps the exception,
/// and the block that resumes the unwind.
struct Pads<'ctx> {
    function: FunctionValue<'ctx>,
    exn: PointerValue<'ctx>,
    caught: StructType<'ctx>,
    resume: std::cell::Cell<Option<BasicBlock<'ctx>>>,
}

impl<'ctx> Pads<'ctx> {
    /// The block that resumes the unwind, made on first use.
    fn resume(&self, emit: &Emit<'ctx, '_>) -> BasicBlock<'ctx> {
        if let Some(block) = self.resume.get() {
            return block;
        }
        self.personality(emit);
        let here = emit.builder.get_insert_block();
        let block = emit.cx.append_basic_block(self.function, "resume");
        emit.builder.position_at_end(block);
        if let Ok(exn) = emit.builder.build_load(self.caught, self.exn, "exn") {
            let _ = emit.builder.build_resume(exn);
        }
        if let Some(here) = here {
            emit.builder.position_at_end(here);
        }
        self.resume.set(Some(block));
        block
    }

    /// The frame's personality, set on first use.
    fn personality(&self, emit: &Emit<'ctx, '_>) -> FunctionValue<'ctx> {
        let personality = match emit.module.get_function(crate::lower::PERSONALITY) {
            Some(function) => function,
            None => emit.module.add_function(
                crate::lower::PERSONALITY,
                emit.cx.i32_type().fn_type(&[], true),
                Some(Linkage::External),
            ),
        };
        self.function.set_personality_function(personality);
        personality
    }

    /// A landing pad that keeps the exception and runs `then`.
    fn landing(&self, emit: &Emit<'ctx, '_>, then: BasicBlock<'ctx>) -> BasicBlock<'ctx> {
        let here = emit.builder.get_insert_block();
        let personality = self.personality(emit);
        let pad = emit.cx.append_basic_block(self.function, "unwind");
        emit.builder.position_at_end(pad);
        if let Ok(lp) = emit
            .builder
            .build_landing_pad(self.caught, personality, &[], true, "lp")
        {
            let _ = emit.builder.build_store(self.exn, lp);
        }
        let _ = emit.builder.build_unconditional_branch(then);
        if let Some(here) = here {
            emit.builder.position_at_end(here);
        }
        pad
    }

    /// Per part, where a panic in its drop goes: a block dropping the parts
    /// after it by their glue (a panic there aborts, in the runtime), then
    /// `cont`; the last part's is `cont`. Entry 0, made when `from` is 0, is
    /// a panic before any (in `Drop::drop`).
    fn rest(
        &self,
        ctxt: &GlobalCtxt<'_>,
        emit: &Emit<'ctx, '_>,
        parts: &[(Ty, PointerValue<'ctx>)],
        from: usize,
        cont: Option<BasicBlock<'ctx>>,
    ) -> Vec<Option<BasicBlock<'ctx>>> {
        let here = emit.builder.get_insert_block();
        let mut conts = vec![cont; parts.len() + 1];
        for index in (from..parts.len()).rev() {
            let (ty, addr) = parts[index];
            let block = emit.cx.append_basic_block(self.function, "rest");
            emit.builder.position_at_end(block);
            call_symbol(
                emit,
                &symbol(ctxt, emit.package, ty),
                addr,
                false,
                None,
                self,
            );
            let next = conts[index + 1].unwrap_or_else(|| self.resume(emit));
            let _ = emit.builder.build_unconditional_branch(next);
            conts[index] = Some(block);
        }
        if let Some(here) = here {
            emit.builder.position_at_end(here);
        }
        conts
    }
}

/// Drop `parts` in order: a panic in one's drop goes to the next's rest.
fn parts<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    pads: &Pads<'ctx>,
    parts: &[(Ty, PointerValue<'ctx>)],
    conts: &[Option<BasicBlock<'ctx>>],
    depth: u32,
) {
    for (index, &(ty, addr)) in parts.iter().enumerate() {
        let cont = conts[index + 1];
        if shiba_mono::glue_inlines(ctxt, ty) {
            walk(ctxt, emit, pads, ty, addr, depth + 1, cont);
        } else {
            let glue = symbol(ctxt, emit.package, ty);
            call_symbol(emit, &glue, addr, false, cont, pads);
        }
    }
}

/// Walk the value at `addr` and drop what it owns.
/// `cont` is where a panic here goes: what is left of the values
/// around it, then the resume; none when nothing is.
fn walk<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    pads: &Pads<'ctx>,
    ty: Ty,
    addr: PointerValue<'ctx>,
    depth: u32,
    cont: Option<BasicBlock<'ctx>>,
) {
    if !needs_drop(ctxt, ty) {
        return;
    }
    if depth > DEPTH_LIMIT {
        // Call the glue of the rest rather than inlining it forever. The
        // caller declares it, so `define` can find it by name.
        call_symbol(
            emit,
            &symbol(ctxt, emit.package, ty),
            addr,
            false,
            cont,
            pads,
        );
        return;
    }
    let tcx = ctxt.tcx();
    let layout = layout_of(ctxt, ty);
    match tcx.kind(ty) {
        TyKind::Adt(def, substs) => {
            let method = drop_method(ctxt, def);
            let Some(adt) = ctxt.adt_def(def) else {
                return;
            };
            match adt.kind {
                AdtKind::Struct(_) => {
                    let fields = adt
                        .variants
                        .first()
                        .map(|variant| payload(ctxt, emit, &layout, variant, 0, &substs, addr))
                        .unwrap_or_default();
                    let conts = pads.rest(ctxt, emit, &fields, usize::from(method.is_none()), cont);
                    // `Drop::drop` first, then the fields (SPEC §4.4); a
                    // panic in it drops every field.
                    if let Some(method) = method {
                        let name = shiba_mono::symbol(ctxt, emit.package, method, &substs);
                        let tracked = crate::abi::tracked(ctxt, method);
                        call_symbol(emit, &name, addr, tracked, conts[0], pads);
                    }
                    parts(ctxt, emit, pads, &fields, &conts, depth);
                }
                AdtKind::Enum => {
                    // The variant is read before `Drop::drop` runs, so
                    // a panic in it still drops the live variant's payload.
                    enumeration(
                        ctxt, emit, pads, def, &substs, ty, addr, depth, cont, method,
                    );
                }
            }
        }
        TyKind::Tuple(items) => {
            let fields: Vec<_> = items
                .into_iter()
                .enumerate()
                .filter_map(|(index, item)| Some((item, layout.field(0, index)?)))
                .filter(|&(item, _)| needs_drop(ctxt, item))
                .map(|(item, at)| (item, offset(ctxt, emit, addr, at)))
                .collect();
            let conts = pads.rest(ctxt, emit, &fields, 1, cont);
            parts(ctxt, emit, pads, &fields, &conts, depth);
        }
        TyKind::Array(inner, len) => {
            let size = layout_of(ctxt, inner).size;
            let len = ctxt.tcx().len_of(len);
            if len <= ARRAY_LIMIT && needs_drop(ctxt, inner) {
                let elements: Vec<_> = (0..len)
                    .map(|index| (inner, offset(ctxt, emit, addr, index * size)))
                    .collect();
                let conts = pads.rest(ctxt, emit, &elements, 1, cont);
                parts(ctxt, emit, pads, &elements, &conts, depth);
            } else if len > ARRAY_LIMIT {
                // A panic in the loop drops the elements after it.
                each(ctxt, emit, pads, inner, size, len, addr, depth);
            }
        }
        TyKind::Closure(_, substs) => {
            if let Some(env) = substs.ty(0) {
                walk(ctxt, emit, pads, env, addr, depth + 1, cont);
            }
        }
        _ => {}
    }
}

/// Drop `len` elements of `inner` from `addr` in a loop.
///
/// A panic in element `i`'s drop drops the elements after it, as rustc's
/// does, so the loop's body invokes the element's glue with a `rest` block that
/// finishes the array before the unwind resumes.
#[allow(clippy::too_many_arguments)]
fn each<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    pads: &Pads<'ctx>,
    inner: Ty,
    size: u64,
    len: u64,
    addr: PointerValue<'ctx>,
    depth: u32,
) {
    let cx = emit.cx;
    let builder = emit.builder;
    let Some(function) = builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
    else {
        return;
    };
    let usize_ty = usize_type(cx, ctxt);
    let header = cx.append_basic_block(function, "each");
    let body = cx.append_basic_block(function, "each_body");
    let after = cx.append_basic_block(function, "each_after");
    let rest = cx.append_basic_block(function, "each_rest");
    let zero = usize_ty.const_zero();
    let before = builder.get_insert_block().expect("a block");
    let _ = builder.build_unconditional_branch(header);
    builder.position_at_end(header);
    let phi = builder.build_phi(usize_ty, "i").expect("a phi");
    phi.add_incoming(&[(&zero, before)]);
    let current = phi.as_basic_value().into_int_value();
    let limit = usize_ty.const_int(len, false);
    let more = builder
        .build_int_compare(inkwell::IntPredicate::ULT, current, limit, "more")
        .expect("a comparison");
    let _ = builder.build_conditional_branch(more, body, after);
    builder.position_at_end(body);
    let step = usize_ty.const_int(size.max(1), false);
    let scaled = builder
        .build_int_mul(current, step, "scaled")
        .expect("a product");
    let at =
        unsafe { builder.build_gep(cx.i8_type(), addr, &[scaled], "element") }.expect("a pointer");
    // The element's own glue, as an `invoke` whose pad finishes the array.
    call_symbol(
        emit,
        &symbol(ctxt, emit.package, inner),
        at,
        false,
        Some(rest),
        pads,
    );
    let here = builder.get_insert_block().expect("a block");
    let one = usize_ty.const_int(1, false);
    let next = builder.build_int_add(current, one, "next").expect("a sum");
    let _ = builder.build_unconditional_branch(header);
    phi.add_incoming(&[(&next, here)]);
    builder.position_at_end(rest);
    // Elements `i + 1 ..` are still to drop: `rest` loops over them, then
    // resumes the unwind.
    let from = builder.build_int_add(current, one, "from").expect("a sum");
    let tail = cx.append_basic_block(function, "each_tail");
    let tail_body = cx.append_basic_block(function, "each_tail_body");
    let _ = builder.build_unconditional_branch(tail);
    builder.position_at_end(tail);
    let tail_phi = builder.build_phi(usize_ty, "j").expect("a phi");
    tail_phi.add_incoming(&[(&from, rest)]);
    let index = tail_phi.as_basic_value().into_int_value();
    let still = builder
        .build_int_compare(inkwell::IntPredicate::ULT, index, limit, "still")
        .expect("a comparison");
    let _ = builder.build_conditional_branch(still, tail_body, pads.resume(emit));
    builder.position_at_end(tail_body);
    let tail_scaled = builder
        .build_int_mul(index, step, "scaled")
        .expect("a product");
    let tail_at = unsafe { builder.build_gep(cx.i8_type(), addr, &[tail_scaled], "element") }
        .expect("a pointer");
    walk(ctxt, emit, pads, inner, tail_at, depth + 1, None);
    let tail_here = builder.get_insert_block().expect("a block");
    let tail_next = builder.build_int_add(index, one, "next").expect("a sum");
    let _ = builder.build_unconditional_branch(tail);
    tail_phi.add_incoming(&[(&tail_next, tail_here)]);
    builder.position_at_end(after);
}

/// Drop an enum's payload, which the tag selects.
///
/// The type's own `drop` runs here, per variant, so the tag is read
/// first and a panic in it still drops the live payload.
#[allow(clippy::too_many_arguments)]
fn enumeration<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    pads: &Pads<'ctx>,
    def: shiba_hir::DefId,
    substs: &Substs,
    ty: Ty,
    addr: PointerValue<'ctx>,
    depth: u32,
    cont: Option<BasicBlock<'ctx>>,
    method: Option<shiba_hir::DefId>,
) {
    let Some(adt) = ctxt.adt_def(def) else {
        return;
    };
    let layout = layout_of(ctxt, ty);
    let cx = emit.cx;
    let builder = emit.builder;
    let Some(function) = builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
    else {
        return;
    };
    // The type's own `drop`, through the pad that drops the live payload.
    let own = |cont: Option<BasicBlock<'ctx>>| {
        if let Some(method) = method {
            let name = shiba_mono::symbol(ctxt, emit.package, method, substs);
            let tracked = crate::abi::tracked(ctxt, method);
            call_symbol(emit, &name, addr, tracked, cont, pads);
        }
    };
    let after = cx.append_basic_block(function, "enum_after");
    // A null niche: a pointer that is not null has a payload.
    if let Variants::NullNiche { some_variant } = layout.variants {
        let ptr = cx.ptr_type(AddressSpace::default());
        let word = builder.build_load(ptr, addr, "word").expect("a load");
        let BasicValueEnum::PointerValue(word) = word else {
            own(cont);
            return;
        };
        let null = ptr.const_null();
        let present = builder
            .build_int_compare(inkwell::IntPredicate::NE, word, null, "present")
            .expect("a comparison");
        let some = cx.append_basic_block(function, "some");
        let none = cx.append_basic_block(function, "none");
        let _ = builder.build_conditional_branch(present, some, none);
        // The null variant has no payload, but the type's own `drop` still runs.
        builder.position_at_end(none);
        own(cont);
        let _ = builder.build_unconditional_branch(after);
        builder.position_at_end(some);
        let fields = adt
            .variants
            .get(some_variant as usize)
            .map(|variant| payload(ctxt, emit, &layout, variant, some_variant, substs, addr))
            .unwrap_or_default();
        let conts = pads.rest(ctxt, emit, &fields, 0, cont);
        own(conts[0]);
        parts(ctxt, emit, pads, &fields, &conts, depth);
        let _ = builder.build_unconditional_branch(after);
        builder.position_at_end(after);
        return;
    }
    let Variants::Tagged {
        tag_ty, tag_offset, ..
    } = layout.variants
    else {
        own(cont);
        return;
    };
    let Abi::Scalar(kind) = layout_of(ctxt, tag_ty).abi else {
        own(cont);
        return;
    };
    let Some(word) = crate::abi::scalar_type(cx, ctxt, kind) else {
        own(cont);
        return;
    };
    let at = offset(ctxt, emit, addr, tag_offset);
    let tag = builder.build_load(word, at, "tag").expect("a load");
    let BasicValueEnum::IntValue(tag) = tag else {
        return;
    };
    let dispatch = builder.get_insert_block().expect("a block");
    let mut arms = Vec::new();
    for (index, variant) in adt.variants.iter().enumerate() {
        let block = cx.append_basic_block(function, "variant");
        let value = ctxt.tag(adt, index);
        let words = [value as u64, (value >> 64) as u64];
        let value = match tag.get_type().get_bit_width() {
            128 => tag.get_type().const_int_arbitrary_precision(&words),
            _ => tag.get_type().const_int(words[0], false),
        };
        arms.push((value, block));
        builder.position_at_end(block);
        let fields = payload(ctxt, emit, &layout, variant, index as u32, substs, addr);
        let conts = pads.rest(ctxt, emit, &fields, 0, cont);
        own(conts[0]);
        parts(ctxt, emit, pads, &fields, &conts, depth);
        let _ = builder.build_unconditional_branch(after);
    }
    builder.position_at_end(dispatch);
    let _ = builder.build_switch(tag, after, &arms);
    builder.position_at_end(after);
}

/// The droppable fields of one variant, by address.
fn payload<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    layout: &shiba_mono::Layout,
    variant: &shiba_typeck::VariantDef,
    index: u32,
    substs: &Substs,
    addr: PointerValue<'ctx>,
) -> Vec<(Ty, PointerValue<'ctx>)> {
    variant
        .fields
        .iter()
        .enumerate()
        .filter_map(|(at, field)| Some((ctxt.field_ty(field, substs), layout.field(index, at)?)))
        .filter(|&(field, _)| needs_drop(ctxt, field))
        .map(|(field, at)| (field, offset(ctxt, emit, addr, at)))
        .collect()
}

/// Call the glue `symbol` names, declaring it if the module has not seen it;
/// Through an `invoke` into a pad running `cont` when there is one.
fn call_symbol<'ctx>(
    emit: &Emit<'ctx, '_>,
    symbol: &str,
    addr: PointerValue<'ctx>,
    tracked: bool,
    cont: Option<BasicBlock<'ctx>>,
    pads: &Pads<'ctx>,
) {
    // A `#[track_caller]` `drop` takes a null location last.
    let sig = if tracked {
        crate::abi::with_location(emit.cx, signature(emit.cx))
    } else {
        signature(emit.cx)
    };
    let function = match emit.module.get_function(symbol) {
        Some(function) => function,
        None => emit
            .module
            .add_function(symbol, sig, Some(Linkage::External)),
    };
    let arg: BasicValueEnum<'_> = addr.into();
    let mut args = vec![arg.into()];
    if tracked {
        let null = emit
            .cx
            .ptr_type(inkwell::AddressSpace::default())
            .const_null();
        args.push(null.into());
    }
    let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("nounwind");
    let nounwind = function
        .get_enum_attribute(inkwell::attributes::AttributeLoc::Function, kind)
        .is_some();
    let Some(cont) = cont.filter(|_| !nounwind) else {
        let _ = emit.builder.build_call(function, &args, "");
        return;
    };
    let values: Vec<BasicValueEnum<'ctx>> = args
        .iter()
        .filter_map(|arg| BasicValueEnum::try_from(*arg).ok())
        .collect();
    let then = emit.cx.append_basic_block(pads.function, "dropped");
    let pad = pads.landing(emit, cont);
    let _ = emit
        .builder
        .build_direct_invoke(function, &values, then, pad, "");
    emit.builder.position_at_end(then);
}

/// `addr + by`, as a byte offset.
fn offset<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    emit: &Emit<'ctx, '_>,
    addr: PointerValue<'ctx>,
    by: u64,
) -> PointerValue<'ctx> {
    if by == 0 {
        return addr;
    }
    let at = usize_type(emit.cx, ctxt).const_int(by, false);
    unsafe {
        emit.builder
            .build_gep(emit.cx.i8_type(), addr, &[at], "field")
    }
    .expect("an in-bounds field offset")
}

/// The integer type `usize` is, which is the target's pointer width.
fn usize_type<'ctx>(cx: &'ctx Context, ctxt: &GlobalCtxt<'_>) -> inkwell::types::IntType<'ctx> {
    match shiba_mono::pointer_size(ctxt) {
        4 => cx.i32_type(),
        _ => cx.i64_type(),
    }
}

/// The LLVM type of a scalar, for the tag load.
#[allow(dead_code)]
fn scalar(ty: BasicTypeEnum<'_>) -> BasicTypeEnum<'_> {
    ty
}
