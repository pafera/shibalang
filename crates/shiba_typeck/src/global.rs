//! Every type-level fact about a package, computed once.

use std::any::{Any, TypeId};
use std::hash::{BuildHasher, Hash};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use shiba_ast::rehome::{Move, Rehome};
use shiba_ast::{Attr, Symbol, Vis};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{
    DefData, DefId, DefKind, EnumDef, Headers, HirExpr, HirType, ItemKind, Package, PkgId, PrimTy,
    StructDef, StructKind, VariantKind,
};
use shiba_span::FileId;
use shiba_span::Span;
use shiba_types::{
    erase_regions, fold_ty, Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags,
    TyKind, TyStore,
};

use crate::binding::Binding;
use crate::infer::{ClosureKind, TypeckResults};
use crate::lower::{int_ty, uint_ty, Lowerer};
use crate::variances::{Guess, Variances};
use shiba_hir::{Read, Reader};

/// What a struct or enum is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdtKind {
    Struct(StructKind),
    Enum,
}

/// A struct or enum, with every field type in terms of its own parameters.
#[derive(Debug, Clone)]
pub struct AdtDef {
    pub kind: AdtKind,
    /// One entry for a struct, one per variant for an enum.
    pub variants: Vec<VariantDef>,
    pub repr: Repr,
}

impl AdtDef {
    /// The variant called `name`.
    #[must_use]
    pub fn variant(&self, name: Symbol) -> Option<&VariantDef> {
        self.variants.iter().find(|variant| variant.name == name)
    }

    /// A struct's one variant. An enum's fields are only a match's to
    /// read.
    #[must_use]
    pub fn as_struct(&self) -> Option<&VariantDef> {
        match self.kind {
            AdtKind::Struct(_) => self.variants.first(),
            AdtKind::Enum => None,
        }
    }
}

/// One variant; a struct has exactly one, named after the struct.
#[derive(Debug, Clone)]
pub struct VariantDef {
    pub def_id: DefId,
    pub name: Symbol,
    pub kind: VariantKind,
    pub fields: Vec<FieldDef>,
    /// The `const` holding a written discriminant (`= 1`).
    pub discr: Option<DefId>,
}

/// One field.
#[derive(Debug, Clone)]
pub struct FieldDef {
    pub def_id: DefId,
    pub name: Symbol,
    pub ty: Ty,
    pub vis: Vis,
}

/// The `#[repr(...)]` of a struct or enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repr {
    pub c: bool,
    pub transparent: bool,
    pub packed: bool,
    /// The integer type a `#[repr(u8)]` enum is tagged with.
    pub int: Option<Ty>,
}

impl Repr {
    /// The layout of an item with no `repr` attribute.
    pub const NONE: Repr = Repr {
        c: false,
        transparent: false,
        packed: false,
        int: None,
    };

    /// Read every `#[repr(...)]` of an item.
    pub(crate) fn of(tcx: &TyCtxt, attrs: &[Attr]) -> Repr {
        let mut repr = Repr::NONE;
        for attr in attrs {
            if attr.name.name.as_str() != "repr" {
                continue;
            }
            for arg in &attr.args {
                match arg.name.name.as_str() {
                    "c" | "C" => repr.c = true,
                    "transparent" => repr.transparent = true,
                    "packed" => repr.packed = true,
                    name => repr.int = tag_ty(tcx, name),
                }
            }
        }
        repr
    }
}

fn tag_ty(tcx: &TyCtxt, name: &str) -> Option<Ty> {
    match PrimTy::from_name(name)? {
        PrimTy::Int(int) => Some(tcx.int(int_ty(int))),
        PrimTy::Uint(uint) => Some(tcx.uint(uint_ty(uint))),
        _ => None,
    }
}

/// A function's type-level signature.
#[derive(Debug, Clone)]
pub struct FnSig {
    pub inputs: Vec<Ty>,
    pub output: Ty,
    pub is_unsafe: bool,
    pub abi: Option<Symbol>,
    /// Whether the first input is a `self` receiver.
    pub has_self: bool,
}

/// What a `-> impl Trait` promises: the traits, and the associated types
/// they bind (`Iterator<Item = i32>`), each on the opaque type at the
/// function's own parameters.
#[derive(Debug, Clone, Default)]
pub struct OpaqueBounds {
    pub traits: Vec<TraitRef>,
    pub bindings: Vec<Binding>,
}

impl OpaqueBounds {
    /// The type arguments of the traits, without the opaque type `ty` itself, which is `Rhs` in
    /// `impl Add` and may be within one (`trait Tr<R = Option<Self>>`): what walks a type would
    /// not end.
    pub(crate) fn args<'a>(&'a self, tcx: &'a TyCtxt<'_>, ty: Ty) -> impl Iterator<Item = Ty> + 'a {
        (self.traits.iter())
            .flat_map(|bound| bound.substs.tys())
            .filter(move |&arg| !same_opaque(tcx, arg, ty))
            .map(move |arg| put_for_opaque(tcx, arg, ty, tcx.error()))
    }

    /// The bounds as the function's body has to meet them: `impl Add` for the `hidden` type is
    /// `Add<hidden>`. `ty` is the opaque type.
    pub fn reveal(&mut self, tcx: &TyCtxt<'_>, ty: Ty, hidden: Ty) {
        let named = (self.bindings.iter_mut()).map(|binding| &mut binding.bound);
        for bound in self.traits.iter_mut().chain(named) {
            for arg in &mut bound.substs.0 {
                if let GenericArg::Ty(arg) = arg {
                    *arg = put_for_opaque(tcx, *arg, ty, hidden);
                }
            }
        }
    }
}

/// Whether both are one `impl Trait` of one function at the same types, whatever its lifetimes:
/// in `f(f(1))` the argument is not what the outer call returns.
pub(crate) fn same_opaque(tcx: &TyCtxt<'_>, a: Ty, b: Ty) -> bool {
    let (TyKind::Opaque(x, i, xs), TyKind::Opaque(y, j, ys)) = (tcx.kind_ref(a), tcx.kind_ref(b))
    else {
        return false;
    };
    let erased = |ty| erase_regions(tcx, ty);
    (x, i) == (y, j) && xs.tys().map(erased).eq(ys.tys().map(erased))
}

/// `ty` with `to` wherever it names the `impl Trait` that `opaque` is.
pub(crate) fn put_for_opaque(tcx: &TyCtxt<'_>, ty: Ty, opaque: Ty, to: Ty) -> Ty {
    struct Put {
        opaque: Ty,
        to: Ty,
    }
    impl Folder for Put {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if same_opaque(tcx, ty, self.opaque) {
                return self.to;
            }
            fold_ty(self, tcx, ty)
        }
    }
    Put { opaque, to }.fold_ty(tcx, ty)
}

/// The generic parameters of one definition.
#[derive(Debug, Clone)]
pub struct Generics {
    /// The definition these parameters belong to, if it is nested in another.
    pub parent: Option<DefId>,
    /// How many type parameters come before these: the enclosing chain's, and
    /// a trait's `Self`. A parameter's index is `offset` plus its position.
    pub offset: u32,
    pub params: Vec<GenericParam>,
    pub lifetimes: Vec<Symbol>,
    /// Declared `'long: 'short` bounds, by name.
    pub outlives: Vec<(Symbol, Symbol)>,
    /// Declared `T: 'a` bounds, a type parameter outliving a named
    /// lifetime (`None` for `'static`). Without them `T: 'r` would be no
    /// obligation at all.
    pub type_outlives: Vec<(DefId, Option<Symbol>)>,
    /// The `<...>` of the declaration, or the point right after its name.
    pub span: Span,
}

/// One type or const parameter, in declaration order.
#[derive(Debug, Clone, Copy)]
pub struct GenericParam {
    pub def_id: DefId,
    pub name: Symbol,
    /// `const N: usize`: its argument is a const, not a type.
    pub is_const: bool,
}

impl GenericParam {
    /// This parameter, if it is a const.
    pub(crate) fn const_id(&self) -> Option<DefId> {
        self.is_const.then_some(self.def_id)
    }
}

impl Generics {
    fn empty(span: Span) -> Generics {
        Generics {
            parent: None,
            offset: 0,
            params: Vec::new(),
            lifetimes: Vec::new(),
            outlives: Vec::new(),
            type_outlives: Vec::new(),
            span,
        }
    }

    fn new(parent: Option<DefId>, hir: Option<&shiba_hir::Generics>) -> Generics {
        let Some(hir) = hir else {
            return Generics::empty(Span::DUMMY);
        };
        Generics {
            parent,
            offset: 0,
            params: hir
                .params
                .iter()
                .map(|param| GenericParam {
                    def_id: param.def_id,
                    name: param.name,
                    is_const: param.is_const,
                })
                .collect(),
            lifetimes: hir.lifetimes.iter().map(|lifetime| lifetime.name).collect(),
            outlives: (hir.outlives.iter())
                .map(|(long, short)| (long.name, short.name))
                .collect(),
            type_outlives: (hir.type_outlives.iter())
                .map(|&(param, lifetime)| {
                    let name = lifetime.name.as_str().trim_start_matches('\'');
                    let short = (name != "static").then_some(lifetime.name);
                    (param, short)
                })
                .collect(),
            span: hir.span,
        }
    }

    /// The index of a type parameter of this definition.
    #[must_use]
    pub fn param_index(&self, def: DefId) -> Option<u32> {
        self.params
            .iter()
            .position(|param| param.def_id == def)
            .map(|index| self.offset + index as u32)
    }

    /// The index of the lifetime parameter called `name`.
    #[must_use]
    pub fn lifetime_index(&self, name: Symbol) -> Option<u32> {
        self.lifetimes
            .iter()
            .position(|&lifetime| lifetime == name)
            .map(|index| index as u32)
    }

    /// The arguments that leave every parameter in place.
    pub fn identity(&self, tcx: &TyCtxt) -> Substs {
        let mut args = Vec::with_capacity(self.lifetimes.len() + self.params.len());
        for index in 0..self.lifetimes.len() {
            args.push(GenericArg::Region(Region::Param(index as u32)));
        }
        for (index, param) in self.params.iter().enumerate() {
            args.push(GenericArg::Ty(
                tcx.intern(TyKind::Param(self.offset + index as u32, param.name)),
            ));
        }
        Substs::new(args)
    }

    /// How many type parameters the enclosing chain contributes.
    #[must_use]
    pub fn chain_len(&self) -> u32 {
        self.offset + self.params.len() as u32
    }
}

/// Only `span` names a file.
impl Rehome for Generics {
    fn rehome(&mut self, by: Move) {
        let Generics {
            parent: _,
            offset: _,
            params: _,
            lifetimes: _,
            outlives: _,
            type_outlives: _,
            span,
        } = self;
        span.rehome(by);
    }
}

static NO_GENERICS: Generics = Generics {
    parent: None,
    offset: 0,
    params: Vec::new(),
    lifetimes: Vec::new(),
    outlives: Vec::new(),
    type_outlives: Vec::new(),
    span: Span::DUMMY,
};

