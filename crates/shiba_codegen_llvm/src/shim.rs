//! The function a `dyn Fn` vtable calls: it takes the environment by pointer,
//! as a `dyn` receiver is, and passes it to the closure body as the body takes it.

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::{Linkage, Module};
use inkwell::types::BasicType;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue};
use inkwell::AddressSpace;
use shiba_hir::DefId;
use shiba_mono::{layout_of, Abi};
use shiba_typeck::GlobalCtxt;
use shiba_types::{Substs, Ty, TyKind};

use crate::abi;
use crate::glue;
use crate::lower;

/// Define the shim for one closure's vtable. `kept` is whether the call must
/// drop the environment after the body returns.
#[allow(clippy::too_many_arguments)]
pub(super) fn define<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    cx: &'ctx Context,
    builder: &Builder<'ctx>,
    module: &Module<'ctx>,
    package: &str,
    ret_of: &dyn Fn(&str) -> Option<Ty>,
    closure: (Ty, DefId, &Substs),
    vtable: &str,
    kept: bool,
) -> Result<(FunctionValue<'ctx>, usize), String> {
    let (ty, def, substs) = closure;
    let body_substs = shiba_mono::closure_body_substs(substs);
    let symbol = shiba_mono::symbol(ctxt, package, def, &body_substs);
    let target = module
        .get_function(&symbol)
        .ok_or_else(|| format!("`{symbol}` is not declared"))?;
    let ret = ret_of(&symbol).ok_or_else(|| format!("`{symbol}` has no body for its vtable"))?;
    let sret = usize::from(matches!(layout_of(ctxt, ret).abi, Abi::Aggregate));
    let words = abi::param_types(cx, ctxt, ty).ok_or("a closure with no parameter types")?;
    let ptr = cx.ptr_type(AddressSpace::default());
    let target_sig = target.get_type();
    // An `Fn` or `FnMut` body takes a reference to its environment, and the data
    // pointer is already that: pass it, do not load from it.
    let by_ref = shiba_mono::env_reference(ctxt, def, substs).is_some();
    let mut params = target_sig.get_param_types();
    params.splice(
        sret..sret + if by_ref { 1 } else { words.len() },
        [ptr.into()],
    );
    let sig = match target_sig.get_return_type() {
        Some(result) => result.fn_type(&params, false),
        None => cx.void_type().fn_type(&params, false),
    };
    let shim = module.add_function(&format!("{vtable}::call"), sig, Some(Linkage::Internal));
    let entry = cx.append_basic_block(shim, "entry");
    // A vtable is built outside any body, so nothing else is being emitted.
    builder.position_at_end(entry);
    let incoming = shim.get_params();
    let data = incoming[sret].into_pointer_value();
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> =
        incoming[..sret].iter().map(|&value| value.into()).collect();
    if by_ref {
        args.push(data.into());
    } else {
        match layout_of(ctxt, ty).abi {
            Abi::Aggregate => args.push(data.into()),
            Abi::Scalar(_) | Abi::ScalarPair => {
                let second = abi::pair_types(ctxt, ty).map_or(0, |(_, _, offset)| offset);
                for (index, word) in words.iter().enumerate() {
                    let at = if index == 0 {
                        data
                    } else {
                        let by = cx.i64_type().const_int(second, false);
                        unsafe { builder.build_gep(cx.i8_type(), data, &[by], "field") }
                            .map_err(|error| error.to_string())?
                    };
                    let value = builder
                        .build_load(*word, at, "env")
                        .map_err(|error| error.to_string())?;
                    args.push(value.into());
                }
            }
            _ => {}
        }
    }
    args.extend(incoming[sret + 1..].iter().map(|&value| {
        let value: BasicMetadataValueEnum<'ctx> = value.into();
        value
    }));
    // A kept environment is dropped if the body panics too: the call
    // is an `invoke` whose landing pad drops it and resumes the unwind.
    let declare = |name: &str, sig| {
        module
            .get_function(name)
            .unwrap_or_else(|| module.add_function(name, sig, Some(Linkage::External)))
    };
    let drop = (kept && shiba_borrowck::needs_drop(ctxt, ty))
        .then(|| declare(&glue::symbol(ctxt, package, ty), glue::signature(cx)));
    let err = |error: inkwell::builder::BuilderError| error.to_string();
    let site = match drop {
        Some(drop) => {
            let returned = cx.append_basic_block(shim, "returned");
            let pad = cx.append_basic_block(shim, "unwind");
            let values: Vec<BasicValueEnum<'ctx>> = args
                .iter()
                .map(|arg| BasicValueEnum::try_from(*arg).ok())
                .collect::<Option<_>>()
                .ok_or("a shim argument that is not a value")?;
            let site = builder
                .build_direct_invoke(target, &values, returned, pad, "call")
                .map_err(err)?;
            builder.position_at_end(pad);
            let personality = declare(lower::PERSONALITY, cx.i32_type().fn_type(&[], true));
            shim.set_personality_function(personality);
            let caught = cx.struct_type(&[ptr.into(), cx.i32_type().into()], false);
            let lp = builder
                .build_landing_pad(caught, personality, &[], true, "lp")
                .map_err(err)?;
            builder.build_call(drop, &[data.into()], "").map_err(err)?;
            builder.build_resume(lp).map_err(err)?;
            builder.position_at_end(returned);
            builder.build_call(drop, &[data.into()], "").map_err(err)?;
            site
        }
        None => builder.build_call(target, &args, "call").map_err(err)?,
    };
    let result = site.try_as_basic_value().basic();
    match result {
        Some(value) => builder.build_return(Some(&value)),
        None => builder.build_return(None),
    }
    .map_err(|error| error.to_string())?;
    Ok((shim, sret))
}

