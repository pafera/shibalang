//! Variance of a definition's lifetime and type parameters, so a
//! constraint on `Vec<&'a T>` becomes one on `'a`.

use rustc_hash::FxHashMap;
use shiba_hir::{DefId, DefKind};
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, Region, RegionVar, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

pub(crate) use shiba_typeck::variances;
pub(super) use shiba_typeck::{regions_of, Var};

/// What a closure's body needs of the regions its type and signature name,
/// numbered `0..` as: static, the function's lifetimes, then the rest.
#[derive(Debug, Clone)]
pub(crate) struct Summary {
    pub(super) env: Ty,
    pub(super) inputs: Vec<Ty>,
    pub(super) output: Ty,
    pub(super) named: u32,
    pub(super) count: u32,
    /// (long, short).
    pub(super) needs: Vec<(u32, u32)>,
    /// (summary var, type parameter index) for every parameter this
    /// closure's `Build` numbered, so the parent maps them back to its own.
    pub(super) params: Vec<(u32, u32)>,
    /// (summary var, erased projection), mapped back the same way.
    pub(super) projs: Vec<(u32, Ty)>,
}

impl Summary {
    /// Whether the closure's result may hold the borrow of a variable it
    /// captures by reference, rather than only what that variable holds
    /// (`fn() { words[1] }` over a `Vec<&str>`).
    pub(crate) fn lends_captures(&self, tcx: &TyCtxt<'_>) -> bool {
        let captures = match tcx.kind(self.env) {
            TyKind::Tuple(items) => items,
            _ => vec![self.env],
        };
        let output = vars_of(tcx, self.output);
        captures.iter().any(|&capture| match tcx.kind(capture) {
            TyKind::Ref(Region::Infer(RegionVar(own)), _, _) => {
                output.contains(&own)
                    || (self.needs.iter())
                        .any(|(long, short)| *long == own && output.contains(short))
            }
            // A captured value is the closure's own.
            _ => vars_of(tcx, capture).iter().any(|own| {
                output.contains(own)
                    || (self.needs.iter())
                        .any(|(long, short)| long == own && output.contains(short))
            }),
        })
    }
}

pub(crate) type Summaries = FxHashMap<DefId, std::sync::Arc<Summary>>;

/// At most how many `regions_of` lists, without listing them: a `fn`'s own count too.
pub(super) fn region_count(tcx: &TyCtxt<'_>, ty: Ty) -> usize {
    fn count(tcx: &TyCtxt<'_>, ty: Ty, known: &mut FxHashMap<Ty, usize>) -> usize {
        if !(tcx.flags(ty)).intersects(TyFlags::REGION | TyFlags::ERASED) {
            return 0;
        }
        if let Some(&found) = known.get(&ty) {
            return found;
        }
        let named = |substs: &Substs| {
            let regions = substs.0.iter();
            regions
                .filter(|arg| matches!(arg, GenericArg::Region(_)))
                .count()
        };
        let own = match tcx.kind_ref(ty) {
            TyKind::Ref(..) => 1,
            TyKind::Adt(_, substs)
            | TyKind::FnDef(_, substs)
            | TyKind::Closure(_, substs)
            | TyKind::Opaque(_, _, substs)
            | TyKind::Projection { substs, .. } => named(substs),
            TyKind::Dyn(refs, ..) => 1 + refs.iter().map(|one| named(&one.substs)).sum::<usize>(),
            _ => 0,
        };
        let all = (ty.walk(tcx)).fold(own, |sum: usize, one| {
            sum.saturating_add(count(tcx, one, known))
        });
        known.insert(ty, all);
        all
    }
    count(tcx, ty, &mut FxHashMap::default())
}

pub(super) fn vars_of(tcx: &TyCtxt<'_>, ty: Ty) -> Vec<u32> {
    let mut regions = Vec::new();
    regions_of(tcx, ty, &mut regions);
    regions
        .into_iter()
        .filter_map(|region| match region {
            Region::Infer(RegionVar(var)) => Some(var),
            _ => None,
        })
        .collect()
}