/// Every type-level fact about a package.
pub struct GlobalCtxt<'pkg> {
    tcx: TyCtxt<'pkg>,
    generics: FxHashMap<DefId, Generics>,
    param_owners: FxHashMap<DefId, (DefId, u32)>,
    types: FxHashMap<DefId, Ty>,
    sigs: FxHashMap<DefId, FnSig>,
    predicates: FxHashMap<DefId, Vec<TraitRef>>,
    /// The `Name = Type` bindings of each definition's where-clauses.
    bindings: FxHashMap<DefId, Vec<Binding>>,
    /// The bounds of each `impl Trait` a function returns, in the order its
    /// return type writes them.
    opaques: FxHashMap<DefId, Vec<OpaqueBounds>>,
    impl_traits: FxHashMap<DefId, TraitRef>,
    trait_impls: FxHashMap<DefId, Vec<DefId>>,
    inherent_impls: FxHashMap<DefId, Vec<DefId>>,
    adts: FxHashMap<DefId, AdtDef>,
    /// Every impl block, in definition order: method probing walks it once
    /// per call, so it is built once rather than per lookup.
    impls: Vec<DefId>,
    /// The impl blocks that define a method called each name. Method probing
    /// asks for one name at a time, and scanning every impl for it is what
    /// made a 100k-line package take four seconds.
    impls_by_method: FxHashMap<Symbol, Vec<DefId>>,
    /// The types and traits `std` defines, by name: the language items.
    lang: FxHashMap<Symbol, DefId>,
    /// `lang` by the name's text, so a lookup takes no interner lock.
    lang_by_str: FxHashMap<&'static str, DefId>,
    /// The first definition of each name and kind.
    by_name: FxHashMap<(&'static str, DefKind), DefId>,
    /// The impls of each trait for each struct or enum, in source order.
    adt_trait_impls: FxHashMap<(DefId, DefId), Vec<DefId>>,
    /// The `Drop` impl of each struct or enum that has one.
    drop_impls: FxHashMap<DefId, DefId>,
    memos: Memos,
    /// The types a structural trait holds for in every body ([`Self::auto_holds`]).
    autos: [RwLock<FxHashSet<(DefId, Ty)>>; MEMO_SHARDS],
    /// Each checked closure's kind and signature (in its owner's
    /// parameters), so mono's solver can select `Fn` bounds on it, and its
    /// environment.
    closures: Mutex<FxHashMap<DefId, (ClosureInfo, Option<Ty>)>>,
    /// The type each checked body returns for each of its `impl Trait`s, in the
    /// function's parameters; mono replaces the opaque types with them.
    hidden: Mutex<FxHashMap<DefId, Vec<Ty>>>,
    /// The same before the check that none is made of itself.
    written: Mutex<FxHashMap<DefId, Vec<Ty>>>,
    /// The functions whose opaque type each body mono instantiated names:
    /// its object depends on their bodies too.
    opaque_uses: Mutex<FxHashMap<DefId, Vec<DefId>>>,
    /// See [`Self::note_searched`].
    searched: Mutex<FxHashMap<DefId, FxHashSet<DefId>>>,
    /// Constant values and `const fn` bodies, evaluated once.
    pub(crate) consts: crate::consts::Cache,
    /// The target's pointer width in bytes.
    pointer_size: u64,
    /// The variances of each definition's lifetime and type parameters.
    variances: Mutex<FxHashMap<DefId, Variances>>,
    /// Whether each type names every borrow it can hold ([`Self::names_borrows`]).
    names_borrows: Mutex<FxHashMap<DefId, bool>>,
    /// What [`crate::method_regions::invariant`] found of each type.
    invariant: RwLock<FxHashMap<DefId, bool>>,
    /// Each trait's impls as written, for lowering, which comes before `trait_impls`.
    written_impls: OnceLock<FxHashMap<DefId, Vec<DefId>>>,
    /// The consts and fns of the inherent impls by name, for lowering too.
    written_items: OnceLock<FxHashMap<Symbol, Vec<DefId>>>,
    /// The impl headers lowered before their turn.
    headers: Mutex<FxHashMap<DefId, Option<TraitRef>>>,
}

/// A [`GlobalCtxt`] without the package it borrows, kept by a resident
/// compiler across builds whose items are unchanged (docs/architecture.md, Resident compiler).
pub struct Detached {
    tcx: TyStore,
    generics: FxHashMap<DefId, Generics>,
    param_owners: FxHashMap<DefId, (DefId, u32)>,
    types: FxHashMap<DefId, Ty>,
    sigs: FxHashMap<DefId, FnSig>,
    predicates: FxHashMap<DefId, Vec<TraitRef>>,
    bindings: FxHashMap<DefId, Vec<Binding>>,
    opaques: FxHashMap<DefId, Vec<OpaqueBounds>>,
    impl_traits: FxHashMap<DefId, TraitRef>,
    trait_impls: FxHashMap<DefId, Vec<DefId>>,
    inherent_impls: FxHashMap<DefId, Vec<DefId>>,
    adts: FxHashMap<DefId, AdtDef>,
    impls: Vec<DefId>,
    impls_by_method: FxHashMap<Symbol, Vec<DefId>>,
    lang: FxHashMap<Symbol, DefId>,
    lang_by_str: FxHashMap<&'static str, DefId>,
    by_name: FxHashMap<(&'static str, DefKind), DefId>,
    adt_trait_impls: FxHashMap<(DefId, DefId), Vec<DefId>>,
    drop_impls: FxHashMap<DefId, DefId>,
    pointer_size: u64,
}

/// std's per-definition tables and type interner, built once over
/// all of std and shared by every session that starts from it. Aggregates
/// (impl and name indexes, lang items) are recomputed per session.
pub struct StdGlobal {
    tcx: TyStore,
    pkg: PkgId,
    /// Lang items and `Static` as lowering read them: a session where they
    /// differ copies nothing.
    lang: FxHashMap<Symbol, DefId>,
    static_: Option<DefId>,
    /// Trait impls whose `impls::check` asked the solver, which the rest
    /// of a package can answer otherwise.
    solver_impls: FxHashSet<DefId>,
    /// Per impl, the later ones of its trait whose headers unify with it:
    /// whether one excludes the other depends on every impl (`coherence`).
    overlaps: FxHashMap<DefId, Vec<DefId>>,
    generics: FxHashMap<DefId, Generics>,
    param_owners: FxHashMap<DefId, (DefId, u32)>,
    types: FxHashMap<DefId, Ty>,
    sigs: FxHashMap<DefId, FnSig>,
    predicates: FxHashMap<DefId, Vec<TraitRef>>,
    bindings: FxHashMap<DefId, Vec<Binding>>,
    opaques: FxHashMap<DefId, Vec<OpaqueBounds>>,
    impl_traits: FxHashMap<DefId, TraitRef>,
    adts: FxHashMap<DefId, AdtDef>,
}

impl StdGlobal {
    /// The base interner; a session forks it.
    #[must_use]
    pub fn types(&self) -> &TyStore {
        &self.tcx
    }

    /// How many definitions have generics.
    #[must_use]
    pub fn defs(&self) -> usize {
        self.generics.len()
    }
}

impl GlobalCtxt<'_> {
    /// The per-definition tables, for [`StdGlobal`].
    #[must_use]
    pub fn into_std(self) -> StdGlobal {
        let pkg = self.pkg().pkg;
        let lang = self.lang.clone();
        let static_ = crate::probe::named(&self, "Static", DefKind::Trait);
        let solver_impls = crate::impls::solver_impls(&self);
        let overlaps = crate::solve::overlapping(&self);
        let Detached {
            tcx,
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            adts,
            ..
        } = self.detach();
        StdGlobal {
            tcx,
            pkg,
            lang,
            static_,
            solver_impls,
            overlaps,
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            adts,
        }
    }
}

/// What the checks visit: every definition, or all but those whose
/// entries came from `std` (`fixed`), plus the impls and pairs whose
/// verdict the rest of the package can change.
#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    fixed: &'a [Range<u32>],
    std: Option<&'a StdGlobal>,
}

impl<'a> Scope<'a> {
    pub(crate) const ALL: Scope<'static> = Scope {
        fixed: &[],
        std: None,
    };

    /// Whether `id` is checked here.
    pub(crate) fn visits(&self, id: DefId) -> bool {
        let at = self.fixed.partition_point(|range| range.end <= id.index);
        !self
            .fixed
            .get(at)
            .is_some_and(|range| range.contains(&id.index))
    }

    /// The definitions of `pkg` it visits, in id order.
    pub(crate) fn defs<'p>(self, pkg: &'p Package) -> impl Iterator<Item = (DefId, &'p DefData)>
    where
        'a: 'p,
    {
        let starts = std::iter::once(0).chain(self.fixed.iter().map(|range| range.end));
        let ends = (self.fixed.iter().map(|range| range.start)).chain([pkg.len()]);
        (starts.zip(ends)).flat_map(|(start, end)| pkg.iter_defs_in(start..end))
    }

    /// Whether the trait impl `id` is checked here.
    pub(crate) fn visits_impl(&self, id: DefId) -> bool {
        self.visits(id) || self.std.is_some_and(|std| std.solver_impls.contains(&id))
    }

    /// The later impls `std`'s impl `id` is compared with, though both
    /// are std's: those it overlaps.
    pub(crate) fn overlapping(&self, id: DefId) -> &'a [DefId] {
        (self.std.and_then(|std| std.overlaps.get(&id))).map_or(&[], Vec::as_slice)
    }
}

impl Detached {
    /// How many types the kept interner holds.
    #[must_use]
    pub fn types_interned(&self) -> usize {
        self.tcx.count()
    }

    /// The context over `pkg`, a package whose items are those it was
    /// built from up to spans, but for the definitions bodies allocated
    /// again: `again` now, `old` before, each a closure or a local `fn` or
    /// `const` with its parameters. Per-type memos and closure signatures
    /// start empty, as in a new one; `edited` says which files' spans may
    /// have moved. `None` when a local item now reports something.
    #[must_use]
    pub fn attach<'pkg>(
        self,
        pkg: &'pkg Package,
        edited: impl Fn(FileId) -> bool,
        again: &[std::ops::Range<u32>],
        old: &[std::ops::Range<u32>],
    ) -> Option<GlobalCtxt<'pkg>> {
        let Detached {
            tcx,
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            trait_impls,
            inherent_impls,
            adts,
            impls,
            impls_by_method,
            lang,
            lang_by_str,
            by_name,
            adt_trait_impls,
            drop_impls,
            pointer_size,
        } = self;
        let mut ctxt = GlobalCtxt {
            tcx: tcx.attach(pkg),
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            trait_impls,
            inherent_impls,
            adts,
            impls,
            impls_by_method,
            lang,
            lang_by_str,
            by_name,
            adt_trait_impls,
            drop_impls,
            memos: Memos::default(),
            autos: Default::default(),
            closures: Mutex::default(),
            hidden: Mutex::default(),
            written: Mutex::default(),
            opaque_uses: Mutex::default(),
            searched: Mutex::default(),
            consts: crate::consts::Cache::default(),
            pointer_size,
            variances: Mutex::default(),
            names_borrows: Mutex::default(),
            invariant: RwLock::default(),
            written_impls: OnceLock::new(),
            written_items: OnceLock::new(),
            headers: Mutex::default(),
        };
        // Only a generics span can name a moved position.
        for (id, data) in pkg.iter_defs() {
            if !edited(data.span.file) {
                continue;
            }
            if let (Some(hir), Some(generics)) = (hir_generics(pkg, id), ctxt.generics.get_mut(&id))
            {
                generics.span = hir.span;
            }
        }
        ctxt.generics.retain(|id, _| pkg.contains(*id));
        // What the definitions allocated again held is dropped.
        for index in old.iter().flat_map(Clone::clone) {
            let id = DefId::new(pkg.pkg, index);
            ctxt.generics.remove(&id);
            ctxt.param_owners.remove(&id);
            ctxt.types.remove(&id);
            ctxt.sigs.remove(&id);
            ctxt.predicates.remove(&id);
            ctxt.bindings.remove(&id);
            ctxt.opaques.remove(&id);
        }
        let stale =
            |id: &DefId| !pkg.contains(*id) || old.iter().any(|range| range.contains(&id.index));
        let mut removed = rustc_hash::FxHashSet::default();
        ctxt.by_name.retain(|key, id| {
            let keep = !stale(id);
            if !keep {
                removed.insert(*key);
            }
            keep
        });
        removed.remove(&("", DefKind::Closure));
        ctxt.by_name.remove(&("", DefKind::Closure));
        if let Some((id, _)) = pkg
            .iter_defs()
            .find(|(_, data)| data.kind == DefKind::Closure)
        {
            ctxt.by_name.insert(("", DefKind::Closure), id);
        }
        if !removed.is_empty() {
            for (id, data) in pkg.iter_defs() {
                let key = (data.name.as_str(), data.kind);
                if removed.contains(&key) {
                    ctxt.by_name.entry(key).or_insert(id);
                }
            }
        }
        let new: Vec<DefId> = (again.iter().flat_map(Clone::clone))
            .map(|index| DefId::new(pkg.pkg, index))
            .collect();
        ctxt.add_generics(&new);
        let locals: Vec<DefId> = (new.into_iter())
            .filter(|&id| pkg.def(id).kind != DefKind::Closure)
            .collect();
        if locals.is_empty() {
            return Some(ctxt);
        }
        for &id in &locals {
            let data = pkg.def(id);
            let first = ctxt
                .by_name
                .entry((data.name.as_str(), data.kind))
                .or_insert(id);
            if id.index < first.index {
                *first = id;
            }
        }
        // As `build` does for these kinds, reporting nothing.
        let mut sink = ErrorSink::new();
        ctxt.lower_items(Some(&locals), &mut sink);
        for &id in &locals {
            crate::sized::interior_const(&ctxt, id, &mut sink);
            crate::lifetime::check_def(&ctxt, id, &mut sink);
            crate::export::check_def(&ctxt, id, &mut sink);
            crate::solve::sync_static(&ctxt, id, &mut sink);
        }
        if locals.iter().any(|&id| !pkg.def(id).attrs.is_empty()) {
            crate::export::plain_names(&ctxt, &mut sink);
        }
        sink.is_empty().then_some(ctxt)
    }
}

