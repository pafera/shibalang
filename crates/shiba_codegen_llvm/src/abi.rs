//! The calling convention, in LLVM's types.
//!
//! This mirrors `shiba_codegen::abi` case for case, because both backends have
//! to agree: a program's object is linked against the same C runtime whichever
//! backend produced it, and the differential test compares their behaviour.

use shiba_mono::{field_types, layout_of, pointer_size, Abi, ScalarTy};
use shiba_typeck::GlobalCtxt;
use shiba_types::UintTy;
#[cfg(feature = "llvm")]
use shiba_types::{FloatTy, IntTy};
use shiba_types::{Ty, TyKind};

#[cfg(feature = "llvm")]
use inkwell::context::Context;
#[cfg(feature = "llvm")]
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType};
#[cfg(feature = "llvm")]
use inkwell::AddressSpace;

/// The `iN` type of a scalar, or `None` when the backend cannot represent it.
#[cfg(feature = "llvm")]
#[must_use]
pub fn scalar_type<'ctx>(
    cx: &'ctx Context,
    ctxt: &GlobalCtxt<'_>,
    kind: ScalarTy,
) -> Option<BasicTypeEnum<'ctx>> {
    Some(match kind {
        ScalarTy::Int(int) => match int {
            IntTy::I8 => cx.i8_type().into(),
            IntTy::I16 => cx.i16_type().into(),
            IntTy::I32 => cx.i32_type().into(),
            IntTy::I64 => cx.i64_type().into(),
            IntTy::I128 => cx.i128_type().into(),
            IntTy::Isize => ptr_sized(cx, ctxt),
        },
        ScalarTy::Uint(uint) => match uint {
            UintTy::U8 => cx.i8_type().into(),
            UintTy::U16 => cx.i16_type().into(),
            UintTy::U32 => cx.i32_type().into(),
            UintTy::U64 => cx.i64_type().into(),
            UintTy::U128 => cx.i128_type().into(),
            UintTy::Usize => ptr_sized(cx, ctxt),
        },
        ScalarTy::Float(float) => match float {
            FloatTy::F32 => cx.f32_type().into(),
            FloatTy::F64 => cx.f64_type().into(),
        },
        // A byte, as Cranelift and the C runtime have it.
        ScalarTy::Bool => cx.i8_type().into(),
        ScalarTy::Char => cx.i32_type().into(),
        ScalarTy::Ptr => cx.ptr_type(AddressSpace::default()).into(),
    })
}

/// The integer type `usize`/`isize` are, which is the target's pointer width.
///
/// The width is read from the ctxt rather than from a `TargetData`: a
/// `TargetData` is built from a *data layout* string, not from a triple, which
/// is what `TargetData::create` was wrongly handed here once.
#[cfg(feature = "llvm")]
fn ptr_sized<'ctx>(cx: &'ctx Context, ctxt: &GlobalCtxt<'_>) -> BasicTypeEnum<'ctx> {
    match pointer_size(ctxt) {
        4 => cx.i32_type().into(),
        _ => cx.i64_type().into(),
    }
}

/// The two halves of a `ScalarPair` and the offset of the second.
#[must_use]
pub fn pair_types(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<(ScalarTy, ScalarTy, u64)> {
    let ty = shiba_mono::unwrapped(ctxt, ty);
    let layout = layout_of(ctxt, ty);
    let fields = field_types(ctxt, ty);
    match fields.as_slice() {
        // A transparent wrapper is laid out as what it wraps.
        [only] if layout_of(ctxt, *only).size == layout.size => pair_types(ctxt, *only),
        [first, second] => {
            let (one, two) = (layout_of(ctxt, *first), layout_of(ctxt, *second));
            let (Abi::Scalar(one), Abi::Scalar(two)) = (one.abi, two.abi) else {
                return None;
            };
            // The halves go in memory order, which sorting by alignment may
            // have swapped.
            let (at_one, at_two) = (*layout.fields.first()?, *layout.fields.get(1)?);
            Some(if at_one <= at_two {
                (one, two, at_two)
            } else {
                (two, one, at_one)
            })
        }
        // A fat pointer is (address, length or vtable).
        _ if layout.size == 2 * pointer_size(ctxt) => Some((
            ScalarTy::Ptr,
            ScalarTy::Uint(UintTy::Usize),
            pointer_size(ctxt),
        )),
        _ => None,
    }
}

/// The LLVM types one value of `ty` is passed as, or `None` when the backend
/// cannot represent it.
#[cfg(feature = "llvm")]
#[must_use]
pub fn param_types<'ctx>(
    cx: &'ctx Context,
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
) -> Option<Vec<BasicTypeEnum<'ctx>>> {
    let layout = layout_of(ctxt, ty);
    Some(match layout.abi {
        Abi::Scalar(kind) => vec![scalar_type(cx, ctxt, kind)?],
        Abi::ScalarPair => {
            let (first, second, _) = pair_types(ctxt, ty)?;
            vec![
                scalar_type(cx, ctxt, first)?,
                scalar_type(cx, ctxt, second)?,
            ]
        }
        Abi::Aggregate => vec![cx.ptr_type(AddressSpace::default()).into()],
        Abi::Zst | Abi::Uninhabited => Vec::new(),
        Abi::Unsized => return None,
    })
}

