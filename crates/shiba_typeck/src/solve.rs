//! Trait solving: candidate selection, projections and coherence.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{Mutability, Symbol};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind, ItemKind};
use shiba_types::{
    FloatTy, Folder, GenericArg, IntTy, Memo, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind,
};

use crate::binding::Binding;
use crate::global::{GlobalCtxt, Scope};
use crate::impls::alike;
use crate::infer::{ClosureKind, InferCtxt, VarKind};
use crate::overlap;
use crate::probe;

/// The depth at which selection gives up, reported as `E0723`: rustc's default
/// `recursion_limit`.
pub const DEPTH_LIMIT: u32 = 128;

/// How many types `ty` is made of. One that is there twice is looked at once.
pub fn parts(tcx: &TyCtxt, ty: Ty) -> usize {
    fn count(tcx: &TyCtxt, ty: Ty, known: &mut FxHashMap<Ty, usize>) -> usize {
        if let Some(&found) = known.get(&ty) {
            return found;
        }
        let inner = (ty.walk(tcx)).fold(1, |sum: usize, one| {
            sum.saturating_add(count(tcx, one, known))
        });
        known.insert(ty, inner);
        inner
    }
    count(tcx, ty, &mut FxHashMap::default())
}

/// What is said of an associated type that has no end, or none that is near.
#[must_use]
pub fn no_end_message(trait_: Symbol, name: Symbol) -> String {
    format!(
        "`{trait_}::{name}` was not found: an impl gives it as the `{name}` of another type, and \
         so on, for more than {DEPTH_LIMIT} steps"
    )
}

/// The traits the language defines, recognised by name until `std` is a package.
const BUILTIN_TRAITS: [&str; 10] = [
    "Sized", "Copy", "Clone", "Send", "Sync", "Static", "Fn", "FnMut", "FnOnce", "Drop",
];

/// `std` types that are never `Send`, whatever their fields (`rc::Weak` is
/// neither through its raw pointer).
const NOT_SEND: [&str; 7] = [
    "Rc",
    "Ref",
    "RefMut",
    "MutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "PhantomNotSend",
];

/// `std` types that are never `Sync`, whatever their fields.
const NOT_SYNC: [&str; 6] = [
    "Rc",
    "Cell",
    "RefCell",
    "UnsafeCell",
    "Receiver",
    "PhantomNotSend",
];

/// How an obligation was satisfied.
#[derive(Debug, Clone)]
pub enum ImplSource {
    /// An impl block, with its generic arguments.
    Impl(DefId, Substs),
    /// A bound of the surrounding where-clauses, by its position in the environment.
    Param(u32),
    /// A rule the language defines without an impl block.
    Builtin(BuiltinImpl),
    /// A closure, whose capture kind decides which `Fn` traits it implements.
    Closure(DefId),
    /// A function item or pointer, or a `Box<dyn Fn*>`.
    FnPointer,
    /// `dyn Trait` implements `Trait`.
    Object(DefId),
    /// The self type is not known yet, so the obligation is assumed to hold.
    Deferred,
}

/// A rule the solver applies without an impl block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinImpl {
    Sized,
    Copy,
    Clone,
    Send,
    Sync,
    Static,
    /// The self type is already an error; the caller must stay quiet.
    Error,
}

/// Why an obligation could not be satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionError {
    /// More than one impl applies, so the choice would be arbitrary.
    Ambiguous,
    /// The search recursed past [`DEPTH_LIMIT`].
    Overflow,
    /// No impl and no built-in rule applies.
    NotImplemented,
}

/// A recursive matcher over the impl list, with a depth limit.
pub struct Solver<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    infcx: &'a InferCtxt<'a, 'pkg>,
    closures: &'a FxHashMap<DefId, ClosureKind>,
    /// The closure signatures of the body being checked, if any.
    sigs: Option<&'a FxHashMap<DefId, (Vec<Ty>, Ty)>>,
    /// What the body's where-clauses bind an associated type to:
    /// `D: Deref<Target = String>`.
    bindings: &'a [Binding],
    /// The item whose `Param`s these are, for their `?Sized`.
    owner: Option<DefId>,
    /// Method lookup passes over the inherent methods `owner` may not name.
    visible_only: Cell<bool>,
    /// The traits a file or block has in scope at the call being looked up.
    scope: &'pkg [DefId],
    /// Every `#[not_prelude]` trait counts as in scope (for a hint).
    any_scope: bool,
    /// See [`Self::found_at`].
    found_at: Cell<(usize, Option<Mutability>)>,
    /// The top module of the owner's package.
    home: Cell<Option<DefId>>,
    /// The second round of a method lookup, of the traits that are not in scope.
    far: Cell<bool>,
    depth: Cell<u32>,
    /// Auto-trait obligations being proved, assumed to hold when met again
    /// (a recursive type is `Send` when its fields are).
    auto_stack: RefCell<Vec<(DefId, Ty)>>,
    /// The pairs shown to hold under `auto_stack`'s assumptions, in order: each part of a
    /// type is looked at once, however many fields lead to it.
    auto_held: RefCell<Vec<(DefId, Ty)>>,
    auto_known: RefCell<FxHashSet<(DefId, Ty)>>,
    /// The goals the outermost `select` running has answered, all under
    /// the environment at `memo_env` (address and length); nothing binds a
    /// variable meanwhile. A nested `Chain` asks for each level's impl twice.
    memo: RefCell<FxHashMap<TraitRef, Result<ImplSource, SelectionError>>>,
    memo_env: Cell<(*const TraitRef, usize)>,
    /// Which filling of `memo` this is, for what its answers read.
    memo_age: Cell<u64>,
    /// The last answers of [`Self::impls_named`] and [`Self::defaults_named`].
    named: RefCell<Option<(Symbol, NamedMethods)>>,
    /// With the round they are for.
    defaults: RefCell<Option<((Symbol, bool), NamedMethods)>>,
    /// The search passed the limit: all of it is an overflow, as in rustc.
    overflowed: Cell<bool>,
    /// The associated types that [`Self::normalize`] is replacing, each met in the last.
    expanding: RefCell<Vec<Ty>>,
    /// They have no end: the rest is left as it is.
    endless: Cell<bool>,
    /// The trait and name of the associated type where that showed.
    no_end: Cell<Option<(DefId, Symbol)>>,
    /// What the outermost of those calls has replaced so far, and with which bounds: each
    /// binding's arguments name the associated types before it again.
    replaced: RefCell<FxHashMap<Ty, Ty>>,
    replaced_with: Cell<Option<*const TraitRef>>,
    /// As `memo_age`, for `replaced`.
    replaced_age: Cell<u64>,
    /// How often one was left as it is because it needs itself.
    cycles: Cell<u32>,
    /// What a callable's signature is read through, for a caller whose types
    /// name what is behind each `-> impl Trait`.
    reveal: Option<&'a dyn Fn(Ty) -> Ty>,
    /// See [`Self::with_rust_sizes`].
    rust_sizes: bool,
}

static MEMO_AGE: AtomicU64 = AtomicU64::new(0);

/// Impls, each with its method of one name and how that takes `self`.
type NamedMethods = std::rc::Rc<[(DefId, DefId, Takes)]>;

/// How a method takes `self`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Takes {
    Value,
    Ref(Mutability),
    /// `self: Box<Self>`, `Rc` or `Arc`.
    Pointer,
    /// An associated function with no `self`.
    Nothing,
}

