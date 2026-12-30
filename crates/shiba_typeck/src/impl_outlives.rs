//! An impl's self type meets its trait's `Self: 'x` (`trait K<'x>:
//! 'x`), supertraits' included, under the impl's bounds and the bounds its
//! header's types imply (rustc's E0309/E0478 on the impl's trait ref).

use rustc_hash::FxHashSet;
use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, ItemKind};
use shiba_span::Span;
use shiba_types::{fold_ty, Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use crate::global::GlobalCtxt;
use crate::method_regions::has_self;

/// What the impl may assume: `'a: 'b`, and `T: 'a` by parameter index.
#[derive(Default)]
pub(crate) struct Facts {
    pub(crate) regions: FxHashSet<(Region, Region)>,
    pub(crate) params: FxHashSet<(u32, Region)>,
    /// `<T as Tr>::Out: 'a`, which says nothing of `T`.
    pub(crate) aliases: FxHashSet<(Ty, Region)>,
}

enum Lacks {
    Type(String),
    Region(Region),
}

impl Facts {
    /// Whether `long: short` follows. An unnamed region proves nothing wrong.
    fn region(&self, long: Region, short: Region) -> bool {
        // An elided region left after `Fresh` is bound: nothing is asked.
        if !matches!(short, Region::Static | Region::Param(_)) {
            return true;
        }
        let mut seen = vec![long];
        let mut at = 0;
        while let Some(&r) = seen.get(at) {
            if r == short || r == Region::Static {
                return true;
            }
            for &(a, b) in &self.regions {
                if a == r && !seen.contains(&b) {
                    seen.push(b);
                }
            }
            at += 1;
        }
        false
    }

    fn param(&self, param: u32, short: Region) -> bool {
        (self.params.iter()).any(|&(p, long)| p == param && self.region(long, short))
    }

    /// What the traits in `env` say of a type and of its associated types: `T: Tr<'r>` with
    /// `trait Tr<'a>: 'a`, `type Out: 'a` or `type Out: 'static`.
    pub(crate) fn said(&mut self, ctxt: &GlobalCtxt<'_>, env: Vec<TraitRef>) {
        let tcx = ctxt.tcx();
        for bound in crate::check::deep_env(ctxt, crate::check::complete_env(ctxt, env)) {
            if ctxt.lang_name(bound.trait_) == Some("Static") {
                self.add(tcx, bound.self_ty, Region::Static);
            }
            for index in ctxt.trait_self_outlives(bound.trait_) {
                if let Some(region) = bound.substs.region(index as usize) {
                    self.add(tcx, bound.self_ty, region);
                }
            }
            for &item in ctxt.pkg().children(bound.trait_) {
                // Each use of a `type Item<'x>` has lifetimes of its own.
                if !ctxt.generics_of(item).lifetimes.is_empty() {
                    continue;
                }
                for index in ctxt.item_outlives(item) {
                    let Some(region) = bound.substs.region(index as usize) else {
                        continue;
                    };
                    let mut args = vec![GenericArg::Ty(bound.self_ty)];
                    args.extend(bound.substs.0.iter().copied());
                    let name = ctxt.pkg().def(item).name;
                    self.add(tcx, ctxt.projection(bound.trait_, args, name), region);
                }
            }
        }
    }

    /// Whether the associated type `ty` outlives `short`: it is said, or all that it is
    /// made of does.
    fn alias(&self, tcx: &TyCtxt<'_>, ty: Ty, short: Region) -> bool {
        (self.aliases.iter()).any(|&(known, long)| known == ty && self.region(long, short))
            || match tcx.kind(ty) {
                TyKind::Projection { substs, .. } => substs.0.iter().all(|arg| match *arg {
                    GenericArg::Ty(ty) => self.lacks(tcx, ty, short).is_none(),
                    GenericArg::Region(region) => self.region(region, short),
                }),
                _ => true,
            }
    }

    /// The part of `ty` that is not known to outlive `short`.
    fn lacks(&self, tcx: &TyCtxt<'_>, ty: Ty, short: Region) -> Option<Lacks> {
        let (regions, params) = parts(tcx, ty);
        if let Some(&(_, name)) = params.iter().find(|&&(p, _)| !self.param(p, short)) {
            return Some(Lacks::Type(name.to_string()));
        }
        if let Some(&long) = regions.iter().find(|&&r| !self.region(r, short)) {
            return Some(Lacks::Region(long));
        }
        let mut inner = Vec::new();
        aliases(tcx, ty, &mut inner);
        let alias = (inner.into_iter()).find(|&ty| !self.alias(tcx, ty, short))?;
        Some(Lacks::Type(alias.display(tcx).to_string()))
    }

    /// `ty: long` gives each of its parts `: long`.
    pub(crate) fn add(&mut self, tcx: &TyCtxt<'_>, ty: Ty, long: Region) {
        // One that a `fn` type binds is nobody's.
        if long == Region::Erased {
            return;
        }
        let (regions, params) = parts(tcx, ty);
        self.regions.extend(regions.into_iter().map(|r| (r, long)));
        let mut inner = Vec::new();
        aliases(tcx, ty, &mut inner);
        self.aliases.extend(inner.into_iter().map(|ty| (ty, long)));
        self.params
            .extend(params.into_iter().map(|(p, _)| (p, long)));
    }

    /// What the well-formed `types` give: `&'a T` says that `T: 'a`.
    pub(crate) fn implied(&mut self, ctxt: &GlobalCtxt<'_>, types: Vec<Ty>) {
        let tcx = ctxt.tcx();
        // Bounded: a polymorphically recursive struct expands without end.
        let mut seen = FxHashSet::default();
        let mut stack = types;
        while let Some(ty) = stack.pop() {
            if seen.len() > 512 || !seen.insert(ty) {
                continue;
            }
            match tcx.kind(ty) {
                TyKind::Ref(region, _, inner) => self.add(tcx, inner, region),
                TyKind::Adt(def, substs) => {
                    // Its declared `T: 'a` and `'a: 'b` hold where it is well-formed.
                    let region = |index: u32| substs.region(index as usize);
                    for (long, short) in ctxt.declared_outlives(def) {
                        if let (Some(long), Some(short)) = (region(long), region(short)) {
                            self.regions.insert((long, short));
                        }
                    }
                    for long in ctxt.declared_static(def).into_iter().filter_map(region) {
                        self.regions.insert((long, Region::Static));
                    }
                    for (p, short) in ctxt.declared_param_outlives(def) {
                        if let (Some(arg), Some(short)) = (substs.ty(p as usize), region(short)) {
                            self.add(tcx, arg, short);
                        }
                    }
                    let statics = (ctxt.predicates_of(def).iter())
                        .filter(|bound| ctxt.lang_name(bound.trait_) == Some("Static"))
                        .map(|bound| substs.subst(tcx, bound.self_ty));
                    for arg in statics.collect::<Vec<_>>() {
                        self.add(tcx, arg, Region::Static);
                    }
                    let params = ctxt.declared_param_static(def).into_iter();
                    for arg in params.filter_map(|p| substs.ty(p as usize)) {
                        self.add(tcx, arg, Region::Static);
                    }
                    for variant in ctxt.adt_def(def).map_or(&[][..], |adt| &adt.variants) {
                        stack.extend(
                            variant
                                .fields
                                .iter()
                                .map(|field| substs.subst(tcx, field.ty)),
                        );
                    }
                }
                _ => {}
            }
            stack.extend(ty.walk(tcx));
        }
    }
}

/// The associated types in `ty`, those in the arguments of another left out.
pub(crate) fn aliases(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Ty>) {
    // A type that has a part many times is long to look through.
    let mut seen = FxHashSet::default();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match tcx.kind_ref(ty) {
            TyKind::Projection { .. } => out.push(ty),
            TyKind::Opaque(..) | TyKind::Closure(..) => {}
            _ => stack.extend(ty.walk(tcx)),
        }
    }
}