pub(super) fn is_fn_trait(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> bool {
    matches!(ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
}

/// Where a `dyn` with no written region stands.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Site {
    Plain,
    /// Behind a reference of this region.
    Behind(Region),
    /// In a type that a body writes: behind `&dyn Tr` it is inferred, behind
    /// `&'a dyn Tr` it is `'a`.
    Body,
    /// In a type that inference made: no `dyn` in it has a default, for
    /// `&mut *owner` holds the owner's `dyn Tr + 'static` for less long.
    Inferred,
}

/// How many regions an `impl Trait` that `def` returns captures: what an elided
/// one in its bounds is, the lifetimes in scope, and each one written or elided
/// in a parameter.
pub(super) fn captures(ctxt: &GlobalCtxt<'_>, def: DefId) -> usize {
    let inputs = ctxt.fn_sig(def).map_or(&[][..], |sig| &sig.inputs);
    let elided: usize = (inputs.iter())
        .map(|&ty| map(ctxt, ty, Site::Plain, false, &mut |_| Region::UNNAMED))
        .map(|ty| vars_of(ctxt.tcx(), ty).len())
        .sum();
    1 + ctxt.lifetimes_above(Some(def)) as usize + elided
}

/// The trait method whose `-> impl Trait`, at an implementor not known yet, the
/// projection to `name` is, and how many lifetimes its trait declares. One
/// bounded by `'static` holds no borrow, so it captures nothing.
pub(super) fn opaque_method(
    ctxt: &GlobalCtxt<'_>,
    trait_: DefId,
    name: shiba_ast::Symbol,
) -> Option<(DefId, usize)> {
    let method = shiba_hir::opaque_assoc_method(name)?;
    let pkg = ctxt.pkg();
    let def = (pkg.children(trait_).iter().copied()).find(|&item| {
        let data = pkg.def(item);
        data.kind == DefKind::AssocFn && data.name == method
    })?;
    let hidden = (pkg.children(trait_).iter().copied()).find(|&item| {
        let data = pkg.def(item);
        data.kind == DefKind::AssocType && data.name == name
    })?;
    let owned = (ctxt.predicates_of(hidden).iter())
        .any(|bound| ctxt.lang_name(bound.trait_) == Some("Static"));
    (!owned).then(|| (def, ctxt.lifetimes_above(Some(trait_)) as usize))
}

/// `ty` with each opaque type's regions, when it has none yet: the one its
/// value is valid for, then those it captures. A trait method's has the
/// trait's lifetimes in place of the first.
pub(super) fn with_captures(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    struct Add<'a, 'pkg>(&'a GlobalCtxt<'pkg>);
    impl shiba_types::Folder for Add<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let ty = shiba_types::fold_ty(self, tcx, ty);
            let unknown = GenericArg::Region(Region::UNNAMED);
            match tcx.kind(ty) {
                TyKind::Opaque(def, index, mut substs) => {
                    let known =
                        |arg: &GenericArg| matches!(arg, GenericArg::Region(Region::Infer(_)));
                    if substs.0.iter().any(known) {
                        return ty;
                    }
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    let regions = 1 + captures(self.0, def);
                    substs.0.extend(std::iter::repeat_n(unknown, regions));
                    tcx.intern(TyKind::Opaque(def, index, substs))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } => {
                    let Some((def, own)) = opaque_method(self.0, trait_, name) else {
                        return ty;
                    };
                    let have = substs.0.len() - substs.tys().count();
                    if have > own {
                        return ty;
                    }
                    let regions = own - have + captures(self.0, def);
                    substs.0.extend(std::iter::repeat_n(unknown, regions));
                    tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    })
                }
                _ => ty,
            }
        }
    }
    if ctxt.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
        shiba_types::Folder::fold_ty(&mut Add(ctxt), ctxt.tcx(), ty)
    } else {
        ty
    }
}

