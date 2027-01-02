//! `Display` for types, substitutions and regions in SPEC syntax.

use std::fmt;

use crate::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

/// A type written the way SPEC §3 writes it.
pub struct DisplayTy<'a, 'pkg> {
    tcx: &'a TyCtxt<'pkg>,
    ty: Ty,
}

impl Ty {
    /// Display `self` in SPEC syntax.
    pub fn display<'a, 'pkg>(self, tcx: &'a TyCtxt<'pkg>) -> DisplayTy<'a, 'pkg> {
        DisplayTy { tcx, ty: self }
    }
}

impl fmt::Display for DisplayTy<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_ty(f, self.ty)
    }
}

impl DisplayTy<'_, '_> {
    fn fmt_ty(&self, f: &mut fmt::Formatter<'_>, ty: Ty) -> fmt::Result {
        match self.tcx.kind(ty) {
            TyKind::Int(int) => f.write_str(int.name()),
            TyKind::Uint(uint) => f.write_str(uint.name()),
            TyKind::Float(float) => f.write_str(float.name()),
            TyKind::Bool => f.write_str("bool"),
            TyKind::Char => f.write_str("char"),
            TyKind::Str => f.write_str("str"),
            TyKind::Unit => f.write_str("()"),
            TyKind::Never => f.write_str("!"),
            TyKind::Adt(id, substs) => {
                f.write_str(self.tcx.def_name(id).as_str())?;
                if !substs.is_empty() {
                    write!(f, "<{}>", substs.display(self.tcx))?;
                }
                Ok(())
            }
            TyKind::Tuple(items) => {
                f.write_str("(")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", item.display(self.tcx))?;
                }
                if items.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            TyKind::Array(inner, len) => write!(
                f,
                "[{}; {}]",
                inner.display(self.tcx),
                len.display(self.tcx)
            ),
            TyKind::Const(value) => write!(f, "{value}"),
            TyKind::Slice(inner) => write!(f, "[{}]", inner.display(self.tcx)),
            TyKind::Ref(region, mutability, inner) => {
                f.write_str("&")?;
                if !matches!(region, Region::Erased) {
                    write!(f, "{} ", DisplayRegion(region))?;
                }
                if mutability.is_mut() {
                    f.write_str("mut ")?;
                }
                write!(f, "{}", inner.display(self.tcx))
            }
            TyKind::Ptr(mutability, inner) => {
                let keyword = if mutability.is_mut() {
                    "*mut "
                } else {
                    "*const "
                };
                write!(f, "{keyword}{}", inner.display(self.tcx))
            }
            TyKind::FnPtr(inputs, output) => {
                f.write_str("fn(")?;
                for (index, input) in inputs.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", input.display(self.tcx))?;
                }
                f.write_str(")")?;
                if !matches!(self.tcx.kind(output), TyKind::Unit) {
                    write!(f, " -> {}", output.display(self.tcx))?;
                }
                Ok(())
            }
            TyKind::FnDef(id, _) => write!(f, "fn {}", self.tcx.def_name(id)),
            TyKind::Closure(..) => f.write_str("{closure}"),
            TyKind::Opaque(id, 0, _) => write!(f, "impl Trait of `{}`", self.tcx.def_name(id)),
            TyKind::Opaque(id, index, _) => {
                write!(
                    f,
                    "impl Trait #{} of `{}`",
                    index + 1,
                    self.tcx.def_name(id)
                )
            }
            TyKind::Dyn(refs, bindings, region) => {
                f.write_str("dyn ")?;
                for (index, reference) in refs.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" + ")?;
                    }
                    let mut text = reference.clone().display(self.tcx).to_string();
                    // `Iterator<Item = u32>`: the bindings go in the brackets.
                    for &(assoc, value) in &bindings {
                        if self.tcx.pkg().def(assoc).parent != Some(reference.trait_) {
                            continue;
                        }
                        let binding =
                            format!("{} = {}", self.tcx.def_name(assoc), value.display(self.tcx));
                        if text.ends_with('>') {
                            text.insert_str(text.len() - 1, &format!(", {binding}"));
                        } else {
                            text.push_str(&format!("<{binding}>"));
                        }
                    }
                    f.write_str(&text)?;
                }
                // `'static` (the default) and an elided one print as written.
                if !(region.is_unknown() || matches!(region, Region::OPEN))
                    && matches!(region, Region::Param(_) | Region::Infer(_))
                {
                    write!(f, " + {}", DisplayRegion(region))?;
                }
                Ok(())
            }
            TyKind::Param(_, name) => f.write_str(name.as_str()),
            TyKind::Projection {
                trait_,
                substs,
                name,
            } => {
                let self_ty = substs.ty(0).unwrap_or(ty);
                write!(
                    f,
                    "<{} as {}>::{}",
                    self_ty.display(self.tcx),
                    self.tcx.def_name(trait_),
                    name
                )
            }
            // A diagnostic never shows an inference variable or an error.
            TyKind::Infer(_) | TyKind::Error => f.write_str("_"),
        }
    }
}