impl<'a, 'pkg> Solver<'a, 'pkg> {
    /// A solver that reads closure kinds from the body being checked.
    pub fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        infcx: &'a InferCtxt<'a, 'pkg>,
        closures: &'a FxHashMap<DefId, ClosureKind>,
    ) -> Solver<'a, 'pkg> {
        Solver {
            ctxt,
            infcx,
            closures,
            sigs: None,
            bindings: &[],
            owner: None,
            visible_only: Cell::new(false),
            scope: &[],
            any_scope: false,
            found_at: Cell::new((0, None)),
            home: Cell::new(None),
            far: Cell::new(false),
            depth: Cell::new(0),
            auto_stack: RefCell::new(Vec::new()),
            auto_held: RefCell::default(),
            auto_known: RefCell::default(),
            memo: RefCell::default(),
            memo_env: Cell::new((std::ptr::null(), 0)),
            memo_age: Cell::new(0),
            named: RefCell::default(),
            defaults: RefCell::default(),
            overflowed: Cell::new(false),
            expanding: RefCell::default(),
            endless: Cell::new(false),
            no_end: Cell::new(None),
            replaced: RefCell::default(),
            replaced_with: Cell::new(None),
            replaced_age: Cell::new(0),
            cycles: Cell::new(0),
            reveal: None,
            rust_sizes: false,
        }
    }

    /// This solver, reading each callable's signature through `reveal`.
    #[must_use]
    pub fn revealing(mut self, reveal: &'a dyn Fn(Ty) -> Ty) -> Solver<'a, 'pkg> {
        self.reveal = Some(reveal);
        self
    }

    /// This solver, also reading closure signatures from `sigs`.
    #[must_use]
    pub fn with_sigs(mut self, sigs: &'a FxHashMap<DefId, (Vec<Ty>, Ty)>) -> Solver<'a, 'pkg> {
        self.sigs = Some(sigs);
        self
    }

    /// This solver, also reading the associated types the owner's where-clauses
    /// bind.
    #[must_use]
    pub fn with_bindings(mut self, bindings: &'a [Binding]) -> Solver<'a, 'pkg> {
        self.bindings = bindings;
        self
    }

    /// The traits a file or block has in scope at the call.
    #[must_use]
    pub fn with_scope(mut self, scope: &'pkg [DefId]) -> Solver<'a, 'pkg> {
        self.scope = scope;
        self
    }

    /// As if every `#[not_prelude]` trait were in scope.
    #[must_use]
    pub fn with_any_scope(mut self) -> Solver<'a, 'pkg> {
        self.any_scope = true;
        self
    }

    /// The item whose parameters a `Param` names.
    #[must_use]
    pub fn with_owner(mut self, owner: DefId) -> Solver<'a, 'pkg> {
        self.owner = Some(owner);
        self
    }

    /// Whether `ty` is a `Param` declared `?Sized` (a trait's `Self`
    /// is), or a projection whose `type A: ?Sized` it cannot normalize past.
    pub fn is_relaxed(&self, ty: Ty, param_env: &[TraitRef]) -> bool {
        let tcx = self.tcx();
        let pkg = self.ctxt.pkg();
        let ty = self.infcx.resolve(ty);
        // `where Self: Sized` or a `Sized` supertrait re-adds the bound.
        let bound_sized = |ty: Ty| {
            let sized = self.ctxt.lang_item("Sized");
            (param_env.iter())
                .any(|bound| Some(bound.trait_) == sized && self.infcx.resolve(bound.self_ty) == ty)
        };
        match tcx.kind(ty) {
            TyKind::Param(..) | TyKind::Projection { .. } if bound_sized(ty) => false,
            TyKind::Param(index, _) => {
                let mut current = self.owner;
                while let Some(id) = current {
                    let generics = self.ctxt.generics_of(id);
                    let base = generics.offset;
                    let count = generics.params.len() as u32;
                    if pkg.def(id).kind == DefKind::Trait && index == base + count {
                        return true;
                    }
                    if (base..base + count).contains(&index) {
                        return generics
                            .params
                            .get((index - base) as usize)
                            .is_some_and(|param| self.ctxt.relaxes_sized(param.def_id));
                    }
                    current = pkg.scope_parent(id);
                }
                false
            }
            TyKind::Projection { .. } => {
                let normal = self.normalize(ty, param_env);
                // One that is still a projection is not normalized again: an endless impl
                // would give a longer one each time.
                let TyKind::Projection { trait_, name, .. } = tcx.kind(normal) else {
                    return self.is_unsized(normal, param_env);
                };
                if normal != ty && bound_sized(normal) {
                    return false;
                }
                pkg.children(trait_).iter().any(|&item| {
                    let data = pkg.def(item);
                    data.kind == DefKind::AssocType
                        && data.name == name
                        && matches!(
                            pkg.item(item),
                            Some(shiba_hir::ItemKind::TypeAlias(alias)) if alias.unsized_
                        )
                })
            }
            _ => false,
        }
    }

    /// A solver that takes a type for unsized where Rust does, also if only its last field is:
    /// not for all checks, as impls of std leave out `?Sized` where rustc's have it.
    pub(crate) fn with_rust_sizes(mut self) -> Self {
        self.rust_sizes = true;
        self
    }

    /// Whether `ty` is unsized in Rust, or may be: by its last field, and that of it in turn.
    pub(crate) fn ends_unsized(&self, ty: Ty) -> bool {
        let is_of = |id, names: &[&str]| names.iter().any(|name| self.ctxt.is_lang(id, name));
        let mut ty = ty;
        for _ in 0..64 {
            ty = self.normalize(self.infcx.resolve(ty), &[]);
            let last = match self.tcx().kind(ty) {
                TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..) | TyKind::Projection { .. } => {
                    return true;
                }
                // Structs with a reference here.
                TyKind::Adt(id, _) if is_of(id, &["Path", "OsStr", "CStr"]) => return true,
                // The value is their last field there.
                TyKind::Adt(id, substs) if is_of(id, &["RefCell", "BufReader", "BufWriter"]) => {
                    substs.tys().next()
                }
                _ => Some(self.last_field(ty)).filter(|&last| last != ty),
            };
            let Some(last) = last else {
                return false;
            };
            ty = last;
        }
        // Without an end, or too long to follow.
        true
    }

    /// Whether `ty` is, or may be, unsized: `str`, `[T]`, `dyn`, or
    /// [`Self::is_relaxed`].
    pub fn is_unsized(&self, ty: Ty, param_env: &[TraitRef]) -> bool {
        let ty = self.infcx.resolve(ty);
        matches!(
            self.tcx().kind_ref(ty),
            TyKind::Slice(_) | TyKind::Str | TyKind::Dyn(..)
        ) || self.is_relaxed(ty, param_env)
            || self.rust_sizes && self.ends_unsized(ty)
    }

    /// What decides whether `ty` is `Sized`: the last field of a struct or tuple, and of
    /// that in turn.
    fn tail(&self, ty: Ty) -> Ty {
        let mut ty = self.infcx.resolve(ty);
        // Bounded: a struct may hold itself behind no pointer (an error of its own).
        for _ in 0..64 {
            let last = self.last_field(ty);
            if last == ty {
                break;
            }
            ty = self.infcx.resolve(last);
        }
        ty
    }

    /// The type of the last field of a struct or tuple, or `ty` if it is none.
    fn last_field(&self, ty: Ty) -> Ty {
        let last = match self.tcx().kind(ty) {
            TyKind::Tuple(items) => items.last().copied(),
            TyKind::Adt(id, substs) => (self.ctxt.adt_def(id))
                .filter(|_| self.ctxt.pkg().def(id).kind == DefKind::Struct)
                .and_then(|def| def.variants.first()?.fields.last())
                .map(|field| self.ctxt.field_ty(field, &substs)),
            _ => None,
        };
        last.unwrap_or(ty)
    }

    /// A closure's kind: the body's own record, else the package's.
    fn closure_kind(&self, id: DefId) -> ClosureKind {
        self.closures
            .get(&id)
            .copied()
            .or_else(|| self.ctxt.closure_info(id).map(|info| info.0))
            .unwrap_or(ClosureKind::FnOnce)
    }

    /// The `Fn`-family bound of a `dyn`, with the kind it names.
    fn dyn_fn_bound(&self, ty: Ty) -> Option<(TraitRef, ClosureKind)> {
        let TyKind::Dyn(bounds, ..) = self.tcx().kind(self.infcx.resolve(ty)) else {
            return None;
        };
        bounds.into_iter().find_map(|bound| {
            let kind = match self.ctxt.lang_name(bound.trait_)? {
                "Fn" => ClosureKind::Fn,
                "FnMut" => ClosureKind::FnMut,
                "FnOnce" => ClosureKind::FnOnce,
                _ => return None,
            };
            Some((bound, kind))
        })
    }

    /// The `Fn`-trait arguments `(inputs), output` a callable `ty` has, if it
    /// is one.
    pub(crate) fn callable_sig(&self, ty: Ty) -> Option<Vec<Ty>> {
        self.callable_args(self.infcx.resolve(ty))
    }

    /// The `Fn`-trait arguments `(inputs), output` a callable `ty` has.
    fn callable_args(&self, ty: Ty) -> Option<Vec<Ty>> {
        let tcx = self.tcx();
        let (inputs, output) = match tcx.kind(ty) {
            // A `Box<dyn Fn(A) -> B>` has its `dyn`'s.
            TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => {
                return self.callable_args(self.infcx.resolve(substs.ty(0)?));
            }
            // `&F`/`&mut F` has `F`'s, a `dyn Fn(A) -> B` its bound's.
            TyKind::Ref(_, _, inner) => return self.callable_args(self.infcx.resolve(inner)),
            TyKind::Dyn(..) => {
                let (bound, _) = self.dyn_fn_bound(ty)?;
                return Some(
                    bound
                        .substs
                        .tys()
                        .map(|ty| self.infcx.resolve(ty))
                        .collect(),
                );
            }
            TyKind::Closure(id, substs) => {
                let (inputs, output) = if let Some(sig) = self.sigs.and_then(|sigs| sigs.get(&id)) {
                    sig.clone()
                } else {
                    let (_, inputs, output) = self.ctxt.closure_info(id)?;
                    (inputs, output)
                };
                // The signature is in the owner's parameters, which follow the environment;
                // a projection they make concrete is normalized.
                let owner = Substs::new(substs.tys().skip(1).map(GenericArg::Ty).collect());
                let subst = |ty: Ty| self.normalize(owner.subst(tcx, ty), &[]);
                (inputs.iter().map(|&ty| subst(ty)).collect(), subst(output))
            }
            TyKind::FnPtr(inputs, output) => (inputs, output),
            TyKind::FnDef(id, substs) => {
                let sig = self.ctxt.fn_sig(id)?;
                // `str::parse`'s `Result<F, F::Err>` once `F` is known.
                let subst = |ty: Ty| self.normalize(self.infcx.resolve(substs.subst(tcx, ty)), &[]);
                (
                    sig.inputs.iter().map(|&ty| subst(ty)).collect(),
                    subst(sig.output),
                )
            }
            _ => return None,
        };
        let inputs: Vec<Ty> = inputs.iter().map(|&ty| self.infcx.resolve(ty)).collect();
        let args = if inputs.is_empty() {
            tcx.unit()
        } else {
            tcx.intern(TyKind::Tuple(inputs))
        };
        let reveal = |ty| self.reveal.map_or(ty, |reveal| reveal(ty));
        Some(vec![reveal(args), reveal(self.infcx.resolve(output))])
    }

    /// The self type the one impl gives whose trait arguments are this
    /// obligation's and whose self type fits the partly known `self_ty`:
    /// `Vec<_>: FromIterator<i64>` is `Vec<i64>`. An impl for any type is asked what it wants
    /// of that type: `impl<T, R> Ext<R> for T where T: Service<R>`.
    pub(crate) fn self_ty_of(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        self.self_ty_within(obligation, self_ty, param_env, 4)
    }

    fn self_ty_within(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
        depth: usize,
    ) -> Option<Ty> {
        let tcx = self.tcx();
        self.searches(obligation.trait_, self_ty);
        let wanted: Vec<Ty> = obligation
            .substs
            .tys()
            .map(|ty| self.infcx.resolve(ty))
            .collect();
        let mut found = Vec::new();
        for &id in self.ctxt.impls_of_trait(obligation.trait_) {
            let Some(reference) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            let declared: Vec<Ty> = reference.substs.tys().collect();
            if declared.len() != wanted.len() {
                continue;
            }
            if self.literal_clash(reference.self_ty, self_ty) {
                continue;
            }
            let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
            let fits = (declared.iter().zip(&wanted)).all(|(&pattern, &actual)| {
                probe::match_ty(self.ctxt, pattern, actual, &mut bindings)
            }) && probe::match_ty(self.ctxt, reference.self_ty, self_ty, &mut bindings);
            if !fits {
                continue;
            }
            // Its where-clauses may say more: `impl<F: Fn(A), A> T for Of<F, (A,)>`.
            self.infer_from_predicates(id, &mut bindings, param_env);
            let substs = self.substs_of(id, &bindings);
            if (self.ctxt.predicates_of(id).iter())
                .any(|bound| self.call_differs(&self.substitute(bound, &substs), param_env))
            {
                continue;
            }
            found.push((id, substs, reference.self_ty));
        }
        // Of several, one whose bounds fail is none: `Vec<_>: Extend<&D>` where `D` is not
        // `Copy` is `Vec<&D>`.
        if found.len() > 1 {
            found.retain(|(id, substs, _)| {
                (self.ctxt.predicates_of(*id).iter()).all(|bound| {
                    let bound = self.resolved(&self.substitute(bound, substs));
                    let known = |ty: Ty| !ty.has_error(tcx) && !ty.has_infer(tcx);
                    !known(bound.self_ty)
                        || !bound.substs.tys().all(known)
                        || self.select(&bound, param_env).is_ok()
                            // Rust's `Extend<&T>` wants `Copy`: guess no copies made by `clone`.
                            && (self.ctxt.lang_name(bound.trait_) != Some("Clone")
                                || self.is_copy(bound.self_ty, param_env))
                })
            });
        }
        if found.len() > 1 {
            return None;
        }
        let (id, substs, declared) = found.pop()?;
        if depth > 0 && matches!(tcx.kind_ref(declared), TyKind::Param(..)) {
            let mut wants = (self.ctxt.predicates_of(id).iter())
                .filter(|predicate| predicate.self_ty == declared)
                .map(|predicate| self.substitute(predicate, &substs))
                .filter(|goal| !goal.substs.tys().any(|ty| ty.has_error(tcx)));
            return wants
                .find_map(|goal| self.self_ty_within(&goal, self_ty, param_env, depth - 1));
        }
        let found = Some(substs.subst(tcx, declared)).filter(|ty| !ty.has_error(tcx))?;
        // What the impl wants of a type inside may decide that: `impl<I: T> T for Of<I>`.
        for predicate in self.ctxt.predicates_of(id).iter().filter(|_| depth > 0) {
            let goal = self.substitute(predicate, &substs);
            let inner = self.infcx.resolve(goal.self_ty);
            let open = inner.has_infer(tcx) && !matches!(tcx.kind_ref(inner), TyKind::Infer(_));
            let known = !goal.substs.tys().any(|ty| {
                let ty = self.infcx.resolve(ty);
                ty.has_error(tcx) || ty.has_infer(tcx)
            });
            if open && known && !inner.has_error(tcx) {
                if let Some(ty) = self.self_ty_within(&goal, inner, param_env, depth - 1) {
                    self.infcx.unify(inner, ty);
                }
            }
        }
        Some(found)
    }

    /// The trait arguments with which `self_ty` implements `trait_`, when one
    /// bound, signature or impl decides them.
    pub(crate) fn trait_args_of(
        &self,
        predicate: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<Vec<Ty>> {
        let tcx = self.tcx();
        let self_ty = self.infcx.resolve(self_ty);
        let trait_ = predicate.trait_;
        let mut bounds = param_env
            .iter()
            .filter(|bound| bound.trait_ == trait_ && self.infcx.resolve(bound.self_ty) == self_ty);
        if let Some(bound) = bounds.next() {
            if bounds.next().is_some() {
                return None;
            }
            return Some(
                bound
                    .substs
                    .tys()
                    .map(|ty| self.infcx.resolve(ty))
                    .collect(),
            );
        }
        // An opaque type's own bounds (`impl Fn(i32) -> i32`).
        if let Some(bound) = (self.opaque_env(self_ty).iter()).find(|bound| bound.trait_ == trait_)
        {
            return Some(bound.substs.tys().collect());
        }
        if matches!(self.ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce")) {
            return self.callable_args(self_ty);
        }
        // An error type matches whatever an impl declares.
        let any = |keep: bool| TraitRef {
            trait_,
            self_ty,
            substs: Substs::new(
                (predicate.substs.0.iter())
                    .map(|arg| match arg {
                        GenericArg::Ty(ty) => {
                            let ty = self.infcx.resolve(*ty);
                            GenericArg::Ty(if keep && !ty.has_infer(tcx) {
                                ty
                            } else {
                                tcx.error()
                            })
                        }
                        GenericArg::Region(region) => GenericArg::Region(*region),
                    })
                    .collect(),
            ),
        };
        let open = any(false);
        // Where several impls may do, the arguments that are known can decide.
        let source = self.select(&open, param_env).ok().or_else(|| {
            let known = any(true);
            (known != open)
                .then(|| self.select(&known, param_env).ok())
                .flatten()
        })?;
        self.args_of_source(&source, trait_, self_ty)
    }

    /// The same where the arguments that are partly known decide between impls:
    /// `&Set<i32>: Borrow<Set<_>>` is `Borrow<T> for &T`, not `Borrow<T> for T`.
    pub(crate) fn trait_args_fitting(
        &self,
        predicate: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<Vec<Ty>> {
        let source = self.source_fitting(predicate, self_ty, param_env)?;
        self.args_of_source(&source, predicate.trait_, self_ty)
    }

    /// What meets `predicate`, where what is known of it fits no other impl.
    pub(crate) fn source_fitting(
        &self,
        predicate: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<ImplSource> {
        let source = self.select(predicate, param_env).ok()?;
        if let ImplSource::Impl(chosen, _) = source {
            let others = self.ctxt.impls_of_trait(predicate.trait_);
            let open =
                |&id: &DefId| id != chosen && self.may_apply(id, predicate, self_ty, param_env, 4);
            if others.iter().any(open) {
                return None;
            }
        }
        Some(source)
    }

    /// Whether impl `id` fits as far as is known. `select` passes over one with a
    /// `where` that more than one impl can meet. A `where` deeper than `depth`
    /// counts as met.
    pub(crate) fn may_apply(
        &self,
        id: DefId,
        predicate: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
        depth: usize,
    ) -> bool {
        let Some(reference) = self.ctxt.impl_trait_ref(id) else {
            return false;
        };
        let Some(substs) = self.match_impl(id, reference, predicate, self_ty, param_env) else {
            return false;
        };
        self.ctxt.predicates_of(id).iter().all(|bound| {
            let bound = self.substitute(bound, &substs);
            match self.select(&bound, param_env) {
                Err(SelectionError::NotImplemented) => {}
                _ => return true,
            }
            // An impl that meets it may itself have such a `where`.
            let self_ty = self.normalize(self.infcx.resolve(bound.self_ty), param_env);
            let bound = TraitRef { self_ty, ..bound };
            self.searches(bound.trait_, self_ty);
            depth == 0
                || (self.ctxt.impls_of_trait(bound.trait_).iter())
                    .any(|&id| self.may_apply(id, &bound, self_ty, param_env, depth - 1))
        })
    }

    /// The trait arguments `source` gives `self_ty: trait_`.
    fn args_of_source(&self, source: &ImplSource, trait_: DefId, self_ty: Ty) -> Option<Vec<Ty>> {
        let tcx = self.tcx();
        match *source {
            ImplSource::Impl(id, ref substs) => {
                let reference = self.ctxt.impl_trait_ref(id)?;
                Some(
                    reference
                        .substs
                        .tys()
                        .map(|ty| substs.subst(tcx, ty))
                        .collect(),
                )
            }
            ImplSource::Object(_) => match tcx.kind(self_ty) {
                TyKind::Dyn(refs, ..) => refs
                    .iter()
                    .find(|reference| reference.trait_ == trait_)
                    .map(|reference| reference.substs.tys().collect()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The arguments of impl `id` whose header matched with `bindings`, the
    /// parameters it leaves open inferred from its where-clauses.
    pub fn impl_substs(
        &self,
        id: DefId,
        mut bindings: Vec<Option<Ty>>,
        param_env: &[TraitRef],
    ) -> Substs {
        self.infer_from_predicates(id, &mut bindings, param_env);
        self.substs_of(id, &bindings)
    }

    /// Bind the impl parameters its header leaves open from its where-clauses:
    /// `impl<T, B, I, F> Iterator for Map<I, F> where I: IterExt<T>,
    /// F: FnMut(T) -> B` learns `T` from `I`'s impl and `B` from `F`.
    fn infer_from_predicates(
        &self,
        id: DefId,
        bindings: &mut [Option<Ty>],
        param_env: &[TraitRef],
    ) {
        /// Puts what `to` says in the place of each projection of `known` types.
        struct Settle<'a> {
            known: &'a dyn Fn(Ty) -> bool,
            to: &'a dyn Fn(Ty) -> Ty,
        }
        impl Folder for Settle<'_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                if matches!(tcx.kind_ref(ty), TyKind::Projection { .. }) && (self.known)(ty) {
                    return (self.to)(ty);
                }
                shiba_types::fold_ty(self, tcx, ty)
            }
        }
        let tcx = self.tcx();
        let open = |ty: Ty, bindings: &[Option<Ty>]| {
            let mut stack = vec![ty];
            while let Some(ty) = stack.pop() {
                if let TyKind::Param(index, _) = tcx.kind(ty) {
                    if bindings.get(index as usize).is_some_and(Option::is_none) {
                        return true;
                    }
                }
                stack.extend(ty.walk(tcx));
            }
            false
        };
        loop {
            if bindings.iter().all(Option::is_some) {
                return;
            }
            let mut progress = false;
            for predicate in self.ctxt.predicates_of(id) {
                if open(predicate.self_ty, bindings)
                    || !predicate.substs.tys().any(|ty| open(ty, bindings))
                {
                    continue;
                }
                let substs = self.substs_of(id, bindings);
                let goal = self.substitute(predicate, &substs);
                let Some(actual) = self.trait_args_of(&goal, goal.self_ty, param_env) else {
                    continue;
                };
                // `S::Item` in `F: FnMut(S::Item) -> T` is what the known `S` makes it.
                let mut settle = Settle {
                    known: &|ty| !open(ty, bindings),
                    to: &|ty| self.normalize(substs.subst(tcx, ty), param_env),
                };
                let pattern: Vec<Ty> = (predicate.substs.tys())
                    .map(|ty| settle.fold_ty(tcx, ty))
                    .collect();
                if pattern.len() != actual.len() {
                    continue;
                }
                let mut trial = bindings.to_vec();
                // An impl for any argument (`impl<N> Shl<N> for i64`) does not decide that.
                if (pattern.into_iter().zip(actual))
                    .filter(|(_, actual)| !actual.has_error(tcx))
                    .all(|(pattern, actual)| {
                        probe::match_ty(self.ctxt, pattern, actual, &mut trial)
                    })
                {
                    progress |= trial.iter().flatten().count() > bindings.iter().flatten().count();
                    bindings.copy_from_slice(&trial);
                }
            }
            // A parameter only a binding names: `T` in `where I: Iterator<Item = T>`.
            for binding in self.ctxt.bindings_of(id) {
                let value = binding.value;
                if open(binding.bound.self_ty, bindings) || !open(value, bindings) {
                    continue;
                }
                let data = self.ctxt.pkg().def(binding.assoc);
                let Some(predicate) = binding.reference(self.ctxt) else {
                    continue;
                };
                if predicate.substs.tys().any(|ty| open(ty, bindings)) {
                    continue;
                }
                let reference = self.substitute(&predicate, &self.substs_of(id, bindings));
                // `I: Iterator` with no `Item = …`: `T` is `<I as Iterator>::Item`.
                let Some(actual) = self
                    .assoc_type_of(&reference, data.name.as_str(), param_env)
                    .or_else(|| self.param_projection(&reference, data.name, param_env))
                else {
                    continue;
                };
                let actual = self.normalize(self.infcx.resolve(actual), param_env);
                if actual.has_error(tcx) {
                    continue;
                }
                let mut trial = bindings.to_vec();
                if probe::match_ty(self.ctxt, value, actual, &mut trial) {
                    progress |= trial.iter().flatten().count() > bindings.iter().flatten().count();
                    bindings.copy_from_slice(&trial);
                }
            }
            if !progress {
                return;
            }
        }
    }

    pub(crate) fn tcx(&self) -> &'a shiba_types::TyCtxt<'pkg> {
        self.ctxt.tcx()
    }

    /// Satisfy one obligation, recursing into an impl's where-clauses.
    ///
    /// Selection never binds a variable of the caller: an impl is matched
    /// structurally, and an argument the header does not constrain stays as it
    /// was. An obligation whose self type is still a variable is `Deferred`
    /// rather than guessed, so a type that nothing constrains is reported once
    /// by `InferCtxt::finalize` instead of here.
    pub fn select(
        &self,
        obligation: &TraitRef,
        param_env: &[TraitRef],
    ) -> Result<ImplSource, SelectionError> {
        // An auto-trait obligation is not charged to the impl-search depth.
        //
        // Both of its cases terminate on their own: a real cycle repeats a (trait, type)
        // pair, which `auto_trait` recognises through `auto_stack` and answers
        // coinductively, and a finite type ends at a leaf that fails (an `Rc`, a raw
        // pointer). Charging the shared counter made the cycle case fail instead: each
        // field re-descends from the top, so `TokenInner`'s `Option<(Weak<TokenInner>,
        // u64)>` had already spent 32 frames before `auto_stack` could see the repeat.
        //
        // A budget for auto traits cannot be set safely: any limit accepts a finite type
        // one level deeper than the last cycle it must still prove. Removing the budget
        // is what separates the two cases, and the recursion is bounded by the type.
        let auto = matches!(
            self.ctxt.lang_name(obligation.trait_),
            Some("Send" | "Sync" | "Static")
        );
        if auto {
            return self.select_inner(obligation, param_env);
        }
        let depth = self.depth.get();
        let env = (param_env.as_ptr(), param_env.len());
        if depth == 0 {
            self.memo.borrow_mut().clear();
            self.memo_age.set(MEMO_AGE.fetch_add(1, Ordering::Relaxed));
            self.memo_env.set(env);
            self.overflowed.set(false);
        }
        if self.overflowed.get() || depth >= DEPTH_LIMIT {
            self.overflowed.set(true);
            return Err(SelectionError::Overflow);
        }
        // An answer under `auto_stack` may rest on what it assumes.
        let key = (depth > 0 && self.memo_env.get() == env && self.auto_stack.borrow().is_empty())
            .then(|| self.resolved(obligation));
        if let Some(found) = key
            .as_ref()
            .and_then(|key| self.memo.borrow().get(key).cloned())
        {
            self.ctxt.replay("select", (self.memo_age.get(), &key));
            return found;
        }
        self.depth.set(depth + 1);
        let keeping = self.ctxt.keep("select", (self.memo_age.get(), &key));
        self.read_goal(obligation);
        let selected = self.select_inner(obligation, param_env);
        if let Ok(ImplSource::Impl(id, _)) = &selected {
            self.ctxt.pkg().read(shiba_hir::Read::Impl(*id));
        }
        drop(keeping);
        self.depth.set(depth);
        if self.overflowed.get() {
            return Err(SelectionError::Overflow);
        }
        if let Some(key) = key {
            self.memo.borrow_mut().insert(key, selected.clone());
        }
        selected
    }

    /// The impls of a trait for a type are written at the one or the other.
    fn read_goal(&self, goal: &TraitRef) {
        let pkg = self.ctxt.pkg();
        if pkg.reads().is_none() {
            return;
        }
        pkg.read(shiba_hir::Read::Def(goal.trait_));
        for ty in std::iter::once(goal.self_ty).chain(goal.substs.tys()) {
            let mut ty = self.infcx.resolve(ty);
            while let TyKind::Ref(_, _, inner) = *self.tcx().kind_ref(ty) {
                ty = inner;
            }
            if let TyKind::Adt(id, _) = *self.tcx().kind_ref(ty) {
                pkg.read(shiba_hir::Read::Def(id));
            }
        }
    }

    /// `reference` with every known variable replaced.
    fn resolved(&self, reference: &TraitRef) -> TraitRef {
        TraitRef {
            trait_: reference.trait_,
            self_ty: self.infcx.resolve(reference.self_ty),
            substs: Substs::new(
                (reference.substs.0.iter())
                    .map(|arg| match *arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(self.infcx.resolve(ty)),
                        region @ GenericArg::Region(_) => region,
                    })
                    .collect(),
            ),
        }
    }

    fn select_inner(
        &self,
        obligation: &TraitRef,
        param_env: &[TraitRef],
    ) -> Result<ImplSource, SelectionError> {
        let tcx = self.tcx();
        let self_ty = self.infcx.resolve(obligation.self_ty);
        let self_ty = self.infcx.shallow(self_ty);
        match tcx.kind(self_ty) {
            TyKind::Error => return Ok(ImplSource::Builtin(BuiltinImpl::Error)),
            TyKind::Infer(_) => return Ok(ImplSource::Deferred),
            _ => {}
        }
        if let Some(index) = self.param_env_bound(obligation, self_ty, param_env) {
            return Ok(ImplSource::Param(index));
        }
        // `I::Item: Clone` at `I = Iter<'_, String>` is `&String: Clone`, and
        // `I::Item: PartialEq<I::Item>` normalizes its argument too.
        if matches!(tcx.kind_ref(self_ty), TyKind::Projection { .. }) {
            let normalized = TraitRef {
                trait_: obligation.trait_,
                self_ty: self.normalize(self_ty, param_env),
                substs: Substs::new(
                    (obligation.substs.0.iter())
                        .map(|arg| match *arg {
                            GenericArg::Ty(ty) => GenericArg::Ty(self.normalize(ty, param_env)),
                            region @ GenericArg::Region(_) => region,
                        })
                        .collect(),
                ),
            };
            if normalized.self_ty != self_ty {
                return self.select(&normalized, param_env);
            }
        }
        // An opaque type implements what its `impl Trait` names.
        let opaque = self.opaque_env(self_ty);
        if self.param_env_bound(obligation, self_ty, &opaque).is_some() {
            return Ok(ImplSource::Param(u32::MAX));
        }
        let builtin = self.builtin(obligation, self_ty, param_env);
        if let Some(Ok(source)) = builtin {
            return Ok(source);
        }
        match self.impl_candidates(obligation, self_ty, param_env) {
            Ok(source) => Ok(source),
            Err(SelectionError::NotImplemented) => match builtin {
                Some(failed) => failed,
                None => Err(SelectionError::NotImplemented),
            },
            Err(other) => Err(other),
        }
    }

    /// The bounds of `ty` when it is the opaque type of a `-> impl Trait`,
    /// supertraits included.
    pub(crate) fn opaque_env(&self, ty: Ty) -> Vec<TraitRef> {
        let TyKind::Opaque(def, index, substs) = self.tcx().kind(ty) else {
            return Vec::new();
        };
        let mut bounds = self.ctxt.opaque_bounds(def, index, &substs).traits;
        for bound in &mut bounds {
            bound.self_ty = ty;
        }
        crate::check::elaborate(self.ctxt, bounds)
    }

    /// The position in `param_env` of a bound that is exactly this obligation.
    fn param_env_bound(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<u32> {
        // Regions are borrowck's; typeck matches up to them.
        let erased = |ty: Ty| crate::impls::Erase.fold_ty(self.tcx(), self.infcx.resolve(ty));
        let want = erased(self_ty);
        let index = param_env.iter().position(|bound| {
            bound.trait_ == obligation.trait_
                && erased(bound.self_ty) == want
                && bound
                    .substs
                    .tys()
                    .map(erased)
                    .eq(obligation.substs.tys().map(erased))
        })?;
        Some(index as u32)
    }

    /// The rule the language defines for this trait and self type, if any.
    fn builtin(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<Result<ImplSource, SelectionError>> {
        let tcx = self.tcx();
        let name = self.ctxt.lang_name(obligation.trait_).unwrap_or("");
        let kind = tcx.kind(self_ty);
        match name {
            "Sized" => Some(builtin_if(
                !self.is_unsized(self_ty, param_env),
                BuiltinImpl::Sized,
            )),
            // `is_copy` asks its bounds without these sizes.
            "Copy" | "Clone" if self.rust_sizes && matches!(kind, TyKind::Adt(..)) => None,
            "Copy" | "Clone"
                if self.rust_sizes && matches!(kind, TyKind::Tuple(_) | TyKind::Array(..)) =>
            {
                let holds = |ty: Ty| self.holds(obligation.trait_, ty, param_env);
                let all = match kind {
                    TyKind::Array(item, _) => holds(item),
                    _ => self_ty.walk(tcx).all(holds),
                };
                Some(builtin_if(all, BuiltinImpl::Clone))
            }
            "Copy" => Some(builtin_if(
                self.is_copy(self_ty, param_env),
                BuiltinImpl::Copy,
            )),
            // Every built-in `Copy` type is a built-in `Clone` type, and no
            // other type is: an ADT needs an impl either way.
            "Clone" => {
                // A closure is what it captured.
                let captured = match kind {
                    TyKind::Closure(_, substs) if !self.is_copy(self_ty, param_env) => substs.ty(0),
                    _ => None,
                };
                let holds = match captured {
                    Some(env) => self.holds(obligation.trait_, env, param_env),
                    None => self.is_copy(self_ty, param_env),
                };
                Some(builtin_if(holds, BuiltinImpl::Clone))
            }
            "Send" | "Sync" | "Static" => {
                let kind = match name {
                    "Send" => BuiltinImpl::Send,
                    "Sync" => BuiltinImpl::Sync,
                    _ => BuiltinImpl::Static,
                };
                self.auto_trait(obligation.trait_, name, self_ty, param_env)
                    .map(|holds| builtin_if(holds, kind))
            }
            "Fn" | "FnMut" | "FnOnce" => Some(match kind {
                TyKind::Closure(id, _) => {
                    let capture = self.closure_kind(id);
                    let holds = match name {
                        "FnOnce" => true,
                        "FnMut" => matches!(capture, ClosureKind::Fn | ClosureKind::FnMut),
                        _ => capture == ClosureKind::Fn,
                    };
                    if holds {
                        Ok(ImplSource::Closure(id))
                    } else {
                        Err(SelectionError::NotImplemented)
                    }
                }
                // An `unsafe fn` is not `Fn*`; nor is a foreign fn.
                TyKind::FnDef(id, _)
                    if self.ctxt.fn_sig(id).is_some_and(|sig| sig.is_unsafe)
                        || self.ctxt.pkg().def(id).kind == DefKind::ExternFn =>
                {
                    Err(SelectionError::NotImplemented)
                }
                TyKind::FnPtr(..) | TyKind::FnDef(..) => Ok(ImplSource::FnPointer),
                // `&F` is `Fn*` when `F: Fn`, `&mut F` `FnMut`/`FnOnce`
                // when `F: FnMut`, as Rust's blanket impls.
                TyKind::Ref(_, mutability, inner) => {
                    let need = if mutability.is_mut() { "FnMut" } else { "Fn" };
                    let inner_bound = self.ctxt.lang_item(need).map(|trait_| TraitRef {
                        trait_,
                        self_ty: inner,
                        substs: obligation.substs.clone(),
                    });
                    match inner_bound {
                        Some(_) if mutability.is_mut() && name == "Fn" => {
                            Err(SelectionError::NotImplemented)
                        }
                        Some(bound) => self
                            .select(&bound, param_env)
                            .map(|_| ImplSource::FnPointer),
                        None => Err(SelectionError::NotImplemented),
                    }
                }
                // `Box<dyn Fn*>` and `dyn Fn*` implement what the `dyn` does.
                // `Box<F>` has `F`'s impl, as Rust's blanket
                // `impl<F: Fn<A> + ?Sized> Fn<A> for Box<F>`.
                TyKind::Adt(..) | TyKind::Dyn(..) => {
                    let inner = match tcx.kind(self_ty) {
                        TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => substs.ty(0),
                        TyKind::Dyn(..) => Some(self_ty),
                        _ => None,
                    };
                    let Some(inner) = inner else {
                        return Some(Err(SelectionError::NotImplemented));
                    };
                    let capture = self.dyn_fn_bound(inner);
                    if let Some((_, capture)) = capture {
                        let holds = match name {
                            "FnOnce" => true,
                            "FnMut" => matches!(capture, ClosureKind::Fn | ClosureKind::FnMut),
                            _ => capture == ClosureKind::Fn,
                        };
                        return Some(if holds {
                            Ok(ImplSource::FnPointer)
                        } else {
                            Err(SelectionError::NotImplemented)
                        });
                    }
                    // The inner type is not a `dyn Fn*`: ask whether it is
                    // itself callable, as the blanket impl does.
                    let bound = self.ctxt.lang_item(name).map(|trait_| TraitRef {
                        trait_,
                        self_ty: inner,
                        substs: obligation.substs.clone(),
                    });
                    match bound {
                        Some(bound) => self
                            .select(&bound, param_env)
                            .map(|_| ImplSource::FnPointer)
                            .map_err(|_| SelectionError::NotImplemented),
                        None => Err(SelectionError::NotImplemented),
                    }
                }
                _ => Err(SelectionError::NotImplemented),
            }),
            "Drop" => Some(Err(SelectionError::NotImplemented)),
            // `dyn Sub` implements `Sub` and every supertrait of it.
            _ => match kind {
                TyKind::Dyn(bounds, ..) => self.object(obligation, self_ty, bounds, param_env),
                _ => None,
            },
        }
    }

    /// Whether `self_ty`, a `dyn` of `bounds`, implements the trait of `obligation`:
    /// it names it at those arguments, and the types it binds are what the trait and
    /// its supertraits say of them. A body assumes that of any `T: Trait`, and no impl
    /// has been asked: `dyn Table<Key = String>` is a type also where `type Key: Copy`.
    fn object(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        bounds: Vec<TraitRef>,
        param_env: &[TraitRef],
    ) -> Option<Result<ImplSource, SelectionError>> {
        let tcx = self.tcx();
        let bounds = bounds
            .into_iter()
            .map(|bound| TraitRef { self_ty, ..bound });
        let mut named = crate::check::elaborate(self.ctxt, bounds.collect());
        named.retain(|bound| bound.trait_ == obligation.trait_);
        if named.is_empty() {
            return None;
        }
        let known = |ty: Ty| self.normalize(self.infcx.resolve(ty), param_env);
        let at = |bound: &&TraitRef| {
            (bound.substs.tys().zip(obligation.substs.tys()))
                .all(|(have, want)| self.may_be(known(have), known(want)))
        };
        let Some(own) = named.iter().find(at) else {
            return Some(Err(SelectionError::NotImplemented));
        };
        let pkg = self.ctxt.pkg();
        let mut wanted = Vec::new();
        let mut bound_to = Vec::new();
        for bound in crate::check::elaborate(self.ctxt, vec![own.clone()]) {
            let substs = crate::check::trait_substs(self.ctxt, &bound);
            let mut read = |item: DefId, needed: bool| {
                let predicates = self.ctxt.predicates_of(item);
                if needed {
                    wanted.extend(predicates.iter().map(|want| self.substitute(want, &substs)));
                }
                for binding in self.ctxt.own_bindings(item) {
                    if let Some(want) = binding.reference(self.ctxt) {
                        let want = self.substitute(&want, &substs);
                        let value = substs.subst(tcx, binding.value);
                        bound_to.push((want, pkg.def(binding.assoc).name, value));
                    }
                }
            };
            // Its supertraits are in this list too.
            read(bound.trait_, false);
            for &child in pkg.children(bound.trait_) {
                if pkg.def(child).kind == DefKind::AssocType {
                    read(child, true);
                }
            }
        }
        for want in wanted {
            let want = TraitRef {
                self_ty: known(want.self_ty),
                ..want
            };
            // A type that the `dyn` does not bind is not known to anybody.
            if matches!(tcx.kind(want.self_ty), TyKind::Projection { substs, .. }
                if substs.ty(0) == Some(self_ty))
            {
                continue;
            }
            // The region check asks with its lifetimes erased, and proves each of them
            // itself. Only what a type parameter may hold is decided here.
            let want = if self.ctxt.is_lang(want.trait_, "Static") {
                TraitRef {
                    self_ty: Lasting.fold_ty(tcx, want.self_ty),
                    ..want
                }
            } else {
                want
            };
            match self.select(&self.known_args(&want, param_env), param_env) {
                Ok(_) => {}
                Err(SelectionError::Overflow) => return Some(Err(SelectionError::Overflow)),
                Err(SelectionError::Ambiguous) if self.holds_at_default(&want, param_env) => {}
                Err(_) => return Some(Err(SelectionError::NotImplemented)),
            }
        }
        for (want, name, value) in bound_to {
            let want = self.known_args(&want, param_env);
            let found = self.assoc_type_of(&want, name.as_str(), param_env);
            if found.is_some_and(|found| !self.may_be(known(found), known(value))) {
                return Some(Err(SelectionError::NotImplemented));
            }
        }
        Some(Ok(ImplSource::Object(obligation.trait_)))
    }

    /// The associated type `name` of a `dyn` that has the trait of `reference`, `None`
    /// inside if nothing says it: what the `dyn` binds, as in `dyn Iterator<Item = u32>`,
    /// or one of its traits. An impl says it for the trait at other arguments.
    pub fn object_item(
        &self,
        reference: &TraitRef,
        name: &str,
        param_env: &[TraitRef],
    ) -> Option<Option<Ty>> {
        let self_ty = self.infcx.resolve(reference.self_ty);
        let TyKind::Dyn(bounds, ..) = self.tcx().kind(self_ty) else {
            return None;
        };
        let binding = dyn_binding(self.ctxt, self_ty, reference.trait_, name);
        if binding.is_some() && reference.substs.tys().next().is_none() {
            return Some(binding);
        }
        let bounds = bounds
            .into_iter()
            .map(|bound| TraitRef { self_ty, ..bound });
        let env = crate::check::elaborate(self.ctxt, bounds.collect());
        let known = |ty: Ty| self.normalize(self.infcx.resolve(ty), param_env);
        let mut maybe = false;
        for bound in env.iter().filter(|b| b.trait_ == reference.trait_) {
            let pairs = || {
                (bound.substs.tys().zip(reference.substs.tys()))
                    .map(|(have, want)| (known(have), known(want)))
            };
            if pairs().all(|(have, want)| self.may_be(have, want)) {
                return Some(binding.or_else(|| self.supertrait_binding(&env, reference, name)));
            }
            maybe |= pairs().all(|(have, want)| may_equal(self.tcx(), have, want));
        }
        // At a parameter it depends on the caller: the `dyn` may say it, or an impl.
        maybe.then_some(None)
    }

    /// What one of the traits `env` of a `dyn` binds the associated type `name` of its
    /// supertrait `reference` to: `trait Sub: Table<Key = i32>` says it of `dyn Sub`.
    fn supertrait_binding(&self, env: &[TraitRef], reference: &TraitRef, name: &str) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        for bound in env {
            for binding in self.ctxt.own_bindings(bound.trait_) {
                let data = pkg.def(binding.assoc);
                if data.name.as_str() != name || data.parent != Some(reference.trait_) {
                    continue;
                }
                let Some(have) = binding.reference(self.ctxt) else {
                    continue;
                };
                let substs = crate::check::bound_substs(self.ctxt, bound);
                let have = self.substitute(&have, &substs);
                let pairs = std::iter::once((have.self_ty, reference.self_ty))
                    .chain(have.substs.tys().zip(reference.substs.tys()));
                if (pairs.into_iter())
                    .all(|(have, want)| self.may_be(have, self.infcx.resolve(want)))
                {
                    return Some(substs.subst(self.tcx(), binding.value));
                }
            }
        }
        None
    }

    /// `reference` with its associated types replaced by what they are.
    fn known_args(&self, reference: &TraitRef, param_env: &[TraitRef]) -> TraitRef {
        let known = |ty: Ty| self.normalize(self.infcx.resolve(ty), param_env);
        TraitRef {
            trait_: reference.trait_,
            self_ty: known(reference.self_ty),
            substs: Substs::new(
                (reference.substs.0.iter())
                    .map(|arg| match *arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(known(ty)),
                        region @ GenericArg::Region(_) => region,
                    })
                    .collect(),
            ),
        }
    }

    /// Whether `found` is `value` up to lifetimes, or may turn out to be.
    fn may_be(&self, found: Ty, value: Ty) -> bool {
        let tcx = self.tcx();
        if found.has_error(tcx) || value.has_error(tcx) {
            return true;
        }
        if found.has_infer(tcx) || value.has_infer(tcx) {
            return found.has_params(tcx)
                || value.has_params(tcx)
                || probe::match_ty(self.ctxt, found, value, &mut []);
        }
        let erased = |ty: Ty| crate::impls::Erase.fold_ty(tcx, ty);
        erased(found) == erased(value)
    }

    /// Whether a value of `ty` may be copied bit for bit.
    fn is_copy(&self, ty: Ty, param_env: &[TraitRef]) -> bool {
        is_copy_in(self.ctxt, ty, &copy_env_tys(self.ctxt, param_env))
    }

    /// Whether the auto trait `name` holds for `ty` by its structure, or
    /// `None` when an impl of it for `ty`'s ADT decides instead.
    fn auto_trait(
        &self,
        trait_: DefId,
        name: &str,
        ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<bool> {
        let tcx = self.tcx();
        if let TyKind::Adt(id, _) = tcx.kind(ty) {
            if !self.ctxt.impls_of_trait_for(trait_, id).is_empty() {
                return None;
            }
        }
        let pair = (trait_, ty);
        // What a body says of a type without parameters is only true there, and what is
        // found with other sizes only here.
        let shared = !self.rust_sizes
            && matches!(tcx.kind_ref(ty), TyKind::Adt(..))
            && param_env.iter().all(|bound| bound.self_ty.has_params(tcx))
            && is_settled(tcx, ty);
        if shared && self.ctxt.auto_holds(pair) {
            return Some(true);
        }
        if self.auto_stack.borrow().is_empty() {
            self.auto_held.borrow_mut().clear();
            self.auto_known.borrow_mut().clear();
        }
        if self.auto_stack.borrow().contains(&pair) {
            return Some(true);
        }
        if self.auto_known.borrow().contains(&pair) {
            self.ctxt.replay("an auto trait", (pair, self.rust_sizes));
            return Some(true);
        }
        let before = self.auto_held.borrow().len();
        self.auto_stack.borrow_mut().push(pair);
        let keeping = self.ctxt.keep("an auto trait", (pair, self.rust_sizes));
        let holds = self.auto_structural(trait_, name, ty, param_env);
        drop(keeping);
        self.auto_stack.borrow_mut().pop();
        // Below the top it may rest on a type that is not decided yet.
        if holds && shared && self.auto_stack.borrow().is_empty() {
            self.ctxt.auto_held(pair);
        }
        let mut held = self.auto_held.borrow_mut();
        let mut known = self.auto_known.borrow_mut();
        if holds {
            held.push(pair);
            known.insert(pair);
        } else {
            // What held under it may rest on it.
            for pair in held.drain(before..) {
                known.remove(&pair);
            }
        }
        Some(holds)
    }

    /// Whether `ty` meets the auto trait `name` because its parts do.
    fn auto_structural(&self, trait_: DefId, name: &str, ty: Ty, param_env: &[TraitRef]) -> bool {
        let tcx = self.tcx();
        // Parts normalized: `<S as Tr>::Item` is what S's impl says.
        let holds = |part: Ty| self.holds(trait_, self.normalize(part, param_env), param_env);
        let static_ = name == "Static";
        match tcx.kind(ty) {
            // A raw pointer is neither `Send` nor `Sync`; it outlives what its
            // target does.
            TyKind::Ptr(_, inner) => static_ && holds(inner),
            TyKind::Ref(region, mutability, inner) => {
                if static_ {
                    return region == Region::Static && holds(inner);
                }
                // `&T` is `Send` and `Sync` exactly when `T` is `Sync`.
                if mutability == Mutability::Not {
                    return probe::named(self.ctxt, "Sync", DefKind::Trait)
                        .is_some_and(|sync| self.holds(sync, inner, param_env));
                }
                holds(inner)
            }
            TyKind::Tuple(items) => items.iter().all(|&item| holds(item)),
            TyKind::Array(item, _) | TyKind::Slice(item) => holds(item),
            TyKind::Dyn(refs, _, region) => {
                let bounds = crate::check::elaborate(self.ctxt, refs);
                if static_ {
                    // A `'static` `dyn` is `Static` whatever it holds, and an
                    // inferred one may be (borrowck decides); otherwise an
                    // owned `dyn Trait` is `'static` (E0810), except a
                    // closure's that names a lifetime, whose borrows are
                    // tracked instead.
                    return matches!(region, Region::Static | Region::Erased)
                        || bounds.iter().any(|bound| bound.trait_ == trait_)
                        || !bounds.iter().any(|bound| {
                            matches!(
                                self.ctxt.lang_name(bound.trait_),
                                Some("Fn" | "FnMut" | "FnOnce")
                            )
                        });
                }
                bounds.iter().any(|bound| bound.trait_ == trait_)
            }
            TyKind::Adt(id, substs) => {
                let opted_out = match name {
                    "Send" => NOT_SEND.as_slice(),
                    "Sync" => NOT_SYNC.as_slice(),
                    _ => &[],
                };
                if self
                    .ctxt
                    .lang_name(id)
                    .is_some_and(|lang| opted_out.contains(&lang))
                    && self.ctxt.is_lang(id, tcx.def_name(id).as_str())
                {
                    return false;
                }
                // `PhantomData<T>` is `Send`/`Sync` exactly when `T`
                // is (rustc's `marker.rs`); its being fieldless made it
                // vacuously both. `Static` already takes its argument above.
                if self.ctxt.is_lang(id, "PhantomData") {
                    return substs.ty(0).is_none_or(holds);
                }
                if static_ {
                    // A type outlives what its arguments do: a struct with no
                    // parameter cannot hold a shorter borrow (E0810).
                    // A const argument is a value.
                    let params = &self.ctxt.generics_of(id).params;
                    let is_const = |at: usize| params.get(at).is_some_and(|param| param.is_const);
                    let mut at = 0..;
                    return substs.0.iter().all(|arg| match *arg {
                        GenericArg::Ty(ty) => at.next().is_some_and(is_const) || holds(ty),
                        GenericArg::Region(region) => region == Region::Static,
                    });
                }
                let Some(adt) = self.ctxt.adt_def(id) else {
                    return true;
                };
                adt.variants
                    .iter()
                    .flat_map(|variant| &variant.fields)
                    .all(|field| holds(self.ctxt.field_ty(field, &substs)))
            }
            // A closure is what its captured environment is.
            TyKind::Closure(_, substs) => substs.ty(0).is_none_or(holds),
            TyKind::FnDef(_, substs) => !static_ || substs.tys().all(holds),
            // `Send`/`Sync` leak through a fn's `-> impl Trait`, as in
            // Rust; unknown (a cycle) is not `Send`. So does `Static`;
            // a trait method's has no one hidden type, so only what it names.
            // A trait's default body is one, at a concrete `Self`
            // whose impl does not override it.
            TyKind::Opaque(def, index, substs) => {
                (!self.is_trait_method(def) || self.default_body_used(def, &substs, param_env))
                    && self
                        .ctxt
                        .hidden_ty(def, index)
                        .is_some_and(|hidden| holds(substs.subst(tcx, hidden)))
            }
            // A trait method's `-> impl Trait` at an unknown `Self`
            // (`<T as Mk>::mk::{impl}`): only what it names, which `select`
            // has already looked for.
            // Any projection left undecided fails closed too, but it outlives what its
            // arguments do.
            TyKind::Projection { substs, .. } => {
                static_
                    && substs.0.iter().all(|arg| match *arg {
                        GenericArg::Ty(ty) => holds(ty),
                        GenericArg::Region(region) => region == Region::Static,
                    })
            }
            // A parameter meets it only through a where-clause, which
            // `select` has already looked for.
            TyKind::Param(..) => false,
            // A result's borrow is held; a parameter's is
            // contravariant, so only the result decides.
            TyKind::FnPtr(inputs, output) if static_ => {
                let own = regions_of(self.ctxt, inputs, Pos::Inv);
                regions_of(self.ctxt, vec![output], Pos::Co)
                    .into_iter()
                    .all(|region| match region {
                        Region::Static | Region::Erased => true,
                        // A type has no binder: `fn(&'a str) -> &'a str` with the
                        // enclosing fn's `'a` looks the same as a bound one.
                        Region::Param(_) => own.contains(&region),
                        // Borrowck asks it of the lifetime that this stands for.
                        Region::OPEN => true,
                        region if region.is_unknown() => true,
                        Region::Infer(_) => false,
                    })
            }
            _ => true,
        }
    }

    /// Whether `def` is a trait's method (its opaque has no single body).
    fn is_trait_method(&self, def: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        pkg.def(def)
            .parent
            .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait)
    }

    /// Whether the trait method `def` at `substs` runs its default
    /// body: `Self` is concrete and its impl leaves the method out.
    fn default_body_used(&self, def: DefId, substs: &Substs, param_env: &[TraitRef]) -> bool {
        let pkg = self.ctxt.pkg();
        let Some(trait_) = pkg.def(def).parent else {
            return false;
        };
        let tys: Vec<Ty> = substs.tys().collect();
        let own = self.ctxt.generics_of(trait_).params.len();
        let Some(&self_ty) = tys.get(own) else {
            return false;
        };
        let open = TyFlags::INFER | TyFlags::PARAM | TyFlags::PROJECTION | TyFlags::ERROR;
        if self.tcx().flags(self_ty).intersects(open) {
            return false;
        }
        let obligation = TraitRef {
            trait_,
            self_ty,
            substs: Substs::new(tys[..own].iter().map(|&ty| GenericArg::Ty(ty)).collect()),
        };
        matches!(self.select(&obligation, param_env), Ok(ImplSource::Impl(id, _))
            if self.impl_method(id, pkg.def(def).name).is_none())
    }

    /// Whether `ty` meets the trait `trait_`, which takes no arguments.
    fn holds(&self, trait_: DefId, ty: Ty, param_env: &[TraitRef]) -> bool {
        let obligation = TraitRef {
            trait_,
            self_ty: ty,
            substs: Substs::empty(),
        };
        self.select(&obligation, param_env).is_ok()
    }

    /// Note that the impls of `trait_` decide for `self_ty`, if that is not known: no name in the
    /// body says which types have one.
    fn searches(&self, trait_: DefId, self_ty: Ty) {
        let mut ty = self.infcx.shallow(self_ty);
        while let TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) = *self.tcx().kind_ref(ty) {
            ty = self.infcx.shallow(inner);
        }
        let open = match self.tcx().kind_ref(ty) {
            TyKind::Error => true,
            TyKind::Infer(_) => self.infcx.var_kind_of(ty) == Some(VarKind::General),
            TyKind::Projection { .. } => ty.has_infer(self.tcx()) || ty.has_error(self.tcx()),
            _ => false,
        };
        if open {
            self.infcx.searched.borrow_mut().insert(trait_);
        }
    }

    /// Try every impl of the obligation's trait.
    fn impl_candidates(
        &self,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Result<ImplSource, SelectionError> {
        self.searches(obligation.trait_, self_ty);
        let mut found: Option<ImplSource> = None;
        for &id in self.ctxt.impls_of_trait(obligation.trait_) {
            let Some(reference) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            let Some(substs) = self.match_impl(id, reference, obligation, self_ty, param_env)
            else {
                continue;
            };
            let mut satisfied = true;
            for predicate in self.ctxt.predicates_of(id) {
                let predicate = self.substitute(predicate, &substs);
                if self.call_differs(&predicate, param_env) {
                    satisfied = false;
                    break;
                }
                match self.select(&predicate, param_env) {
                    Ok(_) => {}
                    Err(SelectionError::Overflow) => return Err(SelectionError::Overflow),
                    // `&{integer}: PartialOrd` is ambiguous until the literal
                    // defaults; it holds if it does at the default.
                    Err(SelectionError::Ambiguous)
                        if self.holds_at_default(&predicate, param_env) => {}
                    Err(_) => {
                        satisfied = false;
                        break;
                    }
                }
            }
            if !satisfied {
                continue;
            }
            if !self.bindings_hold(id, &substs, param_env) {
                continue;
            }
            // The impl's own parameters are implicitly `Sized`, so
            // `impl<T: Speak> Speak for W<T>` is no impl for `W<dyn Both>`.
            if !self.implicit_sized(id, &substs, param_env) {
                continue;
            }
            // Nor is one whose trait arguments are unsized without
            // the trait's `?Sized`: `Dog: Conv<str>` has no impl.
            if !self.trait_args_are_sized(obligation, param_env) {
                continue;
            }
            if found.is_some() {
                return Err(SelectionError::Ambiguous);
            }
            found = Some(ImplSource::Impl(id, substs));
        }
        found.ok_or(SelectionError::NotImplemented)
    }

    /// Whether `bound` is an `Fn`-family one whose callable takes or gives something else.
    /// Selection itself only asks whether the type can be called, so without this
    /// `impl<F: Fn(u64)> Tr for F` would be one for `fn(String)`. What is not known yet passes.
    pub(crate) fn call_differs(&self, bound: &TraitRef, param_env: &[TraitRef]) -> bool {
        let is_fn = |trait_| {
            let name = self.ctxt.lang_name(trait_);
            matches!(name, Some("Fn" | "FnMut" | "FnOnce"))
        };
        if !is_fn(bound.trait_) {
            return false;
        }
        let tcx = self.tcx();
        let known = |ty: Ty| self.normalize(self.infcx.resolve(ty), param_env);
        let inputs = |args: Option<&Ty>| {
            args.and_then(|&args| match tcx.kind(self.infcx.resolve(args)) {
                TyKind::Tuple(items) => Some(items),
                TyKind::Unit => Some(Vec::new()),
                _ => None,
            })
        };
        let fits = |have: Ty, want: Ty| {
            let (have, want) = (known(have), known(want));
            !self.heads_differ(want, have) && self.may_be(have, want)
        };
        let wanted: Vec<Ty> = bound.substs.tys().collect();
        let differs = |have: &[Ty]| {
            let is_other = match (inputs(wanted.first()), inputs(have.first())) {
                (Some(wanted), Some(taken)) => {
                    wanted.len() != taken.len()
                        || (taken.iter().zip(&wanted)).any(|(&have, &want)| !fits(have, want))
                }
                _ => false,
            };
            is_other
                || matches!((have.get(1), wanted.get(1)), (Some(&have), Some(&want))
                    if !fits(have, want))
        };
        let mut callable = self.infcx.resolve(bound.self_ty);
        if let Some(sig) = self.callable_sig(callable) {
            return differs(&sig);
        }
        // `&F` and `Box<F>` are called as `F` is.
        loop {
            callable = match tcx.kind(callable) {
                TyKind::Ref(_, _, inner) => self.infcx.resolve(inner),
                TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => match substs.ty(0) {
                    Some(inner) => self.infcx.resolve(inner),
                    None => break,
                },
                _ => break,
            };
        }
        // A parameter or an `impl Fn(..)` has bounds instead, of which one is enough.
        let opaque = self.opaque_env(callable);
        let mut haves = (opaque.iter())
            .chain(
                (param_env.iter())
                    .filter(|have| alike(tcx, self.infcx.resolve(have.self_ty), callable)),
            )
            .filter(|have| is_fn(have.trait_))
            .peekable();
        haves.peek().is_some() && haves.all(|have| differs(&have.substs.tys().collect::<Vec<_>>()))
    }

    /// Whether the associated types that impl `id`'s where-clauses bind are
    /// what they say at `substs`: `impl<T: Add<Output = T>>` is no impl for a
    /// `T` whose sum is a `String`. A type not known yet passes.
    fn bindings_hold(&self, id: DefId, substs: &Substs, param_env: &[TraitRef]) -> bool {
        let tcx = self.tcx();
        self.ctxt.bindings_of(id).into_iter().all(|binding| {
            let value = self.infcx.resolve(substs.subst(tcx, binding.value));
            let value = self.normalize(value, param_env);
            let Some(bound) = binding.reference(self.ctxt) else {
                return true;
            };
            let reference = self.substitute(&bound, substs);
            let name = self.ctxt.pkg().def(binding.assoc).name;
            let found = self
                .assoc_type_of(&reference, name.as_str(), param_env)
                // Only a body's solver knows what its bounds bind.
                .or_else(|| {
                    self.owner?;
                    self.param_projection(&reference, name, param_env)
                });
            let Some(found) = found else {
                return true;
            };
            let found = self.normalize(self.infcx.resolve(found), param_env);
            self.may_be(found, value)
        })
    }

    /// Whether `a` and `b`, not known in full, are of two kinds or two named types whatever
    /// the rest is: an `i32` or a closure is no `Result<_, _>`.
    fn heads_differ(&self, a: Ty, b: Ty) -> bool {
        let known = |kind: &TyKind| {
            matches!(
                kind,
                TyKind::Adt(..)
                    | TyKind::Closure(..)
                    | TyKind::Int(_)
                    | TyKind::Uint(_)
                    | TyKind::Float(_)
                    | TyKind::Bool
                    | TyKind::Char
                    | TyKind::Str
                    | TyKind::Unit
                    | TyKind::Tuple(_)
                    | TyKind::Ref(..)
                    | TyKind::Slice(_)
                    | TyKind::Array(..)
            )
        };
        match (self.tcx().kind(a), self.tcx().kind(b)) {
            (TyKind::Adt(a, _), TyKind::Adt(b, _)) => a != b,
            (a, b) => {
                known(&a) && known(&b) && std::mem::discriminant(&a) != std::mem::discriminant(&b)
            }
        }
    }

    /// Whether `predicate` holds with its unbound literal variables at their
    /// defaults (`i64`, `f64`); `false` when it has none.
    fn holds_at_default(&self, predicate: &TraitRef, param_env: &[TraitRef]) -> bool {
        self.at_default(predicate)
            .is_some_and(|predicate| self.select(&predicate, param_env).is_ok())
    }

    /// What the parameters of the impl `id` with this `head` are if `obligation`, with what is
    /// open in it, can be of that impl.
    pub(crate) fn header_fits(
        &self,
        id: DefId,
        head: &TraitRef,
        obligation: &TraitRef,
    ) -> Option<Vec<Option<Ty>>> {
        let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
        let have = std::iter::once(head.self_ty).chain(head.substs.tys());
        let want = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
        let tcx = self.tcx();
        let fits = have.zip(want).all(|(have, want)| {
            // What `X::Item` is depends on the impl's bounds, so it may be anything; so may
            // `<{integer} as Tr>::Out` be.
            let open = |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Projection { .. });
            let part = tcx.flags(have)
                | if want.has_infer(tcx) {
                    tcx.flags(want)
                } else {
                    TyFlags::EMPTY
                };
            let fits = if part.intersects(TyFlags::PROJECTION) {
                open(have) || open(want) || !probe::heads_differ(tcx, have, want)
            } else {
                probe::match_ty(self.ctxt, have, want, &mut bindings)
            };
            fits && !self.literal_clash(have, want)
        });
        fits.then_some(bindings)
    }

    /// `predicate` with its unbound literal variables at their defaults
    /// (`i64`, `f64`); `None` when it has none.
    pub(crate) fn at_default(&self, predicate: &TraitRef) -> Option<TraitRef> {
        self.with_ints(predicate, IntTy::I64)
    }

    /// [`Self::at_default`] with integers as `int`.
    pub(crate) fn with_ints(&self, predicate: &TraitRef, int: IntTy) -> Option<TraitRef> {
        struct Default<'s, 'a, 'pkg>(&'s InferCtxt<'a, 'pkg>, IntTy, bool);
        impl Folder for Default<'_, '_, '_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                match self.0.var_kind_of(ty) {
                    Some(VarKind::Int) => {
                        self.2 = true;
                        tcx.int(self.1)
                    }
                    Some(VarKind::Float) => {
                        self.2 = true;
                        tcx.float(FloatTy::F64)
                    }
                    _ => shiba_types::fold_ty(self, tcx, self.0.resolve(ty)),
                }
            }
        }
        let mut folder = Default(self.infcx, int, false);
        let defaulted = folder.fold_trait_ref(self.tcx(), predicate.clone());
        folder.2.then_some(defaulted)
    }

    /// Whether an integer or float literal variable in `actual` sits where `pattern` has a type
    /// that it cannot be: `&T`, `()`, or a number of the other kind.
    fn literal_clash(&self, pattern: Ty, actual: Ty) -> bool {
        let tcx = self.tcx();
        let actual = self.infcx.shallow(actual);
        let clash = |x: Ty, y: Ty| self.literal_clash(x, y);
        match (tcx.kind_ref(pattern), tcx.kind_ref(actual)) {
            (TyKind::Projection { .. }, _) if actual.has_infer(tcx) && !pattern.has_params(tcx) => {
                let known = self.normalize(pattern, &[]);
                known != pattern && clash(known, actual)
            }
            // What these are is not known yet.
            (
                TyKind::Param(..) | TyKind::Infer(_) | TyKind::Projection { .. } | TyKind::Error,
                _,
            ) => false,
            (pattern, TyKind::Infer(_)) => match self.infcx.var_kind_of(actual) {
                Some(VarKind::Int) => !matches!(pattern, TyKind::Int(_) | TyKind::Uint(_)),
                Some(VarKind::Float) => !matches!(pattern, TyKind::Float(_)),
                _ => false,
            },
            (TyKind::Ref(_, _, x), TyKind::Ref(_, _, y))
            | (TyKind::Ptr(_, x), TyKind::Ptr(_, y))
            | (TyKind::Slice(x), TyKind::Slice(y))
            | (TyKind::Array(x, _), TyKind::Array(y, _)) => clash(*x, *y),
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
                xs.tys().zip(ys.tys()).any(|(x, y)| clash(x, y))
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).any(|(&x, &y)| clash(x, y))
            }
            (TyKind::FnPtr(xs, x), TyKind::FnPtr(ys, y)) => {
                xs.len() == ys.len()
                    && (xs.iter().zip(ys).any(|(&x, &y)| clash(x, y)) || clash(*x, *y))
            }
            _ => false,
        }
    }

    /// [`Self::literal_clash`] with an impl's parameters known, for the associated types of
    /// them in its header: `impl<T: H> M for W<T, <T as H>::O>`. One that is still not known,
    /// `<{integer} as H>::O`, is no literal's type.
    fn literal_clash_at(&self, pattern: Ty, substs: &Substs, actual: Ty, env: &[TraitRef]) -> bool {
        // A literal is no `()`.
        struct Unknown;
        impl Folder for Unknown {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                match tcx.kind(ty) {
                    TyKind::Projection { .. } => tcx.unit(),
                    _ => shiba_types::fold_ty(self, tcx, ty),
                }
            }
        }
        let tcx = self.tcx();
        tcx.flags(pattern).intersects(TyFlags::PROJECTION) && {
            let known = self.normalize(substs.subst(tcx, pattern), env);
            self.literal_clash(Unknown.fold_ty(tcx, known), actual)
        }
    }

    /// rustc's implicit `T: Sized` on every type parameter, checked
    /// against the types `def` was instantiated at. A `?Sized` parameter has
    /// no bound and a const parameter has no type.
    ///
    /// It is not in `predicates_of` because a `Sized` bound there would be
    /// read as a where-clause by coherence's overlap rules; the probe asks
    /// here instead, so a candidate that would erase an unsized type is
    /// dropped and the next deref step is tried, as rustc's does.
    ///
    /// The test is the builtin rule itself — `str`, `[T]` and `dyn` are the
    /// only unsized types — so it never recurses into selection: a parameter
    /// the caller left relaxed is reported where it is passed, not here.
    fn implicit_sized(&self, def: DefId, substs: &Substs, param_env: &[TraitRef]) -> bool {
        self.params_are_sized(def, substs, param_env)
    }

    /// The same test for a caller outside the solver. A coercion
    /// to a `dyn` selects an impl (`impl<T> Speak for W<T>`) and must reject it
    /// when the impl's own parameter would be an unsized type — rustc's E0277
    /// on `W<dyn Both>`, whose `T` is implicitly `Sized`.
    ///
    /// `true` when every parameter `def` does not declare `?Sized` was
    /// instantiated at a sized type.
    pub fn params_are_sized(&self, def: DefId, substs: &Substs, param_env: &[TraitRef]) -> bool {
        let generics = self.ctxt.generics_of(def);
        for (at, param) in generics.params.iter().enumerate() {
            if param.is_const || self.ctxt.relaxes_sized(param.def_id) {
                continue;
            }
            let Some(ty) = substs.ty(at) else { continue };
            if self.is_unsized(ty, param_env) {
                return false;
            }
        }
        true
    }

    /// [`Self::params_are_sized`], looking for the unsized type inside structs and tuples
    /// too. Not for selection: impls of std leave out `?Sized` where rustc's have it.
    pub fn params_end_sized(&self, def: DefId, substs: &Substs, param_env: &[TraitRef]) -> bool {
        let ends = substs.0.iter().map(|arg| match arg {
            GenericArg::Ty(ty) => GenericArg::Ty(self.tail(*ty)),
            region @ GenericArg::Region(_) => *region,
        });
        self.params_are_sized(def, &Substs::new(ends.collect::<Vec<_>>()), param_env)
    }

    /// Whether every type argument of `reference` meets the trait's
    /// own implicit `Sized` bounds: `Dog: Conv<str>` holds only when `Conv`
    /// declares `T: ?Sized`, as rustc requires.
    pub fn trait_args_are_sized(&self, reference: &TraitRef, param_env: &[TraitRef]) -> bool {
        let generics = self.ctxt.generics_of(reference.trait_);
        for (at, param) in generics.params.iter().enumerate() {
            if param.is_const || self.ctxt.relaxes_sized(param.def_id) {
                continue;
            }
            let Some(ty) = reference.substs.ty(at) else {
                continue;
            };
            if self.is_unsized(ty, param_env) {
                return false;
            }
        }
        true
    }

    /// The arguments that make `reference` equal this obligation, if they can.
    fn match_impl(
        &self,
        id: DefId,
        reference: &TraitRef,
        obligation: &TraitRef,
        self_ty: Ty,
        param_env: &[TraitRef],
    ) -> Option<Substs> {
        // Most impls differ here already.
        if probe::heads_differ(self.tcx(), reference.self_ty, self_ty)
            || (reference.substs.tys().zip(obligation.substs.tys())).any(|(pattern, actual)| {
                probe::heads_differ(self.tcx(), pattern, self.infcx.shallow(actual))
            })
        {
            return None;
        }
        let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
        if !probe::match_ty(self.ctxt, reference.self_ty, self_ty, &mut bindings)
            || self.literal_clash(reference.self_ty, self_ty)
        {
            return None;
        }
        self.infer_from_predicates(id, &mut bindings, param_env);
        let declared: Vec<Ty> = reference.substs.tys().collect();
        let wanted: Vec<Ty> = obligation
            .substs
            .tys()
            .map(|ty| self.infcx.resolve(ty))
            .collect();
        if declared.len() != wanted.len() {
            return None;
        }
        for (pattern, actual) in declared.into_iter().zip(wanted) {
            if self.literal_clash(pattern, actual) {
                return None;
            }
            if !probe::match_ty(self.ctxt, pattern, actual, &mut bindings) {
                return None;
            }
        }
        self.infer_from_predicates(id, &mut bindings, param_env);
        Some(self.substs_of(id, &bindings))
    }

    /// The arguments of `def`, with an unconstrained parameter as `Error`.
    pub(crate) fn substs_of(&self, def: DefId, bindings: &[Option<Ty>]) -> Substs {
        self.substs_with(def, bindings, &[])
    }

    /// The arguments of `def`, its own lifetimes taken from `regions` where
    /// the match decided them and `OPEN` otherwise: an erased one in a `fn` type is
    /// that type's own.
    fn substs_with(
        &self,
        def: DefId,
        bindings: &[Option<Ty>],
        regions: &[Option<Region>],
    ) -> Substs {
        let tcx = self.tcx();
        let generics = self.ctxt.generics_of(def);
        let mut args = Vec::with_capacity(generics.lifetimes.len() + generics.params.len());
        for index in 0..generics.lifetimes.len() {
            let known = regions.get(index).copied().flatten();
            args.push(GenericArg::Region(known.unwrap_or(Region::OPEN)));
        }
        for index in 0..generics.params.len() {
            let ty = bindings
                .get(index)
                .copied()
                .flatten()
                .unwrap_or_else(|| tcx.error());
            args.push(GenericArg::Ty(ty));
        }
        Substs::new(args)
    }

    /// `predicate` with the impl's arguments put in place of its parameters.
    pub(crate) fn substitute(&self, predicate: &TraitRef, substs: &Substs) -> TraitRef {
        let tcx = self.tcx();
        let args = predicate
            .substs
            .0
            .iter()
            .map(|arg| match *arg {
                GenericArg::Ty(ty) => GenericArg::Ty(placed(self.ctxt, substs.subst(tcx, ty))),
                GenericArg::Region(Region::Param(index)) => {
                    let region = substs.region(index as usize);
                    GenericArg::Region(
                        region
                            .filter(|&r| r != Region::OPEN)
                            .unwrap_or(Region::Erased),
                    )
                }
                GenericArg::Region(region) => GenericArg::Region(region),
            })
            .collect();
        TraitRef {
            trait_: predicate.trait_,
            self_ty: placed(self.ctxt, substs.subst(tcx, predicate.self_ty)),
            substs: Substs::new(args),
        }
    }

    /// The type an associated type is bound to, once the obligation is satisfied.
    pub fn assoc_type_of(
        &self,
        reference: &TraitRef,
        name: &str,
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        let found = self.assoc_type_at(reference, name, &[], param_env)?;
        Some(placed(self.ctxt, found))
    }

    /// [`Self::assoc_type_of`] with the lifetimes `own` for those that
    /// `type name<'x>` declares.
    fn assoc_type_at(
        &self,
        reference: &TraitRef,
        name: &str,
        own: &[GenericArg],
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        // Its own proof asks for it.
        if let Some(found) = self.object_item(reference, name, param_env) {
            return found;
        }
        match self.select(reference, param_env).ok()? {
            ImplSource::Impl(id, substs) => {
                let substs = self.with_lifetimes(id, substs, reference);
                self.impl_value(id, Symbol::intern(name), substs, own)
            }
            // A bound parameter's associated type is what its where-clause
            // binds it to: `D: Deref<Target = String>` gives `String`.
            ImplSource::Param(_) => {
                let self_ty = self.infcx.resolve(reference.self_ty);
                // `<I as IntoIterator>::Item` is `T` under `Item = T`.
                let reference = TraitRef {
                    self_ty,
                    ..reference.clone()
                };
                self.binding(&reference, name, param_env)
                    .map(|ty| self.normalize(ty, param_env))
            }
            ImplSource::Deferred if name == "Output" => self.literal_output(reference),
            _ => None,
        }
    }

    /// [`Self::assoc_type_of`] with the regions the impl's header fixes, which
    /// selection erases.
    pub(crate) fn assoc_type_in(
        &self,
        reference: &TraitRef,
        name: Symbol,
        own: &[GenericArg],
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        let ImplSource::Impl(id, _) = self.select(reference, param_env).ok()? else {
            let found = self.assoc_type_at(reference, name.as_str(), own, param_env)?;
            return Some(placed(self.ctxt, found));
        };
        self.impl_type_at(id, reference, name, own, param_env)
    }

    /// [`Self::assoc_type_in`] when an impl has it.
    pub fn impl_type(
        &self,
        reference: &TraitRef,
        name: Symbol,
        own: &[GenericArg],
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        match self.select(reference, param_env).ok()? {
            ImplSource::Impl(id, _) => self.impl_type_at(id, reference, name, own, param_env),
            _ => None,
        }
    }

    fn impl_type_at(
        &self,
        id: DefId,
        reference: &TraitRef,
        name: Symbol,
        own: &[GenericArg],
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        let (mut types, regions) = self.header_match(id, reference)?;
        self.infer_from_predicates(id, &mut types, param_env);
        let substs = self.substs_with(id, &types, &regions);
        let found = self.impl_value(id, name, substs, own)?;
        Some(placed(self.ctxt, found))
    }

    /// What the impl `id` has for `name` at `substs`, and at `own` for the lifetimes that the
    /// associated type declares. An elided one of them is of where the associated type stands,
    /// so in a `fn` type of the impl's it is an outside one, of which no more is known:
    /// `<S<'_> as Tp>::Y` is no `for<'x> fn(&'x str)` where `Y` is `fn(&'s str)`.
    fn impl_value(
        &self,
        id: DefId,
        name: Symbol,
        substs: Substs,
        own: &[GenericArg],
    ) -> Option<Ty> {
        let elided = |arg: &GenericArg| *arg == GenericArg::Region(Region::Erased);
        if !substs.0.iter().chain(own).any(elided) {
            return self.ctxt.impl_assoc_value(id, name, &substs, own);
        }
        let here = |arg: &GenericArg| {
            if elided(arg) {
                GenericArg::Region(Region::HERE)
            } else {
                *arg
            }
        };
        let substs = Substs::new(substs.0.iter().map(here).collect());
        let own: Vec<GenericArg> = own.iter().map(here).collect();
        let found = self.ctxt.impl_assoc_value(id, name, &substs, &own)?;
        Some(settled(self.ctxt, found, Region::HERE))
    }

    /// What `reference` gives for the parameters and the lifetimes of the impl `id`.
    fn header_match(&self, id: DefId, reference: &TraitRef) -> Option<HeaderMatch> {
        let header = self.ctxt.impl_trait_ref(id)?;
        let generics = self.ctxt.generics_of(id);
        let mut regions = vec![None; generics.lifetimes.len()];
        let mut types = vec![None; generics.params.len()];
        let headers = std::iter::once(header.self_ty).chain(header.substs.tys());
        let given = std::iter::once(reference.self_ty).chain(reference.substs.tys());
        for (pattern, actual) in headers.zip(given) {
            probe::match_regions(self.ctxt, pattern, actual, &mut regions);
            probe::match_ty(self.ctxt, pattern, actual, &mut types);
        }
        // `impl<'x> De<'x> for U` has its lifetime from the trait alone.
        for index in 0..self.ctxt.generics_of(header.trait_).lifetimes.len() {
            if let Some(Region::Param(own)) = header.substs.region(index) {
                if let Some(slot @ None) = regions.get_mut(own as usize) {
                    *slot = reference.substs.region(index);
                }
            }
        }
        Some((types, regions))
    }

    /// `substs`, with which the impl `id` was selected for `reference`, with the lifetimes that
    /// `reference` has, which selection leaves out.
    fn with_lifetimes(&self, id: DefId, substs: Substs, reference: &TraitRef) -> Substs {
        let tcx = self.tcx();
        let named = |ty: Ty| tcx.flags(ty).intersects(TyFlags::REGION);
        let shown = (reference.substs.0.iter()).any(|arg| match *arg {
            GenericArg::Ty(ty) => named(ty),
            GenericArg::Region(region) => region != Region::Erased,
        });
        let marks = !self.ctxt.generics_of(id).lifetimes.is_empty();
        if !(shown || marks || named(reference.self_ty)) {
            return substs;
        }
        let Some((types, regions)) = self.header_match(id, reference) else {
            return substs;
        };
        let erased = |ty: Ty| crate::impls::Erase.fold_ty(tcx, ty);
        let types: Vec<Option<Ty>> = (substs.tys().zip(types))
            .map(|(found, given)| {
                let given = given.filter(|&given| erased(given) == erased(found));
                Some(given.unwrap_or(found))
            })
            .collect();
        self.substs_with(id, &types, &regions)
    }

    /// `Output` of an operator on an open number literal and its own type:
    /// that type, whichever it turns out to be.
    fn literal_output(&self, reference: &TraitRef) -> Option<Ty> {
        let tcx = self.tcx();
        let operand = self.infcx.shallow(self.infcx.resolve(reference.self_ty));
        self.infcx
            .var_kind_of(operand)
            .filter(|kind| matches!(kind, VarKind::Int | VarKind::Float))?;
        let same = reference.substs.tys().all(|ty| {
            let ty = self.infcx.resolve(ty);
            let ty = match tcx.kind(ty) {
                TyKind::Ref(_, Mutability::Not, inner) => inner,
                _ => ty,
            };
            self.infcx.shallow(ty) == operand
        });
        let arithmetic = matches!(
            self.ctxt.lang_name(reference.trait_),
            Some(
                "Add"
                    | "Sub"
                    | "Mul"
                    | "Div"
                    | "Rem"
                    | "Neg"
                    | "Not"
                    | "BitAnd"
                    | "BitOr"
                    | "BitXor"
            )
        );
        (same && arithmetic).then_some(operand)
    }

    /// `<P as Trait>::name` when a bound of the surrounding where-clauses is
    /// what makes the parameter `P` implement `reference`.
    fn param_projection(
        &self,
        reference: &TraitRef,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        let self_ty = self.infcx.resolve(reference.self_ty);
        if !matches!(
            self.tcx().kind_ref(self_ty),
            TyKind::Param(..) | TyKind::Projection { .. }
        ) {
            return None;
        }
        let ImplSource::Param(_) = self.select(reference, param_env).ok()? else {
            return None;
        };
        let mut args = vec![GenericArg::Ty(self_ty)];
        args.extend(reference.substs.0.iter().copied());
        Some(self.ctxt.projection(reference.trait_, args, name))
    }

    /// What a where-clause binds the associated type `name` of `reference` to, if one with
    /// the same arguments does. One whose arguments are not known yet has none.
    fn binding(&self, reference: &TraitRef, name: &str, param_env: &[TraitRef]) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        let of = |bindings: &[Binding]| {
            (bindings.iter())
                .find(|binding| {
                    pkg.def(binding.assoc).name.as_str() == name
                        && self.binds(binding, reference, param_env)
                })
                .map(|binding| binding.value)
        };
        if let TyKind::Opaque(def, index, substs) = self.tcx().kind(reference.self_ty) {
            let bounds = self.ctxt.opaque_bounds(def, index, &substs).bindings;
            let bounds: Vec<Binding> =
                (bounds.iter().map(|binding| binding.of(reference.self_ty))).collect();
            return of(&bounds).or_else(|| self.opaque_binding(reference, name, param_env));
        }
        of(self.bindings)
    }

    /// What a supertrait clause of the opaque type of `reference` binds `name` to:
    /// `impl Sub` where `trait Sub: Table<Key = u8>`. It may name the type itself, as
    /// `Add<Output = Self>` does, so it is no part of the type's own bounds.
    fn opaque_binding(
        &self,
        reference: &TraitRef,
        name: &str,
        param_env: &[TraitRef],
    ) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        for bound in self.opaque_env(reference.self_ty) {
            for binding in self.ctxt.own_bindings(bound.trait_) {
                let data = pkg.def(binding.assoc);
                if data.name.as_str() != name || data.parent != Some(reference.trait_) {
                    continue;
                }
                let substs = crate::check::bound_substs(self.ctxt, &bound);
                let binding = binding.subst(self.tcx(), &substs);
                if self.binds(&binding, reference, param_env) {
                    return Some(binding.value);
                }
            }
        }
        None
    }

    /// Whether `binding` is of `reference`: of its trait, for its type and arguments.
    pub fn binds(&self, binding: &Binding, reference: &TraitRef, param_env: &[TraitRef]) -> bool {
        if self.ctxt.pkg().def(binding.assoc).parent != Some(reference.trait_) {
            return false;
        }
        let same = |a: Ty, b: Ty| {
            let erased = |ty: Ty| crate::impls::Erase.fold_ty(self.tcx(), self.infcx.resolve(ty));
            let (a, b) = (erased(a), erased(b));
            if a == b {
                return true;
            }
            // `T: Tab<T::Item>` is asked for as `Tab<u32>` where `T::Item` is that.
            let open = |ty: Ty| self.tcx().flags(ty).intersects(TyFlags::PROJECTION);
            let known = |ty: Ty| erased(self.normalize(ty, param_env));
            (open(a) || open(b)) && known(a) == known(b)
        };
        // The bound's type first: most are of another parameter.
        same(binding.bound.self_ty, reference.self_ty)
            && binding.reference(self.ctxt).is_some_and(|bound| {
                bound.substs.tys().count() == reference.substs.tys().count()
                    && (bound.substs.tys().zip(reference.substs.tys())).all(|(a, b)| same(a, b))
            })
    }

    /// Unify what a where-clause binds an associated type to with what the
    /// obligation actually names: for `fn first<I, T>(iter: I) where I:
    /// Iterator<Item = T>` called on an `IntoIter<i32>`, `T` becomes `i32`.
    ///
    /// `bindings` is the callee's, substituted at the call — `(I, Item, T)` with
    /// `I` already `IntoIter<i32>`. A binding can otherwise only *check* a type
    /// that is already known, never decide an unknown one.
    pub fn bind_associated(
        &self,
        obligation: &TraitRef,
        bindings: &[Binding],
        param_env: &[TraitRef],
    ) -> bool {
        let pkg = self.ctxt.pkg();
        let mut bound = false;
        for binding in bindings {
            if !self.binds(binding, obligation, param_env) {
                continue;
            }
            let (data, value) = (pkg.def(binding.assoc), binding.value);
            let Some(actual) = self.assoc_type_of(obligation, data.name.as_str(), param_env) else {
                continue;
            };
            let actual = self.normalize(self.infcx.resolve(actual), param_env);
            let value = self.normalize(self.infcx.resolve(value), param_env);
            if actual != value && self.infcx.unify(actual, value) {
                bound = true;
            }
        }
        bound
    }

    /// `ty` with every associated type replaced by what it names where the self
    /// type is known: `<IntoIter<i32> as Iterator>::Item` is `i32`. A projection
    /// nothing decides — a type parameter with no binding — is left as it is.
    pub fn normalize(&self, ty: Ty, param_env: &[TraitRef]) -> Ty {
        if !self.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        let outermost = self.replaced_with.get().is_none();
        if outermost {
            self.endless.set(false);
            self.no_end.set(None);
            self.replaced_with.set(Some(param_env.as_ptr()));
            self.replaced_age
                .set(MEMO_AGE.fetch_add(1, Ordering::Relaxed));
            if self.depth.get() == 0 {
                self.overflowed.set(false);
            }
        }
        struct Normalizer<'s, 'a, 'pkg> {
            solver: &'s Solver<'a, 'pkg>,
            param_env: &'s [TraitRef],
        }
        impl Folder for Normalizer<'_, '_, '_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
                    return ty;
                }
                let solver = self.solver;
                let same = solver.replaced_with.get() == Some(self.param_env.as_ptr());
                let key = (solver.replaced_age.get(), ty);
                if let Some(&known) = solver.replaced.borrow().get(&ty).filter(|_| same) {
                    solver.ctxt.replay("a replaced type", key);
                    return known;
                }
                let before = solver.cycles.get();
                let keeping = same.then(|| solver.ctxt.keep("a replaced type", key));
                let found = self.replace(tcx, ty);
                drop(keeping);
                // One cut short in a cycle is only right inside of it.
                if same && solver.cycles.get() == before {
                    solver.replaced.borrow_mut().insert(ty, found);
                }
                found
            }
        }
        impl Normalizer<'_, '_, '_> {
            fn replace(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                let ty = shiba_types::fold_ty(self, tcx, ty);
                let TyKind::Projection {
                    trait_,
                    substs,
                    name,
                } = tcx.kind(ty)
                else {
                    return ty;
                };
                let Some(self_ty) = substs.ty(0) else {
                    return ty;
                };
                // One that needs itself stays as it is, and so do those that go on for ever.
                {
                    let mut expanding = self.solver.expanding.borrow_mut();
                    if expanding.len() >= DEPTH_LIMIT as usize {
                        self.solver.never_ends(trait_, name);
                    }
                    if self.solver.endless.get() || expanding.contains(&ty) {
                        self.solver.cycles.set(self.solver.cycles.get() + 1);
                        return ty;
                    }
                    expanding.push(ty);
                }
                let found = self.expand(ty, trait_, self_ty, &substs, name);
                self.solver.expanding.borrow_mut().pop();
                found
            }

            /// What the associated type `ty`, `<self_ty as trait_>::name`, is.
            fn expand(
                &self,
                ty: Ty,
                trait_: DefId,
                self_ty: Ty,
                substs: &Substs,
                name: Symbol,
            ) -> Ty {
                let tcx = self.solver.tcx();
                // A bound parameter's associated type is what its where-clause
                // binds it to: `D: Deref<Target = String>` decides
                // `<D as Deref>::Target` without any impl.
                let (args, own) = self.solver.ctxt.split_projection(trait_, name, substs);
                let reference = TraitRef {
                    trait_,
                    self_ty,
                    substs: Substs::new(args.iter().skip(1).copied().collect()),
                };
                if matches!(
                    tcx.kind_ref(self_ty),
                    TyKind::Param(..) | TyKind::Opaque(..) | TyKind::Projection { .. }
                ) {
                    let value = (self.solver).binding(&reference, name.as_str(), self.param_env);
                    if let Some(value) = value {
                        return self.solver.normalize(value, self.param_env);
                    }
                }
                let found =
                    (self.solver).assoc_type_at(&reference, name.as_str(), own, self.param_env);
                // Each of the others would end there as well, after as long a search.
                if self.solver.overflowed.get() {
                    self.solver.never_ends(trait_, name);
                }
                // An impl that names its own associated type: leave the cycle
                // to the definition check rather than recursing forever.
                match found {
                    Some(found) if found != ty => self.solver.normalize(found, self.param_env),
                    _ => ty,
                }
            }
        }
        let found = Normalizer {
            solver: self,
            param_env,
        }
        .fold_ty(self.tcx(), ty);
        if outermost {
            self.replaced_with.set(None);
            self.replaced.borrow_mut().clear();
            // Half of the way would be a longer type, and longer again the next time.
            if self.endless.get() {
                return ty;
            }
            return placed(self.ctxt, found);
        }
        found
    }

    /// The trait and name of the associated type for which [`Self::normalize`] comes to no end.
    pub(crate) fn no_end(&self, ty: Ty, param_env: &[TraitRef]) -> Option<(DefId, Symbol)> {
        self.normalize(ty, param_env);
        self.no_end.get()
    }

    fn never_ends(&self, trait_: DefId, name: Symbol) {
        if !self.endless.replace(true) {
            self.no_end.set(Some((trait_, name)));
        }
    }

    /// `ty`'s `Deref::Target` when `ty` is a struct or enum other than `Box`
    /// (whose deref is builtin) or a parameter bounded by `Deref`, and whether
    /// it implements `DerefMut`.
    pub fn overloaded_deref(&self, ty: Ty, param_env: &[TraitRef]) -> Option<(Ty, bool)> {
        let ty = self.infcx.resolve(ty);
        match self.tcx().kind(ty) {
            TyKind::Adt(id, _) if !probe::is_box(self.ctxt, id) => {}
            // `D: Deref<Target = X>` derefs to `X`; without the binding the
            // target is unknown and nothing can be looked up through it.
            TyKind::Param(..) | TyKind::Opaque(..) => {}
            _ => return None,
        }
        let reference = |name: &str| {
            Some(TraitRef {
                trait_: probe::named(self.ctxt, name, DefKind::Trait)?,
                self_ty: ty,
                substs: Substs::new(Vec::new()),
            })
        };
        let target = self.assoc_type_of(&reference("Deref")?, "Target", param_env)?;
        let mutable = reference("DerefMut")
            .is_some_and(|reference| self.select(&reference, param_env).is_ok());
        Some((target, mutable))
    }

    /// Every method called `name` that `ty` accepts, as rustc probes: at each
    /// dereference `T` (references, `Box`, user `Deref`, then an array's
    /// slice), those whose `self` is `T`, then `&T`, then `&mut T`.
    ///
    /// A private one gives way to any other, as in Rust; alone it is found, for the error.
    pub fn method_candidates(
        &self,
        ty: Ty,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Vec<probe::Candidate> {
        let found = self.candidates(ty, name, param_env);
        let hidden =
            |def| (self.owner).is_some_and(|at| !probe::visible_in(self.ctxt.pkg(), at, def));
        if !(found.iter()).any(|one| one.trait_.is_none() && hidden(one.def)) {
            return found;
        }
        self.visible_only.set(true);
        let seen = self.candidates(ty, name, param_env);
        self.visible_only.set(false);
        if seen.is_empty() {
            found
        } else {
            seen
        }
    }

    /// In two rounds, each over all steps: what Rust would find (inherent methods and those
    /// of the traits in scope), then the other traits that the package can name.
    fn candidates(&self, ty: Ty, name: Symbol, param_env: &[TraitRef]) -> Vec<probe::Candidate> {
        let mut steps = vec![self.infcx.resolve(ty)];
        let mut found = Vec::new();
        for far in [false, true] {
            self.far.set(far);
            found = self.methods_at(&mut steps, name, param_env);
            if !found.is_empty() {
                break;
            }
        }
        self.far.set(false);
        if !found.is_empty() {
            return found;
        }
        // Not callable with a receiver; the caller says so.
        steps
            .iter()
            .map(|&step| self.inherent_methods(step, name, Some(Takes::Nothing)))
            .find(|found| !found.is_empty())
            .unwrap_or_default()
    }

    /// One round of [`Self::candidates`] over `steps`, the types the receiver derefs to,
    /// which the first round adds to.
    fn methods_at(
        &self,
        steps: &mut Vec<Ty>,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Vec<probe::Candidate> {
        let tcx = self.tcx();
        let mut at = 0;
        while let Some(&step) = steps.get(at) {
            self.ctxt.read_method(step, name);
            let found_at = |by| self.found_at.set((at, by));
            if self.is_open(step) {
                found_at(None);
                if !self.far.get() {
                    let found = self.inherent_methods(step, name, None);
                    if !found.is_empty() {
                        return found;
                    }
                    let found = self.own_bound_methods(step, name, param_env, None);
                    if !found.is_empty() {
                        return found;
                    }
                }
                return self.impl_methods(step, name, param_env, None);
            }
            let by_ref = |m| tcx.intern(TyKind::Ref(Region::Erased, m, step));
            for (probe, by) in [
                (step, None),
                (by_ref(Mutability::Not), Some(Mutability::Not)),
                (by_ref(Mutability::Mut), Some(Mutability::Mut)),
            ] {
                let found = self.methods_taking(probe, name, param_env);
                if !found.is_empty() {
                    found_at(by);
                    return found;
                }
            }
            at += 1;
            // SIR peels as far.
            if at < steps.len() || self.far.get() || steps.len() > probe::AUTODEREF_STEPS {
                continue;
            }
            let next = match tcx.kind(step) {
                // An array has the methods of the slice of its elements.
                TyKind::Array(element, _) => Some(tcx.intern(TyKind::Slice(element))),
                _ => probe::deref_once(self.ctxt, step).or_else(|| {
                    self.overloaded_deref(step, param_env)
                        .map(|(target, _)| target)
                }),
            };
            steps.extend(next.map(|next| self.infcx.resolve(next)));
        }
        Vec::new()
    }

    /// Where the last lookup found a method: after how many derefs, and the reference taken.
    pub(crate) fn found_at(&self) -> (usize, Option<Mutability>) {
        self.found_at.get()
    }

    /// Whether nothing is known of `ty`: an open literal is a number.
    fn is_open(&self, ty: Ty) -> bool {
        matches!(self.tcx().kind_ref(ty), TyKind::Error)
            || self.infcx.var_kind_of(ty) == Some(VarKind::General)
    }

    /// The methods whose `self` parameter has the type `probe`: inherent ones
    /// and a parameter's or `dyn`'s bounds, else those of other traits.
    fn methods_taking(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Vec<probe::Candidate> {
        let mut selfs = vec![(probe, Takes::Value)];
        match self.tcx().kind(probe) {
            TyKind::Ref(_, mutability, inner) => selfs.push((inner, Takes::Ref(mutability))),
            TyKind::Adt(id, substs) if probe::is_unsize_ptr(self.ctxt, id) => {
                selfs.extend(substs.ty(0).map(|inner| (inner, Takes::Pointer)));
            }
            _ => {}
        }
        for (self_ty, _) in &mut selfs {
            *self_ty = self.infcx.resolve(*self_ty);
            self.ctxt.read_method(*self_ty, name);
        }
        selfs.retain(|&(self_ty, _)| !self.is_open(self_ty));
        let mut out = Vec::new();
        for &(self_ty, takes) in &selfs {
            if self.far.get() {
                break;
            }
            // A reference type has no inherent impl.
            if !matches!(self.tcx().kind_ref(self_ty), TyKind::Ref(..)) {
                out.extend(self.inherent_methods(self_ty, name, Some(takes)));
            }
            out.extend(self.own_bound_methods(self_ty, name, param_env, Some(takes)));
        }
        if !out.is_empty() {
            return out;
        }
        for &(self_ty, takes) in &selfs {
            out.extend(self.impl_methods(self_ty, name, param_env, Some(takes)));
            // `rr.clone()` on `&&X` is `<&X as Clone>::clone`: `&X`.
            let is_clone = match takes {
                Takes::Ref(Mutability::Not) => name.as_str() == "clone",
                Takes::Ref(Mutability::Mut) => name.as_str() == "clone_from",
                _ => false,
            };
            if is_clone && out.is_empty() && !self.far.get() {
                out.extend(self.builtin_clone(self_ty, name, param_env));
            }
        }
        out
    }

    /// How the method `def` takes `self`.
    fn takes(&self, def: DefId) -> Takes {
        let Some(sig) = self.ctxt.fn_sig(def).filter(|sig| sig.has_self) else {
            return Takes::Nothing;
        };
        let tcx = self.tcx();
        let taken = sig.inputs[0];
        let by_other = match tcx.kind_ref(taken) {
            TyKind::Ref(_, mutability, _) => Takes::Ref(*mutability),
            TyKind::Adt(id, _) if probe::is_unsize_ptr(self.ctxt, *id) => Takes::Pointer,
            _ => return Takes::Value,
        };
        // An impl for `&X` or `Box<X>` takes that as `self`.
        let owner = self.ctxt.pkg().def(def).parent;
        let own = owner.and_then(|owner| self.ctxt.type_of(owner));
        if own.is_some_and(|own| same_up_to_regions(tcx, taken, own)) {
            Takes::Value
        } else {
            by_other
        }
    }

    /// `receiver`'s inherent methods called `name`; `takes` keeps those that
    /// take `self` so.
    fn inherent_methods(
        &self,
        receiver: Ty,
        name: Symbol,
        takes: Option<Takes>,
    ) -> Vec<probe::Candidate> {
        let mut out = Vec::new();
        for &(id, def, how) in self.impls_named(name).iter() {
            if takes.is_some_and(|takes| takes != how) || self.ctxt.impl_trait_ref(id).is_some() {
                continue;
            }
            if self.visible_only.get()
                && (self.owner).is_some_and(|at| !probe::visible_in(self.ctxt.pkg(), at, def))
            {
                continue;
            }
            let Some(self_ty) = self.ctxt.type_of(id) else {
                continue;
            };
            if probe::heads_differ(self.tcx(), self_ty, receiver)
                || !self.literal_fits(self_ty, receiver)
            {
                continue;
            }
            let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
            if !probe::match_ty(self.ctxt, self_ty, receiver, &mut bindings) {
                continue;
            }
            out.push(probe::Candidate {
                def,
                substs: self.substs_of(id, &bindings),
                trait_: None,
                near: !self.far.get(),
            });
        }
        out
    }

    /// Whether an integer/float literal receiver can be `self_ty` (
    /// `{integer}.to_json()` is not `PhotoTags::to_json`).
    fn literal_fits(&self, self_ty: Ty, receiver: Ty) -> bool {
        let tcx = self.tcx();
        let (mut pattern, mut actual) = (self_ty, receiver);
        while let (TyKind::Ref(_, _, x), TyKind::Ref(_, _, y)) =
            (tcx.kind(pattern), tcx.kind(self.infcx.shallow(actual)))
        {
            (pattern, actual) = (x, y);
        }
        match (self.infcx.var_kind_of(actual), tcx.kind(pattern)) {
            (_, TyKind::Param(..) | TyKind::Infer(_) | TyKind::Error) => true,
            (Some(VarKind::Int), kind) => matches!(kind, TyKind::Int(_) | TyKind::Uint(_)),
            (Some(VarKind::Float), kind) => matches!(kind, TyKind::Float(_)),
            // `Box<{integer}>` is not a `Box<str>`.
            _ => !self.literal_clash(pattern, actual),
        }
    }

    /// The methods named `name` of `bound`'s trait and of its supertraits.
    ///
    /// `K: Eq` implies `K: PartialEq<K>`, so `eq` is found through the
    /// supertrait even though the bound names only `Eq`.
    fn bound_methods(&self, bound: &TraitRef, name: Symbol) -> Vec<probe::Candidate> {
        let mut out = Vec::new();
        let mut pending = vec![bound.clone()];
        let mut seen: Vec<DefId> = Vec::new();
        while let Some(reference) = pending.pop() {
            if seen.contains(&reference.trait_) {
                continue;
            }
            seen.push(reference.trait_);
            if let Some(def) = self.trait_method(reference.trait_, name) {
                out.push(probe::Candidate {
                    def,
                    substs: self.bound_substs(&reference),
                    trait_: Some(reference.trait_),
                    near: true,
                });
            }
            let substs = self.bound_substs(&reference);
            for supertrait in self.ctxt.predicates_of(reference.trait_) {
                pending.push(self.substitute(supertrait, &substs));
            }
        }
        out
    }

    /// Whether a trait in scope provides `name` for `probe`. A
    /// primitive's own inherent method shadows the trait's in
    /// [`Self::method_candidates`], so this is asked separately.
    pub(crate) fn has_trait_method(&self, probe: Ty, name: Symbol, env: &[TraitRef]) -> bool {
        !self.trait_methods(probe, name, env, None).is_empty()
    }

    /// The methods named `name` that traits give `ty` itself.
    pub(crate) fn methods_of_traits(
        &self,
        ty: Ty,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Vec<probe::Candidate> {
        self.trait_methods(ty, name, param_env, None)
    }

    fn trait_methods(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
        takes: Option<Takes>,
    ) -> Vec<probe::Candidate> {
        let found = self.own_bound_methods(probe, name, param_env, takes);
        if !found.is_empty() {
            return found;
        }
        let found = self.impl_methods(probe, name, param_env, takes);
        if !found.is_empty() {
            return found;
        }
        self.far.set(true);
        let found = self.impl_methods(probe, name, param_env, takes);
        self.far.set(false);
        found
    }

    /// The methods a trait object, or a type parameter's bounds, give `probe`:
    /// rustc ranks them with the inherent ones.
    fn own_bound_methods(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
        takes: Option<Takes>,
    ) -> Vec<probe::Candidate> {
        let mut out = Vec::new();
        match self.tcx().kind(probe) {
            // A trait object: the method of its trait or of a supertrait.
            TyKind::Dyn(refs, ..) => {
                for reference in refs {
                    let reference = TraitRef {
                        self_ty: probe,
                        ..reference
                    };
                    // A provided method the vtable leaves out is only for sized
                    // types (`Box<dyn Iterator>` has `map` through its own impl).
                    out.extend(self.bound_methods(&reference, name).into_iter().filter(
                        |candidate| {
                            crate::check::dispatchable(self.ctxt, candidate.def)
                                || !self.ctxt.pkg().bodies.contains_key(&candidate.def)
                        },
                    ));
                }
            }
            TyKind::Param(..) => {
                for bound in param_env {
                    if alike(self.tcx(), self.infcx.resolve(bound.self_ty), probe) {
                        out.extend(self.bound_methods(bound, name));
                    }
                }
            }
            _ => {}
        }
        out.retain(|found| takes.is_none_or(|takes| takes == self.takes(found.def)));
        out
    }

    fn impl_methods(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
        takes: Option<Takes>,
    ) -> Vec<probe::Candidate> {
        let wanted = |def| takes.is_none_or(|takes| takes == self.takes(def));
        let mut out = Vec::new();
        // The bounds of a type that is no parameter: `where Wr<T>: Show`, those `type Item: B`
        // gives `<T as Trait>::Item`, an `impl Show`'s own. Their traits must be in scope.
        let bounds = match self.tcx().kind_ref(probe) {
            TyKind::Param(..) | TyKind::Dyn(..) | TyKind::Infer(_) | TyKind::Error => &[][..],
            _ => param_env,
        };
        let opaque = self.opaque_env(probe);
        let erased = |ty: Ty| crate::impls::Erase.fold_ty(self.tcx(), self.infcx.resolve(ty));
        let mut want = None;
        for bound in bounds.iter().chain(&opaque) {
            let of = self.infcx.resolve(bound.self_ty);
            if !matches!(self.tcx().kind_ref(of), TyKind::Param(..))
                && (alike(self.tcx(), of, probe)
                    || erased(of) == *want.get_or_insert_with(|| erased(probe)))
            {
                let found = self.bound_methods(bound, name).into_iter();
                out.extend(found.filter(|found| {
                    wanted(found.def) && found.trait_.is_some_and(|of| self.gives(of, name))
                }));
            }
        }
        for one in &mut out {
            one.near = !self.far.get();
        }
        // They stand for the impls of their traits.
        let bound: Vec<DefId> = out.iter().filter_map(|one| one.trait_).collect();
        let mut last = None;
        for &(id, def, how) in self.impls_named(name).iter() {
            if takes.is_some_and(|takes| takes != how) {
                continue;
            }
            let Some(reference) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            // The impls of one trait are often side by side.
            let trait_ = reference.trait_;
            let gives = match last {
                Some((of, gives)) if of == trait_ => gives,
                _ => !bound.contains(&trait_) && self.gives(trait_, name),
            };
            last = Some((trait_, gives));
            if !gives {
                continue;
            }
            self.searches(trait_, probe);
            if probe::heads_differ(self.tcx(), reference.self_ty, probe)
                // `Box<{integer}>` is not a `Box<str>`.
                || self.literal_clash(reference.self_ty, probe)
            {
                continue;
            }
            let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
            if !probe::match_ty(self.ctxt, reference.self_ty, probe, &mut bindings) {
                continue;
            }
            let mut regions = vec![None; self.ctxt.generics_of(id).lifetimes.len()];
            if !probe::match_regions(self.ctxt, reference.self_ty, probe, &mut regions) {
                continue;
            }
            if self.primitive_operator(id) {
                continue;
            }
            self.infer_from_predicates(id, &mut bindings, param_env);
            let substs = self.substs_with(id, &bindings, &regions);
            let mut satisfied = true;
            for predicate in self.ctxt.predicates_of(id) {
                let predicate = self.substitute(predicate, &substs);
                if !self.may_hold(&predicate, param_env) {
                    satisfied = false;
                    break;
                }
            }
            if !satisfied || self.literal_clash_at(reference.self_ty, &substs, probe, param_env) {
                continue;
            }
            if !self.implicit_sized(id, &substs, param_env) {
                continue;
            }
            // The trait's own arguments obey its `Sized` bounds too.
            if !self.trait_args_are_sized(&self.substitute(reference, &substs), param_env) {
                continue;
            }
            out.push(probe::Candidate {
                def,
                substs,
                trait_: Some(reference.trait_),
                near: !self.far.get(),
            });
        }
        let defaults = self.default_methods(probe, name, param_env, takes);
        out.extend(
            (defaults.into_iter()).filter(|one| !one.trait_.is_some_and(|of| bound.contains(&of))),
        );
        out
    }

    /// `clone` or `clone_from` of a built-in `Clone` type (`&T` for any `T`, a `fn`
    /// pointer), which has no impl to find: Rust's `impl Clone for &T`.
    fn builtin_clone(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
    ) -> Option<probe::Candidate> {
        let clone = probe::named(self.ctxt, "Clone", DefKind::Trait)?;
        let reference = TraitRef {
            trait_: clone,
            self_ty: probe,
            substs: Substs::new(Vec::new()),
        };
        if !matches!(
            self.select(&reference, param_env),
            Ok(ImplSource::Builtin(BuiltinImpl::Clone))
        ) {
            return None;
        }
        Some(probe::Candidate {
            def: self.trait_method(clone, name)?,
            substs: self.trait_substs(&reference),
            trait_: Some(clone),
            near: !self.far.get(),
        })
    }

    /// Whether a candidate's `predicate` can hold: of an open literal or a
    /// reference to one, for some number type (`&mut {integer}: Iterator`
    /// cannot).
    fn may_hold(&self, predicate: &TraitRef, param_env: &[TraitRef]) -> bool {
        let tcx = self.tcx();
        let mut refs = Vec::new();
        let mut inner = self.infcx.resolve(predicate.self_ty);
        while let TyKind::Ref(region, mutability, to) = tcx.kind(inner) {
            refs.push((region, mutability));
            inner = to;
        }
        let kind = self.infcx.var_kind_of(inner);
        match kind.and_then(|kind| probe::literal_types(tcx, kind)) {
            Some(options) => options.into_iter().any(|number| {
                let self_ty = refs.iter().rev().fold(number, |to, &(region, mutability)| {
                    tcx.intern(TyKind::Ref(region, mutability, to))
                });
                let at = TraitRef {
                    self_ty,
                    ..predicate.clone()
                };
                self.select(&at, param_env).is_ok()
            }),
            None => self.select(predicate, param_env).is_ok(),
        }
    }

    /// The impls that define a method `name`, with it: one scan for all the
    /// probes of a call.
    fn impls_named(&self, name: Symbol) -> NamedMethods {
        if let Some((seen, found)) = &*self.named.borrow() {
            // Asked again where what is read is recorded.
            if *seen == name && self.ctxt.pkg().reads().is_none() {
                return found.clone();
            }
        }
        let found: NamedMethods = (self.ctxt.impls_with_method(name).iter())
            .filter_map(|&id| {
                let def = self.impl_method(id, name)?;
                Some((id, def, self.takes(def)))
            })
            .collect();
        *self.named.borrow_mut() = Some((name, found.clone()));
        found
    }

    /// The impls that leave the default method `name` of a trait in scope as
    /// it is, with that method.
    fn defaults_named(&self, name: Symbol) -> NamedMethods {
        let key = (name, self.far.get());
        if let Some((seen, found)) = &*self.defaults.borrow() {
            // Asked again where what is read is recorded.
            if *seen == key && self.ctxt.pkg().reads().is_none() {
                return found.clone();
            }
        }
        let mut found = Vec::new();
        for (trait_, impls) in self.ctxt.implemented_traits() {
            let Some(def) = self.trait_method(trait_, name) else {
                continue;
            };
            if !self.gives(trait_, name) {
                continue;
            }
            let takes = self.takes(def);
            let keeps = |id: &&DefId| self.impl_method(**id, name).is_none();
            found.extend(impls.iter().filter(keeps).map(|&id| (id, def, takes)));
        }
        found.sort_unstable_by_key(|&(id, _, _)| id);
        let found: NamedMethods = found.into();
        *self.defaults.borrow_mut() = Some((key, found.clone()));
        found
    }

    /// A trait's default method `name`, for an impl of that trait on `probe`
    /// that does not override it.
    fn default_methods(
        &self,
        probe: Ty,
        name: Symbol,
        param_env: &[TraitRef],
        takes: Option<Takes>,
    ) -> Vec<probe::Candidate> {
        let mut out = Vec::new();
        for &(id, def, how) in self.defaults_named(name).iter() {
            if takes.is_some_and(|takes| takes != how) {
                continue;
            }
            let Some(reference) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            self.searches(reference.trait_, probe);
            if probe::heads_differ(self.tcx(), reference.self_ty, probe)
                || self.literal_clash(reference.self_ty, probe)
            {
                continue;
            }
            let mut bindings = vec![None; self.ctxt.generics_of(id).params.len()];
            if !probe::match_ty(self.ctxt, reference.self_ty, probe, &mut bindings) {
                continue;
            }
            let mut regions = vec![None; self.ctxt.generics_of(id).lifetimes.len()];
            if !probe::match_regions(self.ctxt, reference.self_ty, probe, &mut regions) {
                continue;
            }
            self.infer_from_predicates(id, &mut bindings, param_env);
            let substs = self.substs_with(id, &bindings, &regions);
            if self
                .ctxt
                .predicates_of(id)
                .iter()
                .any(|p| !self.may_hold(&self.substitute(p, &substs), param_env))
                || !self.implicit_sized(id, &substs, param_env)
                || self.literal_clash_at(reference.self_ty, &substs, probe, param_env)
            {
                continue;
            }
            let reference = self.substitute(reference, &substs);
            // The trait's own arguments obey its `Sized` bounds too.
            if !self.trait_args_are_sized(&reference, param_env) {
                continue;
            }
            out.push(probe::Candidate {
                def,
                substs: self.trait_substs(&reference),
                trait_: Some(reference.trait_),
                near: !self.far.get(),
            });
        }
        out
    }

    /// Whether the trait `of` gives its method `name` in this round: one in scope in the first,
    /// any other that the package can name in the second. A `#[not_prelude]` one must be in scope.
    fn gives(&self, of: DefId, name: Symbol) -> bool {
        let near = self.scope.contains(&of) || in_rust_prelude(self.ctxt, of, name);
        if !self.far.get() {
            return near;
        }
        !near && (self.any_scope || !is_not_prelude(self.ctxt, of)) && self.can_name(of)
    }

    /// Whether the package of the body can name the trait `of`.
    fn can_name(&self, of: DefId) -> bool {
        let Some(owner) = self.owner else {
            return true;
        };
        let pkg = self.ctxt.pkg();
        let home = self.home.get().unwrap_or_else(|| pkg.package_of(owner));
        self.home.set(Some(home));
        pkg.can_name(home, of)
    }

    /// Whether impl `id` is a primitive's operator impl. It serves bounds and
    /// paths, not `1.add(2)`: the operator traits count as in scope everywhere,
    /// so it would take the call from a program's own `add`.
    fn primitive_operator(&self, id: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        (pkg.def(id).parent).is_some_and(|module| pkg.def(module).name.as_str() == "ops_prim")
            && in_std(self.ctxt, id)
    }

    fn impl_method(&self, impl_id: DefId, name: Symbol) -> Option<DefId> {
        self.ctxt
            .pkg()
            .children(impl_id)
            .iter()
            .copied()
            .find(|child| {
                let data = self.ctxt.pkg().def(*child);
                data.kind == DefKind::AssocFn && data.name == name
            })
    }

    fn trait_method(&self, trait_: DefId, name: Symbol) -> Option<DefId> {
        self.ctxt
            .pkg()
            .children(trait_)
            .iter()
            .copied()
            .find(|child| {
                let data = self.ctxt.pkg().def(*child);
                data.kind == DefKind::AssocFn && data.name == name
            })
    }

    /// `trait_substs` for a method of a bound. The region checker ties a
    /// `dyn`'s lifetimes to the ones it was given, so there all but `'static`
    /// are `UNNAMED`: `Erased` would make a `fn(&'a str)` in them a `fn(&str)`.
    fn bound_substs(&self, bound: &TraitRef) -> Substs {
        let mut substs = self.trait_substs(bound);
        if !matches!(self.tcx().kind_ref(bound.self_ty), TyKind::Dyn(..)) {
            return substs;
        }
        let lifetimes = self.ctxt.generics_of(bound.trait_).lifetimes.len();
        for (index, arg) in substs.0.iter_mut().take(lifetimes).enumerate() {
            *arg = GenericArg::Region(match bound.substs.region(index) {
                Some(Region::Static) => Region::Static,
                _ => Region::UNNAMED,
            });
        }
        substs
    }

    /// The trait's own arguments with `Self` appended, as its items see them.
    fn trait_substs(&self, bound: &TraitRef) -> Substs {
        let tcx = self.tcx();
        let generics = self.ctxt.generics_of(bound.trait_);
        let mut args = Vec::with_capacity(generics.lifetimes.len() + generics.params.len() + 1);
        for _ in 0..generics.lifetimes.len() {
            args.push(GenericArg::Region(Region::Erased));
        }
        for index in 0..generics.params.len() {
            let ty = bound.substs.ty(index).unwrap_or_else(|| tcx.error());
            args.push(GenericArg::Ty(ty));
        }
        args.push(GenericArg::Ty(bound.self_ty));
        Substs::new(args)
    }
}

/// Makes each lifetime `'static`.
struct Lasting;

impl Folder for Lasting {
    fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
        Region::Static
    }
}

/// What the `dyn` `ty` binds the associated type `name` of `trait_` to.
fn dyn_binding(ctxt: &GlobalCtxt<'_>, ty: Ty, trait_: DefId, name: &str) -> Option<Ty> {
    let TyKind::Dyn(_, bindings, ..) = ctxt.tcx().kind(ty) else {
        return None;
    };
    let pkg = ctxt.pkg();
    bindings.iter().find_map(|&(assoc, value)| {
        let data = pkg.def(assoc);
        (data.name.as_str() == name && data.parent == Some(trait_)).then_some(value)
    })
}

/// Whether `one` and `other` may be one type for some value of the parameters in them.
/// It says yes of two that differ only inside.
#[must_use]
pub fn may_equal(tcx: &TyCtxt<'_>, one: Ty, other: Ty) -> bool {
    let erased = |ty: Ty| crate::impls::Erase.fold_ty(tcx, ty);
    if erased(one) == erased(other) {
        return true;
    }
    let open = |ty: Ty| {
        let flags = TyFlags::PARAM | TyFlags::PROJECTION | TyFlags::INFER;
        tcx.flags(ty).intersects(flags)
    };
    if !open(one) && !open(other) {
        return false;
    }
    let unknown = |kind: &TyKind| {
        matches!(
            kind,
            TyKind::Param(..) | TyKind::Projection { .. } | TyKind::Opaque(..) | TyKind::Infer(..)
        )
    };
    match (tcx.kind(one), tcx.kind(other)) {
        (one, other) if unknown(&one) || unknown(&other) => true,
        (TyKind::Adt(one, _), TyKind::Adt(other, _)) => one == other,
        (one, other) => std::mem::discriminant(&one) == std::mem::discriminant(&other),
    }
}

/// Whether two references name one trait at the same arguments, up to lifetimes:
/// `Put<i32>` and `Put<String>` each have their methods.
pub fn same_trait(ctxt: &GlobalCtxt<'_>, one: &TraitRef, other: &TraitRef) -> bool {
    let erased = |ty: Ty| crate::impls::Erase.fold_ty(ctxt.tcx(), ty);
    one.trait_ == other.trait_
        && (one.substs.tys().zip(other.substs.tys())).all(|(a, b)| erased(a) == erased(b))
}

/// The methods a vtable for `reference` holds, in slot order: the trait's
/// own in declaration order, then each supertrait's, each with the trait
/// reference it belongs to. A method a vtable cannot hold (a provided one
/// taking `self` by value or generic) is left out.
pub fn object_methods(ctxt: &GlobalCtxt<'_>, reference: &TraitRef) -> Vec<(TraitRef, DefId)> {
    let pkg = ctxt.pkg();
    let mut out = Vec::new();
    let mut seen: Vec<TraitRef> = Vec::new();
    for bound in crate::check::elaborate(ctxt, vec![reference.clone()]) {
        if seen.iter().any(|one| same_trait(ctxt, one, &bound)) {
            continue;
        }
        seen.push(bound.clone());
        for &child in pkg.children(bound.trait_) {
            if pkg.def(child).kind == DefKind::AssocFn && crate::check::dispatchable(ctxt, child) {
                out.push((bound.clone(), child));
            }
        }
    }
    out
}

/// Where in a type a part sits: which way its lifetimes may move.
#[derive(Clone, Copy, PartialEq)]
enum Pos {
    Co,
    Contra,
    Inv,
}

/// Every region a type holds. A nested `fn` pointer's parameters may
/// grow to `'static`, so they do not count where the type is variant in them.
fn regions_of(ctxt: &GlobalCtxt<'_>, tys: Vec<Ty>, at: Pos) -> Vec<Region> {
    let tcx = ctxt.tcx();
    let mut found = Vec::new();
    // Whether the part is right behind a reference, too.
    let mut stack: Vec<(Ty, Pos, bool)> = tys.into_iter().map(|ty| (ty, at, false)).collect();
    while let Some((ty, pos, behind)) = stack.pop() {
        let mut regions = Vec::new();
        let mut inner = pos;
        match tcx.kind(ty) {
            TyKind::FnPtr(inputs, output) => {
                let flipped = match pos {
                    Pos::Co => Pos::Contra,
                    Pos::Contra => Pos::Co,
                    Pos::Inv => Pos::Inv,
                };
                stack.extend(inputs.into_iter().map(|ty| (ty, flipped, false)));
                stack.push((output, pos, false));
                continue;
            }
            TyKind::Ref(region, mutability, _) => {
                regions.push(region);
                if mutability.is_mut() {
                    inner = Pos::Inv;
                }
            }
            TyKind::Dyn(refs, _, region) => {
                inner = Pos::Inv;
                let names = |name: &str| refs.iter().any(|r| ctxt.is_lang(r.trait_, name));
                let closure = names("Fn") || names("FnMut") || names("FnOnce");
                if closure && !behind && region != Region::Static {
                    regions.push(Region::UNNAMED);
                }
            }
            TyKind::Tuple(_) | TyKind::Array(..) | TyKind::Slice(_) => {}
            kind => {
                if !matches!(kind, TyKind::Adt(id, _) if !crate::method_regions::invariant(ctxt, id))
                {
                    inner = Pos::Inv;
                }
                if let TyKind::Adt(_, substs)
                | TyKind::FnDef(_, substs)
                | TyKind::Closure(_, substs)
                | TyKind::Opaque(_, _, substs)
                | TyKind::Projection { substs, .. } = kind
                {
                    regions.extend(substs.0.iter().filter_map(|arg| match arg {
                        GenericArg::Region(region) => Some(*region),
                        GenericArg::Ty(_) => None,
                    }));
                    // An ADT's own lifetimes vary as its type arguments do.
                    if inner != Pos::Contra {
                        found.append(&mut regions);
                    }
                }
            }
        }
        if pos != Pos::Contra {
            found.append(&mut regions);
        }
        let behind = matches!(tcx.kind_ref(ty), TyKind::Ref(..) | TyKind::Ptr(..));
        stack.extend(ty.walk(tcx).map(|ty| (ty, inner, behind)));
    }
    found
}

/// Whether the language's own rules make `ty` a `Copy` type.
///
/// An ADT is `Copy` only when it has an `impl Copy` of its own, which
/// coherence (`E0725`) allows for a local type and refuses for any other.
pub fn is_copy(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    is_copy_in(ctxt, ty, &[])
}

/// The types `owner`'s bounds make `Copy` (`T: Copy`, a supertrait's
/// `Copy`, an impl's bounds), for [`is_copy_in`].
pub fn copy_params(ctxt: &GlobalCtxt<'_>, owner: DefId) -> Vec<Ty> {
    let Some(copy_trait) = probe::named(ctxt, "Copy", DefKind::Trait) else {
        return Vec::new();
    };
    crate::check::param_env(ctxt, owner)
        .into_iter()
        .filter(|bound| bound.trait_ == copy_trait)
        .map(|bound| bound.self_ty)
        .collect()
}

/// [`is_copy`], also taking each of `copies` (see [`copy_params`]) as `Copy`.
pub fn is_copy_in(ctxt: &GlobalCtxt<'_>, ty: Ty, copies: &[Ty]) -> bool {
    is_copy_cx(
        ctxt,
        ty,
        &CopyCx {
            copies,
            env: &[],
            lit: None,
            pending: None,
        },
    )
}

/// What a `Copy` question is asked under: the types the caller's bounds
/// make `Copy`, those bounds whole (an impl's `where T: Tr` is answered from
/// them), and the type rustc gives a literal variable (`i32`, `f64`).
#[derive(Clone, Copy)]
pub struct CopyCx<'x> {
    pub copies: &'x [Ty],
    pub env: &'x [TraitRef],
    pub lit: Option<&'x dyn Fn(Ty) -> Option<Ty>>,
    /// Where a matched impl's `(literal variable, the type it must be)` pairs
    /// go, for the caller to unify once the answer is `true`.
    pub pending: Option<&'x std::cell::RefCell<Vec<(Ty, Ty)>>>,
}

/// What [`bind_pattern`] sets aside: projections to normalize once the impl's
/// parameters are bound, and literal variables the impl's types decide.
struct Deferred<'x> {
    proj: Vec<(Ty, Ty)>,
    lits: Vec<(Ty, Ty)>,
    /// The type of a literal variable of the caller's.
    lit: Option<&'x dyn Fn(Ty) -> Option<Ty>>,
}