/// The regions and type parameters `ty: 'r` asks `: 'r` of. A projection's
/// or an opaque type's are not known here and are left out. An elided region
/// left after [`Fresh`] is bound by a `fn` type and asks nothing.
pub(crate) fn parts(tcx: &TyCtxt<'_>, ty: Ty) -> (Vec<Region>, Vec<(u32, Symbol)>) {
    let (mut regions, mut params) = (Vec::new(), Vec::new());
    let mut seen = FxHashSet::default();
    let mut stack = vec![ty];
    let push = |args: &Substs, regions: &mut Vec<Region>| {
        for arg in &args.0 {
            if let GenericArg::Region(region) = arg {
                regions.push(*region);
            }
        }
    };
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) => regions.push(region),
            TyKind::Dyn(refs, bindings, region) => {
                regions.push(region);
                for reference in &refs {
                    push(&reference.substs, &mut regions);
                    stack.extend(reference.substs.tys());
                }
                stack.extend(bindings.iter().map(|&(_, value)| value));
                continue;
            }
            TyKind::Adt(_, substs) | TyKind::FnDef(_, substs) => push(&substs, &mut regions),
            TyKind::Param(index, name) => params.push((index, name)),
            TyKind::Projection { .. } | TyKind::Opaque(..) | TyKind::Closure(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    regions.retain(|&region| region != Region::Erased);
    (regions, params)
}

/// Each elided region of the header is its own fresh lifetime, numbered past
/// any declared one; one a `fn` type or a `dyn Fn(..)` binds stays elided.
struct Fresh<'c, 'pkg> {
    ctxt: &'c GlobalCtxt<'pkg>,
    next: u32,
    bound: bool,
}