/// `ty`, the declared result of a call of `def`, with the regions its opaque
/// types capture there.
pub(super) fn capture(ctxt: &GlobalCtxt<'_>, def: DefId, ty: Ty, captured: &[Region]) -> Ty {
    struct Capture<'a, 'pkg>(&'a GlobalCtxt<'pkg>, DefId, &'a [Region]);
    impl shiba_types::Folder for Capture<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let ty = shiba_types::fold_ty(self, tcx, ty);
            let captured = self.2.iter().map(|&region| GenericArg::Region(region));
            match tcx.kind(ty) {
                TyKind::Opaque(def, index, mut substs) if def == self.1 => {
                    substs.0.extend(captured);
                    tcx.intern(TyKind::Opaque(def, index, substs))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } => match opaque_method(self.0, trait_, name) {
                    Some((def, own)) if def == self.1 => {
                        substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                        // The elided one is first, then the trait's.
                        substs.0.extend(captured.clone().skip(1).take(own));
                        substs.0.extend(captured);
                        tcx.intern(TyKind::Projection {
                            trait_,
                            substs,
                            name,
                        })
                    }
                    _ => ty,
                },
                _ => ty,
            }
        }
    }
    shiba_types::Folder::fold_ty(&mut Capture(ctxt, def, captured), ctxt.tcx(), ty)
}

/// `ty` with each region replaced by `f`; `fn` types keep their elided ones.
/// A `dyn` and an opaque type get a region argument.
pub(super) fn map(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    site: Site,
    bound: bool,
    f: &mut dyn FnMut(Region) -> Region,
) -> Ty {
    let tcx = ctxt.tcx();
    let within = match site {
        Site::Inferred | Site::Body => site,
        _ => Site::Plain,
    };
    let map_args = |substs: &Substs, bound: bool, f: &mut dyn FnMut(Region) -> Region| {
        Substs(
            substs
                .0
                .iter()
                .map(|arg| match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(map(ctxt, ty, within, bound, f)),
                    GenericArg::Region(Region::Erased) if bound => *arg,
                    GenericArg::Region(region) => GenericArg::Region(f(region)),
                })
                .collect(),
        )
    };
    let kind = match tcx.kind(ty) {
        TyKind::Ref(region, m, inner) => {
            let elided = region == Region::Erased;
            let region = if bound && elided { region } else { f(region) };
            let behind = match site {
                Site::Inferred => site,
                Site::Body if elided && !bound => site,
                _ => Site::Behind(region),
            };
            TyKind::Ref(region, m, map(ctxt, inner, behind, bound, f))
        }
        TyKind::Ptr(m, inner) => TyKind::Ptr(m, map(ctxt, inner, within, bound, f)),
        TyKind::Slice(inner) => TyKind::Slice(map(ctxt, inner, within, bound, f)),
        TyKind::Array(inner, len) => TyKind::Array(map(ctxt, inner, within, bound, f), len),
        TyKind::Tuple(items) => TyKind::Tuple(
            items
                .into_iter()
                .map(|ty| map(ctxt, ty, within, bound, f))
                .collect(),
        ),
        TyKind::Adt(id, substs) => {
            let mut substs = map_args(&substs, bound, f);
            // Typeck may leave a type's lifetimes out.
            let want = ctxt.generics_of(id).lifetimes.len();
            let have = substs
                .0
                .iter()
                .filter(|arg| matches!(arg, GenericArg::Region(_)))
                .count();
            for _ in have..want {
                let region = if bound {
                    Region::Erased
                } else {
                    f(Region::Erased)
                };
                substs.0.insert(have, GenericArg::Region(region));
            }
            TyKind::Adt(id, substs)
        }
        TyKind::FnDef(id, substs) => TyKind::FnDef(id, map_args(&substs, bound, f)),
        TyKind::Closure(id, substs) => TyKind::Closure(id, map_args(&substs, bound, f)),
        TyKind::Projection {
            trait_,
            substs,
            name,
        } => TyKind::Projection {
            trait_,
            substs: map_args(&substs, bound, f),
            name,
        },
        TyKind::Opaque(id, index, substs) => {
            let mut own: Vec<Region> = (substs.0.iter())
                .filter_map(|arg| match arg {
                    GenericArg::Region(region @ Region::Infer(_)) => Some(*region),
                    _ => None,
                })
                .collect();
            if own.is_empty() {
                own.push(Region::Erased);
            }
            let mut args = map_args(
                &Substs(
                    substs
                        .0
                        .iter()
                        .filter(|arg| matches!(arg, GenericArg::Ty(_)))
                        .copied()
                        .collect(),
                ),
                bound,
                f,
            );
            args.0
                .extend(own.into_iter().map(|region| GenericArg::Region(f(region))));
            TyKind::Opaque(id, index, args)
        }
        TyKind::FnPtr(inputs, output) => TyKind::FnPtr(
            inputs
                .into_iter()
                .map(|ty| map(ctxt, ty, within, true, f))
                .collect(),
            map(ctxt, output, within, true, f),
        ),
        TyKind::Dyn(refs, bindings, region) => {
            let calls = refs.iter().any(|r| is_fn_trait(ctxt, r.trait_));
            let refs: Vec<TraitRef> = refs
                .into_iter()
                .map(|mut reference| {
                    reference.substs = map_args(&reference.substs, bound || calls, f);
                    reference
                })
                .collect();
            // Behind `&'r`, an unwritten region is `'r` (Rust's default).
            let region = match (region, site) {
                (Region::Erased, Site::Behind(outer)) => outer,
                (Region::Erased, _) if bound => region,
                _ => f(region),
            };
            let bindings = bindings
                .into_iter()
                .map(|(def, ty)| (def, map(ctxt, ty, within, bound || calls, f)))
                .collect();
            TyKind::Dyn(refs, bindings, region)
        }
        _ => return ty,
    };
    tcx.intern(kind)
}