/// The types `env` makes `Copy`.
pub fn copy_env_tys(ctxt: &GlobalCtxt<'_>, env: &[TraitRef]) -> Vec<Ty> {
    let Some(copy_trait) = probe::named(ctxt, "Copy", DefKind::Trait) else {
        return Vec::new();
    };
    env.iter()
        .filter(|bound| bound.trait_ == copy_trait)
        .map(|bound| bound.self_ty)
        .collect()
}

/// [`is_copy_in`] under a whole [`CopyCx`].
pub fn is_copy_cx(ctxt: &GlobalCtxt<'_>, ty: Ty, cx: &CopyCx<'_>) -> bool {
    let tcx = ctxt.tcx();
    let copies = cx.copies;
    if copies.contains(&ty) {
        return true;
    }
    // Only answers that hold without bounds are memoized.
    let memo = |compute: &dyn Fn() -> bool| {
        if copies.is_empty() && cx.env.is_empty() && cx.lit.is_none() {
            let mut asked = false;
            let is_copy = tcx.memo(ty, Memo::IsCopy, || {
                asked = true;
                let _keeping = ctxt.keep("Copy", ty);
                compute()
            });
            // std's types may come with their answers, from before anything was recorded.
            if !asked && (ctxt.pkg().reads()).is_some_and(|reads| !reads.replays("Copy", ty)) {
                let _keeping = ctxt.keep("Copy", ty);
                compute();
            }
            is_copy
        } else {
            compute()
        }
    };
    match tcx.kind_ref(ty) {
        TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Bool
        | TyKind::Char
        | TyKind::Unit
        | TyKind::Never => true,
        TyKind::Ref(_, Mutability::Not, _) => true,
        TyKind::Ptr(_, _) | TyKind::FnPtr(..) | TyKind::FnDef(..) => true,
        // An error type is already reported; treating it as `Copy` keeps one
        // fault from turning every read of it into a move.
        TyKind::Error => true,
        TyKind::Tuple(items) => memo(&|| items.iter().all(|&item| is_copy_cx(ctxt, item, cx))),
        TyKind::Array(item, _) => is_copy_cx(ctxt, *item, cx),
        // A closure is `Copy` when its environment is: a capture by
        // value of a non-`Copy` type, or by `&mut`, is not. Not memoized: the
        // environment's own types settle later than the closure's type does.
        TyKind::Closure(_, substs) => substs.ty(0).is_none_or(|env| is_copy_cx(ctxt, env, cx)),
        TyKind::Adt(def, _) => memo(&|| has_copy_impl(ctxt, *def, ty, cx)),
        TyKind::Infer(_) => cx.lit.is_some_and(|lit| lit(ty).is_some()),
        TyKind::Projection { trait_, name, .. } => declared_copy(ctxt, *trait_, *name),
        // `-> impl Copy`, or a trait that needs it.
        TyKind::Opaque(def, index, substs) => {
            let bounds = ctxt.opaque_bounds(*def, *index, substs).traits;
            // The bounds have the lifetimes of the function.
            let is_it = |bound: &TraitRef| crate::global::same_opaque(tcx, bound.self_ty, ty);
            (crate::check::elaborate(ctxt, bounds).iter())
                .any(|bound| ctxt.lang_name(bound.trait_) == Some("Copy") && is_it(bound))
        }
        _ => false,
    }
}

