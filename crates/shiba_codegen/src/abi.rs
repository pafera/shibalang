//! The calling convention: which values travel in registers and which by
//! pointer.

use cranelift_codegen::ir::{types, AbiParam, Signature, Type};
use shiba_mono::{field_types, layout_of, pointer_size, Abi, ScalarTy};
use shiba_typeck::GlobalCtxt;
use shiba_types::{FloatTy, IntTy, Ty, UintTy};

/// The CLIF type of one scalar.
pub fn scalar_type(kind: ScalarTy, ptr_ty: Type) -> Option<Type> {
    Some(match kind {
        ScalarTy::Int(int) => match int {
            IntTy::I8 => types::I8,
            IntTy::I16 => types::I16,
            IntTy::I32 => types::I32,
            IntTy::I64 => types::I64,
            IntTy::I128 => types::I128,
            IntTy::Isize => ptr_ty,
        },
        ScalarTy::Uint(uint) => match uint {
            UintTy::U8 => types::I8,
            UintTy::U16 => types::I16,
            UintTy::U32 => types::I32,
            UintTy::U64 => types::I64,
            UintTy::U128 => types::I128,
            UintTy::Usize => ptr_ty,
        },
        ScalarTy::Float(float) => match float {
            FloatTy::F32 => types::F32,
            FloatTy::F64 => types::F64,
        },
        ScalarTy::Bool => types::I8,
        ScalarTy::Char => types::I32,
        ScalarTy::Ptr => ptr_ty,
    })
}

/// The two halves of a `ScalarPair`: their types and the offset of the second.
pub fn pair_types(ctxt: &GlobalCtxt<'_>, ty: Ty, ptr_ty: Type) -> Option<(Type, Type, u64)> {
    let ty = shiba_mono::unwrapped(ctxt, ty);
    let layout = layout_of(ctxt, ty);
    let word = pointer_size(ctxt);
    if layout.size != 2 * word {
        let fields = field_types(ctxt, ty);
        if fields.len() == 2 {
            let (first, second) = (layout_of(ctxt, fields[0]), layout_of(ctxt, fields[1]));
            let (Abi::Scalar(one), Abi::Scalar(two)) = (first.abi, second.abi) else {
                return None;
            };
            // The halves go in memory order, which sorting by alignment may
            // have swapped.
            let (at_one, at_two) = (*layout.fields.first()?, *layout.fields.get(1)?);
            let (low, high, offset) = if at_one <= at_two {
                (one, two, at_two)
            } else {
                (two, one, at_one)
            };
            return Some((
                scalar_type(low, ptr_ty)?,
                scalar_type(high, ptr_ty)?,
                offset,
            ));
        }
        return None;
    }
    Some((ptr_ty, ptr_ty, word))
}

/// The CLIF types one value of `ty` is passed as, or `None` when the backend
/// cannot represent it.
pub fn param_types(ctxt: &GlobalCtxt<'_>, ty: Ty, ptr_ty: Type) -> Option<Vec<Type>> {
    let layout = layout_of(ctxt, ty);
    Some(match layout.abi {
        Abi::Scalar(kind) => vec![scalar_type(kind, ptr_ty)?],
        Abi::ScalarPair => {
            let (first, second, _) = pair_types(ctxt, ty, ptr_ty)?;
            vec![first, second]
        }
        Abi::Aggregate => vec![ptr_ty],
        Abi::Zst | Abi::Uninhabited => Vec::new(),
        Abi::Unsized => return None,
    })
}

/// The CLIF signature of a function taking `params` and returning `ret`.
///
/// An aggregate return becomes a leading pointer argument, which the callee
/// writes into; every aggregate argument is a pointer too, and the callee
/// copies it, so passing by value keeps the caller's copy intact.
pub fn signature(
    ctxt: &GlobalCtxt<'_>,
    params: &[Ty],
    ret: Ty,
    ptr_ty: Type,
    call_conv: cranelift_codegen::isa::CallConv,
) -> Option<Signature> {
    let mut sig = Signature::new(call_conv);
    let ret_layout = layout_of(ctxt, ret);
    match ret_layout.abi {
        Abi::Scalar(kind) => sig.returns.push(AbiParam::new(scalar_type(kind, ptr_ty)?)),
        Abi::ScalarPair => {
            let (first, second, _) = pair_types(ctxt, ret, ptr_ty)?;
            sig.returns.push(AbiParam::new(first));
            sig.returns.push(AbiParam::new(second));
        }
        Abi::Aggregate => sig.params.push(AbiParam::new(ptr_ty)),
        Abi::Zst | Abi::Uninhabited => {}
        Abi::Unsized => return None,
    }
    for &param in params {
        for ty in param_types(ctxt, param, ptr_ty)? {
            sig.params.push(AbiParam::new(ty));
        }
    }
    Some(sig)
}

/// The signature of `def` instantiated at `substs`, read from its declared
/// signature rather than from a body.
pub fn signature_of_def(
    ctxt: &GlobalCtxt<'_>,
    def: shiba_hir::DefId,
    substs: &shiba_types::Substs,
    ptr_ty: Type,
    call_conv: cranelift_codegen::isa::CallConv,
) -> Option<Signature> {
    let tcx = ctxt.tcx();
    let sig = ctxt.fn_sig(def)?;
    // A projection whose self type the substitution made concrete is what its
    // impl declares: `<S as Source>::Out` at `S = Seven` is `i32`, not a type
    // with no layout.
    let params: Vec<Ty> = sig
        .inputs
        .iter()
        .map(|&ty| shiba_mono::normalize(ctxt, substs.subst(tcx, ty)))
        .collect();
    let ret = shiba_mono::normalize(ctxt, substs.subst(tcx, sig.output));
    let mut sig = signature(ctxt, &params, ret, ptr_ty, call_conv)?;
    if tracked(ctxt, def) {
        sig.params.push(AbiParam::new(ptr_ty));
    }
    Some(sig)
}

/// Whether `def` is `#[track_caller]`: its signature ends in a hidden
/// pointer to the caller's `Location` (0 for none).
pub fn tracked(ctxt: &GlobalCtxt<'_>, def: shiba_hir::DefId) -> bool {
    shiba_mono::has_attr(ctxt, def, "track_caller")
}