const MEMO_SHARDS: usize = 16;

type MemoShard = RwLock<FxHashMap<(TypeId, Ty), Arc<dyn Any + Send + Sync>>>;

/// Per-type values that later passes compute once, such as layouts. Sharded,
/// since bodies are checked on several threads.
#[derive(Default)]
struct Memos {
    shards: [MemoShard; MEMO_SHARDS],
}

/// A closure's kind, parameter types and return type.
pub type ClosureInfo = (ClosureKind, Vec<Ty>, Ty);

impl<'pkg> GlobalCtxt<'pkg> {
    /// The `T` memoized for `ty`, computed with `compute` the first time.
    /// Two threads may race to compute it; the first value stored wins.
    pub fn memo<T: Any + Send + Sync>(&self, ty: Ty, compute: impl FnOnce() -> T) -> Arc<T> {
        if let Some(value) = self.memoized(ty) {
            return value;
        }
        // Computed outside the lock: `compute` may memoize other types.
        let key = (TypeId::of::<T>(), ty);
        let keeping = self.keep("a value of a type", key);
        let value = Arc::new(compute());
        drop(keeping);
        let shard = &self.memos.shards[(FxBuildHasher.hash_one(key) as usize) % MEMO_SHARDS];
        let mut map = shard.write().unwrap_or_else(PoisonError::into_inner);
        let stored = map.entry(key).or_insert_with(|| value.clone());
        stored.clone().downcast::<T>().unwrap_or(value)
    }

    /// The `T` that [`Self::memo`] stored for `ty`, if it did.
    pub fn memoized<T: Any + Send + Sync>(&self, ty: Ty) -> Option<Arc<T>> {
        let key = (TypeId::of::<T>(), ty);
        let shard = &self.memos.shards[(FxBuildHasher.hash_one(key) as usize) % MEMO_SHARDS];
        let found = (shard.read().unwrap_or_else(PoisonError::into_inner))
            .get(&key)
            .cloned();
        let value = found?.downcast::<T>().ok()?;
        self.replay("a value of a type", key);
        Some(value)
    }

    fn auto_shard(&self, pair: (DefId, Ty)) -> &RwLock<FxHashSet<(DefId, Ty)>> {
        &self.autos[(FxBuildHasher.hash_one(pair) as usize) % MEMO_SHARDS]
    }

    /// Whether `Send`, `Sync` or `Static` is known to hold for a type, whoever asks.
    pub(crate) fn auto_holds(&self, pair: (DefId, Ty)) -> bool {
        let shard = self.auto_shard(pair).read();
        let holds = (shard.unwrap_or_else(PoisonError::into_inner)).contains(&pair);
        if holds {
            self.replay("an auto trait", pair);
        }
        holds
    }

    pub(crate) fn auto_held(&self, pair: (DefId, Ty)) {
        let shard = self.auto_shard(pair).write();
        shard.unwrap_or_else(PoisonError::into_inner).insert(pair);
    }

    pub(crate) fn read(&self, def: DefId) {
        self.pkg().read(Read::Def(def));
    }

    /// Keep what is read from here with an answer, when reads are recorded.
    pub fn keep(&self, kind: &'static str, key: impl Hash) -> Option<shiba_hir::Keeping<'_>> {
        self.pkg().reads().map(|reads| reads.keep(kind, key))
    }

    /// The answer was kept: whoever asks now reads what it read.
    pub fn replay(&self, kind: &'static str, key: impl Hash) {
        if let Some(reads) = self.pkg().reads() {
            reads.replay(kind, key);
        }
    }

    /// Note that `ty` is asked for its methods called `name`. A user's impl for a type of the
    /// language is structure, which every key has.
    pub fn read_method(&self, ty: Ty, name: Symbol) {
        let Some(reads) = self.pkg().reads() else {
            return;
        };
        let mut ty = ty;
        while let TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) = *self.tcx.kind_ref(ty) {
            ty = inner;
        }
        match self.tcx.kind_ref(ty) {
            TyKind::Adt(id, _) => reads.note(Read::Method(*id, name)),
            TyKind::Param(..)
            | TyKind::Projection { .. }
            | TyKind::Opaque(..)
            | TyKind::Dyn(..)
            | TyKind::Infer(_)
            | TyKind::Error => reads.note(Read::Name(name)),
            _ => {}
        }
    }

    /// The body of `def`, for another body's sake.
    pub(crate) fn foreign_body(&self, def: DefId) -> Option<&shiba_hir::Body> {
        self.read_text(def);
        self.pkg().bodies.get(&def)
    }

    pub(crate) fn read_text(&self, def: DefId) {
        self.pkg().read(Read::Text(def));
    }

    pub(crate) fn read_name(&self, name: Symbol) {
        self.pkg().read(Read::Name(name));
    }

    /// Every impl block in the package, in definition order.
    pub fn impls(&self) -> &[DefId] {
        &self.impls
    }

    /// Every impl block of a trait, before the traits are lowered.
    pub(crate) fn written_impls(&self, trait_: DefId) -> &[DefId] {
        let all = self.written_impls.get_or_init(|| {
            let mut all: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
            for &id in &self.impls {
                if let Some(ItemKind::Impl(def)) = self.pkg().item(id) {
                    if let Some(of) = &def.trait_ref {
                        all.entry(of.trait_).or_default().push(id);
                    }
                }
            }
            all
        });
        all.get(&trait_).map_or(&[], Vec::as_slice)
    }