/// A substitution list written as `<i32, bool>` without the brackets.
pub struct DisplaySubsts<'a, 'pkg> {
    tcx: &'a TyCtxt<'pkg>,
    substs: Substs,
}

impl Substs {
    /// Display `self` in SPEC syntax, without the surrounding `<>`.
    pub fn display<'a, 'pkg>(&self, tcx: &'a TyCtxt<'pkg>) -> DisplaySubsts<'a, 'pkg> {
        DisplaySubsts {
            tcx,
            substs: self.clone(),
        }
    }
}

impl fmt::Display for DisplaySubsts<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, arg) in self.substs.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            match arg {
                GenericArg::Ty(ty) => write!(f, "{}", ty.display(self.tcx))?,
                GenericArg::Region(region) => write!(f, "{}", DisplayRegion(*region))?,
            }
        }
        Ok(())
    }
}

/// A trait applied to a type, written `Iterator<i32>`.
pub struct DisplayTraitRef<'a, 'pkg> {
    tcx: &'a TyCtxt<'pkg>,
    reference: TraitRef,
}

impl TraitRef {
    /// Display `self` in SPEC syntax.
    pub fn display<'a, 'pkg>(&self, tcx: &'a TyCtxt<'pkg>) -> DisplayTraitRef<'a, 'pkg> {
        DisplayTraitRef {
            tcx,
            reference: self.clone(),
        }
    }
}

impl fmt::Display for DisplayTraitRef<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.tcx.def_name(self.reference.trait_).as_str();
        f.write_str(name)?;
        let mut tys = self.reference.substs.tys();
        if let ("Fn" | "FnMut" | "FnOnce", Some(args), Some(output), None) =
            (name, tys.next(), tys.next(), tys.next())
        {
            // `Fn(A, B) -> R`, as it is written.
            let inputs = match self.tcx.kind(args) {
                TyKind::Tuple(items) => items,
                TyKind::Unit => Vec::new(),
                _ => vec![args],
            };
            f.write_str("(")?;
            for (index, input) in inputs.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{}", input.display(self.tcx))?;
            }
            f.write_str(")")?;
            if !matches!(self.tcx.kind(output), TyKind::Unit) {
                write!(f, " -> {}", output.display(self.tcx))?;
            }
            return Ok(());
        }
        if !self.reference.substs.is_empty() {
            write!(f, "<{}>", self.reference.substs.display(self.tcx))?;
        }
        Ok(())
    }
}

/// A region, written `'static`, `'a` or `'_`.
pub struct DisplayRegion(pub Region);

impl fmt::Display for DisplayRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Region::Static => f.write_str("'static"),
            Region::Param(index) => {
                let letter = b'a' + (index % 26) as u8;
                write!(f, "'{}", letter as char)
            }
            Region::Erased | Region::OPEN => f.write_str("'_"),
            region if region.is_unknown() => f.write_str("'_"),
            Region::Infer(var) => write!(f, "'?{}", var.0),
        }
    }
}