/// The first index [`Fresh`] gives.
pub(crate) const FRESH: u32 = 1 << 29;

impl Fresh<'_, '_> {
    /// Whether `ty` binds the lifetimes elided in it.
    fn binds(&self, tcx: &TyCtxt, ty: Ty) -> bool {
        match tcx.kind(ty) {
            TyKind::FnPtr(..) => true,
            TyKind::Dyn(refs, ..) => refs.iter().any(|r| {
                matches!(
                    self.ctxt.lang_name(r.trait_),
                    Some("Fn" | "FnMut" | "FnOnce")
                )
            }),
            _ => false,
        }
    }
}

impl Folder for Fresh<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let bound = self.bound;
        self.bound |= self.binds(tcx, ty);
        let ty = fold_ty(self, tcx, ty);
        self.bound = bound;
        ty
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if region != Region::Erased || self.bound {
            return region;
        }
        self.next += 1;
        Region::Param(self.next - 1)
    }
}

/// Numbers the lifetimes of [`Fresh`] from here on instead, and counts them.
pub(crate) struct Renumber(pub(crate) u32, pub(crate) u32);

impl Folder for Renumber {
    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Param(index) if index >= FRESH => {
                self.1 = self.1.max(index - FRESH + 1);
                Region::Param(self.0 + index - FRESH)
            }
            _ => region,
        }
    }
}

/// An impl's associated type with [`Fresh`] lifetimes: `Self` has the header's, and one that
/// another impl's elided is known by nothing.
struct OfImpl<'c, 'pkg> {
    fresh: Fresh<'c, 'pkg>,
    /// `Self` as it is written and as it is numbered.
    own: (Ty, Ty),
    /// Whether the source says `Self`: the `&str` of `fn(&str)` is not that of `for &str`.
    says_self: bool,
}

impl Folder for OfImpl<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if ty == self.own.0 && (self.says_self || !self.fresh.bound) {
            return self.own.1;
        }
        let bound = self.fresh.bound;
        self.fresh.bound |= self.fresh.binds(tcx, ty);
        let ty = fold_ty(self, tcx, ty);
        self.fresh.bound = bound;
        ty
    }

    fn fold_region(&mut self, tcx: &TyCtxt, region: Region) -> Region {
        self.fresh.fold_region(tcx, region)
    }
}

/// The trait reference of the impl `id` with [`Fresh`] lifetimes.
pub(crate) fn numbered(ctxt: &GlobalCtxt<'_>, id: DefId, reference: &TraitRef) -> TraitRef {
    let tcx = ctxt.tcx();
    let mut fresh = Fresh {
        ctxt,
        next: FRESH,
        bound: false,
    };
    let mut named = TraitRef {
        self_ty: fresh.fold_ty(tcx, reference.self_ty),
        ..reference.clone()
    };
    // `impl Add for V<'_>` adds a `Self`, `impl Add<V<'_>> for V<'_>` a type of its own.
    if named.self_ty != reference.self_ty && named.substs.tys().next().is_some() {
        named = crate::lower::header_named(ctxt, id, &named).unwrap_or(named);
    }
    named.substs = fresh.fold_substs(tcx, named.substs);
    named
}

/// `E0744` unless the impl `id`'s `type Name` outlives each lifetime that the trait's,
/// `wanted`, has as a bound (rustc E0477). `item` is the impl's own, and `value` its type.
pub(crate) fn check_item(
    ctxt: &GlobalCtxt<'_>,
    (id, wanted, item): (DefId, DefId, DefId),
    reference: &TraitRef,
    value: Ty,
    span: Span,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let asked = ctxt.item_outlives(wanted);
    if asked.is_empty() || value.has_error(tcx) {
        return;
    }
    let written = reference.self_ty;
    let reference = numbered(ctxt, id, reference);
    let mut of_impl = OfImpl {
        fresh: Fresh {
            ctxt,
            next: FRESH + (1 << 28),
            bound: false,
        },
        own: (written, reference.self_ty),
        says_self: matches!(ctxt.pkg().item(item), Some(ItemKind::TypeAlias(alias))
            if alias.ty.as_ref().is_some_and(has_self)),
    };
    let value = of_impl.fold_ty(tcx, value);
    let of_trait = ctxt.generics_of(reference.trait_).lifetimes.len() as u32;
    let above = ctxt.lifetimes_above(Some(id));
    let header = std::iter::once(reference.self_ty).chain(reference.substs.tys());
    let mut facts = facts(ctxt, id, header.collect());
    facts.said(ctxt, ctxt.predicates_of(id).to_vec());
    for (ty, short) in ctxt.declared_proj_outlives(id) {
        facts.add(tcx, ty, Region::Param(short));
    }
    for (long, short) in ctxt.declared_outlives(item) {
        (facts.regions).insert((Region::Param(long), Region::Param(short)));
    }
    for index in asked {
        // The lifetimes of `type Name<'x>` itself follow the impl's, as they do the trait's.
        let short = match index.checked_sub(of_trait) {
            None => reference.substs.region(index as usize),
            Some(own) => Some(Region::Param(above + own)),
        };
        let Some(short) = short else {
            continue;
        };
        let what = match facts.lacks(tcx, value, short) {
            None => continue,
            Some(Lacks::Type(name)) => name,
            Some(Lacks::Region(region)) => show(ctxt, item, region),
        };
        let message = format!(
            "`type {}` has to outlive `{}`, as the trait `{}` says, which `{what}` may not",
            ctxt.pkg().def(wanted).name,
            show(ctxt, item, short),
            tcx.def_name(reference.trait_),
        );
        sink.emit(Diagnostic::error(codes::E0744, span, message));
        return;
    }
}