/// Whether the associated type `name` of `trait_` is `Copy` in every impl: the trait
/// declares it `type Name: Copy`, or with a trait that needs it.
fn declared_copy(ctxt: &GlobalCtxt<'_>, trait_: DefId, name: Symbol) -> bool {
    let pkg = ctxt.pkg();
    let item = (pkg.children(trait_).iter().copied()).find(|&item| {
        let data = pkg.def(item);
        data.kind == DefKind::AssocType && data.name == name
    });
    let bounds = item.map_or(&[][..], |item| ctxt.predicates_of(item));
    let is_it = |ty: Ty| {
        matches!(ctxt.tcx().kind_ref(ty),
            TyKind::Projection { trait_: of, name: own, .. } if (*of, *own) == (trait_, name))
    };
    !bounds.is_empty()
        && (crate::check::elaborate(ctxt, bounds.to_vec()).iter())
            .any(|bound| ctxt.lang_name(bound.trait_) == Some("Copy") && is_it(bound.self_ty))
}

/// Whether `ty`, an `adt`, has a `Copy` impl whose `Copy` bounds its type
/// arguments meet.
fn has_copy_impl(ctxt: &GlobalCtxt<'_>, adt: DefId, ty: Ty, cx: &CopyCx<'_>) -> bool {
    let Some(copy_trait) = probe::named(ctxt, "Copy", DefKind::Trait) else {
        return false;
    };
    ctxt.impls_of_trait_for(copy_trait, adt)
        .iter()
        .any(|&impl_| match_impl(ctxt, impl_, ty, cx, &mut Vec::new()).is_some())
}