/// `ty` as typeck knows it.
pub(super) fn erase(tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
    /// Inside a `fn` type or a `dyn Fn(..)` an erased region reads as
    /// elided (bound), so a free one there (`'static`, a named one, a
    /// variable) erases to `'static`: still free, and typeck's selection
    /// ignores which.
    struct Erase(u32);
    impl shiba_types::Folder for Erase {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            // Nothing to erase.
            let flags = TyFlags::REGION | TyFlags::PROJECTION;
            if !tcx.flags(ty).intersects(flags) {
                return ty;
            }
            let (inside, own) = match tcx.kind_ref(ty) {
                TyKind::FnPtr(..) => (true, None),
                TyKind::Dyn(refs, _, region) => {
                    let calls = refs.iter().any(|r| {
                        matches!(tcx.def_name(r.trait_).as_str(), "Fn" | "FnMut" | "FnOnce")
                    });
                    // The `'static` default stays, as typeck lowered it.
                    let own = match *region {
                        Region::Static | Region::Infer(RegionVar(0)) => Region::Static,
                        region => self.fold_region(tcx, region),
                    };
                    (calls, Some(own))
                }
                _ => (false, None),
            };
            self.0 += u32::from(inside);
            let ty = shiba_types::fold_ty(self, tcx, ty);
            self.0 -= u32::from(inside);
            match tcx.kind(ty) {
                TyKind::Dyn(refs, bindings, region) if own.is_some_and(|own| own != region) => {
                    tcx.intern(TyKind::Dyn(refs, bindings, own.unwrap_or(region)))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } if shiba_hir::opaque_assoc_method(name).is_some() => {
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    })
                }
                TyKind::Opaque(id, index, mut substs) => {
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    tcx.intern(TyKind::Opaque(id, index, substs))
                }
                _ => ty,
            }
        }
        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            if self.0 > 0 && region != Region::Erased {
                Region::Static
            } else {
                Region::Erased
            }
        }
    }
    shiba_types::Folder::fold_ty(&mut Erase(0), tcx, ty)
}