/// Define the shim for a `fn` item's vtable: the slot takes a data pointer
/// the item does not have, so the shim drops it and calls the function.
#[allow(clippy::too_many_arguments)]
pub(super) fn define_fn_item<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    cx: &'ctx Context,
    builder: &Builder<'ctx>,
    module: &Module<'ctx>,
    package: &str,
    def: DefId,
    substs: &Substs,
    vtable: &str,
) -> Result<(FunctionValue<'ctx>, usize), String> {
    let symbol = shiba_mono::symbol(ctxt, package, def, substs);
    let target = module
        .get_function(&symbol)
        .ok_or_else(|| format!("`{symbol}` is not declared"))?;
    let tcx = ctxt.tcx();
    let ret = match ctxt.fn_sig(def) {
        Some(sig) => shiba_mono::normalize(ctxt, substs.subst(tcx, sig.output)),
        None => tcx.unit(),
    };
    let sret = usize::from(matches!(layout_of(ctxt, ret).abi, Abi::Aggregate));
    let ptr = cx.ptr_type(AddressSpace::default());
    let target_sig = target.get_type();
    let mut params = target_sig.get_param_types();
    // The slot has the plain signature, without a caller's location.
    let tracked = shiba_mono::has_attr(ctxt, def, "track_caller");
    if tracked {
        params.pop();
    }
    params.insert(sret, ptr.into());
    let sig = match target_sig.get_return_type() {
        Some(result) => result.fn_type(&params, false),
        None => cx.void_type().fn_type(&params, false),
    };
    let shim = module.add_function(&format!("{vtable}::call"), sig, Some(Linkage::Internal));
    let entry = cx.append_basic_block(shim, "entry");
    builder.position_at_end(entry);
    let incoming = shim.get_params();
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> =
        incoming[..sret].iter().map(|&value| value.into()).collect();
    args.extend(incoming[sret + 1..].iter().map(|&value| {
        let value: BasicMetadataValueEnum<'ctx> = value.into();
        value
    }));
    if tracked {
        args.push(ptr.const_null().into());
    }
    let site = builder
        .build_call(target, &args, "call")
        .map_err(|error| error.to_string())?;
    let result = site.try_as_basic_value().basic();
    match result {
        Some(value) => builder.build_return(Some(&value)),
        None => builder.build_return(None),
    }
    .map_err(|error| error.to_string())?;
    Ok((shim, sret))
}