/// Puts for each literal variable the type rustc gives it, noted in `lits`.
struct FillLits<'x> {
    lit: Option<&'x dyn Fn(Ty) -> Option<Ty>>,
    lits: &'x mut Vec<(Ty, Ty)>,
}

impl shiba_types::Folder for FillLits<'_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        match (tcx.kind_ref(ty), self.lit) {
            (TyKind::Infer(_), Some(lit)) => {
                let Some(given) = lit(ty) else { return ty };
                self.lits.push((ty, given));
                given
            }
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }
}

/// The one matcher. Binds an impl's parameters to `ty`'s arguments
/// ([`bind_pattern`]) and asks its predicates at them, so `has_copy_impl` and
/// the `'static` demand ([`copy_static_in`]) cannot disagree about whether an
/// impl applies. `cx` carries the caller's bounds: a `Copy` bound is answered
/// with `is_copy_cx`, any other from `cx.env`. A `T: 'static` bound is a region
/// constraint, pushed to `regions`.
fn match_impl(
    ctxt: &GlobalCtxt<'_>,
    impl_: DefId,
    ty: Ty,
    cx: &CopyCx<'_>,
    regions: &mut Vec<Region>,
) -> Option<FxHashMap<u32, Vec<Ty>>> {
    let tcx = ctxt.tcx();
    let trait_ref = ctxt.impl_trait_ref(impl_)?;
    let mut bound: FxHashMap<u32, Vec<Ty>> = FxHashMap::default();
    let mut rb = FxHashMap::default();
    let mut defer = Deferred {
        proj: Vec::new(),
        lits: Vec::new(),
        lit: cx.lit,
    };
    if !bind_pattern(
        tcx,
        trait_ref.self_ty,
        ty,
        &mut bound,
        &mut rb,
        false,
        &mut defer,
    ) {
        return None;
    }
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    let substs = impl_substs(ctxt, impl_, &bound);
    // A projection in the impl's type is normalized at the bound arguments,
    // then compared (a `Wq<T, <T as Pa>::A>` at `Wq<u8, u16>`).
    for (pattern, actual) in defer.proj {
        let pattern = solver.normalize(substs.subst(tcx, pattern), cx.env);
        let actual = solver.normalize(actual, cx.env);
        if !same_up_to_regions(tcx, pattern, actual) {
            return None;
        }
    }
    let mut lits = std::mem::take(&mut defer.lits);
    let static_ = probe::named(ctxt, "Static", DefKind::Trait);
    let copy_trait = probe::named(ctxt, "Copy", DefKind::Trait);
    for original in ctxt.predicates_of(impl_) {
        // `T: 'static` is a region constraint on every occurrence, not a gate.
        // The unsubstituted predicate names the parameter.
        if static_.is_some() && Some(original.trait_) == static_ {
            if let TyKind::Param(index, _) = tcx.kind(original.self_ty) {
                for &arg in bound.get(&index).into_iter().flatten() {
                    all_regions(tcx, arg, regions);
                }
            }
            continue;
        }
        if copy_trait.is_some() && Some(original.trait_) == copy_trait {
            // `I::Item: Copy` at `I = G` asks `i64: Copy`. `solver`'s
            // own context knows no caller's inference variables.
            let self_ty = substs.subst(tcx, original.self_ty);
            let self_ty = if self_ty.has_infer(tcx) {
                self_ty
            } else {
                solver.normalize(self_ty, cx.env)
            };
            if !is_copy_cx(ctxt, self_ty, cx) {
                return None;
            }
            continue;
        }
        // The predicate's own type arguments count: `T: Tr<i32>` is not `T: Tr`.
        // `solver` knows no variable of the caller's: a literal is its type,
        // and any other leaves the bound open.
        let mut fill = FillLits {
            lit: cx.lit,
            lits: &mut lits,
        };
        let predicate = solver.substitute(original, &substs);
        let predicate = shiba_types::Folder::fold_trait_ref(&mut fill, tcx, predicate);
        let open =
            predicate.self_ty.has_infer(tcx) || predicate.substs.tys().any(|ty| ty.has_infer(tcx));
        if open || solver.select(&predicate, cx.env).is_err() {
            return None;
        }
    }
    // The implicit `T: Sized` is in no `predicates_of`. The language has no
    // `?Sized`, so a parameter that is only ever a direct argument of an ADT
    // (`PhantomData<T>`) is left to that ADT; one under a pointer, a slice or
    // a tuple must be `Sized` (as in `PhantomData<str>`).
    let sized = probe::named(ctxt, "Sized", DefKind::Trait)?;
    let generics = ctxt.generics_of(impl_);
    let mut needs = Vec::new();
    sized_params(tcx, trait_ref.self_ty, &mut needs);
    for index in 0..generics.params.len() {
        let key = generics.offset + index as u32;
        if generics.params[index].is_const || !needs.contains(&key) {
            continue;
        }
        if let Some(arg) = bound.get(&key) {
            // Whatever a variable stands for, the type around it is as sized.
            let is_sized = match tcx.kind(arg[0]) {
                TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..) => false,
                _ => arg[0].has_infer(tcx) || solver.holds(sized, arg[0], cx.env),
            };
            if !is_sized {
                return None;
            }
        }
    }
    if let Some(pending) = cx.pending {
        pending.borrow_mut().extend(lits);
    }
    Some(bound)
}