    /// The consts and fns called `name` of every inherent impl, before those are indexed.
    pub(crate) fn written_items(&self, name: Symbol) -> &[DefId] {
        self.read_name(name);
        let all = self.written_items.get_or_init(|| {
            let mut all: FxHashMap<Symbol, Vec<DefId>> = FxHashMap::default();
            let pkg = self.pkg();
            for &id in &self.impls {
                if matches!(pkg.item(id), Some(ItemKind::Impl(def)) if def.trait_ref.is_none()) {
                    for &item in pkg.children(id) {
                        let data = pkg.def(item);
                        if matches!(data.kind, DefKind::AssocConst | DefKind::AssocFn) {
                            all.entry(data.name).or_default().push(item);
                        }
                    }
                }
            }
            all
        });
        all.get(&name).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn headers(&self) -> MutexGuard<'_, FxHashMap<DefId, Option<TraitRef>>> {
        self.headers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The impl blocks that define a method called `name`.
    pub fn impls_with_method(&self, name: Symbol) -> &[DefId] {
        self.impls_by_method
            .get(&name)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The type or trait `std` defines as `name`, known by identity rather
    /// than by name so a user item of the same name never stands in for it.
    pub fn lang_item(&self, name: &str) -> Option<DefId> {
        self.lang_by_str.get(name).copied()
    }

    /// The first definition called `name` of the given kind.
    pub fn first_named(&self, name: &str, kind: DefKind) -> Option<DefId> {
        self.by_name.get(&(name, kind)).copied()
    }

    /// The impls of `trait_` whose self type is the struct or enum `adt`.
    pub fn impls_of_trait_for(&self, trait_: DefId, adt: DefId) -> &[DefId] {
        self.adt_trait_impls
            .get(&(trait_, adt))
            .map_or(&[], Vec::as_slice)
    }

    /// The `Drop` impl of `adt`, if it has one.
    pub fn drop_impl(&self, adt: DefId) -> Option<DefId> {
        self.read(adt);
        self.drop_impls.get(&adt).copied()
    }

    /// Whether `id` is the `std` item called `name`.
    pub fn is_lang(&self, id: DefId, name: &str) -> bool {
        self.lang_item(name) == Some(id)
    }

    /// The name `id` has as a language item: its own name, when it is `std`'s
    /// item of that name or no `std` item has that name.
    pub fn lang_name(&self, id: DefId) -> Option<&'static str> {
        let name = self.tcx.def_name(id);
        match self.lang.get(&name) {
            Some(&lang) if lang != id => None,
            _ => Some(name.as_str()),
        }
    }

    /// Index every struct, enum and trait under the `std` root by name.
    fn collect_lang_items(&mut self) {
        let pkg = self.tcx.pkg();
        // `std` is the module of that name right under the root.
        let in_std = |mut id: DefId| loop {
            let data = pkg.def(id);
            let Some(parent) = data.parent else {
                return false;
            };
            if pkg.def(parent).parent.is_none() {
                return data.kind == DefKind::Mod && data.name.as_str() == "std";
            }
            id = parent;
        };
        for (id, data) in pkg.iter_defs() {
            self.by_name
                .entry((data.name.as_str(), data.kind))
                .or_insert(id);
            if !matches!(data.kind, DefKind::Struct | DefKind::Enum | DefKind::Trait) {
                continue;
            }
            if !self.lang.contains_key(&data.name) && in_std(id) {
                self.lang.insert(data.name, id);
                self.lang_by_str.insert(data.name.as_str(), id);
            }
        }
    }

    /// Fill `impls_by_method` from `impls`.
    fn index_impl_methods(&mut self) {
        let pkg = self.tcx.pkg();
        for &id in &self.impls {
            for &child in pkg.children(id) {
                let data = pkg.def(child);
                if data.kind != DefKind::AssocFn {
                    continue;
                }
                let entry = self.impls_by_method.entry(data.name).or_default();
                if entry.last() != Some(&id) {
                    entry.push(id);
                }
            }
        }
    }

    /// Compute every type-level fact about `pkg`.
    #[must_use]
    pub fn build(pkg: &'pkg Package) -> (GlobalCtxt<'pkg>, ErrorSink) {
        GlobalCtxt::build_for(pkg, 8)
    }

    /// [`Self::build`] for a target whose pointers have `pointer_size` bytes,
    /// which the lengths in items' types may read.
    #[must_use]
    pub fn build_for(pkg: &'pkg Package, pointer_size: u64) -> (GlobalCtxt<'pkg>, ErrorSink) {
        let mut ctxt = GlobalCtxt::empty(TyCtxt::new(pkg));
        ctxt.pointer_size = pointer_size;
        ctxt.collect_lang_items();
        ctxt.collect_generics();
        ctxt.index_impl_methods();
        let mut sink = ErrorSink::new();
        ctxt.lower_items(None, &mut sink);
        ctxt.check(Scope::ALL, &mut sink);
        (ctxt, sink)
    }

    /// [`Self::build`] for `pkg` on std's snapshot: the entries of
    /// the definitions in `fixed` (index ranges, sorted; std's, whose items
    /// and bodies came from `std`'s package, as did those of every std file
    /// they name) are copied, all else is computed and checked here.
    #[must_use]
    pub fn build_on(
        std: &StdGlobal,
        pkg: &'pkg Package,
        fixed: &[Range<u32>],
        pointer_size: u64,
    ) -> (GlobalCtxt<'pkg>, ErrorSink) {
        let mut ctxt = GlobalCtxt::empty(std.tcx.fork().attach(pkg));
        ctxt.pointer_size = pointer_size;
        ctxt.collect_lang_items();
        let agrees = ctxt.agrees_with(std);
        let scope = Scope {
            fixed: if agrees { fixed } else { &[] },
            std: Some(std),
        };
        ctxt.copy_std(std, scope);
        let rest: Vec<DefId> = scope.defs(pkg).map(|(id, _)| id).collect();
        ctxt.add_generics(&rest);
        ctxt.index_impl_methods();
        let mut sink = ErrorSink::new();
        ctxt.lower_items(Some(&rest), &mut sink);
        ctxt.constructor_sigs(|id| scope.visits(id));
        ctxt.check(scope, &mut sink);
        (ctxt, sink)
    }

    /// Whether [`Self::build_on`] copies `std`'s entries into this context.
    /// A copied entry's lowering read these; fewer std files may move them.
    /// A trait it named is here, so a name this package lacks was not read.
    #[must_use]
    pub fn agrees_with(&self, std: &StdGlobal) -> bool {
        std.pkg == self.pkg().pkg
            && ["Fn", "FnMut", "FnOnce"].iter().all(|name| {
                let name = Symbol::intern(name);
                (self.lang.get(&name)).is_none_or(|id| std.lang.get(&name) == Some(id))
            })
            && crate::probe::named(self, "Static", DefKind::Trait) == std.static_
    }

    /// `std`'s entries of the definitions `scope` skips, each
    /// generics' span from `pkg`.
    fn copy_std(&mut self, std: &StdGlobal, scope: Scope<'_>) {
        let pkg = self.pkg();
        let keep = |id: &DefId| !scope.visits(*id) && pkg.contains(*id);
        fn copied<V: Clone>(
            from: &FxHashMap<DefId, V>,
            keep: impl Fn(&DefId) -> bool,
        ) -> FxHashMap<DefId, V> {
            let mut map = from.clone();
            map.retain(|id, _| keep(id));
            map
        }
        self.generics = copied(&std.generics, keep);
        for (&id, generics) in &mut self.generics {
            if generics.span != Span::DUMMY {
                generics.span = hir_generics(pkg, id).map_or(Span::DUMMY, |hir| hir.span);
            }
        }
        self.param_owners = copied(&std.param_owners, keep);
        self.types = copied(&std.types, keep);
        self.sigs = copied(&std.sigs, keep);
        self.predicates = copied(&std.predicates, keep);
        self.bindings = copied(&std.bindings, keep);
        self.opaques = copied(&std.opaques, keep);
        self.impl_traits = copied(&std.impl_traits, keep);
        self.adts = copied(&std.adts, keep);
    }

    /// Every check of [`Self::build`], on what `scope` visits; `derives`,
    /// `plain_names` and `sync_statics` ask about what any file may add, so see all.
    fn check(&mut self, scope: Scope<'_>, sink: &mut ErrorSink) {
        crate::sized::check(self, scope, sink);
        crate::sized::sized_args(self, scope, sink);
        crate::lifetime::check(self, scope, sink);
        self.index_impls();
        self.normalize_impls(scope, sink);
        // After `index_impls`, so a field's projection normalizes.
        crate::sized::interior_consts(self, scope, sink);
        // After `index_impls`, so an `impl` can meet a bound.
        crate::adt_where::check(self, scope, sink);
        crate::impls::supertrait_cycles(self, scope, sink);
        // After an error that let the build go on, the bodies would follow such a type for ever.
        for item in crate::impls::check(self, scope, sink) {
            self.types.insert(item, self.tcx.error());
        }
        crate::derives::check(self, sink);
        crate::export::check(self, scope, sink);
        crate::export::plain_names(self, sink);
        crate::solve::coherence(self, scope, sink);
        crate::solve::sync_statics(self, sink);
        crate::discr::check(self, scope, sink);
        crate::unused::check(self, scope, sink);
    }

    /// A context over `tcx`'s package with no entries yet.
    fn empty(tcx: TyCtxt<'pkg>) -> GlobalCtxt<'pkg> {
        let pkg = tcx.pkg();
        GlobalCtxt {
            tcx,
            generics: FxHashMap::default(),
            param_owners: FxHashMap::default(),
            types: FxHashMap::default(),
            sigs: FxHashMap::default(),
            predicates: FxHashMap::default(),
            bindings: FxHashMap::default(),
            opaques: FxHashMap::default(),
            impl_traits: FxHashMap::default(),
            trait_impls: FxHashMap::default(),
            inherent_impls: FxHashMap::default(),
            adts: FxHashMap::default(),
            impls: pkg
                .iter_defs()
                .filter(|(_, data)| data.kind == DefKind::Impl)
                .map(|(id, _)| id)
                .collect(),
            impls_by_method: FxHashMap::default(),
            lang: FxHashMap::default(),
            lang_by_str: FxHashMap::default(),
            by_name: FxHashMap::default(),
            adt_trait_impls: FxHashMap::default(),
            drop_impls: FxHashMap::default(),
            memos: Memos::default(),
            autos: Default::default(),
            closures: Mutex::default(),
            hidden: Mutex::default(),
            written: Mutex::default(),
            opaque_uses: Mutex::default(),
            searched: Mutex::default(),
            consts: crate::consts::Cache::default(),
            pointer_size: 8,
            variances: Mutex::default(),
            names_borrows: Mutex::default(),
            invariant: RwLock::default(),
            written_impls: OnceLock::new(),
            written_items: OnceLock::new(),
            headers: Mutex::default(),
        }
    }

    /// Everything but the package, for [`Detached::attach`].
    #[must_use]
    pub fn detach(self) -> Detached {
        let GlobalCtxt {
            tcx,
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            trait_impls,
            inherent_impls,
            adts,
            impls,
            impls_by_method,
            lang,
            lang_by_str,
            by_name,
            adt_trait_impls,
            drop_impls,
            memos: _,
            autos: _,
            closures: _,
            hidden: _,
            written: _,
            opaque_uses: _,
            searched: _,
            consts: _,
            pointer_size,
            variances: _,
            names_borrows: _,
            invariant: _,
            written_impls: _,
            written_items: _,
            headers: _,
        } = self;
        Detached {
            tcx: tcx.detach(),
            generics,
            param_owners,
            types,
            sigs,
            predicates,
            bindings,
            opaques,
            impl_traits,
            trait_impls,
            inherent_impls,
            adts,
            impls,
            impls_by_method,
            lang,
            lang_by_str,
            by_name,
            adt_trait_impls,
            drop_impls,
            pointer_size,
        }
    }

    /// The tables that hold no [`Ty`], for tests comparing a kept context
    /// with a new one.
    #[doc(hidden)]
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fn sorted<K: Ord + std::fmt::Debug, V: std::fmt::Debug>(
            map: impl IntoIterator<Item = (K, V)>,
        ) -> String {
            let mut entries: Vec<(K, V)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            format!("{entries:?}")
        }
        let by_name = self
            .by_name
            .iter()
            .map(|(&(name, kind), id)| ((name, format!("{kind:?}")), id));
        // Types by their text, which no interner order changes.
        let text = |ty: &Ty| ty.display(&self.tcx).to_string();
        let types = self.types.iter().map(|(id, ty)| (id, text(ty)));
        let sigs = (self.sigs.iter()).map(|(id, sig)| {
            (
                id,
                (
                    sig.inputs.iter().map(text).collect::<Vec<_>>(),
                    text(&sig.output),
                ),
            )
        });
        fn keys<V>(map: &FxHashMap<DefId, V>) -> String {
            let mut ids: Vec<&DefId> = map.keys().collect();
            ids.sort();
            format!("{ids:?}")
        }
        format!(
            "{}\n{}\n{}\n{:?}\n{}\n{}\n{}\n{}\n{}\n{}",
            sorted(self.generics.iter()),
            sorted(self.param_owners.iter()),
            sorted(by_name),
            self.impls,
            sorted(self.lang_by_str.iter()),
            sorted(types),
            sorted(sigs),
            keys(&self.predicates),
            keys(&self.bindings),
            keys(&self.opaques),
        )
    }

    /// The tables [`Self::fingerprint`] leaves out, types by text.
    #[doc(hidden)]
    #[must_use]
    pub fn fingerprint_rest(&self) -> String {
        let text = |ty: Ty| ty.display(&self.tcx).to_string();
        let traits = |refs: &[TraitRef]| -> Vec<String> {
            let show = |r: &TraitRef| format!("{:?} {}", r.trait_, r.display(&self.tcx));
            refs.iter().map(show).collect()
        };
        let binds = |list: &[Binding]| -> Vec<(String, DefId, String)> {
            list.iter()
                .map(|b| {
                    let bound = format!("{:?} {}", b.bound.trait_, b.bound.display(&self.tcx));
                    (text(b.bound.self_ty) + &bound, b.assoc, text(b.value))
                })
                .collect()
        };
        fn sorted<K: Ord + std::fmt::Debug, V: std::fmt::Debug>(
            map: impl IntoIterator<Item = (K, V)>,
        ) -> String {
            let mut entries: Vec<(K, V)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            format!("{entries:?}\n")
        }
        let adts = (self.adts.iter()).map(|(id, adt)| {
            let variants: Vec<_> = (adt.variants.iter())
                .map(|v| {
                    let fields: Vec<_> = (v.fields.iter())
                        .map(|f| (f.def_id, f.name, text(f.ty), f.vis))
                        .collect();
                    (v.def_id, v.name, v.kind, v.discr, fields)
                })
                .collect();
            let repr = (
                adt.repr.c,
                adt.repr.transparent,
                adt.repr.packed,
                adt.repr.int.map(text),
            );
            (id, (adt.kind, variants, repr))
        });
        [
            sorted(self.predicates.iter().map(|(id, refs)| (id, traits(refs)))),
            sorted(self.bindings.iter().map(|(id, list)| (id, binds(list)))),
            sorted((self.opaques.iter()).map(|(id, list)| {
                let list: Vec<_> = (list.iter())
                    .map(|o| (traits(&o.traits), binds(&o.bindings)))
                    .collect();
                (id, list)
            })),
            sorted(
                self.impl_traits
                    .iter()
                    .map(|(id, r)| (id, traits(std::slice::from_ref(r)))),
            ),
            sorted(adts),
            sorted(
                self.sigs
                    .iter()
                    .map(|(id, sig)| (id, (sig.is_unsafe, sig.abi, sig.has_self))),
            ),
            sorted(self.trait_impls.iter()),
            sorted(self.inherent_impls.iter()),
            sorted(
                self.impls_by_method
                    .iter()
                    .map(|(name, ids)| (name.as_str(), ids)),
            ),
            sorted(self.adt_trait_impls.iter()),
            sorted(self.drop_impls.iter()),
        ]
        .concat()
    }

    // ---- queries ----------------------------------------------------------

    /// The target's pointer width in bytes: 8 by default, 4 on wasm32.
    #[must_use]
    pub fn pointer_size(&self) -> u64 {
        self.pointer_size
    }

    /// The bytes no value of the target may reach, rustc's
    /// `obj_size_bound`: LLVM counts an object's bits in 64.
    #[must_use]
    pub fn size_bound(&self) -> u64 {
        match self.pointer_size {
            2 => 1 << 15,
            4 => 1 << 31,
            _ => 1 << 61,
        }
    }

    /// The interner every type in this package lives in.
    pub fn tcx(&self) -> &TyCtxt<'pkg> {
        &self.tcx
    }