/// A `fn` pointer behind `dyn Fn`: the vtable slot's data pointer
/// points at the pointer the box holds, so the shim loads the code pointer
/// from it and calls through it.
pub(super) fn define_fn_ptr<'ctx>(
    ctxt: &GlobalCtxt<'_>,
    cx: &'ctx Context,
    builder: &Builder<'ctx>,
    module: &Module<'ctx>,
    ty: Ty,
    vtable: &str,
) -> Result<(FunctionValue<'ctx>, usize), String> {
    let tcx = ctxt.tcx();
    let TyKind::FnPtr(inputs, output) = tcx.kind(ty) else {
        return Err("a `dyn Fn*` vtable for a non-pointer".to_string());
    };
    let plain =
        abi::signature(cx, ctxt, &inputs, output).ok_or("a `fn` pointer with no signature")?;
    let sret = usize::from(matches!(layout_of(ctxt, output).abi, Abi::Aggregate));
    let ptr = cx.ptr_type(AddressSpace::default());
    let mut params = plain.get_param_types();
    params.insert(sret, ptr.into());
    let sig = match plain.get_return_type() {
        Some(result) => result.fn_type(&params, false),
        None => cx.void_type().fn_type(&params, false),
    };
    let shim = module.add_function(&format!("{vtable}::call"), sig, Some(Linkage::Internal));
    let entry = cx.append_basic_block(shim, "entry");
    builder.position_at_end(entry);
    let incoming = shim.get_params();
    let data = incoming[sret].into_pointer_value();
    let code = builder
        .build_load(ptr, data, "code")
        .map_err(|error| error.to_string())?
        .into_pointer_value();
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> =
        incoming[..sret].iter().map(|&value| value.into()).collect();
    args.extend(incoming[sret + 1..].iter().map(|&value| {
        let value: BasicMetadataValueEnum<'ctx> = value.into();
        value
    }));
    let site = builder
        .build_indirect_call(plain, code, &args, "call")
        .map_err(|error| error.to_string())?;
    match site.try_as_basic_value().basic() {
        Some(value) => builder.build_return(Some(&value)),
        None => builder.build_return(None),
    }
    .map_err(|error| error.to_string())?;
    Ok((shim, sret))
}

/// A `Box<F>` behind `dyn Fn` is `F` behind it. The slot's data
/// pointer is the box, whose one word is `F`'s address, so the shim loads
/// that and calls `F`'s own slot with it: the same signature, since the slot
/// takes a data pointer either way.
pub(super) fn define_box<'ctx>(
    cx: &'ctx Context,
    builder: &Builder<'ctx>,
    module: &Module<'ctx>,
    target: FunctionValue<'ctx>,
    sret: usize,
    vtable: &str,
) -> Result<FunctionValue<'ctx>, String> {
    let ptr = cx.ptr_type(AddressSpace::default());
    let target_sig = target.get_type();
    let params = target_sig.get_param_types();
    let sig = match target_sig.get_return_type() {
        Some(result) => result.fn_type(&params, false),
        None => cx.void_type().fn_type(&params, false),
    };
    let shim = module.add_function(&format!("{vtable}::call"), sig, Some(Linkage::Internal));
    let entry = cx.append_basic_block(shim, "entry");
    builder.position_at_end(entry);
    let incoming = shim.get_params();
    let boxed = builder
        .build_load(ptr, incoming[sret].into_pointer_value(), "inner")
        .map_err(|error| error.to_string())?;
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> =
        incoming.iter().map(|&value| value.into()).collect();
    args[sret] = boxed.into();
    let site = builder
        .build_call(target, &args, "call")
        .map_err(|error| error.to_string())?;
    match site.try_as_basic_value().basic() {
        Some(value) => builder.build_return(Some(&value)),
        None => builder.build_return(None),
    }
    .map_err(|error| error.to_string())?;
    Ok(shim)
}