/// The parameters `pattern` mentions anywhere but as a direct ADT argument.
fn sized_params(tcx: &TyCtxt<'_>, pattern: Ty, out: &mut Vec<u32>) {
    let mut stack = vec![pattern];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Param(index, _) => out.push(index),
            TyKind::Adt(_, substs) => {
                stack.extend(
                    substs
                        .tys()
                        .filter(|&t| !matches!(tcx.kind_ref(t), TyKind::Param(..))),
                );
            }
            _ => stack.extend(ty.walk(tcx)),
        }
    }
}

/// Whether two types are the same once their regions are ignored, so
/// `impl Copy for Pin<'static>` answers for a `Pin<'a>`. The `'static` such an
/// impl demands is checked where the copy happens, by borrowck.
fn same_up_to_regions(tcx: &TyCtxt<'_>, a: Ty, b: Ty) -> bool {
    same_up_to_regions_in(tcx, a, b, false)
}

/// [`same_up_to_regions`], with `binder` set once the walk is inside a `fn`
/// pointer, where an elided region is higher-ranked rather than merely unnamed.
fn same_up_to_regions_in(tcx: &TyCtxt<'_>, a: Ty, b: Ty, binder: bool) -> bool {
    same_up_to_regions_bound(tcx, a, b, binder, &mut FxHashMap::default())
}

/// [`same_up_to_regions_in`], recording what each impl lifetime parameter bound
/// to: inside one `fn` pointer every occurrence of it is the same
/// instantiation.
fn same_up_to_regions_bound(
    tcx: &TyCtxt<'_>,
    a: Ty,
    b: Ty,
    binder: bool,
    bound: &mut FxHashMap<u32, Region>,
) -> bool {
    // No `a == b` shortcut: two identical `&'a str` still have to *record* what
    // the impl's `'a` bound to, or a second occurrence escapes the check (r9).
    match (tcx.kind_ref(a), tcx.kind_ref(b)) {
        (&TyKind::Ref(ra, m, x), &TyKind::Ref(rb, n, y)) => {
            regions_agree(ra, rb, binder, bound)
                && m == n
                && same_up_to_regions_bound(tcx, x, y, binder, bound)
        }
        (&TyKind::Ptr(m, x), &TyKind::Ptr(n, y)) => {
            m == n && same_up_to_regions_bound(tcx, x, y, binder, bound)
        }
        (&TyKind::Slice(x), &TyKind::Slice(y)) => {
            same_up_to_regions_bound(tcx, x, y, binder, bound)
        }
        (&TyKind::Array(x, nx), &TyKind::Array(y, ny)) => {
            consts_agree(tcx, nx, ny) && same_up_to_regions_bound(tcx, x, y, binder, bound)
        }
        // A `fn` pointer is `Copy` and rustc does collect a `'static` written
        // inside one: `impl Copy for W<fn(Pin<'static>)>` demands it of a
        // `W<fn(Pin<'a>)>`. An *elided* one is higher-ranked and
        // matches nothing — `regions_agree` decides, from here in.
        // Only the region *scope* restarts: an impl's `'a` is the same `'a`
        // inside a `fn` pointer and outside it, so `bound` carries
        // through.
        (TyKind::FnPtr(xs, xo), TyKind::FnPtr(ys, yo)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(&x, &y)| same_up_to_regions_bound(tcx, x, y, true, bound))
                && same_up_to_regions_bound(tcx, *xo, *yo, true, bound)
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(&x, &y)| same_up_to_regions_bound(tcx, x, y, binder, bound))
        }
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => {
            x == y
                && xs.0.len() == ys.0.len()
                && xs
                    .0
                    .iter()
                    .zip(ys.0.iter())
                    .all(|(left, right)| match (left, right) {
                        (GenericArg::Ty(a), GenericArg::Ty(b)) => {
                            same_up_to_regions_bound(tcx, *a, *b, binder, bound)
                        }
                        (GenericArg::Region(a), GenericArg::Region(b)) => {
                            regions_agree(*a, *b, binder, bound)
                        }
                        _ => false,
                    })
        }
        // A `dyn`'s own object lifetime is part of the type, and
        // `ty.walk` never yields it. So are its associated-type
        // bindings — `dyn It<Item = u8>` is not `dyn It<Item = u16>`.
        (TyKind::Dyn(xs, xb, region), TyKind::Dyn(ys, yb, other)) => {
            regions_agree(*region, *other, binder, bound)
                && xs.len() == ys.len()
                && xs.iter().zip(ys).all(|(x, y)| {
                    x.trait_ == y.trait_
                        && x.substs.0.len() == y.substs.0.len()
                        && x.substs
                            .0
                            .iter()
                            .zip(y.substs.0.iter())
                            .all(|(a, b)| match (a, b) {
                                (GenericArg::Ty(a), GenericArg::Ty(b)) => {
                                    same_up_to_regions_bound(tcx, *a, *b, binder, bound)
                                }
                                (GenericArg::Region(a), GenericArg::Region(b)) => {
                                    regions_agree(*a, *b, binder, bound)
                                }
                                _ => false,
                            })
                })
                && xb.len() == yb.len()
                && xb.iter().zip(yb).all(|(&(def, x), &(other, y))| {
                    def == other && same_up_to_regions_bound(tcx, x, y, binder, bound)
                })
        }
        _ => a == b,
    }
}

/// Whether a region the impl wrote may answer for one at the use site. Outside
/// a `fn` pointer every region is erased — `impl Copy for Pin<'static>` is what
/// makes a `Pin<'a>` value copy. Inside one an elided region is higher-ranked
/// (`for<'x>`), so no written region answers for it and it answers for none;
/// outside a binder an elided region is merely unnamed, which
/// is what a `&str` parameter has.
fn regions_agree(
    written: Region,
    at_use: Region,
    binder: bool,
    bound: &mut FxHashMap<u32, Region>,
) -> bool {
    // An impl's own lifetime parameter binds once, and every occurrence of it
    // must agree — inside a `fn` pointer and outside one: `impl<'a> Copy for
    // C<(P<'a>, P<'a>)>` is not `Copy` at `C<(P<'static>, P<'b>)>`.
    // A `'static` the impl *wrote* is not a parameter: it is a demand borrowck
    // makes at the copy, so outside a binder it stays the wildcard it always
    // was.
    if let Region::Param(index) = written {
        // An elided region inside a `fn` pointer is higher-ranked (`for<'x>`),
        // so no instance covers it.
        if binder && matches!(at_use, Region::Erased) {
            return false;
        }
        if let Some(&first) = bound.get(&index) {
            return first == at_use
                || matches!(first, Region::Infer(_))
                || matches!(at_use, Region::Infer(_));
        }
        bound.insert(index, at_use);
        return true;
    }
    if !binder {
        return true;
    }
    match (written, at_use) {
        (Region::Erased, Region::Erased) => true,
        (Region::Erased, _) | (_, Region::Erased) => false,
        (_, Region::Infer(_)) => true,
        _ => written == at_use,
    }
}

/// Whether two use-site array lengths can be the same: equal, or one is not
/// yet known. An impl's own const parameter is bound by [`bind_pattern`].
fn consts_agree(tcx: &TyCtxt<'_>, a: Ty, b: Ty) -> bool {
    a == b
        || matches!(
            (tcx.kind_ref(a), tcx.kind(b)),
            (TyKind::Infer(_), _) | (_, TyKind::Infer(_))
        )
}

/// Every region `ty` mentions, for a `T: 'static` bound: that bound says all of
/// them outlive `'static`.
fn all_regions(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Region>) {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, inner) => {
                if matches!(region, Region::Infer(_) | Region::Param(_)) {
                    out.push(region);
                }
                stack.push(inner);
            }
            // `walk` yields only the type arguments, so a region nested in an
            // ADT — `W<W2<'a>>` — would never be collected, and a
            // `dyn`'s own object lifetime is in no walk at all.
            TyKind::Dyn(refs, _, region) => {
                if matches!(region, Region::Infer(_) | Region::Param(_)) {
                    out.push(region);
                }
                for reference in refs {
                    stack.push(reference.self_ty);
                    for arg in &reference.substs.0 {
                        if let GenericArg::Ty(ty) = arg {
                            stack.push(*ty);
                        }
                    }
                }
            }
            TyKind::Adt(_, substs)
            | TyKind::FnDef(_, substs)
            | TyKind::Closure(_, substs)
            | TyKind::Opaque(_, _, substs)
            | TyKind::Projection { substs, .. } => {
                for arg in &substs.0 {
                    match arg {
                        GenericArg::Ty(ty) => stack.push(*ty),
                        GenericArg::Region(region) => {
                            if matches!(region, Region::Infer(_) | Region::Param(_)) {
                                out.push(*region);
                            }
                        }
                    }
                }
            }
            _ => stack.extend(ty.walk(tcx)),
        }
    }
}

/// The regions a `Copy` impl demands be `'static` for `ty`, empty when
/// no `Copy` impl writes `'static`. `impl Copy for Pin<'static>` makes a
/// `Pin<'a>` copy only when `'a` is `'static`, which rustc reports as a plain
/// lifetime error; borrowck checks it at each copy.
pub fn copy_static_regions(ctxt: &GlobalCtxt<'_>, ty: Ty, env: &[TraitRef]) -> Vec<Region> {
    let mut out = Vec::new();
    let copies = copy_env_tys(ctxt, env);
    copy_static_in(
        ctxt,
        ty,
        &CopyCx {
            copies: &copies,
            env,
            lit: None,
            pending: None,
        },
        &mut out,
    );
    out
}