    /// The package these facts are about.
    pub fn pkg(&self) -> &'pkg Package {
        self.tcx.pkg()
    }

    /// The generic parameters of a definition, empty for one that has none.
    pub fn generics_of(&self, def: DefId) -> &Generics {
        self.read(def);
        self.generics.get(&def).unwrap_or(&NO_GENERICS)
    }

    /// How many lifetimes `def` and the items above it declare; the
    /// lifetimes of an item below them are numbered after these.
    pub fn lifetimes_above(&self, def: Option<DefId>) -> u32 {
        std::iter::successors(def, |&id| self.pkg().scope_parent(id))
            .map(|id| self.generics_of(id).lifetimes.len() as u32)
            .sum()
    }

    /// The `'long: 'short` bounds `def` and the items above it
    /// declare, as `Region::Param` indices; `'static` and unknown names are
    /// left out.
    pub fn declared_outlives(&self, def: DefId) -> Vec<(u32, u32)> {
        self.read(def);
        let index = |name: Symbol| {
            let mut current = Some(def);
            while let Some(id) = current {
                let parent = self.pkg().scope_parent(id);
                if let Some(own) = self.generics_of(id).lifetime_index(name) {
                    return Some(own + self.lifetimes_above(parent));
                }
                current = parent;
            }
            None
        };
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id))
            .flat_map(|id| self.generics_of(id).outlives.iter())
            .filter_map(|&(long, short)| Some((index(long)?, index(short)?)))
            .collect()
    }

    /// An impl's `Self: 'a` gives `'r: 'a` for each region of its
    /// outlives components (rustc's); an alias is a component of its own.
    /// Kept out of `declared_outlives`: no impl method bound is stricter.
    #[must_use]
    pub fn declared_self_outlives(&self, def: DefId) -> Vec<(u32, u32)> {
        self.read(def);
        let tcx = self.tcx();
        let mut out = Vec::new();
        for (ty, short) in self.declared_proj_outlives(def) {
            let mut stack = vec![ty];
            while let Some(part) = stack.pop() {
                let mut args: Vec<&GenericArg> = Vec::new();
                let mut regions = Vec::new();
                match tcx.kind_ref(part) {
                    TyKind::Projection { .. } | TyKind::Opaque(..) => continue,
                    TyKind::Ref(region, ..) => regions.push(*region),
                    TyKind::Adt(_, substs)
                    | TyKind::FnDef(_, substs)
                    | TyKind::Closure(_, substs) => {
                        args.extend(&substs.0);
                    }
                    TyKind::Dyn(refs, _, region) => {
                        args.extend(refs.iter().flat_map(|r| &r.substs.0));
                        regions.push(*region);
                    }
                    _ => {}
                }
                regions.extend(args.into_iter().filter_map(|arg| match arg {
                    GenericArg::Region(region) => Some(*region),
                    GenericArg::Ty(_) => None,
                }));
                for region in regions {
                    if let Region::Param(long) = region {
                        out.push((long, short));
                    }
                }
                stack.extend(part.walk(tcx));
            }
        }
        out
    }

    /// The lifetimes `def` and its parents declare `'a: 'static`.
    #[must_use]
    pub fn declared_static(&self, def: DefId) -> Vec<u32> {
        self.read(def);
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id))
            .flat_map(|id| {
                let above = self.lifetimes_above(self.pkg().scope_parent(id));
                let own = self.generics_of(id);
                own.outlives
                    .iter()
                    .filter(|(_, short)| short.as_str().trim_start_matches('\'') == "static")
                    .filter_map(move |&(long, _)| Some(own.lifetime_index(long)? + above))
            })
            .collect()
    }

    /// Every type parameter `def` and its parents declare, by index and
    /// name, so borrowck can give each one a region variable.
    #[must_use]
    pub fn params_in_scope(&self, def: DefId) -> Vec<(u32, Symbol)> {
        let mut out = Vec::new();
        for id in std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id)) {
            let own = self.generics_of(id);
            for (at, param) in own.params.iter().enumerate() {
                if !param.is_const {
                    out.push((own.offset + at as u32, param.name));
                }
            }
        }
        out
    }

    /// The index of `param` as the chain from `def` numbers it — the
    /// item that *declares* it, not the one that names the bound. A method's
    /// `where T: 'x` bounds the impl's `T`, which the method's own generics do
    /// not hold.
    fn param_index_above(&self, def: DefId, param: DefId) -> Option<u32> {
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id))
            .find_map(|id| self.generics_of(id).param_index(param))
    }

    /// The same for a lifetime's name.
    fn lifetime_index_above(&self, def: DefId, name: Symbol) -> Option<u32> {
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id)).find_map(|id| {
            let above = self.lifetimes_above(self.pkg().scope_parent(id));
            self.generics_of(id)
                .lifetime_index(name)
                .map(|own| own + above)
        })
    }

    /// The `T: 'static` bounds `def` and its parents declare, by the
    /// type parameter's index.
    #[must_use]
    pub fn declared_param_static(&self, def: DefId) -> Vec<u32> {
        self.read(def);
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id))
            .flat_map(|id| {
                self.generics_of(id)
                    .type_outlives
                    .iter()
                    .filter(|(_, short)| short.is_none())
                    .filter_map(move |&(param, _)| self.param_index_above(id, param))
            })
            .collect()
    }

    /// The `T: 'a` bounds `def` and its parents declare, by the type
    /// parameter's index and the lifetime's.
    #[must_use]
    pub fn declared_param_outlives(&self, def: DefId) -> Vec<(u32, u32)> {
        self.read(def);
        std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id))
            .flat_map(|id| {
                self.generics_of(id)
                    .type_outlives
                    .iter()
                    .filter_map(move |&(param, short)| {
                        Some((
                            self.param_index_above(id, param)?,
                            self.lifetime_index_above(id, short?)?,
                        ))
                    })
            })
            .collect()
    }

    /// The `P: 'a` bounds `def` and its parents declare on a
    /// projection `P`, or on `Self`, by the lifetime's index.
    #[must_use]
    pub fn declared_proj_outlives(&self, def: DefId) -> Vec<(Ty, u32)> {
        self.read(def);
        let mut out = Vec::new();
        for id in std::iter::successors(Some(def), |&id| self.pkg().scope_parent(id)) {
            let where_ = match self.pkg().item(id) {
                Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => &sig.where_,
                Some(ItemKind::Impl(def)) => &def.where_,
                Some(
                    ItemKind::Struct(StructDef { where_, .. })
                    | ItemKind::Enum(EnumDef { where_, .. }),
                ) => where_,
                _ => continue,
            };
            for bound in where_ {
                if bound.lifetimes.is_empty() || (bound.proj.is_none() && !bound.self_ty) {
                    continue;
                }
                let mut sink = ErrorSink::new();
                let Some(ty) = Lowerer::new(self, &mut sink).bound_self_ty(id, bound) else {
                    continue;
                };
                for lifetime in &bound.lifetimes {
                    if let Some(index) = self.lifetime_index_above(id, lifetime.name) {
                        out.push((ty, index));
                    }
                }
            }
        }
        out
    }

    /// `trait X<'a>: 'a`'s lifetimes, by `trait_`'s lifetime index.
    /// Supertraits' come from the elaborated environment, mapped there.
    #[must_use]
    pub fn trait_self_outlives(&self, trait_: DefId) -> Vec<u32> {
        let Some(ItemKind::Trait(def)) = self.pkg().item(trait_) else {
            return Vec::new();
        };
        (def.self_outlives.iter())
            .filter_map(|lifetime| self.lifetime_index_above(trait_, lifetime.name))
            .collect()
    }

    /// The name of the lifetime `Region::Param(index)` in `def`.
    pub fn lifetime_name(&self, def: DefId, index: u32) -> Option<Symbol> {
        let mut current = Some(def);
        while let Some(id) = current {
            let parent = self.pkg().scope_parent(id);
            let above = self.lifetimes_above(parent);
            if let Some(own) = index.checked_sub(above) {
                return self.generics_of(id).lifetimes.get(own as usize).copied();
            }
            current = parent;
        }
        None
    }

    /// The variances of `def`'s lifetime and type parameters, if the
    /// region checker has computed them.
    #[must_use]
    pub fn variances(&self, def: DefId) -> Option<Variances> {
        self.read(def);
        self.variances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
            .cloned()
    }

    /// Remember the variances computed for every definition in a round.
    pub fn store_variances(&self, found: &Guess) {
        let mut memo = self
            .variances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (&id, (regions, tys)) in found {
            memo.entry(id)
                .or_insert_with(|| Arc::new((regions.clone(), tys.clone())));
        }
    }

    /// The definition a type parameter belongs to, and its index there.
    pub fn param_owner(&self, param: DefId) -> Option<(DefId, u32)> {
        self.param_owners.get(&param).copied()
    }

    /// The type a definition introduces, if it introduces one.
    pub fn type_of(&self, def: DefId) -> Option<Ty> {
        self.read(def);
        if let Some(&ty) = self.types.get(&def) {
            return Some(ty);
        }
        if self.pkg().def(def).kind == DefKind::TypeParam {
            let (_, index) = self.param_owner(def)?;
            let name = self.pkg().def(def).name;
            return Some(self.tcx.intern(TyKind::Param(index, name)));
        }
        None
    }

    /// Record the closures one body defines.
    pub(crate) fn record_closures(&self, results: &TypeckResults) {
        if results.closure_kinds.is_empty() {
            return;
        }
        let mut envs: FxHashMap<DefId, Ty> = FxHashMap::default();
        for &ty in results.expr_ty.values() {
            if let TyKind::Closure(def, substs) = self.tcx.kind(ty) {
                if let Some(env) = substs.ty(0) {
                    envs.entry(def).or_insert(env);
                }
            }
        }
        let mut closures = self.closures.lock().unwrap_or_else(PoisonError::into_inner);
        for (&def, &kind) in &results.closure_kinds {
            if let Some((params, ret)) = results.closure_sigs.get(&def) {
                let env = envs.get(&def).copied();
                closures.insert(def, ((kind, params.clone(), *ret), env));
            }
        }
    }

    /// A recorded closure's environment, the first argument of its type.
    pub fn closure_env(&self, def: DefId) -> Option<Ty> {
        self.read(def);
        self.closures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
            .and_then(|(_, env)| *env)
    }

    /// A closure recorded by [`Self::record_closures`].
    pub fn closure_info(&self, def: DefId) -> Option<ClosureInfo> {
        self.read(def);
        self.closures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
            .map(|(info, _)| info.clone())
    }

    /// Whether `def`'s return type holds an `impl Trait` anywhere.
    pub fn returns_opaque(&self, def: DefId) -> bool {
        self.read(def);
        self.opaques.contains_key(&def)
    }

    /// Every function that returns an opaque type, in no order.
    pub fn opaque_fns(&self) -> impl Iterator<Item = DefId> + '_ {
        self.opaques.keys().copied()
    }

    /// The bounds of the opaque type `index` of those `def` returns, at `substs`.
    pub fn opaque_bounds(&self, def: DefId, index: u32, substs: &Substs) -> OpaqueBounds {
        self.read(def);
        let Some(bounds) = (self.opaques.get(&def)).and_then(|list| list.get(index as usize))
        else {
            return OpaqueBounds::default();
        };
        let tcx = &self.tcx;
        // The lifetimes stay the function's: `substs` numbers its own in another way.
        let at = |bound: &TraitRef| {
            let args = bound.substs.0.iter().map(|arg| match *arg {
                GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, ty)),
                region @ GenericArg::Region(_) => region,
            });
            TraitRef {
                trait_: bound.trait_,
                self_ty: substs.subst(tcx, bound.self_ty),
                substs: Substs::new(args.collect()),
            }
        };
        let bindings = bounds.bindings.iter().map(|binding| Binding {
            bound: at(&binding.bound),
            assoc: binding.assoc,
            value: substs.subst(tcx, binding.value),
        });
        OpaqueBounds {
            traits: bounds.traits.iter().map(at).collect(),
            bindings: bindings.collect(),
        }
    }

    /// Record the types the body of `def` returns for its `impl Trait`s.
    pub(crate) fn record_hidden(&self, def: DefId, tys: Vec<Ty>) {
        self.hidden
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(def, tys);
    }

    /// Record what `record_hidden` will, once no cycle is found.
    pub(crate) fn record_written(&self, def: DefId, tys: Vec<Ty>) {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(def, tys);
    }

    /// `hidden_ty`, also of a type that may turn out to be made of itself.
    pub(crate) fn written_ty(&self, def: DefId, index: u32) -> Option<Ty> {
        self.read(def);
        let recorded = || {
            self.written
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&def)
                .cloned()
        };
        let tys = recorded().or_else(|| {
            let _ = self.hidden_tys(def);
            recorded()
        })?;
        tys.get(index as usize).copied()
    }

    /// The type behind the opaque type `index` of those `def` returns.
    pub fn hidden_ty(&self, def: DefId, index: u32) -> Option<Ty> {
        self.hidden_tys(def).get(index as usize).copied()
    }

    /// The types behind the opaque types `def` returns, none when unknown. Mono may ask before
    /// the body is checked, so it is checked here when it has not been; its
    /// diagnostics are reported by the check that keeps the results.
    pub fn hidden_tys(&self, def: DefId) -> Vec<Ty> {
        self.read(def);
        let recorded = || {
            self.hidden
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&def)
                .cloned()
        };
        if let Some(tys) = recorded() {
            return tys;
        }
        if !self.opaques.contains_key(&def) || !self.pkg().bodies.contains_key(&def) {
            return Vec::new();
        }
        // A body that asks for its own hidden types gets none.
        thread_local!(static REVEALING: std::cell::RefCell<Vec<DefId>> = const { std::cell::RefCell::new(Vec::new()) });
        if REVEALING.with(|stack| stack.borrow().contains(&def)) {
            return Vec::new();
        }
        REVEALING.with(|stack| stack.borrow_mut().push(def));
        let reading = shiba_hir::reading(Reader::Body(def));
        let _ = crate::check::typeck_body(self, def);
        drop(reading);
        REVEALING.with(|stack| stack.borrow_mut().pop());
        recorded().unwrap_or_default()
    }

    /// Record that the body of `user` names the opaque types of `opaques`.
    pub fn note_opaque_uses(&self, user: DefId, opaques: Vec<DefId>) {
        let mut uses = self
            .opaque_uses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let known = uses.entry(user).or_default();
        for opaque in opaques {
            if !known.contains(&opaque) {
                known.push(opaque);
            }
        }
        known.sort_by_key(|def| def.index);
    }

    /// Record that the check of `body` looked through the impls of `traits` for a type that was
    /// not known, and holds what the functions `opaque` return.
    pub(crate) fn note_searched(&self, body: DefId, traits: &[DefId], opaque: &FxHashSet<DefId>) {
        if !traits.is_empty() || !opaque.is_empty() {
            let mut all = self.searched.lock().unwrap_or_else(PoisonError::into_inner);
            all.entry(body)
                .or_default()
                .extend(traits.iter().chain(opaque));
        }
    }

    /// Those traits and functions, per body checked so far.
    pub fn searched(&self) -> FxHashMap<DefId, FxHashSet<DefId>> {
        self.searched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The functions whose opaque type the body of `user` names, in order.
    pub fn opaque_uses(&self, user: DefId) -> Vec<DefId> {
        self.opaque_uses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&user)
            .cloned()
            .unwrap_or_default()
    }

    /// The signature of a function, whether or not it is foreign.
    pub fn fn_sig(&self, def: DefId) -> Option<&FnSig> {
        self.read(def);
        self.sigs.get(&def)
    }

    /// Whether a type parameter says `?Sized`, so it carries no
    /// implicit `Sized` bound. Read from the HIR where-clauses rather than a
    /// table, so an incremental session that only re-lowers some items still
    /// sees std's declarations.
    #[must_use]
    pub fn relaxes_sized(&self, param: DefId) -> bool {
        self.read(param);
        let Some((owner, _)) = self.param_owner(param) else {
            return false;
        };
        let where_ = match self.pkg().item(owner) {
            Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => &sig.where_,
            Some(ItemKind::Impl(data)) => &data.where_,
            // A trait's own parameters take `?Sized` the same way.
            Some(ItemKind::Trait(data)) => &data.where_,
            Some(ItemKind::Struct(data)) => &data.where_,
            Some(ItemKind::Enum(data)) => &data.where_,
            _ => return false,
        };
        (where_)
            .iter()
            .any(|bound| bound.unsized_ && bound.param == param)
    }

    /// The where-clauses of a definition, as trait obligations.
    pub fn predicates_of(&self, def: DefId) -> &[TraitRef] {
        self.read(def);
        self.predicates
            .get(&def)
            .map_or(&[], |predicates| predicates.as_slice())
    }

    /// The associated types a definition's where-clauses bind, its parents'
    /// included.
    pub fn bindings_of(&self, def: DefId) -> Vec<Binding> {
        self.read(def);
        let mut out = Vec::new();
        let mut current = Some(def);
        while let Some(id) = current {
            if let Some(bindings) = self.bindings.get(&id) {
                out.extend_from_slice(bindings);
            }
            current = self.pkg().scope_parent(id);
        }
        out
    }

    /// The impl's value for its trait's associated type `name`: its `type
    /// name = T`, or for a method's hidden `-> impl Trait` type, the return
    /// type of the impl's method. The error type when the impl lacks it, which `E0740` or the
    /// parser tells: after an earlier error the bodies that use it are checked all the same.
    pub fn impl_assoc_ty(&self, impl_id: DefId, name: Symbol) -> Option<Ty> {
        let pkg = self.pkg();
        let children = pkg.children(impl_id);
        if let Some(&item) = children.iter().find(|&&item| {
            let data = pkg.def(item);
            data.kind == DefKind::AssocType && data.name == name
        }) {
            return Some(self.type_of(item).unwrap_or_else(|| self.tcx.error()));
        }
        // The trait's `type Name = Default`, for the impl's self type.
        let mut declared = false;
        if let Some(reference) = self.impl_trait_ref(impl_id) {
            let default = pkg.children(reference.trait_).iter().find(|&&item| {
                let data = pkg.def(item);
                data.kind == DefKind::AssocType && data.name == name
            });
            declared = default.is_some();
            if let Some(value) = default.and_then(|&item| self.type_of(item)) {
                let substs = crate::check::trait_substs(self, reference);
                return Some(substs.subst(&self.tcx, value));
            }
        }
        let output = shiba_hir::opaque_assoc_method(name).and_then(|method| {
            let item = children.iter().copied().find(|&item| {
                let data = pkg.def(item);
                data.kind == DefKind::AssocFn && data.name == method
            })?;
            Some(self.fn_sig(item)?.output)
        });
        output.or_else(|| declared.then(|| self.tcx.error()))
    }

    /// The value the impl `impl_id` gives `type name<'x>` of its trait, with the
    /// impl's arguments `substs` and the lifetimes `own` for its `'x`.
    #[must_use]
    pub fn impl_assoc_value(
        &self,
        impl_id: DefId,
        name: Symbol,
        substs: &Substs,
        own: &[GenericArg],
    ) -> Option<Ty> {
        let ty = self.impl_assoc_ty(impl_id, name)?;
        if !self.tcx.flags(ty).intersects(TyFlags::RE_PARAM) {
            return Some(substs.subst(&self.tcx, ty));
        }
        let count = (self.impl_trait_ref(impl_id))
            .map_or(0, |reference| self.item_lifetimes(reference.trait_, name));
        let mut substs = substs.clone();
        // They are numbered after the impl's.
        (substs.0).extend(own.iter().copied().take(count));
        let missing = count.saturating_sub(own.len());
        (substs.0).extend(std::iter::repeat_n(
            GenericArg::Region(Region::Erased),
            missing,
        ));
        Some(substs.subst(&self.tcx, ty))
    }

    /// How many lifetimes the trait's `type name<'x>` declares.
    #[must_use]
    pub fn item_lifetimes(&self, trait_: DefId, name: Symbol) -> usize {
        let pkg = self.pkg();
        let item = (pkg.children(trait_).iter()).find(|&&item| {
            let data = pkg.def(item);
            data.kind == DefKind::AssocType && data.name == name
        });
        item.map_or(0, |&item| self.generics_of(item).lifetimes.len())
    }

    /// `<args[0] as trait_<args[1..]>>::name`, with any lifetime for each that
    /// the associated type declares.
    #[must_use]
    pub fn projection(&self, trait_: DefId, mut args: Vec<GenericArg>, name: Symbol) -> Ty {
        let own = self.item_lifetimes(trait_, name);
        args.extend(std::iter::repeat_n(GenericArg::Region(Region::Erased), own));
        self.tcx.intern(TyKind::Projection {
            trait_,
            substs: Substs::new(args),
            name,
        })
    }

    /// The arguments of a projection: those of the trait, `Self` first, and the
    /// lifetimes of the associated type itself, which come last.
    #[must_use]
    pub fn split_projection<'s>(
        &self,
        trait_: DefId,
        name: Symbol,
        substs: &'s Substs,
    ) -> (&'s [GenericArg], &'s [GenericArg]) {
        let own = match substs.0.last() {
            Some(GenericArg::Region(_)) => self.item_lifetimes(trait_, name),
            _ => 0,
        };
        substs.0.split_at(substs.0.len().saturating_sub(own))
    }

    /// The associated types `def`'s own bounds bind, without its parents'.
    pub fn own_bindings(&self, def: DefId) -> &[Binding] {
        self.read(def);
        self.bindings.get(&def).map_or(&[], Vec::as_slice)
    }

    /// The trait an impl block implements, if it implements one.
    pub fn impl_trait_ref(&self, def: DefId) -> Option<&TraitRef> {
        self.impl_traits.get(&def)
    }

    /// Every impl block of a trait, in source order.
    pub fn impls_of_trait(&self, trait_: DefId) -> &[DefId] {
        self.trait_impls
            .get(&trait_)
            .map_or(&[], |impls| impls.as_slice())
    }

    /// Every trait with an impl, in no order, and its impls.
    pub fn implemented_traits(&self) -> impl Iterator<Item = (DefId, &[DefId])> {
        self.trait_impls
            .iter()
            .map(|(&trait_, impls)| (trait_, impls.as_slice()))
    }

    /// What `compute` answers for the type `def`, worked out once.
    pub fn names_borrows(&self, def: DefId, compute: impl FnOnce() -> bool) -> bool {
        let known = |map: &Mutex<FxHashMap<DefId, bool>>| {
            let map = map.lock().unwrap_or_else(PoisonError::into_inner);
            map.get(&def).copied()
        };
        if let Some(known) = known(&self.names_borrows) {
            self.replay("names_borrows", def);
            return known;
        }
        {
            let keeping = self.keep("names_borrows", def);
            let names = compute();
            drop(keeping);
            let mut map = (self.names_borrows.lock()).unwrap_or_else(PoisonError::into_inner);
            map.insert(def, names);
            names
        }
    }

    /// `compute`d once for each type; the second of what it gives is whether to keep it.
    pub(crate) fn invariant(&self, def: DefId, compute: impl FnOnce() -> (bool, bool)) -> bool {
        let known = self
            .invariant
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(&known) = known.get(&def) {
            self.replay("invariant", def);
            return known;
        }
        drop(known);
        let keeping = self.keep("invariant", def);
        let (is, keep) = compute();
        drop(keeping);
        if keep {
            let mut map = (self.invariant.write()).unwrap_or_else(PoisonError::into_inner);
            map.insert(def, is);
        }
        is
    }

    /// Every inherent impl block of an ADT, in source order.
    pub fn inherent_impls_of(&self, adt: DefId) -> &[DefId] {
        self.inherent_impls
            .get(&adt)
            .map_or(&[], |impls| impls.as_slice())
    }

    /// The struct or enum a definition is.
    pub fn adt_def(&self, def: DefId) -> Option<&AdtDef> {
        self.read(def);
        self.adts.get(&def)
    }

    /// `field`'s type at `substs`, its projections normalized where the self
    /// type is known (`next: Option<I::Item>` at `Chars` is
    /// `Option<char>`). A type with inference variables is left to its body's checker.
    pub fn field_ty(&self, field: &FieldDef, substs: &Substs) -> Ty {
        let tcx = self.tcx();
        let ty = substs.subst(tcx, field.ty);
        let flags = tcx.flags(ty);
        if !flags.intersects(TyFlags::PROJECTION) || flags.intersects(TyFlags::INFER) {
            return ty;
        }
        let infcx = crate::infer::InferCtxt::new(tcx);
        let closures = FxHashMap::default();
        crate::solve::Solver::new(self, &infcx, &closures).normalize(ty, &[])
    }

    /// Lower one `HirType` written inside `owner`.
    pub fn lower_ty(&self, owner: DefId, ty: &HirType, sink: &mut ErrorSink) -> Ty {
        Lowerer::new(self, sink).ty(owner, ty)
    }

    /// [`Self::lower_ty`] inside a body, where each `_` is what `hole` makes.
    pub fn lower_body_ty(
        &self,
        owner: DefId,
        ty: &HirType,
        sink: &mut ErrorSink,
        hole: &dyn Fn(shiba_span::Span) -> Ty,
    ) -> Ty {
        let mut lowerer = Lowerer::new(self, sink);
        lowerer.hole = Some(hole);
        lowerer.ty(owner, ty)
    }

    /// [`Self::lower_body_ty`] for a generic argument: a const where the
    /// parameter is one.
    pub fn lower_body_arg(
        &self,
        owner: DefId,
        arg: &HirType,
        param: Option<DefId>,
        sink: &mut ErrorSink,
        hole: &dyn Fn(shiba_span::Span) -> Ty,
    ) -> Ty {
        let mut lowerer = Lowerer::new(self, sink);
        lowerer.hole = Some(hole);
        lowerer.generic_arg(owner, arg, param)
    }

    /// The region a written lifetime argument names inside `owner`'s body.
    pub fn lower_body_region(
        &self,
        owner: DefId,
        arg: &HirType,
        sink: &mut ErrorSink,
    ) -> Option<Region> {
        let shiba_hir::TypeKind::Lifetime(name) = arg.kind else {
            return None;
        };
        let mut lowerer = Lowerer::new(self, sink);
        Some(lowerer.region(owner, arg.span, Some(name)))
    }

    // ---- construction -----------------------------------------------------

    /// Record the parameters of every definition, so that a `Param` written in
    /// a field or signature can be given its index.
    fn collect_generics(&mut self) {
        let defs: Vec<DefId> = self.tcx.pkg().iter_defs().map(|(id, _)| id).collect();
        self.add_generics(&defs);
    }

    /// [`Self::collect_generics`] for `defs`, in definition order.
    fn add_generics(&mut self, defs: &[DefId]) {
        let pkg = self.tcx.pkg();
        for &id in defs {
            let generics = Generics::new(pkg.scope_parent(id), hir_generics(pkg, id));
            self.generics.insert(id, generics);
        }
        // A nested item's parameters come after its parent's, so one flat
        // `Substs` covers a method together with the impl or trait it is in.
        for &id in defs {
            let offset = self.offset_of(id);
            if let Some(generics) = self.generics.get_mut(&id) {
                generics.offset = offset;
            }
            let params: Vec<DefId> = self
                .generics_of(id)
                .params
                .iter()
                .map(|param| param.def_id)
                .collect();
            for (index, param) in params.into_iter().enumerate() {
                self.param_owners.insert(param, (id, offset + index as u32));
            }
        }
    }

    /// How many type parameters an enclosing chain contributes to `def`.
    fn offset_of(&self, def: DefId) -> u32 {
        let mut offset = 0;
        let mut current = self.generics_of(def).parent;
        while let Some(parent) = current {
            let generics = self.generics_of(parent);
            offset += generics.params.len() as u32;
            if self.pkg().def(parent).kind == DefKind::Trait {
                offset += 1;
            }
            current = generics.parent;
        }
        offset
    }

    /// Lower every item's bounds, type and signature; with `only`, those of
    /// the local items listed.
    fn lower_items(&mut self, only: Option<&[DefId]>, sink: &mut ErrorSink) {
        let pkg = self.tcx.pkg();
        let ids: Vec<DefId> = match only {
            Some(ids) => ids.to_vec(),
            None => pkg.iter_defs().map(|(id, _)| id).collect(),
        };
        let mut types: Vec<(DefId, Ty)> = Vec::new();
        let mut adts: Vec<(DefId, AdtDef)> = Vec::new();
        let mut sigs: Vec<(DefId, FnSig)> = Vec::new();
        let mut opaques: Vec<(DefId, Vec<OpaqueBounds>)> = Vec::new();
        let mut impl_traits: Vec<(DefId, TraitRef)> = Vec::new();

        // Supertraits, then impls: a where-clause may name an impl's `Self::Out`.
        let mut order = ids.clone();
        order.sort_by_key(|&id| match pkg.item(id) {
            Some(ItemKind::Trait(_)) => 0,
            Some(ItemKind::Impl(_)) => 1,
            _ => 2,
        });
        // Where-clauses first: a type lowered below is a projection only once
        // the bound that says which parameter it belongs to is known, and an
        // impl's `type Error = U::Error` is lowered in the same pass as the
        // impl that bounds `U`.
        for &id in &order {
            let (bounds, bindings) = {
                let mut lower = Lowerer::new(self, sink);
                match pkg.item(id) {
                    Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => (
                        lower.where_clauses(id, &sig.where_, false),
                        lower.where_bindings(id, &sig.where_, false),
                    ),
                    Some(ItemKind::Impl(def)) => (
                        lower.where_clauses(id, &def.where_, false),
                        lower.where_bindings(id, &def.where_, false),
                    ),
                    // A struct's or enum's, held at each use.
                    Some(
                        ItemKind::Struct(StructDef { where_, .. })
                        | ItemKind::Enum(EnumDef { where_, .. }),
                    ) => (
                        lower.where_clauses(id, where_, false),
                        lower.where_bindings(id, where_, false),
                    ),
                    Some(ItemKind::Trait(def)) => lower.supertraits(id, &def.supertraits),
                    // `type Item: Display`: `<Self as Trait>::Item: Display`.
                    Some(ItemKind::TypeAlias(alias)) if !alias.bounds.is_empty() => {
                        lower.assoc_bounds(id, &alias.bounds)
                    }
                    _ => (Vec::new(), Vec::new()),
                }
            };
            if !bounds.is_empty() {
                self.predicates.insert(id, bounds);
            }
            if !bindings.is_empty() {
                self.bindings.insert(id, bindings);
            }
        }
        // Bounds on projections once `I::Item` can name `I`'s bound.
        for &id in &ids {
            let where_ = match pkg.item(id) {
                Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => &sig.where_,
                Some(ItemKind::Impl(def)) => &def.where_,
                Some(
                    ItemKind::Struct(StructDef { where_, .. })
                    | ItemKind::Enum(EnumDef { where_, .. }),
                ) => where_,
                _ => continue,
            };
            if where_.iter().all(|bound| bound.proj.is_none()) {
                continue;
            }
            let mut lower = Lowerer::new(self, sink);
            let bounds = lower.where_clauses(id, where_, true);
            let bindings = lower.where_bindings(id, where_, true);
            self.predicates.entry(id).or_default().extend(bounds);
            if !bindings.is_empty() {
                self.bindings.entry(id).or_default().extend(bindings);
            }
        }
        // Those were lowered without all the bounds.
        self.headers().clear();

        for &id in &ids {
            let mut lower = Lowerer::new(self, sink);
            match pkg.item(id) {
                Some(ItemKind::Struct(_) | ItemKind::Enum(_)) => {
                    adts.push((id, lower.adt(id)));
                    types.push((id, self.adt_ty(id)));
                }
                Some(ItemKind::TypeAlias(alias)) => {
                    if let Some(body) = &alias.ty {
                        types.push((id, lower.ty(id, body)));
                    }
                }
                Some(ItemKind::Const(constant)) => {
                    let ty = with_array_lens(&constant.ty, constant.value.as_ref());
                    // An unwritten lifetime in a const's type is `'static`.
                    lower.elide_static = true;
                    let lowered = lower.ty(id, &ty);
                    lower.elide_static = false;
                    types.push((id, lowered));
                }
                Some(ItemKind::Static(data)) => {
                    let ty = with_array_lens(&data.ty, data.value.as_ref());
                    lower.elide_static = true;
                    let lowered = lower.ty(id, &ty);
                    lower.elide_static = false;
                    types.push((id, lowered));
                }
                Some(ItemKind::Fn(_) | ItemKind::ExternFn(_)) => {
                    let identity = self.generics_of(id).identity(&self.tcx);
                    types.push((id, self.tcx.intern(TyKind::FnDef(id, identity))));
                }
                Some(ItemKind::Impl(def)) => {
                    let self_ty = lower.ty(id, &def.self_ty);
                    types.push((id, self_ty));
                    if let Some(reference) = &def.trait_ref {
                        impl_traits.push((id, lower.trait_ref(id, reference, self_ty)));
                    }
                }
                Some(ItemKind::Trait(_)) | None => {}
            }
        }

        self.types.extend(types);
        self.adts.extend(adts);
        self.impl_traits.extend(impl_traits);
        // Signatures last: `S::Out` in one is a projection, and the bound that
        // says which parameter `S` is lives in the where-clauses just lowered.
        for &id in &ids {
            let mut lower = Lowerer::new(self, sink);
            if let Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) = pkg.item(id) {
                let (lowered, bounds) = lower.sig(id, sig);
                if !bounds.is_empty() {
                    opaques.push((id, bounds));
                }
                sigs.push((id, lowered));
            }
        }
        self.sigs.extend(sigs);
        self.opaques.extend(opaques);
        if only.is_none() {
            self.constructor_sigs(|_| true);
        }
    }

    /// A tuple struct's or a tuple variant's constructor is a value of
    /// type `fn(F..) -> Self`. Its signature is the variant's fields, which
    /// `coerce` needs to reify the `FnDef` as a `fn` pointer.
    fn constructor_sigs(&mut self, only: impl Fn(DefId) -> bool) {
        let pkg = self.tcx.pkg();
        let mut sigs: Vec<(DefId, FnSig)> = Vec::new();
        for (id, data) in pkg.iter_defs().filter(|&(id, _)| only(id)) {
            let parent = match data.kind {
                DefKind::Struct => id,
                DefKind::Variant => match data.parent {
                    Some(parent) => parent,
                    None => continue,
                },
                _ => continue,
            };
            let Some(adt) = self.adts.get(&parent) else {
                continue;
            };
            let Some(variant) = adt.variants.iter().find(|variant| variant.def_id == id) else {
                continue;
            };
            if variant.kind != VariantKind::Tuple {
                continue;
            }
            let inputs: Vec<Ty> = variant.fields.iter().map(|field| field.ty).collect();
            let identity = self.generics_of(parent).identity(&self.tcx);
            let output = self.tcx.intern(TyKind::Adt(parent, identity));
            sigs.push((
                id,
                FnSig {
                    inputs,
                    output,
                    is_unsafe: false,
                    abi: None,
                    has_self: false,
                },
            ));
        }
        self.sigs.extend(sigs);
    }

    /// The type of a struct or enum: itself, applied to its own parameters.
    fn adt_ty(&self, id: DefId) -> Ty {
        let identity = self.generics_of(id).identity(&self.tcx);
        self.tcx.intern(TyKind::Adt(id, identity))
    }

    /// Write what it names for each associated type in an impl's header: a projection there
    /// unifies with any type, so `impl Say for <X as Has>::T` would be one more for all.
    fn normalize_impls(&mut self, scope: Scope<'_>, sink: &mut ErrorSink) {
        let open = |tcx: &TyCtxt, header: &TraitRef| {
            let mut types = header.substs.tys().chain([header.self_ty]);
            types.any(|ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
        };
        let mut left: Vec<DefId> = (self.impls.iter().copied())
            .filter(|&id| scope.visits(id))
            .filter(|id| (self.impl_traits.get(id)).is_some_and(|header| open(&self.tcx, header)))
            .collect();
        let projects = |ty: &Ty| self.tcx.flags(*ty).intersects(TyFlags::PROJECTION);
        let inherent: Vec<DefId> = (self.impls.iter().copied())
            .filter(|&id| scope.visits(id) && !self.impl_traits.contains_key(&id))
            .filter(|id| self.types.get(id).is_some_and(projects))
            .collect();
        if left.is_empty() && inherent.is_empty() {
            return;
        }
        let mut all = FxHashSet::default();
        // One header may name what the impl of another gives.
        for _ in 0..64 {
            let mut changed: Vec<(DefId, TraitRef)> = Vec::new();
            for &id in &left {
                let old = &self.impl_traits[&id];
                let types: Vec<Ty> = [old.self_ty].into_iter().chain(old.substs.tys()).collect();
                let mut types = crate::impls::named(self, id, &types).into_iter();
                let mut next = |ty| types.next().unwrap_or(ty);
                let new = TraitRef {
                    trait_: old.trait_,
                    self_ty: next(old.self_ty),
                    substs: Substs::new(
                        (old.substs.0.iter())
                            .map(|arg| match arg {
                                GenericArg::Ty(ty) => GenericArg::Ty(next(*ty)),
                                region @ GenericArg::Region(_) => *region,
                            })
                            .collect(),
                    ),
                };
                if new != *old {
                    changed.push((id, new));
                }
            }
            if changed.is_empty() {
                break;
            }
            for (id, new) in changed {
                self.types.insert(id, new.self_ty);
                self.impl_traits.insert(id, new);
                all.insert(id);
            }
            left.retain(|id| open(&self.tcx, &self.impl_traits[id]));
            self.headers_changed();
        }
        for id in inherent {
            let new = crate::impls::named(self, id, &[self.types[&id]])[0];
            if self.types.insert(id, new) != Some(new) {
                all.insert(id);
            }
        }
        // What is in them has the same types, first of all `self`.
        let mut sigs: Vec<(DefId, FnSig)> = Vec::new();
        let mut types: Vec<(DefId, Ty)> = Vec::new();
        for &child in all.iter().flat_map(|&id| self.pkg().children(id)) {
            if let Some(old) = self.sigs.get(&child) {
                let written: Vec<Ty> = old.inputs.iter().copied().chain([old.output]).collect();
                let mut inputs = crate::impls::named(self, child, &written);
                let output = inputs.pop().unwrap_or(old.output);
                let sig = FnSig {
                    inputs,
                    output,
                    ..old.clone()
                };
                sigs.push((child, sig));
            } else if matches!(
                self.pkg().def(child).kind,
                DefKind::AssocType | DefKind::AssocConst
            ) {
                if let Some(&old) = self.types.get(&child) {
                    types.push((child, crate::impls::named(self, child, &[old])[0]));
                }
            }
        }
        self.sigs.extend(sigs);
        self.types.extend(types);
        self.headers_changed();
        self.unnamed_impls(&left, sink);
    }

    /// An error for each impl of `left` whose associated type names nothing, or any type.
    fn unnamed_impls(&mut self, left: &[DefId], sink: &mut ErrorSink) {
        /// The parameters outside of a projection, and a projection without one.
        #[derive(Default)]
        struct Parts {
            params: FxHashSet<u32>,
            closed: Option<Ty>,
        }
        impl Folder for Parts {
            fn fold_ty(&mut self, tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
                match *tcx.kind_ref(ty) {
                    TyKind::Param(index, _) => {
                        self.params.insert(index);
                        ty
                    }
                    TyKind::Projection { .. } => {
                        if !ty.has_params(tcx) && !ty.has_error(tcx) {
                            self.closed.get_or_insert(ty);
                        }
                        ty
                    }
                    _ => fold_ty(self, tcx, ty),
                }
            }
        }
        /// Every parameter.
        struct Params(FxHashSet<u32>);
        impl Folder for Params {
            fn fold_ty(&mut self, tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
                if let TyKind::Param(index, _) = *tcx.kind_ref(ty) {
                    self.0.insert(index);
                }
                fold_ty(self, tcx, ty)
            }
        }
        let mut broken = Vec::new();
        for &id in left {
            let header = &self.impl_traits[&id];
            let mut parts = Parts::default();
            for ty in header.substs.tys() {
                parts.fold_ty(&self.tcx, ty);
            }
            // The value of `Item = A` is one type for each iterator, so a given `I` gives `A`.
            let mut given = std::mem::take(&mut parts.params);
            loop {
                let known = given.len();
                let is_given = |ty: Ty| match *self.tcx.kind_ref(ty) {
                    TyKind::Param(index, _) => given.contains(&index),
                    _ => !ty.has_params(&self.tcx),
                };
                let results = (self.bindings_of(id).into_iter())
                    .filter(|binding| is_given(binding.bound.self_ty))
                    .map(|binding| binding.value);
                let calls = (self.predicates_of(id).iter())
                    .filter(|bound| is_given(bound.self_ty))
                    .filter(|bound| {
                        let name = self.lang_name(bound.trait_);
                        matches!(name, Some("Fn" | "FnMut" | "FnOnce"))
                    })
                    .flat_map(|bound| bound.substs.tys());
                let mut more = Parts::default();
                for ty in results.chain(calls) {
                    more.fold_ty(&self.tcx, ty);
                }
                given.extend(more.params);
                if given.len() == known {
                    break;
                }
            }
            parts.fold_ty(&self.tcx, header.self_ty);
            let mut used = Params(FxHashSet::default());
            used.fold_ty(&self.tcx, header.self_ty);
            let span = self.pkg().def(id).span;
            let types = [header.self_ty].into_iter().chain(header.substs.tys());
            let endless = types
                .filter(|&ty| self.tcx.flags(ty).intersects(TyFlags::PROJECTION))
                .find_map(|ty| crate::impls::without_end(self, id, ty));
            if let Some(message) = endless {
                sink.emit(Diagnostic::error(codes::E0723, span, message));
            } else if let Some(ty) = parts.closed {
                let message = format!(
                    "`{}` names no type: this needs an impl that gives it one",
                    ty.display(&self.tcx)
                );
                sink.emit(Diagnostic::error(codes::E0744, span, message));
            } else if matches!(self.tcx.kind_ref(header.self_ty), TyKind::Projection { .. })
                && !header.self_ty.has_error(&self.tcx)
                && used.0.is_disjoint(&given)
            {
                let message = format!(
                    "`{}` may be any type, so this impl could apply beside every other; name the \
                     type it is for",
                    header.self_ty.display(&self.tcx)
                );
                sink.emit(Diagnostic::error(codes::E0119, span, message));
            } else {
                continue;
            }
            broken.push(id);
        }
        if broken.is_empty() {
            return;
        }
        let error = self.tcx.error();
        for id in broken {
            if let Some(header) = self.impl_traits.get_mut(&id) {
                header.self_ty = error;
            }
            self.types.insert(id, error);
            for child in self.tcx.pkg().children(id) {
                let Some(sig) = self.sigs.get_mut(child) else {
                    continue;
                };
                for ty in sig.inputs.iter_mut().chain([&mut sig.output]) {
                    if self.tcx.flags(*ty).intersects(TyFlags::PROJECTION) {
                        *ty = error;
                    }
                }
            }
        }
        self.headers_changed();
    }

    /// Forget what was found with the old headers.
    fn headers_changed(&mut self) {
        self.memos = Memos::default();
        self.autos = Default::default();
        self.index_impls();
    }

    fn index_impls(&mut self) {
        let pkg = self.tcx.pkg();
        let mut trait_impls: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
        let mut inherent_impls: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
        let mut adt_trait_impls: FxHashMap<(DefId, DefId), Vec<DefId>> = FxHashMap::default();
        for (id, data) in pkg.iter_defs() {
            if data.kind != DefKind::Impl {
                continue;
            }
            if let Some(reference) = self.impl_traits.get(&id) {
                // An unresolved type would unify with every other one.
                if reference.is_broken(&self.tcx) {
                    continue;
                }
                trait_impls.entry(reference.trait_).or_default().push(id);
                if let TyKind::Adt(adt, _) = *self.tcx.kind_ref(reference.self_ty) {
                    let key = (reference.trait_, adt);
                    adt_trait_impls.entry(key).or_default().push(id);
                }
                continue;
            }
            let Some(ty) = self.types.get(&id).copied() else {
                continue;
            };
            if let TyKind::Adt(adt, _) = *self.tcx.kind_ref(ty) {
                inherent_impls.entry(adt).or_default().push(id);
            }
        }
        self.trait_impls = trait_impls;
        self.inherent_impls = inherent_impls;
        self.adt_trait_impls = adt_trait_impls;
        // `Drop` is found by name, `std`'s or not.
        if let Some(drop) = self.first_named("Drop", DefKind::Trait) {
            for (&(trait_, adt), impls) in &self.adt_trait_impls {
                if trait_ == drop {
                    self.drop_impls.insert(adt, impls[0]);
                }
            }
        }
    }
}