/// The impl's declared bounds, its elaborated where-clauses' `T: Tr<'r>` with
/// `trait Tr<'a>: 'a`, and what its header's types imply: `&'r T` gives
/// `T: 'r`, and so does a struct with such a field (RFC 2093).
fn facts(ctxt: &GlobalCtxt<'_>, id: DefId, header: Vec<Ty>) -> Facts {
    let tcx = ctxt.tcx();
    let mut facts = Facts::default();
    let param = Region::Param;
    for (long, short) in ctxt.declared_outlives(id) {
        facts.regions.insert((param(long), param(short)));
    }
    facts.regions.extend(
        ctxt.declared_static(id)
            .into_iter()
            .map(|r| (param(r), Region::Static)),
    );
    for (p, short) in ctxt.declared_param_outlives(id) {
        facts.params.insert((p, param(short)));
    }
    facts.params.extend(
        ctxt.declared_param_static(id)
            .into_iter()
            .map(|p| (p, Region::Static)),
    );
    for bound in crate::check::param_env(ctxt, id) {
        let TyKind::Param(p, _) = tcx.kind(bound.self_ty) else {
            continue;
        };
        if ctxt.lang_name(bound.trait_) == Some("Static") {
            facts.params.insert((p, Region::Static));
        }
        for index in ctxt.trait_self_outlives(bound.trait_) {
            if let Some(region) = bound.substs.region(index as usize) {
                facts.params.insert((p, region));
            }
        }
    }
    facts.implied(ctxt, header);
    facts
}

fn show(ctxt: &GlobalCtxt<'_>, id: DefId, region: Region) -> String {
    match region {
        Region::Param(index) => ctxt.lifetime_name(id, index).map_or_else(
            || "'_".to_string(),
            |name| format!("'{}", name.as_str().trim_start_matches('\'')),
        ),
        _ => "'static".to_string(),
    }
}

/// `E0805` unless impl `id`'s self type outlives each region its trait, or a
/// supertrait, asks of `Self`.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let tcx = ctxt.tcx();
    let Some(reference) = ctxt.impl_trait_ref(id) else {
        return;
    };
    if reference.self_ty.has_error(tcx) {
        return;
    }
    let reference = numbered(ctxt, id, reference);
    let mut wanted = Vec::new();
    for bound in crate::check::elaborate(ctxt, vec![reference.clone()]) {
        for index in ctxt.trait_self_outlives(bound.trait_) {
            if let Some(region) = bound.substs.region(index as usize) {
                wanted.push((bound.trait_, bound.self_ty, region));
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let facts = facts(
        ctxt,
        id,
        std::iter::once(reference.self_ty)
            .chain(reference.substs.tys())
            .collect(),
    );
    for (trait_, self_ty, short) in wanted {
        let (regions, params) = parts(tcx, self_ty);
        let what = if let Some((_, name)) = params.iter().find(|&&(p, _)| !facts.param(p, short)) {
            format!("the parameter type `{name}` may not live long enough")
        } else if let Some(&long) = regions.iter().find(|&&r| !facts.region(r, short)) {
            format!(
                "lifetime bound not satisfied: `{}` does not outlive `{}`",
                show(ctxt, id, long),
                show(ctxt, id, short)
            )
        } else {
            continue;
        };
        let span = match ctxt.pkg().item(id) {
            Some(ItemKind::Impl(def)) => def.self_ty.span,
            _ => ctxt.pkg().def(id).span,
        };
        let message = format!(
            "{what}: `{}` requires `Self: {}` of the impl's type (add the bound to the impl)",
            tcx.def_name(trait_),
            show(ctxt, id, short)
        );
        sink.emit(Diagnostic::error(codes::E0805, span, message));
        return;
    }
}