/// [`copy_static_regions`], descending the way `is_copy` does: a tuple or an
/// array is `Copy` only through its parts, and an ADT only through the
/// arguments its own `Copy` impl bounds `Copy` — so those parts carry the
/// `'static` demand, and only those.
fn copy_static_in(ctxt: &GlobalCtxt<'_>, ty: Ty, cx: &CopyCx<'_>, out: &mut Vec<Region>) {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Tuple(items) => {
            for item in items {
                copy_static_in(ctxt, item, cx, out);
            }
        }
        TyKind::Array(item, _) => copy_static_in(ctxt, item, cx, out),
        TyKind::Adt(adt, _) => {
            let Some(copy_trait) = probe::named(ctxt, "Copy", DefKind::Trait) else {
                return;
            };
            for &impl_ in ctxt.impls_of_trait_for(copy_trait, adt) {
                let Some(trait_ref) = ctxt.impl_trait_ref(impl_) else {
                    continue;
                };
                let Some(bound) = match_impl(ctxt, impl_, ty, cx, out) else {
                    continue;
                };
                static_regions(tcx, trait_ref.self_ty, ty, out);
                // `impl<T> Copy for PhantomData<T>` demands nothing of `T`;
                // `impl<A, B> Copy for Pair<A, B> where A: Copy` only of `A`.
                // `Option<Pin<'a>>` is `Copy` through `impl<T: Copy>`, so the
                // demand comes from the argument the impl bounds — wherever in
                // its self type that argument sits, and at *every* occurrence of
                // it: `W<(T, T)>` against `W<(Pin<'static>, Pin<'a>)>` must
                // demand `'a`, which only the second occurrence names.
                for predicate in ctxt.predicates_of(impl_) {
                    if predicate.trait_ != copy_trait {
                        continue;
                    }
                    let TyKind::Param(index, _) = tcx.kind(predicate.self_ty) else {
                        continue;
                    };
                    for &arg in bound.get(&index).into_iter().flatten() {
                        copy_static_in(ctxt, arg, cx, out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The arguments an impl is instantiated at, for asking the solver whether its
/// predicates hold: the first occurrence of each bound parameter, an error type
/// for one the pattern does not bind. Regions are irrelevant to those
/// predicates, so they are erased.
fn impl_substs(ctxt: &GlobalCtxt<'_>, impl_: DefId, bound: &FxHashMap<u32, Vec<Ty>>) -> Substs {
    let tcx = ctxt.tcx();
    let generics = ctxt.generics_of(impl_);
    let mut args = Vec::with_capacity(generics.lifetimes.len() + generics.params.len());
    for _ in 0..generics.lifetimes.len() {
        args.push(GenericArg::Region(Region::Erased));
    }
    for index in 0..generics.params.len() {
        let ty = bound
            .get(&(generics.offset + index as u32))
            .map_or_else(|| tcx.error(), |occurrences| occurrences[0]);
        args.push(GenericArg::Ty(ty));
    }
    Substs::new(args)
}

/// Bind an impl's self type `pattern` against a use-site type, one entry per
/// impl parameter — every occurrence of it — or `false` when the impl does not
/// apply. Regions are the wildcard `impl Copy for Pin<'static>` needs;
/// everything else must agree — an array's length, a pointer's mutability, and
/// a repeated parameter's other occurrences, which [`same_up_to_regions`] alone
/// cannot see.
fn bind_pattern(
    tcx: &TyCtxt<'_>,
    pattern: Ty,
    ty: Ty,
    bound: &mut FxHashMap<u32, Vec<Ty>>,
    rb: &mut FxHashMap<u32, Region>,
    binder: bool,
    defer: &mut Deferred<'_>,
) -> bool {
    // No `pattern == ty` shortcut: an impl's `'a` must still be recorded in
    // `rb`, and a parameter still bound in `bound`.
    let rec = |x, y, bound: &mut FxHashMap<u32, Vec<Ty>>, rb: &mut _, binder, defer: &mut _| {
        bind_pattern(tcx, x, y, bound, rb, binder, defer)
    };
    let args = |xs: &Substs,
                ys: &Substs,
                bound: &mut FxHashMap<u32, Vec<Ty>>,
                rb: &mut _,
                binder,
                defer: &mut _| {
        xs.0.len() == ys.0.len()
            && xs.0.iter().zip(ys.0.iter()).all(|(l, r)| match (l, r) {
                (GenericArg::Ty(x), GenericArg::Ty(y)) => rec(*x, *y, bound, rb, binder, defer),
                (GenericArg::Region(x), GenericArg::Region(y)) => regions_agree(*x, *y, binder, rb),
                _ => false,
            })
    };
    match (tcx.kind(pattern), tcx.kind(ty)) {
        (TyKind::Param(index, _), _) => {
            let Some(occurrences) = bound.get_mut(&index) else {
                bound.insert(index, vec![ty]);
                return true;
            };
            // Every occurrence of one parameter must agree — up to regions,
            // since two `Pin<'a>` values carry different inference variables
            // for the same `'a`. Each is kept, because a `'static` in the first
            // occurrence says nothing about the second.
            let agrees = same_up_to_regions(tcx, occurrences[0], ty);
            if agrees {
                occurrences.push(ty);
            }
            agrees
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .into_iter()
                    .zip(ys)
                    .all(|(x, y)| rec(x, y, bound, rb, binder, defer))
        }
        // An impl's const parameter binds once, like a type parameter: every
        // occurrence must be the same length (r8 `c1`/`c2`); a written length
        // must equal the use site's (`e2`: `[T; 2]` is not `[T; M]`).
        (TyKind::Array(x, nx), TyKind::Array(y, ny)) => {
            let len = if let TyKind::Param(index, _) = tcx.kind(nx) {
                match bound.get_mut(&index) {
                    None => {
                        bound.insert(index, vec![ny]);
                        true
                    }
                    Some(occurrences) => {
                        let agrees = consts_agree(tcx, occurrences[0], ny);
                        if agrees {
                            occurrences.push(ny);
                        }
                        agrees
                    }
                }
            } else {
                consts_agree(tcx, nx, ny)
            };
            len && rec(x, y, bound, rb, binder, defer)
        }
        (TyKind::Projection { .. }, _) => {
            defer.proj.push((pattern, ty));
            true
        }
        // An unannotated literal is rustc's `i32` (`f64`) when the copy is
        // checked, not shibac's own default: a `u8` impl does not apply.
        (TyKind::Int(IntTy::I32) | TyKind::Float(FloatTy::F64), TyKind::Infer(_))
            if defer.lit.and_then(|lit| lit(ty)) == Some(pattern) =>
        {
            defer.lits.push((ty, pattern));
            true
        }
        (TyKind::Slice(x), TyKind::Slice(y)) => rec(x, y, bound, rb, binder, defer),
        (TyKind::Ptr(m, x), TyKind::Ptr(n, y)) => m == n && rec(x, y, bound, rb, binder, defer),
        // The field order is `Ref(region, mutability, ty)`.
        (TyKind::Ref(ra, m, x), TyKind::Ref(rb_, n, y)) => {
            m == n && regions_agree(ra, rb_, binder, rb) && rec(x, y, bound, rb, binder, defer)
        }
        // Inside a `fn` pointer an elided region is higher-ranked; the impl's
        // lifetime parameters keep their binding across it.
        (TyKind::FnPtr(xs, xo), TyKind::FnPtr(ys, yo)) => {
            xs.len() == ys.len()
                && xs
                    .into_iter()
                    .zip(ys)
                    .all(|(x, y)| rec(x, y, bound, rb, true, defer))
                && rec(xo, yo, bound, rb, true, defer)
        }
        (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) => {
            a == b && args(&xs, &ys, bound, rb, binder, defer)
        }
        // A `dyn`'s object lifetime, trait arguments and
        // associated-type bindings are all part of the type, and all can name
        // the impl's parameters. The trait's own `Self` is no impl parameter.
        (TyKind::Dyn(xs, xb, region), TyKind::Dyn(ys, yb, other)) => {
            regions_agree(region, other, binder, rb)
                && xs.len() == ys.len()
                && xs.iter().zip(ys).all(|(x, y)| {
                    x.trait_ == y.trait_ && args(&x.substs, &y.substs, bound, rb, binder, defer)
                })
                && xb.len() == yb.len()
                && xb.iter().zip(yb).all(|(&(def, x), (other, y))| {
                    def == other && rec(x, y, bound, rb, binder, defer)
                })
        }
        _ => pattern == ty,
    }
}

/// The `b`-side regions where `a` writes `'static`, for [`copy_static_regions`].
fn static_regions(tcx: &TyCtxt<'_>, a: Ty, b: Ty, out: &mut Vec<Region>) {
    match (tcx.kind(a), tcx.kind(b)) {
        (TyKind::Ref(region, _, x), TyKind::Ref(other, _, y)) => {
            // Only a region borrowck can constrain is a demand: an erased one is
            // elided, and inside a `fn` pointer it is higher-ranked, which no
            // `'static` instance covers — `var()` would read it as `'static` and
            // the obligation would vanish.
            if region == Region::Static && matches!(other, Region::Infer(_) | Region::Param(_)) {
                out.push(other);
            }
            static_regions(tcx, x, y, out);
        }
        (TyKind::Ptr(_, x), TyKind::Ptr(_, y)) | (TyKind::Slice(x), TyKind::Slice(y)) => {
            static_regions(tcx, x, y, out);
        }
        (TyKind::Array(x, _), TyKind::Array(y, _)) => static_regions(tcx, x, y, out),
        (TyKind::FnPtr(xs, xo), TyKind::FnPtr(ys, yo)) => {
            for (x, y) in xs.into_iter().zip(ys) {
                static_regions(tcx, x, y, out);
            }
            static_regions(tcx, xo, yo, out);
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            for (x, y) in xs.into_iter().zip(ys) {
                static_regions(tcx, x, y, out);
            }
        }
        // A `dyn`'s own object lifetime is part of the type, so
        // `impl Copy for C<*const (dyn Named + 'static)>` demands it of
        // `C<*const (dyn Named + 'b)>`.
        (TyKind::Dyn(xs, xb, region), TyKind::Dyn(ys, yb, other)) => {
            if region == Region::Static && matches!(other, Region::Infer(_) | Region::Param(_)) {
                out.push(other);
            }
            for (x, y) in xs.iter().zip(ys) {
                for (a, b) in x.substs.0.iter().zip(y.substs.0.iter()) {
                    match (a, b) {
                        (GenericArg::Ty(a), GenericArg::Ty(b)) => static_regions(tcx, *a, *b, out),
                        (GenericArg::Region(Region::Static), GenericArg::Region(b))
                            if matches!(b, Region::Infer(_) | Region::Param(_)) =>
                        {
                            out.push(*b);
                        }
                        _ => {}
                    }
                }
            }
            for (&(_, x), (_, y)) in xb.iter().zip(yb) {
                static_regions(tcx, x, y, out);
            }
        }
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y => {
            for (arg, other) in xs.0.iter().zip(ys.0.iter()) {
                match (arg, other) {
                    (GenericArg::Region(region), GenericArg::Region(other)) => {
                        if *region == Region::Static
                            && matches!(other, Region::Infer(_) | Region::Param(_))
                        {
                            out.push(*other);
                        }
                    }
                    (GenericArg::Ty(x), GenericArg::Ty(y)) => static_regions(tcx, *x, *y, out),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn builtin_if(holds: bool, kind: BuiltinImpl) -> Result<ImplSource, SelectionError> {
    if holds {
        Ok(ImplSource::Builtin(kind))
    } else {
        Err(SelectionError::NotImplemented)
    }
}

/// Check every impl against the coherence rules: `E0725` orphan, `E0119`
/// overlap, `E0117` orphan; each impl and pair `scope` visits.
pub(crate) fn coherence(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let impls = probe::impls(ctxt);
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        let Some(reference) = ctxt.impl_trait_ref(id) else {
            continue;
        };
        let name = ctxt.lang_name(reference.trait_).unwrap_or("");
        if BUILTIN_TRAITS.contains(&name) && !is_local(ctxt, reference.self_ty) && !in_std(ctxt, id)
        {
            let message = format!(
                "`{name}` is defined by the language, so `{}` cannot implement it here",
                reference.self_ty.display(ctxt.tcx())
            );
            let diag = Diagnostic::error(codes::E0725, ctxt.pkg().def(id).span, message);
            sink.emit(diag);
        }
    }
    // A `dyn` has its traits already, at the arguments it names; an impl at others would
    // apply too where a parameter turns out to be the same (rustc's E0371).
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        let Some(reference) = ctxt.impl_trait_ref(id) else {
            continue;
        };
        let self_ty = reference.self_ty;
        let TyKind::Dyn(bounds, ..) = ctxt.tcx().kind(self_ty) else {
            continue;
        };
        let bounds = bounds
            .into_iter()
            .map(|bound| TraitRef { self_ty, ..bound });
        let own = crate::check::elaborate(ctxt, bounds.collect());
        if own.iter().any(|bound| bound.trait_ == reference.trait_) {
            let message = format!(
                "`{}` implements `{}` itself, so no impl can",
                self_ty.display(ctxt.tcx()),
                ctxt.tcx().def_name(reference.trait_)
            );
            let span = ctxt.pkg().def(id).span;
            sink.emit(Diagnostic::error(codes::E0119, span, message));
        }
    }
    // rustc's orphan rule (E0117) fires on the impl itself, even
    // when no other impl overlaps it (`impl Default for Option<D>`);
    // the overlap pass below skips pairs this already reported.
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        if orphan_impl(ctxt, id) {
            let reference = ctxt.impl_trait_ref(id).expect("orphan_impl checked");
            let trait_name = ctxt.tcx().def_name(reference.trait_);
            let message = format!(
                "`{trait_name}` is not defined in this package and `{}` is not a type this package defines either, so this impl is an orphan",
                reference.self_ty.display(ctxt.tcx())
            );
            sink.emit(Diagnostic::error(
                codes::E0117,
                ctxt.pkg().def(id).span,
                message,
            ));
        }
    }
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        unsafe_impl(ctxt, id, sink);
    }
    foreign_inherent(ctxt, impls, &scope, sink);
    duplicate_inherent(ctxt, impls, &scope, sink);
    unmet_supertraits(ctxt, impls, &scope, sink);
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        crate::impl_outlives::check(ctxt, id, sink);
    }
    // Only impls of one trait can overlap: each pair is visited in the order
    // of the whole list, but only within its trait.
    let mut by_trait: FxHashMap<DefId, Vec<usize>> = FxHashMap::default();
    for (index, &id) in impls.iter().enumerate() {
        if let Some(reference) = ctxt.impl_trait_ref(id) {
            by_trait.entry(reference.trait_).or_default().push(index);
        }
    }
    // Each impl against the later ones of its trait, on the threads;
    // the diagnostics in the order of the whole list.
    // Of two impls `scope` skips, only those whose headers unify.
    let open: FxHashMap<DefId, Vec<usize>> = (by_trait.iter())
        .map(|(&trait_, same)| {
            let open = same.iter().copied().filter(|&at| scope.visits(impls[at]));
            (trait_, open.collect())
        })
        .collect();
    // The right-hand shift of a header, once per impl and not once per pair.
    let shifts: FxHashMap<DefId, Shift> = (impls.iter())
        .filter_map(|&id| Some((id, shifted_header(ctxt, ctxt.impl_trait_ref(id)?))))
        .collect();
    let overlapping = |index: usize| -> Vec<Diagnostic> {
        let left = impls[index];
        let whole = |id| (ctxt.impl_trait_ref(id)).filter(|r| !r.is_broken(ctxt.tcx()));
        let Some(a) = whole(left) else {
            return Vec::new();
        };
        let mut rights: Vec<DefId> = if scope.visits(left) {
            let same = &by_trait[&a.trait_];
            same[same.partition_point(|&at| at <= index)..]
                .iter()
                .map(|&at| impls[at])
                .collect()
        } else {
            let open = &open[&a.trait_];
            let later = open[open.partition_point(|&at| at <= index)..].iter();
            let fixed = scope.overlapping(left).iter().copied();
            let mut rights: Vec<DefId> = (later.map(|&at| impls[at]))
                .chain(fixed.filter(|&right| !scope.visits(right)))
                .collect();
            rights.sort_unstable_by_key(|id| id.index);
            rights
        };
        rights.dedup();
        let mut found = Vec::new();
        let left_tys: Vec<Ty> = std::iter::once(a.self_ty).chain(a.substs.tys()).collect();
        let left_resolved = overlap::Resolved::new();
        let infcx = InferCtxt::new(ctxt.tcx());
        let closures = FxHashMap::default();
        let solver = Solver::new(ctxt, &infcx, &closures).with_rust_sizes();
        for right in rights {
            let Some(b) = whole(right) else {
                continue;
            };
            let shift = &shifts[&right];
            let is_one = if let Some(bindings) = overlaps(ctxt, a, b, shift) {
                !(bound_excludes(ctxt, left, b.self_ty)
                    || bound_excludes(ctxt, right, a.self_ty)
                    || binding_excludes(ctxt, left, 0, &bindings)
                    || binding_excludes(ctxt, right, RIGHT, &bindings)
                    || settled_where_excludes(ctxt, left, 0, &bindings, b.self_ty)
                    || settled_where_excludes(ctxt, right, RIGHT, &bindings, a.self_ty))
            } else {
                let left = overlap::Side {
                    id: left,
                    offset: 0,
                    tys: &left_tys,
                    resolved: &left_resolved,
                };
                let right = overlap::Side {
                    id: right,
                    offset: RIGHT,
                    tys: &shift.tys,
                    resolved: &shift.resolved,
                };
                overlap::has_example(ctxt, &solver, &left, &right)
            };
            if !is_one {
                continue;
            }
            let trait_name = ctxt.tcx().def_name(a.trait_);
            let message = format!(
                "two impls of `{trait_name}` could both apply to `{}`",
                a.self_ty.display(ctxt.tcx())
            );
            // An orphan impl (E0117) is reported on its own above;
            // every other overlap is rustc's E0119.
            if orphan_side(ctxt, &scope, left, right).is_some() {
                continue;
            }
            let diag = Diagnostic::error(codes::E0119, ctxt.pkg().def(right).span, message)
                .with_span(ctxt.pkg().def(left).span, "the other impl");
            found.push(diag);
        }
        found
    };
    // The impls with a pair to compare. A fixed impl with a
    // later visited impl of its trait has one, overlapping in std or not.
    let later_open = |at: usize| {
        (ctxt.impl_trait_ref(impls[at]))
            .is_some_and(|a| open[&a.trait_].last().is_some_and(|&last| last > at))
    };
    let work: Vec<usize> = (0..impls.len())
        .filter(|&at| {
            scope.visits(impls[at]) || !scope.overlapping(impls[at]).is_empty() || later_open(at)
        })
        .collect();
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(work.len().div_ceil(64))
        .max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut found: Vec<(usize, Vec<Diagnostic>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&index) = work.get(at) else {
                            return done;
                        };
                        let diags = overlapping(index);
                        if !diags.is_empty() {
                            done.push((index, diags));
                        }
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    found.sort_by_key(|(index, _)| *index);
    for diag in found.into_iter().flat_map(|(_, diags)| diags) {
        sink.emit(diag);
    }
}

/// Per impl, the later impls of its trait whose headers unify with
/// it: [`coherence`] asks every impl whether one excludes the other.
pub(crate) fn overlapping(ctxt: &GlobalCtxt<'_>) -> FxHashMap<DefId, Vec<DefId>> {
    let mut by_trait: FxHashMap<DefId, Vec<(DefId, &TraitRef, Shift)>> = FxHashMap::default();
    for &id in probe::impls(ctxt) {
        if let Some(reference) = ctxt.impl_trait_ref(id) {
            by_trait.entry(reference.trait_).or_default().push((
                id,
                reference,
                shifted_header(ctxt, reference),
            ));
        }
    }
    let mut found: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
    for same in by_trait.values() {
        for (at, &(left, a, _)) in same.iter().enumerate() {
            for (right, b, shift) in &same[at + 1..] {
                let right = *right;
                if overlaps(ctxt, a, b, shift).is_some() {
                    found.entry(left).or_default().push(right);
                }
            }
        }
    }
    found
}

/// `E0746`: an impl of an `unsafe trait` (`Send`, `Sync`) must be an
/// `unsafe impl` and only one may be; `Static` has no impls at all.
fn unsafe_impl(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let Some(reference) = ctxt.impl_trait_ref(id) else {
        return;
    };
    let pkg = ctxt.pkg();
    let Some(ItemKind::Impl(def)) = pkg.item(id) else {
        return;
    };
    let name = ctxt.tcx().def_name(reference.trait_);
    let trait_unsafe =
        matches!(pkg.item(reference.trait_), Some(ItemKind::Trait(t)) if t.is_unsafe);
    let message = if ctxt.lang_name(reference.trait_) == Some("Static") {
        format!(
            "`{name}` is decided by the compiler from what a type borrows, so no impl may claim it"
        )
    } else if trait_unsafe && !def.is_unsafe {
        format!("`{name}` is an `unsafe trait`, so implementing it needs `unsafe impl`, a promise the compiler cannot check")
    } else if !trait_unsafe && def.is_unsafe {
        format!("`{name}` is not an `unsafe trait`, so its impl must not be `unsafe impl`")
    } else {
        return;
    };
    sink.emit(Diagnostic::error(codes::E0746, pkg.def(id).span, message));
}

/// `E0725`: an inherent impl of a type another package defines, or of
/// one that is no ADT at all (`impl Vec<i64>`, `impl (i64, i64)`).
fn foreign_inherent(
    ctxt: &GlobalCtxt<'_>,
    impls: &[DefId],
    scope: &Scope<'_>,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        if ctxt.impl_trait_ref(id).is_some() {
            continue;
        }
        let Some(ItemKind::Impl(decl)) = pkg.item(id) else {
            continue;
        };
        // std owns the language's own types and adds impls to them.
        if in_std(ctxt, id) {
            continue;
        }
        let shown = decl.self_ty.span;
        let Some(self_ty) = ctxt.type_of(id) else {
            continue;
        };
        // A self type already reported (a self-referential alias, E0701) is
        // not a second error.
        if self_ty.has_error(ctxt.tcx()) {
            continue;
        }
        let local = match ctxt.tcx().kind(self_ty) {
            // std is laid out in this package's ids, so ask `in_std` rather
            // than the package.
            TyKind::Adt(adt, _) => !in_std(ctxt, adt),
            // A local trait's object (its principal trait comes first).
            TyKind::Dyn(refs, ..) => refs.first().is_some_and(|r| !in_std(ctxt, r.trait_)),
            // A primitive, a tuple, a slice, a reference, a pointer.
            _ => false,
        };
        if local {
            continue;
        }
        let name = self_ty.display(ctxt.tcx()).to_string();
        let message = format!(
            "`{name}` is not a type this package defines, so `impl` cannot add items to it"
        );
        sink.emit(Diagnostic::error(codes::E0725, shown, message));
    }
}

/// `E0724`: one name defined by two inherent impls of a type, where
/// both impls' self types can meet (`impl G<i64>` beside `impl G<u8>` cannot).
fn duplicate_inherent(
    ctxt: &GlobalCtxt<'_>,
    impls: &[DefId],
    scope: &Scope<'_>,
    sink: &mut ErrorSink,
) {
    let pkg = ctxt.pkg();
    let mut by_adt: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        if ctxt.impl_trait_ref(id).is_some() {
            continue;
        }
        let Some(TyKind::Adt(adt, _)) = ctxt.type_of(id).map(|ty| ctxt.tcx().kind(ty)) else {
            continue;
        };
        by_adt.entry(adt).or_default().push(id);
    }
    let mut reported: FxHashSet<(DefId, Symbol)> = FxHashSet::default();
    for (_, same) in by_adt {
        for (at, &left) in same.iter().enumerate() {
            for &right in &same[at + 1..] {
                let (Some(a), Some(b)) = (ctxt.type_of(left), ctxt.type_of(right)) else {
                    continue;
                };
                if heads_clash(ctxt, a, b) {
                    continue;
                }
                let mut bindings = FxHashMap::default();
                if !unify_pattern(ctxt, a, shifted(ctxt, b), &mut bindings) {
                    continue;
                }
                for &child in pkg.children(right) {
                    let data = pkg.def(child);
                    if !matches!(
                        data.kind,
                        DefKind::AssocFn | DefKind::AssocConst | DefKind::AssocType
                    ) {
                        continue;
                    }
                    let twin = pkg
                        .children(left)
                        .iter()
                        .any(|&other| pkg.def(other).name == data.name);
                    if !twin || !reported.insert((right, data.name)) {
                        continue;
                    }
                    let message = format!(
                        "`{}` is defined twice in the inherent impls of `{}`",
                        data.name,
                        b.display(ctxt.tcx())
                    );
                    sink.emit(Diagnostic::error(codes::E0724, data.span, message));
                }
            }
        }
    }
}

/// `E0748`, `E0744`: an impl whose self type lacks a supertrait.
fn unmet_supertraits(
    ctxt: &GlobalCtxt<'_>,
    impls: &[DefId],
    scope: &Scope<'_>,
    sink: &mut ErrorSink,
) {
    let static_ = probe::named(ctxt, "Static", DefKind::Trait);
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    for &id in impls.iter().filter(|&&id| scope.visits(id)) {
        // The impl's own `?Sized` parameters are not `Sized`.
        let solver = Solver::new(ctxt, &infcx, &closures).with_owner(id);
        let Some(reference) = ctxt.impl_trait_ref(id) else {
            continue;
        };
        let self_ty = reference.self_ty;
        if self_ty.has_error(ctxt.tcx()) {
            continue;
        }
        let env = crate::check::elaborate(ctxt, ctxt.predicates_of(id).to_vec());
        let assumed = crate::check::body_bindings(ctxt, id);
        let solver_with = Solver::new(ctxt, &infcx, &closures)
            .with_owner(id)
            .with_bindings(&assumed);
        if let Some(message) = supertrait_mismatch(&solver_with, reference, &env) {
            let span = match ctxt.pkg().item(id) {
                Some(ItemKind::Impl(def)) => def.self_ty.span,
                _ => ctxt.pkg().def(id).span,
            };
            sink.emit(Diagnostic::error(codes::E0744, span, message));
            continue;
        }
        let mut bounds = crate::check::elaborate(ctxt, vec![reference.clone()]);
        // `Static` first: an impl gets one error, and its E0748 says more.
        bounds.sort_by_key(|bound| Some(bound.trait_) != static_);
        // The trait's own where-predicates, at the impl's arguments.
        let tcx = ctxt.tcx();
        let substs = crate::check::trait_substs(ctxt, reference);
        let own = crate::check::trait_where(ctxt, reference.trait_);
        let own = own.into_iter().map(|bound| TraitRef {
            trait_: bound.trait_,
            self_ty: substs.subst(tcx, bound.self_ty),
            substs: Substs::new(
                (bound.substs.tys())
                    .map(|ty| GenericArg::Ty(substs.subst(tcx, ty)))
                    .collect(),
            ),
        });
        let bounds: Vec<(TraitRef, bool)> = (own.map(|bound| (bound, true)))
            .chain(bounds.into_iter().map(|bound| (bound, false)))
            .collect();
        for (bound, is_own) in bounds {
            if !is_own && (bound.self_ty != self_ty || bound.trait_ == reference.trait_) {
                continue;
            }
            // A generic impl's other supertraits need what its bounds bind, and
            // give of associated types, to be proved.
            let name = ctxt.lang_name(bound.trait_);
            let auto = matches!(name, Some("Send" | "Sync" | "Static" | "Sized" | "Copy"));
            let found = if auto || ctxt.generics_of(id).chain_len() == 0 {
                solver.select(&bound, &env)
            } else {
                let env = crate::check::param_env(ctxt, id);
                match solver_with.select(&bound, &env) {
                    Err(SelectionError::NotImplemented) => {
                        solver_with.select(&bound, &crate::check::deep_env(ctxt, env))
                    }
                    found => found,
                }
            };
            // `impl Cb for fn(String)` where `trait Cb: Fn(u64)`: callable, but not with that.
            let is_other = solver_with.call_differs(&bound, &crate::check::param_env(ctxt, id));
            let endless = match found {
                Ok(_) if is_other => false,
                Err(SelectionError::NotImplemented) => false,
                Err(SelectionError::Overflow) => true,
                _ => continue,
            };
            let span = match ctxt.pkg().item(id) {
                Some(ItemKind::Impl(def)) => def.self_ty.span,
                _ => ctxt.pkg().def(id).span,
            };
            let code = if endless {
                codes::E0723
            } else if Some(bound.trait_) == static_ {
                codes::E0748
            } else {
                codes::E0744
            };
            let message = if endless {
                endless_bound(ctxt, &bound)
            } else if is_own {
                format!(
                    "`{}` is not `{}`, which the `where` clause of `{}` requires",
                    bound.self_ty.display(ctxt.tcx()),
                    ctxt.tcx().def_name(bound.trait_),
                    ctxt.tcx().def_name(reference.trait_)
                )
            } else {
                let wanted = if is_other {
                    bound.display(ctxt.tcx()).to_string()
                } else {
                    ctxt.tcx().def_name(bound.trait_).to_string()
                };
                format!(
                    "`{}` is not `{wanted}`, which `{}` requires of the types that implement it",
                    self_ty.display(ctxt.tcx()),
                    ctxt.tcx().def_name(reference.trait_)
                )
            };
            sink.emit(Diagnostic::error(code, span, message));
            break;
        }
    }
}

/// What to say of a bound whose search has no end.
pub(crate) fn endless_bound(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> String {
    format!(
        "`{}: {}` needs itself",
        bound.self_ty.display(ctxt.tcx()),
        bound.display(ctxt.tcx())
    )
}

/// What `reference`'s type has for an associated type that a supertrait binds
/// to another: `impl Num for B` where `trait Num: Add<Output = Self>` and the
/// sum of two `B`s is a `String`. Bodies assume the binding from `T: Num`.
fn supertrait_mismatch(
    solver: &Solver<'_, '_>,
    reference: &TraitRef,
    env: &[TraitRef],
) -> Option<String> {
    let (ctxt, tcx) = (solver.ctxt, solver.tcx());
    for bound in crate::check::elaborate(ctxt, vec![reference.clone()]) {
        let substs = crate::check::bound_substs(ctxt, &bound);
        for binding in ctxt.own_bindings(bound.trait_) {
            let data = ctxt.pkg().def(binding.assoc);
            let value = solver.normalize(substs.subst(tcx, binding.value), env);
            if let Some(want) = binding.reference(ctxt) {
                let want = solver.substitute(&want, &substs);
                let found = match solver.assoc_type_in(&want, data.name, &[], env) {
                    Some(found) => found,
                    // Reported as an unmet supertrait.
                    None if matches!(
                        solver.select(&want, env),
                        Err(SelectionError::NotImplemented)
                    ) =>
                    {
                        continue
                    }
                    // `T: Add` alone does not say what the sum is.
                    None => {
                        let mut args = vec![GenericArg::Ty(want.self_ty)];
                        args.extend(want.substs.0.iter().copied());
                        (solver.ctxt).projection(want.trait_, args, data.name)
                    }
                };
                let found = solver.normalize(found, env);
                if found == value || found.has_error(tcx) || value.has_error(tcx) {
                    continue;
                }
                return Some(format!(
                    "`{}` is `{}<{} = {}>`, but `{}` requires `{} = {}`",
                    want.self_ty.display(tcx),
                    tcx.def_name(want.trait_),
                    data.name,
                    found.display(tcx),
                    tcx.def_name(bound.trait_),
                    data.name,
                    value.display(tcx),
                ));
            }
        }
    }
    None
}

/// `E0747`: a `static` is shared by every thread, so its type must be `Sync`.
pub fn sync_statics(ctxt: &GlobalCtxt<'_>, sink: &mut ErrorSink) {
    let Some(sync) = probe::named(ctxt, "Sync", DefKind::Trait) else {
        return;
    };
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    for (id, _) in ctxt.pkg().iter_defs() {
        sync_static_with(ctxt, &solver, sync, id, sink);
    }
}

/// [`sync_statics`] for one definition.
pub(crate) fn sync_static(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let Some(sync) = probe::named(ctxt, "Sync", DefKind::Trait) else {
        return;
    };
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    sync_static_with(ctxt, &Solver::new(ctxt, &infcx, &closures), sync, id, sink);
}

fn sync_static_with(
    ctxt: &GlobalCtxt<'_>,
    solver: &Solver<'_, '_>,
    sync: DefId,
    id: DefId,
    sink: &mut ErrorSink,
) {
    let Some(ItemKind::Static(item)) = ctxt.pkg().item(id) else {
        return;
    };
    let Some(ty) = ctxt.type_of(id) else {
        return;
    };
    // Every use of a foreign static needs `unsafe`, as a `static mut`'s does.
    let foreign = ctxt.pkg().def(id).kind == DefKind::ExternStatic;
    if item.is_mut || foreign || ty.has_error(ctxt.tcx()) {
        return;
    }
    let obligation = TraitRef {
        trait_: sync,
        self_ty: ty,
        substs: Substs::empty(),
    };
    if solver.select(&obligation, &[]).is_err() {
        let message = format!(
            "`{}` is not `Sync`, so a `static` of it could be changed by two threads at once",
            ty.display(ctxt.tcx())
        );
        let span = ctxt.pkg().def(id).span;
        sink.emit(Diagnostic::error(codes::E0747, span, message));
    }
}

/// Whether `id` is defined in the `std` package, which owns the built-in traits.
pub(crate) fn in_std(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    let pkg = ctxt.pkg();
    let mut current = Some(id);
    while let Some(def) = current {
        if pkg.def(def).name.as_str() == "std" {
            return true;
        }
        current = pkg.def(def).parent;
    }
    false
}

/// Which of an overlapping pair breaks the orphan rule, if either:
/// the visited impl whose trait and fundamental type are both another
/// package's (`impl Default for Option<S>`, `From<Vec<S>> for Vec<S>`),
/// where the local type hides in a foreign argument. rustc reports the
/// orphan before the conflict whenever the pair's shared type is a
/// foreign type's instance; a pair meeting at a local type (`From<S>
/// for Box<S>`, fundamentals peel to `S`) overlaps only, so it is E0119.
/// Whether `id` is an orphan impl in rustc's sense, restricted to
/// the case this checker can settle: the trait is `std`'s and the
/// fundamental base of the self type is a `std` type, so neither is this
/// package's (the local type, if any, hides in an argument: `Option<D>`,
/// `Vec<V>`), and nor is an argument of the trait. A pair meeting at a local type (`From<S> for Box<S>`:
/// fundamentals peel to `S`) is an overlap, not an orphan.
fn orphan_impl(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    if in_std(ctxt, id) {
        return false;
    }
    let Some(reference) = ctxt.impl_trait_ref(id) else {
        return false;
    };
    if !in_std(ctxt, reference.trait_) {
        return false;
    }
    let tcx = ctxt.tcx();
    let foreign = |ty: Ty| matches!(tcx.kind(ty), TyKind::Adt(adt, _) if in_std(ctxt, adt));
    if !foreign(fundamental_base(ctxt, reference.self_ty)) {
        return false;
    }
    // `From<Own> for String` is no orphan: one of the trait's own arguments is
    // this package's, and no bare parameter comes before it.
    for ty in reference.substs.tys() {
        match tcx.kind(fundamental_base(ctxt, ty)) {
            TyKind::Adt(adt, _) if !in_std(ctxt, adt) => return false,
            TyKind::Dyn(refs, ..) if refs.iter().any(|r| !in_std(ctxt, r.trait_)) => {
                return false;
            }
            TyKind::Param(..) => return true,
            _ => {}
        }
    }
    true
}

fn orphan_side(
    ctxt: &GlobalCtxt<'_>,
    scope: &Scope<'_>,
    left: DefId,
    right: DefId,
) -> Option<DefId> {
    // Either side may be the orphan: when both sides are visited (a
    // crate-local check seeing std's impls too), picking the first visited
    // side can land on the std impl and miss the orphan.
    [left, right]
        .into_iter()
        .find(|&id| scope.visits(id) && orphan_impl(ctxt, id))
}

/// Whether an impl may implement `ty` here: only a type this package defines.
fn is_local(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let ty = match tcx.kind(ty) {
        TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => inner,
        _ => ty,
    };
    matches!(tcx.kind_ref(ty), TyKind::Adt(..))
}

/// Whether `id` is a blanket impl (`impl<I: Tr> .. for I`) whose bound on
/// its self parameter no impl of `Tr` can meet at `other`.
fn bound_excludes(ctxt: &GlobalCtxt<'_>, id: DefId, other: Ty) -> bool {
    let tcx = ctxt.tcx();
    let Some(own) = ctxt.impl_trait_ref(id) else {
        return false;
    };
    if !matches!(tcx.kind_ref(own.self_ty), TyKind::Param(..))
        || matches!(tcx.kind_ref(other), TyKind::Param(..))
    {
        return false;
    }
    ctxt.predicates_of(id)
        .iter()
        .filter(|bound| bound.self_ty == own.self_ty)
        // A negative fact separates two impls only when the language
        // cannot add the impl later. `String: Copy` does not hold today, but
        // std may add it without a breaking change, so `impl<T: Copy> Tr for T`
        // still overlaps `impl Tr for String`.
        .any(|bound| {
            may_separate(ctxt, id, bound.trait_, other) && !may_impl(ctxt, bound.trait_, other, 2)
        })
}

/// Whether `ty: trait_` failing today may separate two impls: only when the
/// package the impl is in decides the type or the trait, so no later impl can
/// make the bound hold. `String: Copy` does not hold today, but std may add it
/// without a breaking change, so a user's `impl<T: Copy> Tr for T` still
/// overlaps `impl Tr for String`. Inside std both halves are std's, so
/// std keeps the negative reasoning its own impls rely on.
fn may_separate(ctxt: &GlobalCtxt<'_>, id: DefId, trait_: DefId, ty: Ty) -> bool {
    let own = in_std(ctxt, id);
    // rustc's `#[fundamental]` traits are settled everywhere, so "`String` is
    // no `Fn()`" holds whatever std adds later and does keep two impls apart
    // (`impl<T: Fn()> Tr for T` beside `impl Tr for
    // String` stays accepted).
    if matches!(ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce")) {
        return true;
    }
    if in_std(ctxt, trait_) == own {
        return true;
    }
    match ctxt.tcx().kind(fundamental_base(ctxt, ty)) {
        TyKind::Adt(adt, _) => in_std(ctxt, adt) == own,
        _ => false,
    }
}

/// The type a locality question is really about. rustc's `#[fundamental]`
/// wrappers are as local as what they wrap, so `&L`, `&mut L` and `Box<L>`
/// belong to `L`'s package. `Vec<L>` is not fundamental and stays foreign.
fn fundamental_base(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    let tcx = ctxt.tcx();
    let std_box = ctxt.lang_item("Box");
    let mut ty = ty;
    loop {
        ty = match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => inner,
            TyKind::Adt(def, substs) if Some(def) == std_box => match substs.tys().next() {
                Some(inner) => inner,
                None => return ty,
            },
            _ => return ty,
        };
    }
}

/// Whether some impl of `trait_` may apply to `ty`: its header unifies and,
/// `depth` levels down, the bounds on the parameters it binds may hold too
/// (`&mut Vec<T>` is no `Iterator` through `impl Iterator for &mut I where
/// I: Iterator`).
fn may_impl(ctxt: &GlobalCtxt<'_>, trait_: DefId, ty: Ty, depth: u32) -> bool {
    let tcx = ctxt.tcx();
    probe::impls(ctxt).iter().any(|&candidate| {
        let Some(reference) = ctxt.impl_trait_ref(candidate) else {
            return false;
        };
        let mut bindings = FxHashMap::default();
        if reference.trait_ != trait_
            || !unify_pattern(ctxt, reference.self_ty, shifted(ctxt, ty), &mut bindings)
        {
            return false;
        }
        depth == 0
            || ctxt.predicates_of(candidate).iter().all(|bound| {
                let TyKind::Param(index, _) = tcx.kind(bound.self_ty) else {
                    return true;
                };
                match bindings.get(&index) {
                    Some(&bound_ty) if !matches!(tcx.kind_ref(bound_ty), TyKind::Param(..)) => {
                        may_impl(ctxt, bound.trait_, bound_ty, depth - 1)
                    }
                    _ => true,
                }
            })
    })
}

/// Whether `goal`, which still names parameters, may hold for some choice of
/// them: an impl's header meets it, trait arguments included, and so on for
/// its bounds, `depth` levels down. Each mention of a parameter may be any
/// type, so what is refused here holds for none; the rest may hold.
fn may_hold(ctxt: &GlobalCtxt<'_>, goal: &TraitRef, depth: u32) -> bool {
    let tcx = ctxt.tcx();
    // `unify_pattern` reads these as types of their own.
    struct Open(bool);
    impl Folder for Open {
        fn fold_ty(&mut self, tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
            self.0 |= matches!(
                tcx.kind_ref(ty),
                TyKind::Projection { .. } | TyKind::Opaque(..) | TyKind::Error | TyKind::Infer(_)
            );
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    let open = |reference: &TraitRef| {
        let mut found = Open(false);
        for ty in reference.substs.tys().chain([reference.self_ty]) {
            found.fold_ty(tcx, ty);
        }
        found.0
    };
    if depth == 0
        || BUILTIN_TRAITS.contains(&ctxt.lang_name(goal.trait_).unwrap_or(""))
        || matches!(
            tcx.kind_ref(goal.self_ty),
            TyKind::Param(..) | TyKind::Dyn(..) | TyKind::Closure(..) | TyKind::FnDef(..)
        )
        || open(goal)
    {
        return true;
    }
    probe::impls(ctxt).iter().any(|&candidate| {
        let Some(reference) = ctxt.impl_trait_ref(candidate) else {
            return false;
        };
        if reference.trait_ != goal.trait_ {
            return false;
        }
        if open(reference) {
            return true;
        }
        let mut bindings = FxHashMap::default();
        meets(tcx, reference.self_ty, goal.self_ty, &mut bindings)
            && (reference.substs.tys().zip(goal.substs.tys()))
                .all(|(pattern, ty)| meets(tcx, pattern, ty, &mut bindings))
            && (ctxt.predicates_of(candidate).iter())
                .all(|bound| may_hold(ctxt, &subst_predicate(ctxt, bound, 0, &bindings), depth - 1))
    })
}

/// Whether `pattern` and `ty` agree where neither is a parameter. `bindings`
/// gets the first type each parameter of `pattern` stands for.
fn meets(tcx: &TyCtxt<'_>, pattern: Ty, ty: Ty, bindings: &mut FxHashMap<u32, Ty>) -> bool {
    let mut all = |xs: Vec<Ty>, ys: Vec<Ty>| {
        xs.len() == ys.len() && (xs.into_iter().zip(ys)).all(|(x, y)| meets(tcx, x, y, bindings))
    };
    match (tcx.kind(pattern), tcx.kind(ty)) {
        (TyKind::Param(index, _), _) => {
            bindings.entry(index).or_insert(ty);
            true
        }
        (_, TyKind::Param(..)) => true,
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => {
            x == y && all(xs.tys().collect(), ys.tys().collect())
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => all(xs, ys),
        (TyKind::Array(x, n), TyKind::Array(y, m)) => all(vec![x, n], vec![y, m]),
        (TyKind::Slice(x), TyKind::Slice(y)) => all(vec![x], vec![y]),
        (TyKind::Ref(_, a, x), TyKind::Ref(_, b, y)) => a == b && all(vec![x], vec![y]),
        (TyKind::Ptr(a, x), TyKind::Ptr(b, y)) => a == b && all(vec![x], vec![y]),
        (x, y) => std::mem::discriminant(&x) == std::mem::discriminant(&y),
    }
}

/// The offset that keeps the right impl's parameters apart from the left's.
pub(crate) const RIGHT: u32 = 1 << 20;

/// A trait header's self type and arguments, shifted for the right of a pair.
struct Shift {
    /// The self type first.
    tys: Vec<Ty>,
    resolved: overlap::Resolved,
}

fn shifted_header(ctxt: &GlobalCtxt<'_>, reference: &TraitRef) -> Shift {
    let tys = reference.substs.tys().map(|ty| shifted(ctxt, ty));
    Shift {
        tys: (std::iter::once(shifted(ctxt, reference.self_ty)).chain(tys)).collect(),
        resolved: overlap::Resolved::new(),
    }
}

/// Two different ADTs at the head: no shift can make them unify.
fn heads_clash(ctxt: &GlobalCtxt<'_>, a: Ty, b: Ty) -> bool {
    let tcx = ctxt.tcx();
    matches!((tcx.kind_ref(a), tcx.kind_ref(b)), (TyKind::Adt(x, _), TyKind::Adt(y, _)) if x != y)
}

/// Whether `ty` names nothing that a body decides: no variable, parameter, closure or
/// opaque type. Of a `dyn` only the traits count, and of a `fn` pointer nothing.
fn is_settled(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    fn parts(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
        match tcx.kind_ref(ty) {
            TyKind::Adt(_, substs) => substs.tys().all(|ty| parts(tcx, ty)),
            TyKind::Tuple(items) => items.iter().all(|&ty| parts(tcx, ty)),
            TyKind::Array(ty, _)
            | TyKind::Slice(ty)
            | TyKind::Ptr(_, ty)
            | TyKind::Ref(_, _, ty) => parts(tcx, *ty),
            TyKind::Closure(..) | TyKind::FnDef(..) | TyKind::Opaque(..) => false,
            _ => true,
        }
    }
    let open = TyFlags::INFER | TyFlags::PARAM | TyFlags::PROJECTION | TyFlags::ERROR;
    !tcx.flags(ty).intersects(open) && parts(tcx, ty)
}

/// `ty` with a projection at its head resolved through the impls, so
/// `<u8 as As>::X` reads as the `S` it names. A projection of a parameter stays
/// as it is: its impl is unknown here, so no conclusion may be drawn from it.
fn normalized_head(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    if !matches!(ctxt.tcx().kind_ref(ty), TyKind::Projection { .. }) {
        return ty;
    }
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    let resolved = solver.normalize(ty, &[]);
    // A projection nothing resolves stays a projection, so it never unifies
    // with a concrete head: that is the conservative answer, not a clash.
    resolved
}

/// `ty` with every parameter moved past [`RIGHT`], for the right impl of a pair.
fn shifted(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    shifted_by(ctxt, ty, RIGHT)
}

/// `ty` with every parameter `by` further.
pub(crate) fn shifted_by(ctxt: &GlobalCtxt<'_>, ty: Ty, by: u32) -> Ty {
    struct Shift(u32);
    impl Folder for Shift {
        fn fold_ty(&mut self, tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
            // A parameter-free subtree is unchanged: no re-interning.
            if !ty.has_params(tcx) {
                return ty;
            }
            if let TyKind::Param(index, name) = *tcx.kind_ref(ty) {
                return tcx.intern(TyKind::Param(self.0 + index, name));
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    Shift(by).fold_ty(ctxt.tcx(), ty)
}

/// Whether the two impl headers can apply to one type.
/// The bindings that make them one header are returned.
fn overlaps(
    ctxt: &GlobalCtxt<'_>,
    left: &TraitRef,
    right: &TraitRef,
    shift: &Shift,
) -> Option<FxHashMap<u32, Ty>> {
    // `impl Tr for <u8 as As>::X` is an impl of whatever that
    // projection normalizes to, so coherence compares the normalized heads.
    // Without this a projection head never unifies with the ADT it names and
    // the pair reads as disjoint. Normalizing before the shift keeps the two
    // impls' parameter numbering apart.
    let left_self = normalized_head(ctxt, left.self_ty);
    // Millions of pairs: the shift of the usual head is made already.
    let right_self = if matches!(
        ctxt.tcx().kind_ref(right.self_ty),
        TyKind::Projection { .. }
    ) {
        shifted(ctxt, normalized_head(ctxt, right.self_ty))
    } else {
        shift.tys[0]
    };
    if heads_clash(ctxt, left_self, right_self) {
        return None;
    }
    let mut bindings = FxHashMap::default();
    // Each impl numbers its own parameters from zero, so the right one's are
    // moved past `RIGHT` first: without that, `impl<T> From<T> for T` and
    // `impl<T> From<T> for Box<T>` both call their parameter `T`, the reflexive
    // `T := T` holds, and the two look like they overlap.
    if !unify_pattern(ctxt, left_self, right_self, &mut bindings) {
        return None;
    }
    let declared: Vec<Ty> = left.substs.tys().collect();
    let wanted = &shift.tys[1..];
    let all = declared.len() == wanted.len()
        && declared
            .into_iter()
            .zip(wanted.iter().copied())
            .all(|(a, b)| unify_pattern(ctxt, a, b, &mut bindings));
    all.then_some(bindings)
}

/// Whether the overlap binds one of `id`'s parameters to a concrete type
/// that no impl of a trait the parameter is bounded by can match
/// (`impl<E: Error> From<E>` beside `impl From<&str>`).
fn binding_excludes(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    offset: u32,
    bindings: &FxHashMap<u32, Ty>,
) -> bool {
    let tcx = ctxt.tcx();
    ctxt.predicates_of(id).iter().any(|bound| {
        let TyKind::Param(index, _) = tcx.kind(bound.self_ty) else {
            return false;
        };
        let Some(&ty) = bindings.get(&(offset + index)) else {
            return false;
        };
        // The compiler decides the built-in traits; only impls decide the rest.
        let name = ctxt.lang_name(bound.trait_).unwrap_or("");
        // `Sized` is structural, so it decides an overlap on its own:
        // `impl<T: Sized> From<T> for Box<T>` cannot meet a `Box<dyn Error>`,
        // and a `T` bound to an unsized type fails the bound.
        if name == "Sized" {
            return matches!(
                tcx.kind_ref(ty),
                TyKind::Slice(_) | TyKind::Str | TyKind::Dyn(..)
            );
        }
        if ty.has_params(tcx)
            || BUILTIN_TRAITS.contains(&name)
            || matches!(
                tcx.kind_ref(ty),
                TyKind::Infer(_) | TyKind::Error | TyKind::Dyn(..)
            )
        {
            return false;
        }
        // The same locality rule `bound_excludes` uses. `T: Display`
        // bound to `Vec<i32>`, or `T: Default` bound to a std type, does not
        // separate the impls: std decides both halves and may add the impl.
        if !may_separate(ctxt, id, bound.trait_, ty) {
            return false;
        }
        !probe::impls(ctxt).iter().any(|&candidate| {
            ctxt.impl_trait_ref(candidate).is_some_and(|reference| {
                reference.trait_ == bound.trait_
                    && unify_pattern(ctxt, reference.self_ty, ty, &mut FxHashMap::default())
            })
        })
    })
}

/// Whether one of `id`'s `where` predicates is the empty set at
/// the types the overlap binds its parameters to: every predicate, built-in
/// or not, with the parameters substituted, either is not an impl-search
/// question at all (its self type is still a parameter, or still names one)
/// or `select` settles it false. `may_separate` still decides whether that
/// negative fact may separate the pair, applied to each predicate's
/// self type. `impl<T> Clone for Box<T> where T: Clone` therefore excludes
/// `impl Clone for Box<S>` for a non-`Clone` `S` and not for a derived one.
fn settled_where_excludes(
    ctxt: &GlobalCtxt<'_>,
    id: DefId,
    offset: u32,
    bindings: &FxHashMap<u32, Ty>,
    other_self: Ty,
) -> bool {
    let tcx = ctxt.tcx();
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures);
    ctxt.predicates_of(id).iter().any(|bound| {
        // An auto trait's failure today must not separate
        // the pair (upstream may yet impl `Send for Rc<()>`). Other
        // builtins (`Clone`, `Copy`) are ordinary impl-search traits and
        // settle normally; `Sized` is structural.
        let name = ctxt.lang_name(bound.trait_).unwrap_or("");
        if matches!(name, "Send" | "Sync") {
            return false;
        }
        let substituted = subst_predicate(ctxt, bound, offset, bindings);
        if substituted.self_ty.has_error(tcx) {
            return false;
        }
        if substituted.self_ty.has_params(tcx)
            || substituted.substs.tys().any(|ty| ty.has_params(tcx))
        {
            return !may_hold(ctxt, &substituted, 4)
                && may_separate(ctxt, id, bound.trait_, substituted.self_ty)
                && fundamental_local(ctxt, other_self);
        }
        matches!(
            solver.select(
                &crate::impls::Erase.fold_trait_ref(tcx, substituted.clone()),
                &[]
            ),
            Err(SelectionError::NotImplemented)
        ) && may_separate(ctxt, id, bound.trait_, substituted.self_ty)
            && fundamental_local(ctxt, other_self)
    })
}

/// Whether `other`'s fundamental base is a type outside `std` (or not an
/// ADT): `Box<S>` peels to the local `S`, so a bound failing at `S`
/// separates; `Vec<S>` does not peel, so `impl Clone for Vec<S>` stays an
/// overlap (rustc rejects it as an orphan, E0117) even when `S` is
/// not `Clone`.
fn fundamental_local(ctxt: &GlobalCtxt<'_>, other: Ty) -> bool {
    match ctxt.tcx().kind(fundamental_base(ctxt, other)) {
        TyKind::Adt(adt, _) => !in_std(ctxt, adt),
        _ => true,
    }
}

/// `bound` with the overlap's bindings (at `offset`) applied: parameters
/// bound by the overlap are replaced, the rest stay parameters.
fn subst_predicate(
    ctxt: &GlobalCtxt<'_>,
    bound: &TraitRef,
    offset: u32,
    bindings: &FxHashMap<u32, Ty>,
) -> TraitRef {
    let tcx = ctxt.tcx();
    struct Overlap<'b> {
        offset: u32,
        bindings: &'b FxHashMap<u32, Ty>,
    }
    impl Folder for Overlap<'_> {
        fn fold_ty(&mut self, tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
            if let TyKind::Param(index, _) = tcx.kind(ty) {
                if let Some(&bound_ty) = self.bindings.get(&(self.offset + index)) {
                    return bound_ty;
                }
                return ty;
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    let mut folder = Overlap { offset, bindings };
    let self_ty = folder.fold_ty(tcx, bound.self_ty);
    let args: Vec<GenericArg> = bound
        .substs
        .0
        .iter()
        .map(|arg| match *arg {
            GenericArg::Ty(ty) => GenericArg::Ty(folder.fold_ty(tcx, ty)),
            region @ GenericArg::Region(_) => region,
        })
        .collect();
    TraitRef {
        trait_: bound.trait_,
        self_ty,
        substs: Substs::new(args),
    }
}

/// Match two types, treating each side's parameters as variables.
pub(crate) fn unify_pattern(
    ctxt: &GlobalCtxt<'_>,
    a: Ty,
    b: Ty,
    bindings: &mut FxHashMap<u32, Ty>,
) -> bool {
    let tcx = ctxt.tcx();
    if let TyKind::Param(index, _) = tcx.kind(a) {
        return bind(ctxt, bindings, index, b);
    }
    if let TyKind::Param(index, _) = tcx.kind(b) {
        return bind(ctxt, bindings, index, a);
    }
    match (tcx.kind(a), tcx.kind(b)) {
        (TyKind::Infer(_), _) | (_, TyKind::Infer(_)) => true,
        (TyKind::Error, _) | (_, TyKind::Error) => true,
        (TyKind::Adt(x, sx), TyKind::Adt(y, sy)) => {
            x == y && {
                let left: Vec<Ty> = sx.tys().collect();
                let right: Vec<Ty> = sy.tys().collect();
                left.len() == right.len()
                    && left
                        .into_iter()
                        .zip(right)
                        .all(|(a, b)| unify_pattern(ctxt, a, b, bindings))
            }
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .into_iter()
                    .zip(ys)
                    .all(|(a, b)| unify_pattern(ctxt, a, b, bindings))
        }
        (TyKind::Array(x, n), TyKind::Array(y, m)) => {
            unify_pattern(ctxt, n, m, bindings) && unify_pattern(ctxt, x, y, bindings)
        }
        (TyKind::Slice(x), TyKind::Slice(y)) => unify_pattern(ctxt, x, y, bindings),
        (TyKind::Ref(_, ma, x), TyKind::Ref(_, mb, y)) => {
            ma == mb && unify_pattern(ctxt, x, y, bindings)
        }
        (TyKind::Ptr(ma, x), TyKind::Ptr(mb, y)) => ma == mb && unify_pattern(ctxt, x, y, bindings),
        (TyKind::FnPtr(ia, oa), TyKind::FnPtr(ib, ob)) => {
            ia.len() == ib.len()
                && ia
                    .into_iter()
                    .zip(ib)
                    .all(|(a, b)| unify_pattern(ctxt, a, b, bindings))
                && unify_pattern(ctxt, oa, ob, bindings)
        }
        // `dyn Error` and `dyn Error + Send + Sync` are two types.
        (TyKind::Dyn(xs, bx, ..), TyKind::Dyn(ys, by, ..)) => {
            xs.len() == ys.len()
                && xs.iter().zip(&ys).all(|(x, y)| x.trait_ == y.trait_)
                && bx.len() == by.len()
                && bx
                    .iter()
                    .zip(&by)
                    .all(|(&(a, x), &(b, y))| a == b && unify_pattern(ctxt, x, y, bindings))
        }
        (x, y) => x == y,
    }
}

fn bind(ctxt: &GlobalCtxt<'_>, bindings: &mut FxHashMap<u32, Ty>, key: u32, ty: Ty) -> bool {
    if let Some(&bound) = bindings.get(&key) {
        if bound == ty {
            return true;
        }
        // `T := U` (another impl's parameter) still has to meet what a
        // second occurrence of `T` demands: `impl<T> Tr for (T, T)` against
        // `impl<U> Tr for (U, u8)` overlaps at `(u8, u8)`, so `T := U` must
        // then take `U := u8` rather than fail against `U`. A `ty` that reaches
        // `key` through the bindings is a cycle, not a meeting.
        if mentions(ctxt, bindings, key, ty) {
            return false;
        }
        return unify_pattern(ctxt, bound, ty, bindings);
    }
    // A parameter is trivially itself: `T := T` always holds.
    if matches!(ctxt.tcx().kind(ty), TyKind::Param(index, _) if index == key) {
        return true;
    }
    // Occurs check: `T := Box<U>` beside `U := T` is the infinite type
    // `T = Box<T>`, which no impl can satisfy. Without this, every blanket
    // `impl<T> X for T` looks like it overlaps every `impl<U> X for Wrapper<U>`
    // — `impl<T> From<T> for T` against `impl<U> From<U> for Box<U>`.
    if mentions(ctxt, bindings, key, ty) {
        return false;
    }
    bindings.insert(key, ty);
    true
}

/// Whether `ty` reaches the parameter `key` through `bindings`.
fn mentions(ctxt: &GlobalCtxt<'_>, bindings: &FxHashMap<u32, Ty>, key: u32, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let mut stack = vec![ty];
    // Each parameter is expanded once, so a cycle already in `bindings` ends.
    let mut expanded: FxHashSet<u32> = FxHashSet::default();
    while let Some(ty) = stack.pop() {
        if let TyKind::Param(index, _) = tcx.kind(ty) {
            if index == key {
                return true;
            }
            if let Some(&bound) = bindings.get(&index) {
                if expanded.insert(index) {
                    stack.push(bound);
                }
            }
            continue;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether `trait_` is std's and Rust's prelude has it, or its methods
/// there: the `Iter*Ext` hold ones of `Iterator`.
pub(crate) fn in_rust_prelude(ctxt: &GlobalCtxt<'_>, trait_: DefId, name: Symbol) -> bool {
    let known = matches!(
        ctxt.pkg().def(trait_).name.as_str(),
        "AsMut"
            | "AsRef"
            | "Clone"
            | "Default"
            | "DoubleEndedIterator"
            | "Drop"
            | "ExactSizeIterator"
            | "Extend"
            | "Fn"
            | "FnMut"
            | "FnOnce"
            | "From"
            | "FromIterator"
            | "Into"
            | "IntoIterator"
            | "Iterator"
            | "IterBackExt"
            | "IterCloneExt"
            | "IterExactBackExt"
            | "IterExt"
            | "IterPairExt"
            | "IterRefExt"
            | "Ord"
            | "PartialEq"
            | "PartialOrd"
            | "ToOwned"
            | "ToString"
            | "TryFrom"
            | "TryInto"
    );
    // Methods of an iterator that Rust's lacks.
    let only_here = || {
        matches!(
            name.as_str(),
            "drain_all" | "hint" | "into_items" | "next_item"
        )
    };
    known && !only_here() && in_std(ctxt, trait_)
}

/// Whether `trait_` is `#[not_prelude]`: its methods need it in scope.
pub(crate) fn is_not_prelude(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> bool {
    (ctxt.pkg().def(trait_).attrs.iter()).any(|attr| attr.name.name.as_str() == "not_prelude")
}

/// What is known of an impl's type parameters and of its lifetimes.
type HeaderMatch = (Vec<Option<Ty>>, Vec<Option<Region>>);

/// `ty` with each `OPEN` lifetime as what it is where it stands.
pub(crate) fn placed(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    settled(ctxt, ty, Region::OPEN)
}

/// Whether `ty` is a `fn` type or a `dyn Fn`.
fn is_callable(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let calls =
        |one: &TraitRef| matches!(ctxt.lang_name(one.trait_), Some("Fn" | "FnMut" | "FnOnce"));
    match ctxt.tcx().kind_ref(ty) {
        TyKind::FnPtr(..) => true,
        TyKind::Dyn(refs, ..) => refs.iter().any(calls),
        _ => false,
    }
}

/// `ty` with each `mark` as an unknown one in a `fn` type and erased elsewhere.
fn settled(ctxt: &GlobalCtxt<'_>, ty: Ty, mark: Region) -> Ty {
    struct Placed<'x, 'pkg> {
        ctxt: &'x GlobalCtxt<'pkg>,
        mark: Region,
        in_fn: bool,
        /// How many callable types the place is inside of.
        inside: u32,
    }
    impl Folder for Placed<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if !tcx.flags(ty).intersects(TyFlags::REGION) {
                return ty;
            }
            let outside = (self.in_fn, self.inside);
            let own = match *tcx.kind_ref(ty) {
                TyKind::Dyn(_, _, region) if region == self.mark => {
                    Some(self.fold_region(tcx, region))
                }
                _ => None,
            };
            self.in_fn |= is_callable(self.ctxt, ty);
            self.inside += u32::from(shiba_types::is_layer(tcx, ty));
            let out = shiba_types::fold_ty(self, tcx, ty);
            (self.in_fn, self.inside) = outside;
            // How long a `dyn Fn` lasts is not of the calls.
            shiba_types::with_own(tcx, out, own)
        }

        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            match region {
                region if region != self.mark => region,
                Region::HERE if self.in_fn => Region::here(self.inside),
                _ if self.in_fn => Region::UNNAMED,
                _ => Region::Erased,
            }
        }
    }
    let mut placed = Placed {
        ctxt,
        mark,
        in_fn: false,
        inside: 0,
    };
    placed.fold_ty(ctxt.tcx(), ty)
}