/// The generics an item declares, if it is one that can.
pub(crate) fn hir_generics(pkg: &Package, id: DefId) -> Option<&shiba_hir::Generics> {
    match pkg.item(id) {
        Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => Some(&sig.generics),
        Some(ItemKind::Struct(def)) => Some(&def.generics),
        Some(ItemKind::Enum(def)) => Some(&def.generics),
        Some(ItemKind::Trait(def)) => Some(&def.generics),
        Some(ItemKind::Impl(def)) => Some(&def.generics),
        Some(ItemKind::TypeAlias(def)) => Some(&def.generics),
        _ => None,
    }
}

/// `ty` with each `[T; _]` given the length of the matching array in `init`;
/// one that matches nothing stays `_` (`E0701`).
fn with_array_lens(ty: &HirType, init: Option<&HirExpr>) -> HirType {
    use shiba_hir::{ExprKind, TypeKind};
    let Some(init) = init else {
        return ty.clone();
    };
    let kind = match (&ty.kind, &init.kind) {
        (TypeKind::ArrayInfer(inner), ExprKind::Array(items)) => {
            let len = HirExpr {
                id: init.id,
                span: ty.span,
                kind: ExprKind::Lit(shiba_ast::Lit::Int {
                    value: items.len() as u128,
                    suffix: None,
                }),
            };
            let inner = Box::new(with_array_lens(inner, items.first()));
            TypeKind::Array(inner, Box::new(len))
        }
        (TypeKind::ArrayInfer(inner), ExprKind::ArrayRepeat(item, len)) => {
            let inner = Box::new(with_array_lens(inner, Some(item)));
            TypeKind::Array(inner, len.clone())
        }
        (TypeKind::Array(inner, len), ExprKind::Array(items)) => {
            TypeKind::Array(Box::new(with_array_lens(inner, items.first())), len.clone())
        }
        (TypeKind::Array(inner, len), ExprKind::ArrayRepeat(item, _)) => {
            TypeKind::Array(Box::new(with_array_lens(inner, Some(item))), len.clone())
        }
        (TypeKind::Ref(life, m, inner), ExprKind::Ref(_, target)) => {
            TypeKind::Ref(*life, *m, Box::new(with_array_lens(inner, Some(target))))
        }
        _ => return ty.clone(),
    };
    HirType {
        id: ty.id,
        span: ty.span,
        kind,
    }
}

/// Matching headers before any type is lowered.
impl Headers for GlobalCtxt<'_> {
    fn data(&self, id: DefId) -> &DefData {
        self.pkg().def(id)
    }

    fn kind(&self, id: DefId) -> Option<&ItemKind> {
        self.pkg().item(id)
    }

    fn impls_of(&self, trait_: DefId) -> (&[DefId], bool) {
        let std = self.lang_item(self.pkg().def(trait_).name.as_str()) == Some(trait_);
        (self.written_impls(trait_), !std)
    }

    fn is_std(&self, trait_: DefId, name: &str) -> bool {
        self.is_lang(trait_, name)
    }
}