/// The LLVM signature of a function taking `params` and returning `ret`.
#[cfg(feature = "llvm")]
#[must_use]
pub fn signature<'ctx>(
    cx: &'ctx Context,
    ctxt: &GlobalCtxt<'_>,
    params: &[Ty],
    ret: Ty,
) -> Option<FunctionType<'ctx>> {
    let ptr = cx.ptr_type(AddressSpace::default());
    let ret_layout = layout_of(ctxt, ret);
    let mut args: Vec<BasicMetadataTypeEnum<'ctx>> = Vec::new();
    let ret_ty: Option<BasicTypeEnum<'ctx>> = match ret_layout.abi {
        Abi::Scalar(kind) => Some(scalar_type(cx, ctxt, kind)?),
        Abi::ScalarPair => {
            // LLVM returns a two-element struct by value; the C ABI maps it to
            // two registers, which is what the Cranelift backend emits.
            let (first, second, _) = pair_types(ctxt, ret)?;
            let fields = [
                scalar_type(cx, ctxt, first)?,
                scalar_type(cx, ctxt, second)?,
            ];
            Some(cx.struct_type(&fields, false).into())
        }
        Abi::Aggregate => {
            args.push(ptr.into());
            None
        }
        Abi::Zst | Abi::Uninhabited => None,
        Abi::Unsized => return None,
    };
    for &param in params {
        for ty in param_types(cx, ctxt, param)? {
            args.push(ty.into());
        }
    }
    Some(match ret_ty {
        Some(ty) => ty.fn_type(&args, false),
        None => cx.void_type().fn_type(&args, false),
    })
}

/// The type a value of `ty` has in a local alloca: the same shape `signature`
/// gives it, so a value can be stored and reloaded without a bitcast.
#[cfg(feature = "llvm")]
#[must_use]
pub fn storage_type<'ctx>(
    cx: &'ctx Context,
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
) -> Option<BasicTypeEnum<'ctx>> {
    let layout = layout_of(ctxt, ty);
    Some(match layout.abi {
        Abi::Scalar(kind) => scalar_type(cx, ctxt, kind)?,
        Abi::ScalarPair => {
            let (first, second, _) = pair_types(ctxt, ty)?;
            let fields = [
                scalar_type(cx, ctxt, first)?,
                scalar_type(cx, ctxt, second)?,
            ];
            cx.struct_type(&fields, false).into()
        }
        // An aggregate lives in memory as `size` bytes, so one type covers
        // every aggregate and `place_addr` can offset freely. The length has
        // to be the real size: a zero-length array is a zero-byte alloca, and
        // `store` then memcpys over whatever follows it on the stack.
        Abi::Aggregate => cx
            .i8_type()
            .array_type(u32::try_from(layout.size).unwrap_or(u32::MAX))
            .into(),
        Abi::Zst | Abi::Uninhabited => cx.i8_type().array_type(0).into(),
        Abi::Unsized => return None,
    })
}

/// Whether `ty` is an unsized `str`, `[T]` or `dyn Trait`, whose layout is a
/// fat pointer in memory rather than a value.
#[must_use]
pub fn is_unsized(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    matches!(
        ctxt.tcx().kind(ty),
        TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..)
    )
}

