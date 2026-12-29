//! An enum's discriminants, the tag each variant stores and the checks
//! on both. An enum that writes none (`A = 1`) stores variant indexes.

use std::sync::Arc;

use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::VariantKind;
use shiba_types::{IntTy, Ty, TyKind, UintTy};

use crate::check::int_bounds;
use crate::consts::{error, sext, ConstError, ConstValue};
use crate::global::{AdtDef, AdtKind, GlobalCtxt, Scope};

const OVERFLOW: &str = "enum discriminant overflowed";

/// The type of an enum's tag and the tag of each variant.
#[derive(Debug)]
pub(crate) struct Tags(Ty, Vec<u128>);

impl AdtDef {
    /// Whether a variant writes its discriminant.
    #[must_use]
    pub fn writes_discr(&self) -> bool {
        self.variants.iter().any(|variant| variant.discr.is_some())
    }

    /// Whether an `as` may read the discriminant: rustc's `is_payloadfree`.
    pub(crate) fn dataless(&self) -> bool {
        self.kind == AdtKind::Enum
            && (self.variants.iter()).all(|variant| {
                variant.fields.is_empty()
                    && (variant.discr.is_none() || variant.kind == VariantKind::Unit)
            })
    }
}

impl GlobalCtxt<'_> {
    fn discr_ty(&self, adt: &AdtDef) -> Ty {
        (adt.repr.int).unwrap_or_else(|| self.tcx().int(IntTy::Isize))
    }

    /// The discriminant of `variant`; a `u128`'s as the same bits.
    ///
    /// # Errors
    /// When it has no value or does not fit the enum's `repr`.
    pub fn discr(&self, adt: &AdtDef, variant: usize) -> Result<i128, ConstError> {
        let kind = self.tcx().kind(self.discr_ty(adt));
        let (min, max) = int_bounds(kind, self.pointer_size()).unwrap_or((i128::MIN, u128::MAX));
        let written = (adt.variants.iter().take(variant + 1).enumerate().rev())
            .find_map(|(at, variant)| Some((at, variant.discr?)));
        let (at, base) = match written {
            Some((at, def)) => match crate::consts::eval_const(self, def)? {
                ConstValue::Int(bits) => (at, bits),
                _ => return Err(error(codes::E0729, self.pkg().def(def).span, "")),
            },
            None => (0, 0),
        };
        let next = (variant - at) as u128;
        let value = if min < 0 {
            sext(base, max.count_ones() + 1)
                .checked_add(next as i128)
                .filter(|&value| value <= max as i128)
        } else {
            (base.checked_add(next))
                .filter(|&value| value <= max)
                .map(|value| value as i128)
        };
        value.ok_or_else(|| {
            let span = (adt.variants.get(variant)).map(|v| self.pkg().def(v.def_id).span);
            error(
                codes::E0738,
                span.unwrap_or(shiba_span::Span::DUMMY),
                OVERFLOW,
            )
        })
    }

    /// The integer type an enum's tag is stored in.
    #[must_use]
    pub fn tag_ty(&self, adt: &AdtDef) -> Ty {
        let tcx = self.tcx();
        if let Some(int) = adt.repr.int {
            return int;
        }
        if !adt.writes_discr() {
            // A C enum is an `int`, whatever the number of variants.
            return if adt.repr.c {
                tcx.int(IntTy::I32)
            } else if adt.variants.len() <= 1 << 8 {
                tcx.uint(UintTy::U8)
            } else if adt.variants.len() <= 1 << 16 {
                tcx.uint(UintTy::U16)
            } else {
                tcx.uint(UintTy::U32)
            };
        }
        self.tags(adt).0
    }

    /// [`Self::tag_ty`] and each variant's [`Self::tag`], for an enum that
    /// writes discriminants; kept, as each match arm asks.
    fn tags(&self, adt: &AdtDef) -> Arc<Tags> {
        let key = adt.variants.first().map(|variant| variant.def_id);
        let kept = &self.consts.tags;
        let found = (kept.lock().ok()).and_then(|tags| tags.get(&key?).cloned());
        if let Some(found) = found {
            self.replay("tags", key);
            return found;
        }
        let keeping = self.keep("tags", key);
        let tags = Arc::new(self.find_tags(adt));
        drop(keeping);
        // Inside a constant a cycle may have hidden a value.
        if let (Some(key), false, Ok(mut kept)) = (key, crate::consts::evaluating(), kept.lock()) {
            kept.insert(key, Arc::clone(&tags));
        }
        tags
    }

    fn find_tags(&self, adt: &AdtDef) -> Tags {
        let tcx = self.tcx();
        let values: Vec<i128> = (0..adt.variants.len())
            .map(|at| self.discr(adt, at).unwrap_or(at as i128))
            .collect();
        let ty = (adt.repr.int).unwrap_or_else(|| self.smallest(adt, &values));
        let max = match int_bounds(tcx.kind(ty), self.pointer_size()) {
            Some((min, max)) if min < 0 => max << 1 | 1,
            Some((_, max)) => max,
            None => u128::MAX,
        };
        let tags = values.iter().map(|&value| value as u128 & max);
        Tags(ty, tags.collect())
    }

    fn smallest(&self, adt: &AdtDef, values: &[i128]) -> Ty {
        let tcx = self.tcx();
        let low = values.iter().min().map_or(0, |&low| low);
        let high = values.iter().max().map_or(0, |&high| high);
        let fits = |ty: &Ty| {
            int_bounds(tcx.kind(*ty), 8).is_some_and(|(min, max)| min <= low && high <= max as i128)
        };
        let ints = [IntTy::I8, IntTy::I16, IntTy::I32, IntTy::I64].map(|int| tcx.int(int));
        let uints = [UintTy::U8, UintTy::U16, UintTy::U32, UintTy::U64].map(|int| tcx.uint(int));
        if adt.repr.c && fits(&ints[2]) {
            return ints[2];
        }
        let tys = if low < 0 { ints } else { uints };
        let from = if adt.repr.c { 2 } else { 0 };
        tys[from..].iter().copied().find(fits).unwrap_or(tys[3])
    }

    /// The bits of `variant`'s tag, zero-extended from [`Self::tag_ty`].
    #[must_use]
    pub fn tag(&self, adt: &AdtDef, variant: usize) -> u128 {
        if !adt.writes_discr() {
            return variant as u128;
        }
        self.tags(adt).1.get(variant).copied().unwrap_or(0)
    }

    /// The type a read of the tag of `ty` goes in, a `usize` unless the tag
    /// is wider, and what it is for `variant`.
    #[must_use]
    pub fn tag_test(&self, ty: Ty, variant: usize) -> (Ty, u128) {
        let word = self.tcx().uint(UintTy::Usize);
        let TyKind::Adt(def, _) = self.tcx().kind(ty) else {
            return (word, variant as u128);
        };
        let Some(adt) = self.adt_def(def) else {
            return (word, variant as u128);
        };
        let bits = int_bounds(self.tcx().kind(self.tag_ty(adt)), self.pointer_size());
        let wide = bits.is_some_and(|(_, max)| max > (1 << (self.pointer_size() * 8)) - 1);
        let wide = wide.then(|| self.tag_ty(adt));
        (wide.unwrap_or(word), self.tag(adt, variant))
    }
}

/// `E0738`: two equal discriminants, one that overflows, or a written one
/// on an enum with data and no `#[repr(u8)]`; or a `repr` on no variants.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    for (id, data) in scope.defs(pkg) {
        let Some(adt) = ctxt.adt_def(id).filter(|adt| adt.kind == AdtKind::Enum) else {
            continue;
        };
        let repr = adt.repr.c || adt.repr.transparent || adt.repr.int.is_some();
        if adt.variants.is_empty() && repr {
            let message = format!("`{}` has no variants, so it takes no `repr`", data.name);
            sink.emit(Diagnostic::error(codes::E0738, data.span, message));
            continue;
        }
        let written = adt.writes_discr();
        if !written && adt.repr.int.is_none() {
            continue;
        }
        let data_variant = (adt.variants.iter()).any(|variant| variant.kind != VariantKind::Unit);
        if written && data_variant && adt.repr.int.is_none() {
            let message = format!(
                "`{}` has a variant that is not a unit, so its discriminants need an integer `repr`, as `#[repr(u8)]`",
                data.name
            );
            sink.emit(Diagnostic::error(codes::E0738, data.span, message));
            continue;
        }
        let mut seen = rustc_hash::FxHashMap::default();
        for (at, variant) in adt.variants.iter().enumerate() {
            let value = match ctxt.discr(adt, at) {
                Ok(value) => value,
                Err(error) if error.code == codes::E0738 => {
                    sink.emit(Diagnostic::error(error.code, error.span, error.message));
                    break;
                }
                // Reported where the constant is checked.
                Err(_) => break,
            };
            if let Some(first) = seen.insert(value, variant.name) {
                let unsigned = matches!(
                    ctxt.tcx().kind_ref(ctxt.discr_ty(adt)),
                    TyKind::Uint(UintTy::U128)
                );
                let shown = if unsigned {
                    (value as u128).to_string()
                } else {
                    value.to_string()
                };
                let message = format!(
                    "discriminant value `{shown}` assigned more than once: to `{first}` and `{}`",
                    variant.name
                );
                let span = pkg.def(variant.def_id).span;
                sink.emit(Diagnostic::error(codes::E0738, span, message));
            }
        }
    }
}