/// The signature of `def` instantiated at `substs`, read from its declared
/// signature rather than from a body.
#[cfg(feature = "llvm")]
#[must_use]
pub fn signature_of_def<'ctx>(
    cx: &'ctx Context,
    ctxt: &GlobalCtxt<'_>,
    def: shiba_hir::DefId,
    substs: &shiba_types::Substs,
) -> Option<FunctionType<'ctx>> {
    let tcx = ctxt.tcx();
    let sig = ctxt.fn_sig(def)?;
    // A projection whose self type the substitution made concrete is what its
    // impl declares.
    let params: Vec<Ty> = sig
        .inputs
        .iter()
        .map(|&ty| shiba_mono::normalize(ctxt, substs.subst(tcx, ty)))
        .collect();
    let ret = shiba_mono::normalize(ctxt, substs.subst(tcx, sig.output));
    let sig = signature(cx, ctxt, &params, ret)?;
    Some(if tracked(ctxt, def) {
        with_location(cx, sig)
    } else {
        sig
    })
}

/// Whether a parameter of type `ty` may be marked `noalias`: a `&mut`, or a
/// `&` to a value with no interior mutability (SPEC §4.5), so nothing else
/// writes the memory it points at while the call runs.
#[must_use]
pub fn noalias(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    match ctxt.tcx().kind(ty) {
        TyKind::Ref(_, shiba_ast::Mutability::Mut, _) => true,
        TyKind::Ref(_, shiba_ast::Mutability::Not, inner) => shiba_mono::frozen(ctxt, inner),
        _ => false,
    }
}

/// Whether `def` is `#[track_caller]`: its signature ends in a hidden
/// pointer to the caller's `Location` (null for none).
#[must_use]
pub fn tracked(ctxt: &GlobalCtxt<'_>, def: shiba_hir::DefId) -> bool {
    shiba_mono::has_attr(ctxt, def, "track_caller")
}

/// `sig` with the hidden location pointer appended.
#[cfg(feature = "llvm")]
#[must_use]
pub fn with_location<'ctx>(cx: &'ctx Context, sig: FunctionType<'ctx>) -> FunctionType<'ctx> {
    let mut params = sig.get_param_types();
    params.push(cx.ptr_type(AddressSpace::default()).into());
    rebuild(cx, sig, &params)
}

#[cfg(feature = "llvm")]
fn rebuild<'ctx>(
    cx: &'ctx Context,
    sig: FunctionType<'ctx>,
    params: &[BasicMetadataTypeEnum<'ctx>],
) -> FunctionType<'ctx> {
    match sig.get_return_type() {
        Some(ret) => ret.fn_type(params, false),
        None => cx.void_type().fn_type(params, false),
    }
}

/// A function with the plain signature of the `#[track_caller]` `symbol`
/// (whose signature is `target_sig`), calling it with a null location: what
/// a function pointer or a vtable slot points at.
#[cfg(feature = "llvm")]
pub fn untracked_shim<'ctx>(
    cx: &'ctx Context,
    module: &inkwell::module::Module<'ctx>,
    symbol: &str,
    target_sig: FunctionType<'ctx>,
) -> Option<inkwell::values::FunctionValue<'ctx>> {
    use inkwell::values::BasicMetadataValueEnum;
    let name = format!("{symbol}::{{untracked}}");
    if let Some(shim) = module.get_function(&name) {
        return Some(shim);
    }
    let mut params = target_sig.get_param_types();
    params.pop();
    let sig = rebuild(cx, target_sig, &params);
    let shim = module.add_function(&name, sig, Some(inkwell::module::Linkage::Internal));
    let target = module.get_function(symbol).unwrap_or_else(|| {
        module.add_function(symbol, target_sig, Some(inkwell::module::Linkage::External))
    });
    let builder = cx.create_builder();
    builder.position_at_end(cx.append_basic_block(shim, "entry"));
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> =
        shim.get_param_iter().map(Into::into).collect();
    args.push(cx.ptr_type(AddressSpace::default()).const_null().into());
    let call = builder.build_call(target, &args, "").ok()?;
    match call.try_as_basic_value().basic() {
        Some(value) => builder.build_return(Some(&value)).ok()?,
        None => builder.build_return(None).ok()?,
    };
    Some(shim)
}
