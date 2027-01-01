//! Checking expressions, patterns and statements against their types.

mod bounds;
mod calls;
mod closures;
mod coerce;
mod control;
mod exprs;
mod names;
mod operators;
mod patterns;
mod places;
mod static_values;

use rustc_hash::FxHashSet;
use shiba_ast::{AssignOp, BinOp, ByRef, Label, Lit, Mutability, Symbol, UnOp};
use shiba_diag::{codes, similar_name, Confidence, Diagnostic, ErrorSink, Fix};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    CondPart, DefId, DefKind, ExprKind, HirBlock, HirExpr, HirId, HirPat, HirStmt, HirType,
    ItemKind, LocalId, Package, PatKind, Res, StmtKind, StructKind, VariantKind,
};
use shiba_span::Span;
use shiba_types::{
    FloatTy, Folder, GenericArg, IntTy, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind,
    UintTy,
};

use crate::binding::Binding;
use crate::exhaust;
use crate::format::{parse_template, Piece, Spec};
use crate::global::{AdtDef, FnSig, GlobalCtxt};
use crate::infer::{
    CapturePlace, CaptureProj, ClosureKind, InferCtxt, MethodKind, MethodResolution, TypeckResults,
    VarKind,
};
use crate::lower::trait_self;
use crate::probe;
use crate::solve::{ImplSource, SelectionError, Solver};

/// The paths with arguments in an array length or const argument.
struct Paths<'h>(Vec<&'h HirExpr>);

impl<'h> Visitor<'h> for Paths<'h> {
    fn walk_expr(&mut self, expr: &'h HirExpr) {
        if matches!(expr.kind, ExprKind::Res(Res::Def(_), Some(_))) {
            self.0.push(expr);
        }
        walk::expr(self, expr);
    }
}

/// A trailing `.m()` binds only part of a loose expression.
fn loose(expr: &HirExpr) -> bool {
    !matches!(
        expr.kind,
        ExprKind::Lit(_)
            | ExprKind::Res(..)
            | ExprKind::Call(..)
            | ExprKind::MethodCall(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..)
            | ExprKind::Try(_)
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat(..)
            | ExprKind::StructLit(..)
    )
}

/// Whether the expressions spanning `span` are loose, or low (a leading
/// `&`/`*` binds only part); looked up only when a fix needs it.
struct Shape<'hir> {
    pkg: &'hir Package,
    span: Span,
    loose: bool,
    low: bool,
    /// The expression is a place (a local, a field, an element), not a temporary.
    place: bool,
    /// It is a direct argument of a call.
    arg: bool,
}

impl<'hir> Visitor<'hir> for Shape<'hir> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.pkg)
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if (expr.span.lo, expr.span.hi) == (self.span.lo, self.span.hi) {
            self.loose |= loose(expr);
            self.low |= matches!(
                expr.kind,
                ExprKind::Binary(..)
                    | ExprKind::Cast(..)
                    | ExprKind::Range(..)
                    | ExprKind::Assign(..)
                    | ExprKind::Closure(..)
            );
            self.place |= matches!(
                expr.kind,
                ExprKind::Res(Res::Local(_), _) | ExprKind::Field(..) | ExprKind::TupleField(..)
            );
        }
        let args: &[HirExpr] = match &expr.kind {
            ExprKind::Call(_, args) | ExprKind::MethodCall(_, _, _, args) => args,
            _ => &[],
        };
        self.arg |= args
            .iter()
            .any(|arg| (arg.span.lo, arg.span.hi) == (self.span.lo, self.span.hi));
        walk::expr(self, expr);
    }
}

/// Collects the opaque types of `owner` a type names, each once.
struct OwnOpaques {
    owner: DefId,
    found: Vec<(u32, Substs)>,
}

impl Folder for OwnOpaques {
    fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
        if let TyKind::Opaque(def, index, substs) = tcx.kind(ty) {
            if def == self.owner && self.found.iter().all(|found| found.0 != index) {
                self.found.push((index, substs));
            }
        }
        shiba_types::fold_ty(self, tcx, ty)
    }
}

/// Replaces each opaque type of `owner` by its hidden type.
struct Reveal<'a> {
    owner: DefId,
    hidden: &'a [Ty],
}

impl Folder for Reveal<'_> {
    fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
        match tcx.kind(ty) {
            TyKind::Opaque(def, index, _) if def == self.owner => {
                self.hidden.get(index as usize).copied().unwrap_or(ty)
            }
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }
}

/// Publish the types a body returns for its `impl Trait`s, unless one is
/// unknown or names an opaque type of the function itself.
fn record_hidden(ctxt: &GlobalCtxt<'_>, def: DefId, results: &TypeckResults, sink: &mut ErrorSink) {
    let hidden = &results.hidden;
    let tcx = ctxt.tcx();
    if hidden.is_empty() || (hidden.iter()).any(|ty| ty.has_infer(tcx) || ty.has_error(tcx)) {
        return;
    }
    ctxt.record_written(def, hidden.clone());
    // Through the functions whose `impl Trait` it holds, too.
    let mut seen: Vec<(DefId, u32)> = Vec::new();
    let mut stack = hidden.clone();
    while let Some(ty) = stack.pop() {
        if let TyKind::Opaque(id, index, _) = tcx.kind(ty) {
            if id == def {
                let name = ctxt.pkg().def(def).name;
                sink.emit(Diagnostic::error(
                    codes::E0701,
                    ctxt.pkg().def(def).span,
                    format!(
                        "the `impl Trait` `{name}` returns is its own type; return a named type"
                    ),
                ));
                return;
            }
            if !seen.contains(&(id, index)) {
                seen.push((id, index));
                stack.extend(ctxt.written_ty(id, index));
            }
        }
        stack.extend(ty.walk(tcx));
    }
    ctxt.record_hidden(def, hidden.clone());
}

/// Shared, `Arc`/`Rc`, held, by reference: how a callee was reached.
type ReachFlags = (bool, bool, bool, bool);

type DeferredClosure = (DefId, Vec<LocalId>, bool, bool, (Vec<Ty>, Ty), Ty);

/// What `H::S` with the resolver's trait list reads.
enum Pick {
    /// The resolver's item.
    Keep,
    /// Two traits apply (E0724, reported).
    Ambiguous,
    /// This trait's const, at `Self` = the type.
    Through(DefId, Ty),
    /// Another inherent impl's const applies at the type: the
    /// resolver took the first inherent impl; this is the one that applies.
    Item(DefId),
}

/// `def`'s closure info; a closure an incremental build did not check
/// (one in an unchanged static's value) checks its owner first.
pub fn closure_info_checked(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
) -> Option<crate::global::ClosureInfo> {
    if let Some(info) = ctxt.closure_info(def) {
        return Some(info);
    }
    let mut owner = def;
    while ctxt.pkg().def(owner).kind == DefKind::Closure {
        owner = ctxt.pkg().def(owner).parent?;
    }
    let _ = typeck_body(ctxt, owner);
    ctxt.closure_info(def)
}

/// The functions whose `-> impl Trait` a body with these `results` holds or may call for: what
/// they return decides whether it is `Send`. A trait's method, where its impl is not known.
fn opaque_fns(ctxt: &GlobalCtxt<'_>, results: &TypeckResults) -> FxHashSet<DefId> {
    let tcx = ctxt.tcx();
    let types = (results.expr_ty.values())
        .chain(results.pat_ty.values())
        .chain(&results.local_ty);
    let called = types.clone().filter_map(|&ty| match tcx.kind_ref(ty) {
        TyKind::FnDef(def, _) => Some(*def),
        _ => None,
    });
    let returned = (results.method_resolutions.values().map(|method| method.def))
        .chain(called)
        .filter_map(|def| Some(ctxt.fn_sig(def)?.output));
    let mut stack: Vec<Ty> = (types.copied().chain(returned))
        .filter(|&ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
        .collect();
    let (mut found, mut seen) = (FxHashSet::default(), FxHashSet::default());
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match tcx.kind_ref(ty) {
            TyKind::Opaque(def, ..) => {
                found.insert(*def);
            }
            TyKind::Projection { trait_, name, .. } => {
                let method = shiba_hir::opaque_assoc_method(*name);
                let methods = ctxt.pkg().children(*trait_).iter().copied();
                found.extend(methods.filter(|&def| Some(ctxt.pkg().def(def).name) == method));
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    found
}

/// Check one body and return what was learned about it.
pub fn typeck_body(ctxt: &GlobalCtxt<'_>, def: DefId) -> (TypeckResults, ErrorSink) {
    let mut sink = ErrorSink::new();
    // A closure's body is checked together with the function that contains it.
    if ctxt.pkg().def(def).kind == DefKind::Closure {
        return (TypeckResults::default(), sink);
    }
    let results = {
        let mut checker = Checker::new(ctxt, def, &mut sink);
        checker.run();
        checker.finish_results()
    };
    ctxt.record_closures(&results);
    ctxt.note_searched(def, &results.searched, &opaque_fns(ctxt, &results));
    record_hidden(ctxt, def, &results, &mut sink);
    if sink.error_count() == 0 {
        check_const_value(ctxt, def, &mut sink);
        crate::const_cells::check(ctxt, def, &results, &mut sink);
        crate::consts::check_arith(ctxt, def, &results, &mut sink);
        if crate::interp::is_const_fn(ctxt, def) {
            crate::interp::check_const_fn(ctxt, def, &results, &mut sink);
        }
    }
    // Checking an argument against its parameter and then unifying the two
    // reports one mismatch twice; keep the first of identical diagnostics.
    let mut seen = Vec::new();
    // After an error the body's types are guesses, so a discarded
    // value (`W0007`) is noise.
    let errors = sink.has_errors();
    let diagnostics: Vec<Diagnostic> = sink
        .take()
        .into_iter()
        .filter(|diag| !(errors && diag.code == codes::W0007))
        .filter(|diag| {
            let key = (diag.code, diag.primary_span(), diag.message.clone());
            let fresh = !seen.contains(&key);
            if fresh {
                seen.push(key);
            }
            fresh
        })
        .collect();
    sink.extend(diagnostics);
    (results, sink)
}

/// The results of checking `def` again, for constant evaluation, or `None`
/// when it has errors (reported where it is checked).
pub(crate) fn typeck_results(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<TypeckResults> {
    let mut sink = ErrorSink::new();
    let results = {
        let mut checker = Checker::new(ctxt, def, &mut sink);
        checker.run();
        checker.finish_results()
    };
    (sink.error_count() == 0).then_some(results)
}

/// Report a `const` or `static` that has no value.
fn check_const_value(ctxt: &GlobalCtxt<'_>, def: DefId, sink: &mut ErrorSink) {
    let checked = match ctxt.pkg().item(def) {
        Some(ItemKind::Const(data)) => data.value.is_some(),
        Some(ItemKind::Static(data)) => data.value.is_some(),
        _ => false,
    };
    if checked {
        // rustc evaluates an associated const only where it is used,
        // which `check_arith` and mono report.
        let unused = ctxt.pkg().def(def).kind == DefKind::AssocConst;
        // Its type's size first, as rustc.
        let ty = ctxt.type_of(def).unwrap_or_else(|| ctxt.tcx().error());
        if let Some((None, _)) = crate::interp::scalar_layout(ctxt, ty, &|_| false) {
            if unused {
                return;
            }
            let error = crate::consts::too_big(ctxt, ty, ctxt.pkg().def(def).span);
            sink.emit(Diagnostic::error(error.code, error.span, error.message));
            return;
        }
        match crate::consts::eval_declared(ctxt, def) {
            // Mono has its value at each type.
            Err(error)
                if error.waits
                    && unused
                    && crate::consts::is_scalar(ctxt.tcx(), ty)
                    && (ctxt.pkg().def(def).parent).is_some_and(|parent| {
                        crate::consts::in_trait(ctxt, def)
                            || !ctxt.generics_of(parent).params.is_empty()
                    }) => {}
            // A callee's errors are reported where it is checked.
            Err(error) if !(error.message.is_empty() || unused && error.code == codes::E1021) => {
                let mut diag = Diagnostic::error(error.code, error.span, error.message);
                if let Some(note) = error.note {
                    diag = diag.with_extra("note", note);
                }
                sink.emit(diag);
            }
            _ => {}
        }
    }
}

/// How a pattern binds its locals.
#[derive(Clone, Copy, Default)]
struct BindingMode {
    /// The reference mutability to bind through, when a `&` was peeled.
    by_ref: Option<Mutability>,
    /// Whether a shared `&'static` was peeled, so `let s = "lit"` stays
    /// `'static`.
    static_ref: bool,
    /// A destructuring assignment's pattern peels no reference.
    exact: bool,
}

/// `..` or `name @ ..` in a slice pattern.
fn is_rest_pat(pat: &HirPat) -> bool {
    match &pat.kind {
        PatKind::Rest => true,
        PatKind::Bind(_, _, _, Some(sub)) => matches!(sub.kind, PatKind::Rest),
        _ => false,
    }
}

/// An obligation, the span it is reported at, the associated types a
/// callee's where-clauses bind, substituted at the call, and the method
/// whose own `where Self: …` it is (for the message).
type Obligation = (TraitRef, Span, Vec<Binding>, Option<Symbol>);

mod idiom;
mod idiom_static;

pub use idiom::{idiom_contract, IdiomContract};

/// A `match`'s arm patterns, guard flags, scrutinee type and span.
type OpenMatch = (Vec<(HirPat, bool)>, Ty, Span);

/// What a qualified path wrote, as [`Checker::qualified`] holds it.
type Written = Vec<(Option<usize>, Ty)>;

struct Checker<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// The traits a file or block has in scope at the innermost method call.
    scope: &'pkg [DefId],
    infcx: InferCtxt<'a, 'pkg>,
    sink: &'a mut ErrorSink,
    results: TypeckResults,
    owner: DefId,
    ret_ty: Ty,
    self_ty: Option<Ty>,
    /// The local `self` names, in a method.
    self_local: Option<LocalId>,
    unsafe_depth: u32,
    /// Each enclosing loop's label and the type it breaks with (unit for
    /// `while`/`for`).
    breaks: Vec<(Option<Symbol>, Ty)>,
    /// The where-clauses of the owner, which selection may assume.
    param_env: Vec<TraitRef>,
    /// The associated types those where-clauses bind, by parameter.
    bindings: Vec<Binding>,
    /// One frame per closure being checked: which locals were bound before
    /// it, and the outer locals it uses, in order.
    captures: Vec<(Vec<bool>, Vec<LocalId>)>,
    /// The type after each projection of each place a checked closure
    /// captures, beside `closure_captures`.
    capture_tys: rustc_hash::FxHashMap<DefId, Vec<Vec<Ty>>>,
    /// Set when a `Copy` verdict waited on an unresolved literal.
    maybe_copy: std::cell::Cell<bool>,
    /// Closures whose captures wait on literal types: def, uses, `move`,
    /// has an expected signature, signature, environment hole.
    deferred_closures: Vec<DeferredClosure>,
    /// Calls of deferred closures, retyped by their settled kind.
    deferred_calls: Vec<(DefId, HirId)>,
    /// Calls through pointers to a deferred closure, judged once it settles.
    deferred_kind_checks: Vec<(DefId, ReachFlags, Span)>,
    /// Tails Rust reads as a continuation, with the type of the
    /// statement before each.
    continued_tails: Vec<(Ty, Span)>,
    /// The where-clauses of every callee instantiated, checked once the
    /// body's types are known.
    obligations: Vec<Obligation>,
    /// Where a value became a `dyn`, for the note on `E0748`.
    dyn_spans: Vec<Span>,
    /// Spans where an arity mismatch is already reported, so the
    /// type mismatch that follows it stays quiet, as rustc's does.
    arity_spans: Vec<Span>,
    /// The spans where a `!` output was already reported against a
    /// `dyn Fn*`'s, and the `dyn` target it was reported against, for the
    /// same reason — the outer expected type gets its own mismatch.
    never_output_spans: Vec<Span>,
    /// The obligations from `bounds_seen` on whose trait arguments are still
    /// open, by index into `obligations`.
    open_bounds: Vec<usize>,
    bounds_seen: usize,
    /// The `Fn*` obligations' indices, scanned up to `fn_seen`, so each call's
    /// [`Self::match_fn_bounds_from`] is not a pass over every obligation.
    fn_bounds: Vec<usize>,
    fn_seen: usize,
    /// The obligations `bind_new_associated` has read, and those among
    /// them whose bindings still name an open type.
    bindings_seen: usize,
    open_bindings: Vec<usize>,
    /// Every unsuffixed or suffixed integer literal: its type, value, whether
    /// it is negated, and where it is. Ranges are checked after inference.
    int_lits: Vec<(Ty, u128, bool, Span)>,
    /// The operands of built-in operators whose type was not known, with what they must be.
    open_operands: Vec<(Ty, operators::Needs, operators::ReadThrough)>,
    /// The expression whose type last mismatched, with that type.
    mismatched: Option<(shiba_ast::NodeId, Ty)>,
    /// The next `check_block`'s value is never used (`check_unused_block`).
    unused_block: bool,
    /// `String::from("…")` where the literal alone is a `String`: the call
    /// and the literal.
    pub(crate) string_froms: Vec<(Span, Span)>,
    /// What this body's rewrites replace: a loop rewrite waits for them.
    idiom_spans: Vec<Span>,
    /// Per closure, the annotated params and whether the `-> R` its
    /// expected signature already fixes.
    pub(crate) closure_redundant: rustc_hash::FxHashMap<DefId, (Vec<usize>, bool)>,
    /// Closures passed to the body's tail call, whose `R` is the call's
    /// whole result: (closure, the call's expression).
    tail_closures: Vec<(DefId, HirId)>,
    /// Every negation, checked for an unsigned operand after inference.
    negations: Vec<(Ty, Span)>,
    /// The `Ok` types of `?` operands, which default to `()` (`Err(e)?`),
    /// and the return types of closures whose bodies diverge, which default
    /// to `()` as Rust's never-type fallback does (`|| panic!()`). Also the
    /// types of calls that end a block with no value (`if c { any() }`). A
    /// literal's default may decide one first.
    open_units: Vec<Ty>,
    /// The `Box<dyn Fn…>` the closure about to be checked is boxed into.
    boxed_closure: Option<Ty>,
    /// Matches on a type with a literal variable left, checked after defaults.
    open_matches: Vec<OpenMatch>,
    /// Casts whose source or target type was not known when they were checked.
    casts: Vec<(shiba_ast::NodeId, Ty, Ty, Span)>,
    /// `?` errors still `<_ as Trait>::Name` when seen, as (target, source, span).
    try_converts: Vec<(Ty, Ty, Span)>,
    /// Those casts' sources, but integer literals: their type comes from later code.
    pub(crate) open_casts: Vec<shiba_ast::NodeId>,
    /// Each intrinsic named outside `std`, with its arguments.
    intrinsics: Vec<(DefId, Substs, Span)>,
    /// The types a qualified path wrote, each with its index among the
    /// item's type arguments (`None`: the self type of an inherent impl's).
    qualified: Written,
    /// `qualified`, per path expression that named a fn.
    user_paths: Vec<(HirId, Written)>,
    /// Inherent calls on an open literal, resolved once its type is known.
    open_methods: Vec<(HirId, Symbol, Ty, Span)>,
    /// `Object::from(x)` retargeted to the trait (see
    /// [`Self::overlapping_impl_item`]): its obligation, for the ambiguity error,
    /// what the resolver named, and the arguments of the method itself.
    overlap_calls: Vec<(TraitRef, Span, DefId, Vec<Ty>)>,
    /// Calls whose impl waits for an argument's type: the callee, the trait's output
    /// and what the call was given for it (see [`Self::settle_overlap`]).
    waiting_calls: Vec<(HirExpr, Ty, Ty)>,
    /// The callee of the call being checked.
    callee: Option<Span>,
    /// The reads [`Self::settle_generic_consts`] settles.
    generic_consts: Vec<(shiba_ast::NodeId, bool)>,
    /// Calls whose argument was an `E0710`: an unconstrained variable inside
    /// one is that error's follow-on, not its own `E0722`.
    mismatched_calls: Vec<Span>,
    /// Every `std::fmt` argument, checked once its type is known.
    formats: Vec<(Spec, Ty, Span, HirId)>,
}

/// Every type parameter in scope in `def`, the enclosing chain's first.
pub(crate) fn chain_identity(ctxt: &GlobalCtxt<'_>, def: DefId) -> Vec<Ty> {
    let generics = ctxt.generics_of(def);
    let mut tys = match generics.parent {
        Some(parent) => chain_identity(ctxt, parent),
        None => Vec::new(),
    };
    tys.extend(generics.identity(ctxt.tcx()).tys());
    if tys.len() != generics.chain_len() as usize {
        return generics.identity(ctxt.tcx()).tys().collect();
    }
    // A trait's `Self` follows its own parameters.
    if ctxt.pkg().def(def).kind == DefKind::Trait {
        tys.push(crate::lower::trait_self(ctxt, def));
    }
    tys
}

/// `trait_substs` with the lifetime arguments of `bound` too.
pub fn bound_substs(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> Substs {
    let mut substs = trait_substs(ctxt, bound);
    let regions = (bound.substs.0.iter()).filter(|arg| matches!(arg, GenericArg::Region(_)));
    substs.0.splice(0..0, regions.copied());
    substs
}

/// `env` with every supertrait bound it implies, transitively: `T: Ord`
/// gives `T: Eq`, `T: PartialOrd<T>` and `T: PartialEq<T>`.
pub fn elaborate(ctxt: &GlobalCtxt<'_>, env: Vec<TraitRef>) -> Vec<TraitRef> {
    let tcx = ctxt.tcx();
    let mut out: Vec<TraitRef> = Vec::with_capacity(env.len());
    let mut pending = env;
    pending.reverse();
    while let Some(bound) = pending.pop() {
        if out.contains(&bound) {
            continue;
        }
        let substs = bound_substs(ctxt, &bound);
        for supertrait in ctxt.predicates_of(bound.trait_).iter().rev() {
            let mut args: Vec<GenericArg> = Vec::new();
            for arg in &supertrait.substs.0 {
                args.push(match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, ty)),
                    GenericArg::Region(Region::Param(index)) => GenericArg::Region(
                        bound
                            .substs
                            .region(index as usize)
                            .unwrap_or(Region::Erased),
                    ),
                    GenericArg::Region(region) => GenericArg::Region(region),
                });
            }
            pending.push(TraitRef {
                trait_: supertrait.trait_,
                self_ty: substs.subst(tcx, supertrait.self_ty),
                substs: Substs::new(args),
            });
        }
        out.push(bound);
    }
    out
}

/// The supertraits a `dyn reference` can be upcast to, in the order its
/// vtable holds their vtables after its methods. Auto traits, `Sized` and the
/// `Fn*` family (whose vtables have a call shim) have no slot.
pub fn upcast_refs(ctxt: &GlobalCtxt<'_>, reference: &TraitRef) -> Vec<TraitRef> {
    let skip = |trait_: DefId| {
        matches!(
            ctxt.lang_name(trait_),
            Some("Send" | "Sync" | "Static" | "Sized" | "Fn" | "FnMut" | "FnOnce")
        )
    };
    if skip(reference.trait_) {
        return Vec::new();
    }
    let pkg = ctxt.pkg();
    let all = elaborate(ctxt, vec![reference.clone()]);
    // A `dyn` of a supertrait binds its associated types, which change no slot.
    let bindable: Vec<DefId> = (all.iter().flat_map(|bound| pkg.children(bound.trait_)))
        .copied()
        .filter(|&child| pkg.def(child).kind == DefKind::AssocType)
        .collect();
    let mut out: Vec<TraitRef> = Vec::new();
    for bound in all.into_iter().skip(1) {
        if skip(bound.trait_)
            || (out.iter()).any(|seen| crate::solve::same_trait(ctxt, seen, &bound))
            || object_violation(ctxt, bound.trait_, &bindable).is_some()
        {
            continue;
        }
        out.push(bound);
    }
    out
}

/// A trait's own arguments with `Self` after them, as its items see them.
pub(crate) fn trait_substs(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> Substs {
    let own = ctxt.generics_of(bound.trait_).params.len();
    let mut args: Vec<GenericArg> = (0..own)
        .map(|index| GenericArg::Ty(bound.substs.ty(index).unwrap_or_else(|| ctxt.tcx().error())))
        .collect();
    args.push(GenericArg::Ty(bound.self_ty));
    Substs::new(args)
}

/// Why one name would stand for two types in a `dyn trait_`, if it would: a binding names
/// an associated type, not at which arguments of its trait.
fn two_types(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> Option<String> {
    let (pkg, tcx) = (ctxt.pkg(), ctxt.tcx());
    let generics = ctxt.generics_of(trait_);
    let regions = 0..u32::try_from(generics.lifetimes.len()).unwrap_or(u32::MAX);
    let mut args: Vec<GenericArg> = (regions.map(Region::Param))
        .map(GenericArg::Region)
        .collect();
    for (param, index) in generics.params.iter().zip(0..) {
        args.push(GenericArg::Ty(tcx.intern(TyKind::Param(index, param.name))));
    }
    let own = TraitRef {
        trait_,
        self_ty: trait_self(ctxt, trait_),
        substs: Substs(args),
    };
    let all = elaborate(ctxt, vec![own]);
    for (index, one) in all.iter().enumerate() {
        for other in &all[..index] {
            if other.trait_ != one.trait_ || other.substs == one.substs {
                continue;
            }
            let mut items = pkg.children(one.trait_).iter();
            let twice = items.find(|&&child| pkg.def(child).kind == DefKind::AssocType);
            if let Some(&item) = twice {
                return Some(format!(
                    "it has the supertrait `{}` at two arguments, and a binding of `{}` would not say which it is for",
                    pkg.def(one.trait_).name,
                    pkg.def(item).name
                ));
            }
        }
    }
    None
}

/// Why `trait_` cannot be a trait object (SPEC §3), if it
/// cannot: every method, its supertraits' included, must take `&self` or
/// `&mut self`, have no generic parameters and not mention `Self` elsewhere.
fn object_violation(ctxt: &GlobalCtxt<'_>, trait_: DefId, bound: &[DefId]) -> Option<String> {
    let pkg = ctxt.pkg();
    if let Some(reason) = two_types(ctxt, trait_) {
        return Some(reason);
    }
    let mut pending = vec![trait_];
    let mut seen = Vec::new();
    while let Some(current) = pending.pop() {
        if seen.contains(&current) {
            continue;
        }
        seen.push(current);
        if ctxt.lang_name(current) == Some("Sized") {
            return Some("it requires `Sized`".to_string());
        }
        for &child in pkg.children(current) {
            if pkg.def(child).kind != DefKind::AssocFn {
                continue;
            }
            let name = pkg.def(child).name;
            match not_dispatchable(ctxt, child) {
                // A provided method the vtable cannot hold is only for sized
                // `Self`, as if it said `where Self: Sized`.
                Some(_) if pkg.bodies.contains_key(&child) => {}
                Some(reason) => return Some(format!("its method `{name}` {reason}")),
                None => {
                    if let Some(assoc) = unbound_assoc(ctxt, child, bound) {
                        let trait_name = pkg.def(trait_).name;
                        return Some(format!(
                            "its method `{name}` names `Self::{assoc}`, which the `dyn` does not \
                             bind; write `dyn {trait_name}<{assoc} = …>`"
                        ));
                    }
                }
            }
        }
        let self_ty = trait_self(ctxt, current);
        for bound in ctxt.predicates_of(current) {
            // `dyn T` of a `trait T: Put<Self> + Put<i32>` would have a method that an
            // `i32`'s vtable has once.
            if bound.self_ty == self_ty
                && (bound.substs.tys()).any(|ty| mentions_self(ctxt.tcx(), ty, self_ty))
            {
                return Some(format!(
                    "its supertrait `{}` has `Self` as an argument",
                    pkg.def(bound.trait_).name
                ));
            }
            pending.push(bound.trait_);
        }
    }
    None
}

/// A `dyn`'s associated-type bindings: each def and its value.
type DynBindings = Vec<(DefId, Ty)>;

/// Why a vtable cannot hold the trait method `method`, if it cannot.
fn not_dispatchable(ctxt: &GlobalCtxt<'_>, method: DefId) -> Option<&'static str> {
    let tcx = ctxt.tcx();
    let trait_ = ctxt.pkg().def(method).parent?;
    let self_ty = trait_self(ctxt, trait_);
    let sig = ctxt.fn_sig(method)?;
    let by_ref = |ty: Ty| matches!(tcx.kind(ty), TyKind::Ref(_, _, inner) if inner == self_ty);
    if !sig.has_self {
        Some("has no `self` parameter")
    } else if !by_ref(sig.inputs[0]) {
        Some("takes `self` by value")
    } else if !ctxt.generics_of(method).params.is_empty() {
        Some("has generic parameters")
    } else if matches!(tcx.kind(sig.output), TyKind::Projection { name, .. }
        if shiba_hir::opaque_assoc_method(name).is_some())
        || matches!(tcx.kind(sig.output), TyKind::Opaque(def, ..) if def == method)
    {
        Some("returns `impl Trait`, whose type each impl decides")
    } else if sig.inputs[1..]
        .iter()
        .chain([&sig.output])
        .any(|&ty| mentions_self(tcx, ty, self_ty))
    {
        Some("mentions `Self` outside its receiver")
    } else {
        None
    }
}

/// Whether a vtable can hold the trait method `method`.
pub(crate) fn dispatchable(ctxt: &GlobalCtxt<'_>, method: DefId) -> bool {
    not_dispatchable(ctxt, method).is_none()
}

/// An associated type `<Self as T>::Name` the signature of `method` names
/// that `bound` (a `dyn`'s bindings) does not decide.
fn unbound_assoc(ctxt: &GlobalCtxt<'_>, method: DefId, bound: &[DefId]) -> Option<Symbol> {
    let tcx = ctxt.tcx();
    let pkg = ctxt.pkg();
    let trait_ = pkg.def(method).parent?;
    let self_ty = trait_self(ctxt, trait_);
    let sig = ctxt.fn_sig(method)?;
    let mut stack: Vec<Ty> = sig.inputs[1..]
        .iter()
        .copied()
        .chain([sig.output])
        .collect();
    while let Some(ty) = stack.pop() {
        if let TyKind::Projection {
            trait_: of,
            substs,
            name,
        } = tcx.kind(ty)
        {
            if substs.ty(0) == Some(self_ty)
                && !bound.iter().any(|&assoc| {
                    let data = pkg.def(assoc);
                    data.name == name && data.parent == Some(of)
                })
            {
                return Some(name);
            }
        }
        stack.extend(ty.walk(tcx));
    }
    None
}

/// Whether `ty` names `self_ty` other than as the self slot of a `dyn`
/// (`Option<&dyn Error>` inside `Error` is object safe) or of an associated
/// type, which a `dyn` binds (`Option<Self::Item>`).
fn mentions_self(tcx: &shiba_types::TyCtxt, ty: Ty, self_ty: Ty) -> bool {
    if ty == self_ty {
        return true;
    }
    match tcx.kind(ty) {
        TyKind::Dyn(refs, bindings, ..) => {
            refs.iter().any(|reference| {
                reference
                    .substs
                    .tys()
                    .any(|arg| mentions_self(tcx, arg, self_ty))
            }) || bindings
                .iter()
                .any(|&(_, value)| mentions_self(tcx, value, self_ty))
        }
        TyKind::Projection { substs, .. } => substs
            .tys()
            .skip(1)
            .any(|arg| mentions_self(tcx, arg, self_ty)),
        _ => ty.walk(tcx).any(|child| mentions_self(tcx, child, self_ty)),
    }
}

/// The type `self` has inside `owner`'s body: the receiver, as declared.
fn receiver_ty(ctxt: &GlobalCtxt<'_>, owner: DefId) -> Option<Ty> {
    let body = ctxt.pkg().body(owner);
    let local = body.local_named(Symbol::intern("self"))?;
    let index = body.params.iter().position(|(id, _)| *id == local)?;
    ctxt.fn_sig(owner)?.inputs.get(index).copied()
}

/// Whether evaluating `expr` earlier or later gives the same: a literal, a
/// name, and fields, derefs and `&` of one.
fn effect_free(expr: &HirExpr) -> bool {
    match &expr.kind {
        ExprKind::Lit(_) | ExprKind::Res(..) => true,
        ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Deref(inner)
        | ExprKind::Ref(_, inner) => effect_free(inner),
        _ => false,
    }
}

/// Whether `id` is one of `names` in the `std` module `module`.
fn std_fn(ctxt: &GlobalCtxt<'_>, id: DefId, module: &str, names: &[&str]) -> bool {
    let pkg = ctxt.pkg();
    let data = pkg.def(id);
    if !names.contains(&data.name.as_str()) {
        return false;
    }
    let Some(parent) = data.parent else {
        return false;
    };
    let parent = pkg.def(parent);
    if parent.name.as_str() != module {
        return false;
    }
    parent
        .parent
        .is_some_and(|root| pkg.def(root).name.as_str() == "std")
}

/// A trait's where-predicates not on `Self` (those are supertraits):
/// its items assume them and each impl must meet them.
pub fn trait_where(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> Vec<TraitRef> {
    let Some(ItemKind::Trait(def)) = ctxt.pkg().item(trait_) else {
        return Vec::new();
    };
    let mut sink = ErrorSink::new();
    let mut lower = crate::lower::Lowerer::new(ctxt, &mut sink);
    let mut out = lower.where_clauses(trait_, &def.where_, false);
    out.extend(lower.where_clauses(trait_, &def.where_, true));
    out
}

/// The bounds `owner`'s body may assume, supertraits included.
pub fn param_env(ctxt: &GlobalCtxt<'_>, owner: DefId) -> Vec<TraitRef> {
    let tcx = ctxt.tcx();
    let mut param_env = ctxt.predicates_of(owner).to_vec();
    // A method's own parameters reuse the parent's indices, so the
    // parent's bounds are added only when the method declares none.
    if let Some(parent) = ctxt.pkg().def(owner).parent {
        match ctxt.pkg().def(parent).kind {
            DefKind::Impl => {
                param_env.extend_from_slice(ctxt.predicates_of(parent));
            }
            DefKind::Trait => {
                param_env.extend_from_slice(ctxt.predicates_of(parent));
                param_env.extend(trait_where(ctxt, parent));
                // `Self: Trait` holds inside the trait's own body, which is
                // what lets a default method call another one.
                param_env.push(TraitRef {
                    trait_: parent,
                    self_ty: trait_self(ctxt, parent),
                    substs: ctxt.generics_of(parent).identity(tcx),
                });
            }
            _ => {}
        }
    }
    complete_env(ctxt, param_env)
}

/// The bounds that the trait of `bound` declares on its associated types.
fn item_bounds(ctxt: &GlobalCtxt<'_>, bound: &TraitRef, out: &mut Vec<TraitRef>) {
    let tcx = ctxt.tcx();
    let substs = bound_substs(ctxt, bound);
    for &child in ctxt.pkg().children(bound.trait_) {
        if ctxt.pkg().def(child).kind != DefKind::AssocType {
            continue;
        }
        for assoc in ctxt.predicates_of(child) {
            out.push(TraitRef {
                trait_: assoc.trait_,
                self_ty: substs.subst(tcx, assoc.self_ty),
                substs: Substs::new(
                    (assoc.substs.0.iter())
                        .map(|arg| match *arg {
                            GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, ty)),
                            GenericArg::Region(Region::Param(index)) => GenericArg::Region(
                                substs.region(index as usize).unwrap_or(Region::Erased),
                            ),
                            region @ GenericArg::Region(_) => region,
                        })
                        .collect(),
                ),
            });
        }
    }
}

/// `bounds` and what they give: their supertraits, and for `T: Trait` with `type
/// Item: Display` in `Trait`, `<T as Trait>::Item: Display`.
pub fn complete_env(ctxt: &GlobalCtxt<'_>, bounds: Vec<TraitRef>) -> Vec<TraitRef> {
    let tcx = ctxt.tcx();
    let mut env = elaborate(ctxt, bounds);
    let mut assumed = Vec::new();
    for bound in &env {
        if !matches!(tcx.kind_ref(bound.self_ty), TyKind::Param(..)) {
            continue;
        }
        item_bounds(ctxt, bound, &mut assumed);
    }
    for bound in elaborate(ctxt, assumed) {
        if !env.contains(&bound) {
            env.push(bound);
        }
    }
    env
}

/// `env` with what it gives further on: the bounds that traits declare on the
/// associated types of associated types (`<T::Id as Key>::Raw: Debug`), four deep,
/// for `trait Tr { type Next: Tr }` has no end of them; and `T: 'static` for a
/// `Vec<T>: 'static`.
pub fn deep_env(ctxt: &GlobalCtxt<'_>, mut env: Vec<TraitRef>) -> Vec<TraitRef> {
    /// So many bounds that a trait with several such types stays cheap.
    const MOST: usize = 512;
    let tcx = ctxt.tcx();
    let mut from = 0;
    for _ in 0..4 {
        let to = env.len();
        let mut more = Vec::new();
        for bound in &env[from..to] {
            let projection = matches!(tcx.kind_ref(bound.self_ty), TyKind::Projection { .. });
            if ctxt.lang_name(bound.trait_) == Some("Static") {
                // `T::Id: 'static` says nothing of `T`.
                if projection || matches!(tcx.kind_ref(bound.self_ty), TyKind::Opaque(..)) {
                    continue;
                }
                more.extend(bound.self_ty.walk(tcx).map(|part| TraitRef {
                    self_ty: part,
                    ..bound.clone()
                }));
            } else if projection {
                item_bounds(ctxt, bound, &mut more);
            }
        }
        for bound in elaborate(ctxt, more) {
            if env.len() < MOST && !env.contains(&bound) {
                env.push(bound);
            }
        }
        from = to;
    }
    env
}

/// The associated types `owner`'s body may assume bound: its where-clauses'
/// and, for each `T: Trait` it assumes, what `Trait`'s supertraits bind on `T`
/// and its `type Name: B<X = Y>` on `<T as Trait>::Name`.
pub fn body_bindings(ctxt: &GlobalCtxt<'_>, owner: DefId) -> Vec<Binding> {
    bindings_under(ctxt, &param_env(ctxt, owner), ctxt.bindings_of(owner))
}

/// `out`, the bindings written beside the bounds `env`, and those `env` gives.
pub fn bindings_under(
    ctxt: &GlobalCtxt<'_>,
    env: &[TraitRef],
    mut out: Vec<Binding>,
) -> Vec<Binding> {
    let tcx = ctxt.tcx();
    for bound in env {
        let mut substs = bound_substs(ctxt, bound);
        // The trait's lifetimes as the bound has them: `'b` for `trait H<'a>` in `T: H<'b>`.
        let own = ctxt.generics_of(bound.trait_).lifetimes.len();
        let known = |index| !matches!(substs.region(index), None | Some(Region::Erased));
        let named = (0..own).all(known);
        let missing = (0..own)
            .filter(|&index| substs.region(index).is_none())
            .count();
        (substs.0).splice(0..0, vec![GenericArg::Region(Region::Erased); missing]);
        let mut add = |binding: &Binding| {
            // A lifetime that is not known here would be read as one of the body's. Those of
            // the associated type itself, `type Item<'x>: ..`, come after the trait's.
            if tcx.flags(binding.value).intersects(TyFlags::RE_PARAM)
                && !(named && names_only_first(tcx, binding.value, own))
            {
                return;
            }
            let binding = binding.subst(tcx, &substs);
            if !out.contains(&binding) {
                out.push(binding);
            }
        };
        for binding in ctxt.own_bindings(bound.trait_) {
            add(binding);
        }
        if !matches!(tcx.kind_ref(bound.self_ty), TyKind::Param(..)) {
            continue;
        }
        for &child in ctxt.pkg().children(bound.trait_) {
            if ctxt.pkg().def(child).kind != DefKind::AssocType {
                continue;
            }
            for binding in ctxt.own_bindings(child) {
                add(binding);
            }
        }
    }
    out
}

/// Whether each lifetime parameter in `ty` is one of the first `count`.
fn names_only_first(tcx: &TyCtxt, ty: Ty, count: usize) -> bool {
    struct Beyond(usize, bool);
    impl Folder for Beyond {
        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            self.1 |= matches!(region, Region::Param(index) if index as usize >= self.0);
            region
        }
    }
    let mut beyond = Beyond(count, false);
    beyond.fold_ty(tcx, ty);
    !beyond.1
}

impl<'a, 'pkg> Checker<'a, 'pkg> {
    fn new(ctxt: &'a GlobalCtxt<'pkg>, owner: DefId, sink: &'a mut ErrorSink) -> Checker<'a, 'pkg> {
        let tcx = ctxt.tcx();
        let infcx = InferCtxt::new(tcx);
        let sig = ctxt.fn_sig(owner);
        // The body of an `unsafe fn` is unsafe code.
        let unsafe_depth = u32::from(sig.is_some_and(|sig| sig.is_unsafe));
        let ret_ty = sig.map_or_else(|| tcx.unit(), |sig| sig.output);
        let self_ty = receiver_ty(ctxt, owner);
        let local_ty = vec![tcx.error(); ctxt.pkg().body(owner).locals.len()];
        Checker {
            ctxt,
            scope: &[],
            infcx,
            sink,
            results: TypeckResults {
                local_ty,
                ..TypeckResults::default()
            },
            owner,
            ret_ty,
            self_ty,
            self_local: ctxt.pkg().body(owner).local_named(Symbol::intern("self")),
            unsafe_depth,
            breaks: Vec::new(),
            param_env: param_env(ctxt, owner),
            bindings: body_bindings(ctxt, owner),
            captures: Vec::new(),
            capture_tys: rustc_hash::FxHashMap::default(),
            maybe_copy: std::cell::Cell::new(false),
            deferred_closures: Vec::new(),
            deferred_calls: Vec::new(),
            deferred_kind_checks: Vec::new(),
            continued_tails: Vec::new(),
            obligations: Vec::new(),
            dyn_spans: Vec::new(),
            arity_spans: Vec::new(),
            never_output_spans: Vec::new(),
            open_bounds: Vec::new(),
            bounds_seen: 0,
            fn_bounds: Vec::new(),
            fn_seen: 0,
            bindings_seen: 0,
            open_bindings: Vec::new(),
            int_lits: Vec::new(),
            open_operands: Vec::new(),
            mismatched: None,
            unused_block: false,
            string_froms: Vec::new(),
            idiom_spans: Vec::new(),
            closure_redundant: rustc_hash::FxHashMap::default(),
            tail_closures: Vec::new(),
            negations: Vec::new(),
            open_units: Vec::new(),
            boxed_closure: None,
            open_matches: Vec::new(),
            casts: Vec::new(),
            try_converts: Vec::new(),
            open_casts: Vec::new(),
            intrinsics: Vec::new(),
            qualified: Vec::new(),
            user_paths: Vec::new(),
            open_methods: Vec::new(),
            overlap_calls: Vec::new(),
            waiting_calls: Vec::new(),
            callee: None,
            generic_consts: Vec::new(),
            mismatched_calls: Vec::new(),
            formats: Vec::new(),
        }
    }

    /// The solver for this body, which reads the closure kinds it recorded.
    fn solver(&self) -> Solver<'_, 'pkg> {
        Solver::new(self.ctxt, &self.infcx, &self.results.closure_kinds)
            .with_sigs(&self.results.closure_sigs)
            .with_bindings(&self.bindings)
            .with_owner(self.owner)
            .with_scope(self.scope)
            .in_body()
    }

    /// `ty` with every associated type the body decides replaced by what it
    /// names, so no later stage sees a projection it cannot lay out.
    fn normalize(&self, ty: Ty) -> Ty {
        let ty = self.infcx.resolve(ty);
        crate::solve::placed(self.ctxt, self.solver().normalize(ty, &self.param_env))
    }

    /// The obligation `self_ty: name<args>`, if the package defines `name`.
    fn obligation(&self, name: &str, self_ty: Ty, args: &[Ty]) -> Option<TraitRef> {
        let trait_ = probe::named(self.ctxt, name, DefKind::Trait)?;
        let substs: Vec<GenericArg> = args.iter().map(|&arg| GenericArg::Ty(arg)).collect();
        Some(TraitRef {
            trait_,
            self_ty,
            substs: Substs::new(substs),
        })
    }

    fn run(&mut self) {
        let body = self.ctxt.pkg().body(self.owner).clone();
        let inputs = self
            .ctxt
            .fn_sig(self.owner)
            .map(|sig| sig.inputs.clone())
            .unwrap_or_default();
        for (index, (local, pat)) in body.params.iter().enumerate() {
            let ty = inputs
                .get(index)
                .copied()
                .unwrap_or_else(|| self.tcx().unit());
            self.check_pat_irrefutable(pat, ty, "parameter");
            self.set_local(*local, ty);
        }
        self.open_opaque();
        self.check_fn_value(&body.value);
        self.match_fn_bounds(false);
        self.solve_open_bounds();
        self.solve_open_selves();
        self.bind_associated_obligations();
        // `Item = F` may have said what `F: FnOnce() -> T` is about.
        self.match_fn_bounds(true);
        // rustc checks casts before the literal fallback.
        self.open_ref_casts();
        self.solve_closures_by_impls();
        self.solve_literal_bounds();
        self.solve_literal_copies();
        let mut settled = self.settle_waiting_calls();
        // A literal's default may decide what was waiting on it
        // (`let v: Vec<_> = (0..4).map(|i| i * 2).collect()`).
        if self.solve_only_impls() {
            self.solve_open_bounds();
            self.solve_open_selves();
            self.bind_associated_obligations();
            self.solve_closures_by_impls();
            self.solve_literal_bounds();
        }
        self.settle_open_tries();
        self.solve_i32_literals();
        settled |= self.infcx.default_literals();
        settled |= self.settle_waiting_calls();
        if settled {
            self.settle_rest();
        }
        while self.extend_by_value(false) {
            self.settle_rest();
        }
        let open = std::mem::take(&mut self.open_units);
        if self.default_to_unit(open) {
            self.settle_rest();
        }
        self.settle_closures();
        self.check_overlap_calls();
        self.settle_generic_consts();
        self.infcx.finalize(self.sink, &self.mismatched_calls);
        self.check_continued_tails();
        for (arms, ty, span) in std::mem::take(&mut self.open_matches) {
            let arms: Vec<(&HirPat, bool)> = arms.iter().map(|(pat, g)| (pat, *g)).collect();
            self.check_arms(&arms, ty, span);
        }
        self.check_int_lits();
        self.check_negations();
        self.check_open_operands();
        self.resolve_open_methods();
        self.check_casts();
        self.check_try_converts();
        self.check_intrinsics();
        self.check_obligations();
        self.check_idioms();
        for (spec, ty, span, key) in std::mem::take(&mut self.formats) {
            let derefs = self.format_obligation(spec, ty, span);
            if derefs > 0 {
                self.results.format_derefs.insert(key, derefs);
            }
        }
        self.check_decided();
        self.check_sized_args();
    }

    /// What the bounds say after something was decided, and the calls that waited for it.
    fn settle_rest(&mut self) {
        loop {
            self.solve_open_bounds();
            self.solve_open_selves();
            self.bind_associated_obligations();
            if !self.settle_waiting_calls() {
                break;
            }
        }
    }

    /// Make those of `types` that are still open `()`; whether there were any.
    fn default_to_unit(&mut self, types: Vec<Ty>) -> bool {
        let mut any = false;
        for ty in types {
            let ty = self.infcx.resolve(ty);
            if matches!(self.tcx().kind_ref(ty), TyKind::Infer(_))
                && matches!(self.infcx.var_kind_of(ty), Some(VarKind::General))
            {
                let unit = self.tcx().unit();
                self.infcx.unify(ty, unit);
                any = true;
            }
        }
        any
    }

    /// A type argument the language requires to be `Sized` is, as
    /// rustc's implicit `T: Sized` on a type parameter does. `let w =
    /// Vec::new()` followed by `g(&w[0])` inferred `Vec<str>` and was accepted.
    /// Every type the body holds is walked, so a nested `Vec<Vec<str>>`, an
    /// `&Vec<str>` and a tuple's element are found too.
    fn check_sized_args(&mut self) {
        let locals = std::mem::take(&mut self.results.local_ty);
        let body = self.ctxt.pkg().body(self.owner);
        for (index, ty) in locals.iter().enumerate() {
            let span = body
                .locals
                .get(index)
                .map_or_else(|| self.ctxt.pkg().def(self.owner).span, |local| local.span);
            let ty = self.infcx.resolve(*ty);
            self.check_sized_ty(ty, span);
        }
        self.results.local_ty = locals;
    }

    /// [`check_sized_args`] for one type: every `Adt` in it whose head does
    /// not take `T: ?Sized` needs its direct arguments to be `Sized`.
    fn check_sized_ty(&mut self, ty: Ty, span: Span) {
        let tcx = self.tcx();
        match tcx.kind(ty) {
            TyKind::Adt(def, substs) => {
                for (at, arg) in substs.tys().enumerate() {
                    let arg = self.infcx.resolve(arg);
                    if self.is_unsized(arg) && !crate::sized::takes_unsized(self.ctxt, def, at, 0) {
                        let message = format!(
                            "`{}` does not implement `Sized`, so it cannot be the type argument of `{}`",
                            self.show(arg),
                            self.show(ty)
                        );
                        self.emit(codes::E0744, span, message);
                        return;
                    }
                    // `Box<Vec<str>>` is legal only if the `Vec`'s own argument is.
                    self.check_sized_ty(arg, span);
                }
            }
            TyKind::Ref(_, _, inner)
            | TyKind::Ptr(_, inner)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _) => self.check_sized_ty(inner, span),
            TyKind::Tuple(items) => {
                for item in items.iter().copied() {
                    self.check_sized_ty(item, span);
                }
            }
            // `fn(Vec<str>)`: a `fn` type's signature is walked, but its own
            // arguments and result are not a `Sized` position — `fn(str)` and
            // `fn() -> str` are well-formed in rustc. Only what is inside them
            // is checked, so `fn(Vec<str>)` rejects for the `Vec<str>`.
            TyKind::FnPtr(inputs, output) => {
                for &input in inputs.iter().chain(std::iter::once(&output)) {
                    self.check_sized_ty(input, span);
                }
            }
            // `impl Iterator<Item = Vec<str>>`: an opaque type's type arguments
            // are walked, and the associated types its bounds bind too — a
            // binding is a `Sized` position, so `impl Iterator<Item = Vec<str>>`
            // rejects where `impl Iterator<Item = Box<str>>` accepts.
            TyKind::Opaque(def, index, substs) => {
                for arg in substs.tys() {
                    self.check_sized_ty(arg, span);
                }
                let bounds = self.ctxt.opaque_bounds(def, index, &substs);
                // `impl Fn() -> Vec<str>`: the result is the bound's own type
                // argument, not a `Name = Type` binding.
                for arg in bounds.args(tcx, ty) {
                    self.check_sized_ty(arg, span);
                }
                for binding in bounds.bindings {
                    self.check_sized_ty(binding.value, span);
                }
            }
            TyKind::Dyn(refs, bindings, _) => {
                for reference in refs {
                    for arg in reference.substs.tys() {
                        self.check_sized_ty(arg, span);
                    }
                }
                for (_, value) in &bindings {
                    self.check_sized_ty(*value, span);
                }
            }
            _ => {}
        }
    }

    /// The body decides the type of each `impl Trait` it returns: a variable
    /// that owes the bounds as a generic callee's parameter would.
    fn open_opaque(&mut self) {
        if !self.ctxt.returns_opaque(self.owner) {
            return;
        }
        let span = self
            .ctxt
            .pkg()
            .fn_sig(self.owner)
            .map_or(self.ctxt.pkg().def(self.owner).span, |sig| sig.output.span);
        let mut own = OwnOpaques {
            owner: self.owner,
            found: Vec::new(),
        };
        own.fold_ty(self.tcx(), self.ret_ty);
        own.found.sort_by_key(|&(index, _)| index);
        let mut hidden = Vec::with_capacity(own.found.len());
        for (index, substs) in own.found {
            let var = self.infcx.var_at(VarKind::General, span);
            let mut bounds = self.ctxt.opaque_bounds(self.owner, index, &substs);
            let opaque = TyKind::Opaque(self.owner, index, substs);
            bounds.reveal(self.tcx(), self.tcx().intern(opaque), var);
            let bindings: Vec<Binding> = bounds
                .bindings
                .iter()
                .map(|binding| binding.of(var))
                .collect();
            // `impl Sub<Key = u8>` binds an associated type of `Sub`'s supertrait.
            let supers = (bindings.iter())
                .filter_map(|binding| binding.reference(self.ctxt))
                .filter(|bound| !bounds.traits.iter().any(|own| own.same_but_self(bound)))
                .collect::<Vec<_>>();
            for bound in bounds.traits.into_iter().chain(supers) {
                let reference = TraitRef {
                    self_ty: var,
                    ..bound
                };
                self.obligations
                    .push((reference, span, bindings.clone(), None));
            }
            hidden.push(var);
        }
        self.ret_ty = Reveal {
            owner: self.owner,
            hidden: &hidden,
        }
        .fold_ty(self.tcx(), self.ret_ty);
        self.results.hidden = hidden;
    }

    // ---- helpers ----------------------------------------------------------

    fn tcx(&self) -> &'a shiba_types::TyCtxt<'pkg> {
        self.ctxt.tcx()
    }

    fn unit(&self) -> Ty {
        self.tcx().unit()
    }

    fn bool_ty(&self) -> Ty {
        self.tcx().bool()
    }

    fn never(&self) -> Ty {
        self.tcx().never()
    }

    fn error_ty(&self) -> Ty {
        self.tcx().error()
    }

    fn usize_ty(&self) -> Ty {
        self.tcx().uint(UintTy::Usize)
    }

    fn lower(&mut self, ty: &HirType) -> Ty {
        if self.ambiguous_lens(ty) {
            return self.error_ty();
        }
        // `Vec<_>`: a placeholder is an inference variable.
        let infcx = &self.infcx;
        let hole = |span| infcx.var_at(VarKind::General, span);
        let lowered = self.ctxt.lower_body_ty(self.owner, ty, self.sink, &hole);
        self.register_written(lowered, ty.span);
        lowered
    }

    /// The turbofish argument `arg` of the parameter at `index` of `def`.
    fn lower_arg(&mut self, def: DefId, index: usize, arg: &HirType) -> Ty {
        if self.ambiguous_lens(arg) {
            return self.error_ty();
        }
        let want = (self.ctxt.generics_of(def).params.get(index))
            .and_then(crate::global::GenericParam::const_id);
        let infcx = &self.infcx;
        let hole = |span| infcx.var_at(VarKind::General, span);
        let lowered = (self.ctxt).lower_body_arg(self.owner, arg, want, self.sink, &hole);
        self.register_written(lowered, arg.span);
        lowered
    }

    /// A turbofish split into the type the path goes through
    /// (`Buf::<16>::new`) and the arguments of its last name.
    fn split_turbofish(args: &Option<Vec<HirType>>) -> (Option<&HirType>, Option<&[HirType]>) {
        // The resolver's trait list is no argument.
        let args = match args.as_deref() {
            Some([rest @ .., last]) if matches!(last.kind, shiba_hir::TypeKind::Candidates(..)) => {
                Some(rest).filter(|rest| !rest.is_empty())
            }
            other => other,
        };
        match args {
            Some([first, rest @ ..]) => match &first.kind {
                shiba_hir::TypeKind::Qualifier(through) => {
                    (Some(through), (!rest.is_empty()).then_some(rest))
                }
                shiba_hir::TypeKind::QSelf(..) => (Some(first), (!rest.is_empty()).then_some(rest)),
                _ => (None, args),
            },
            other => (None, other),
        }
    }

    /// `Buf::<16>::new`: `def` at `substs` is a member of the written type.
    fn unify_qualifier(&mut self, def: DefId, substs: &Substs, through: &HirType) {
        // `<T as Trait<A>>::f`: `T` is `Self` and `A` the trait's arguments.
        let (through, trait_args) = match &through.kind {
            shiba_hir::TypeKind::QSelf(inner, args) => (&**inner, &args[..]),
            _ => (through, &[][..]),
        };
        let written = self.lower(through);
        let types = trait_args
            .iter()
            .filter(|arg| !matches!(arg.kind, shiba_hir::TypeKind::Lifetime(_)));
        for (index, arg) in types.enumerate() {
            let arg = self.lower(arg);
            self.qualified.push((Some(index), arg));
            if let Some(param) = substs.tys().nth(index) {
                if !self.infcx.unify(param, arg) {
                    self.emit(
                        codes::E0710,
                        through.span,
                        "the trait's arguments do not fit".to_string(),
                    );
                }
            }
        }
        let pkg = self.ctxt.pkg();
        let tcx = self.tcx();
        let of = match pkg.def(def).kind {
            DefKind::Struct | DefKind::Enum => {
                let lifetimes = self.ctxt.generics_of(def).lifetimes.len();
                let mut args = vec![GenericArg::Region(Region::Erased); lifetimes];
                args.extend(substs.0.iter().copied());
                Some(tcx.intern(TyKind::Adt(def, Substs::new(args))))
            }
            // A trait's item: its `Self`, after the trait's own arguments.
            _ if pkg
                .def(def)
                .parent
                .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait) =>
            {
                let trait_ = pkg.def(def).parent.expect("checked above");
                let own = self.ctxt.generics_of(trait_).params.len();
                self.qualified.push((Some(own), written));
                substs.tys().nth(own)
            }
            _ => (pkg.def(def).parent)
                .filter(|&parent| pkg.def(parent).kind == DefKind::Impl)
                .and_then(|parent| self.ctxt.type_of(parent))
                .map(|ty| {
                    self.qualified.push((None, written));
                    self.normalize(substs.subst(tcx, ty))
                }),
        };
        let fits = match of {
            Some(of) => self.infcx.unify(of, written),
            None => false,
        };
        if !fits && !written.has_error(tcx) {
            let message = format!(
                "`{}` is not an item of `{}`",
                pkg.def(def).name,
                self.show(written)
            );
            self.emit(codes::E0710, through.span, message);
        }
    }

    fn show(&self, ty: Ty) -> String {
        // An unconstrained literal shows as `{integer}` or `{float}`, not `_`.
        struct Literals<'x, 'a, 'pkg>(&'x InferCtxt<'a, 'pkg>);
        impl shiba_types::Folder for Literals<'_, '_, '_> {
            fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
                let name = match self.0.var_kind_of(ty) {
                    Some(VarKind::Int) => "{integer}",
                    Some(VarKind::Float) => "{float}",
                    _ => return shiba_types::fold_ty(self, tcx, ty),
                };
                tcx.intern(TyKind::Param(u32::MAX, Symbol::intern(name)))
            }
        }
        let ty = self.infcx.resolve(ty);
        let ty = shiba_types::Folder::fold_ty(&mut Literals(&self.infcx), self.tcx(), ty);
        format!("{}", ty.display(self.tcx()))
    }

    /// Resolve every type recorded, so later stages never see a variable.
    fn finish_results(mut self) -> TypeckResults {
        let (ctxt, infcx) = (self.ctxt, &self.infcx);
        let resolve = |ty: Ty| crate::solve::placed(ctxt, infcx.resolve(ty));
        let resolve_substs = |substs: &Substs| {
            let args = substs.0.iter().map(|&arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(resolve(ty)),
                GenericArg::Region(Region::OPEN) => GenericArg::Region(Region::Erased),
                region @ GenericArg::Region(_) => region,
            });
            Substs::new(args.collect())
        };
        self.results.defaulted = infcx.defaulted();
        self.results.searched = infcx.searched.take().into_iter().collect();
        for ty in self.results.expr_ty.values_mut() {
            *ty = resolve(*ty);
        }
        for ty in self.results.pat_ty.values_mut() {
            *ty = resolve(*ty);
        }
        for ty in &mut self.results.local_ty {
            *ty = resolve(*ty);
        }
        for ty in &mut self.results.hidden {
            *ty = resolve(*ty);
        }
        for resolution in self.results.method_resolutions.values_mut() {
            resolution.substs = resolve_substs(&resolution.substs);
        }
        for (_, substs) in self.results.trait_consts.values_mut() {
            *substs = resolve_substs(substs);
        }
        for (params, ret) in self.results.closure_sigs.values_mut() {
            *params = params.iter().map(|&ty| resolve(ty)).collect();
            *ret = resolve(*ret);
        }
        // The returned call's closure result is the return type's.
        let fn_ret = resolve(self.ret_ty);
        let tcx = self.ctxt.tcx();
        for &(def, call) in &self.tail_closures {
            let Some(&call_ty) = self.results.expr_ty.get(&call) else {
                continue;
            };
            let Some((_, ret)) = self.results.closure_sigs.get_mut(&def) else {
                continue;
            };
            if *ret != call_ty {
                continue;
            }
            if let Some(fixed) = static_dyns(tcx, *ret, fn_ret) {
                *ret = fixed;
            }
        }
        for ty in self.results.unsized_from.values_mut() {
            *ty = resolve(*ty);
        }
        for ty in self.results.view_from.values_mut() {
            *ty = resolve(*ty);
        }
        for ty in self.results.ref_coerced_from.values_mut() {
            *ty = resolve(*ty);
        }
        for ty in self.results.reified_from.values_mut() {
            *ty = resolve(*ty);
        }
        for (source, target, _) in &mut self.results.overloaded_derefs {
            *source = resolve(*source);
            *target = resolve(*target);
        }
        // A projection the body decided is replaced by what it names, so
        // lowering and codegen never meet one.
        let closures = std::mem::take(&mut self.results.closure_kinds);
        let sigs = std::mem::take(&mut self.results.closure_sigs);
        let solver = Solver::new(self.ctxt, infcx, &closures)
            .with_sigs(&sigs)
            .with_bindings(&self.bindings);
        let param_env = &self.param_env;
        let normalize = |ty: Ty| solver.normalize(ty, param_env);
        for ty in self.results.expr_ty.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in self.results.pat_ty.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in &mut self.results.local_ty {
            *ty = normalize(*ty);
        }
        for ty in self.results.unsized_from.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in self.results.view_from.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in self.results.ref_coerced_from.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in self.results.reified_from.values_mut() {
            *ty = normalize(*ty);
        }
        for ty in self.results.closure_binds.values_mut().flatten() {
            ty.1 = normalize(crate::solve::placed(ctxt, binds(ctxt, infcx, ty.1)));
        }
        self.results.closure_kinds = closures;
        self.results.closure_sigs = sigs;
        for (key, written) in std::mem::take(&mut self.user_paths) {
            let Some(&ty) = self.results.expr_ty.get(&key) else {
                continue;
            };
            if let Some(user) = user_fn(self.ctxt, &self.infcx, ty, &written) {
                self.results.user_fns.insert(key, user);
            }
        }
        self.results
    }

    fn hir(&self, id: shiba_ast::NodeId) -> HirId {
        HirId::new(self.owner, id)
    }
}

/// `ty`, written in a closure's parameters, with the lifetimes unnamed that the closure does
/// not bind: those of what fills a `_`, and that of a `dyn` with none beside it.
fn binds(ctxt: &GlobalCtxt<'_>, infcx: &InferCtxt<'_, '_>, ty: Ty) -> Ty {
    struct Binds<'x, 'a, 'pkg> {
        ctxt: &'x GlobalCtxt<'pkg>,
        infcx: &'x InferCtxt<'a, 'pkg>,
        filled: bool,
        behind: bool,
    }
    impl Folder for Binds<'_, '_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let (filled, behind) = (self.filled, std::mem::take(&mut self.behind));
            let mut own = ty;
            match tcx.kind_ref(ty) {
                TyKind::Infer(_) => {
                    self.filled = true;
                    own = self.infcx.resolve(ty);
                }
                TyKind::Ref(..) => self.behind = true,
                _ => {}
            }
            // An erased one in a `fn` type is that type's own.
            let calls = match tcx.kind_ref(own) {
                TyKind::FnPtr(..) => true,
                TyKind::Dyn(refs, ..) => (refs.iter()).any(|r| {
                    let name = self.ctxt.lang_name(r.trait_);
                    matches!(name, Some("Fn" | "FnMut" | "FnOnce"))
                }),
                _ => false,
            };
            if !calls {
                own = shiba_types::fold_ty(self, tcx, own);
            }
            (self.filled, self.behind) = (filled, false);
            match tcx.kind(own) {
                TyKind::Dyn(refs, bindings, Region::Erased) if !behind => {
                    tcx.intern(TyKind::Dyn(refs, bindings, Region::UNNAMED))
                }
                _ => own,
            }
        }
        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            match region {
                Region::Erased | Region::OPEN if self.filled => Region::UNNAMED,
                region => region,
            }
        }
    }
    let mut fold = Binds {
        ctxt,
        infcx,
        filled: false,
        behind: false,
    };
    fold.fold_ty(ctxt.tcx(), ty)
}

/// `ty`, a fn item a qualified path names, with the lifetimes the path
/// wrote in its types (`<H<'static> as R>::r`) and every other region erased;
/// `None` when it wrote none. A `_` is inferred, so what fills it is erased.
fn user_fn(
    ctxt: &GlobalCtxt<'_>,
    infcx: &InferCtxt<'_, '_>,
    ty: Ty,
    written: &[(Option<usize>, Ty)],
) -> Option<Ty> {
    struct Erase;
    impl shiba_types::Folder for Erase {
        fn fold_region(&mut self, _: &shiba_types::TyCtxt, _: Region) -> Region {
            Region::Erased
        }
    }
    struct Written<'x, 'a, 'pkg>(&'x InferCtxt<'a, 'pkg>, bool);
    impl shiba_types::Folder for Written<'_, '_, '_> {
        fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
            if matches!(tcx.kind_ref(ty), TyKind::Infer(_)) {
                let ty = self.0.resolve(ty);
                return shiba_types::Folder::fold_ty(&mut Erase, tcx, ty);
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
        fn fold_region(&mut self, _: &shiba_types::TyCtxt, region: Region) -> Region {
            self.1 |= matches!(region, Region::Static | Region::Param(_));
            region
        }
    }
    let tcx = ctxt.tcx();
    let TyKind::FnDef(def, substs) = tcx.kind(ty) else {
        return None;
    };
    let mut folder = Written(infcx, false);
    let mut regions: Vec<GenericArg> = substs
        .0
        .iter()
        .filter(|arg| matches!(arg, GenericArg::Region(_)))
        .copied()
        .collect();
    let mut tys: Vec<Ty> = substs
        .tys()
        .map(|ty| shiba_types::Folder::fold_ty(&mut Erase, tcx, ty))
        .collect();
    for &(index, written) in written {
        let written = shiba_types::Folder::fold_ty(&mut folder, tcx, written);
        match index {
            Some(index) => {
                if let Some(slot) = tys.get_mut(index) {
                    *slot = written;
                }
            }
            // An inherent impl's item: the impl's lifetimes and type
            // arguments, as its self type has them where the written one does.
            None if regions.is_empty() => {
                let imp = ctxt.pkg().def(def).parent?;
                let generics = ctxt.generics_of(imp);
                let base = ctxt.lifetimes_above(ctxt.pkg().scope_parent(imp));
                let mut found = vec![Region::Erased; generics.lifetimes.len()];
                let declared = ctxt.type_of(imp)?;
                match_written(tcx, declared, written, base, &mut found, &mut tys);
                regions = found.into_iter().map(GenericArg::Region).collect();
            }
            None => {}
        }
    }
    if !folder.1 {
        return None;
    }
    regions.extend(tys.into_iter().map(GenericArg::Ty));
    Some(tcx.intern(TyKind::FnDef(def, Substs::new(regions))))
}

/// Where `declared` names lifetime `base + i`, `found[i]` is the
/// region `written` has there; where it names type parameter `i`, `tys[i]`
/// is the type `written` has there.
fn match_written(
    tcx: &shiba_types::TyCtxt,
    declared: Ty,
    written: Ty,
    base: u32,
    found: &mut [Region],
    tys: &mut [Ty],
) {
    let put = |found: &mut [Region], declared: Region, written: Region| {
        if let Region::Param(index) = declared {
            if let Some(slot) = index
                .checked_sub(base)
                .and_then(|i| found.get_mut(i as usize))
            {
                *slot = written;
            }
        }
    };
    match (tcx.kind(declared), tcx.kind(written)) {
        (TyKind::Param(index, _), _) => {
            if let Some(slot) = tys.get_mut(index as usize) {
                *slot = written;
            }
        }
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y => {
            for (a, b) in xs.0.iter().zip(&ys.0) {
                match (*a, *b) {
                    (GenericArg::Region(a), GenericArg::Region(b)) => put(found, a, b),
                    (GenericArg::Ty(a), GenericArg::Ty(b)) => {
                        match_written(tcx, a, b, base, found, tys);
                    }
                    _ => {}
                }
            }
        }
        (TyKind::Ref(a, m, x), TyKind::Ref(b, n, y)) if m == n => {
            put(found, a, b);
            match_written(tcx, x, y, base, found, tys);
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            for (x, y) in xs.iter().zip(ys.iter()) {
                match_written(tcx, *x, *y, base, found, tys);
            }
        }
        (TyKind::Array(x, _) | TyKind::Slice(x), TyKind::Array(y, _) | TyKind::Slice(y)) => {
            match_written(tcx, x, y, base, found, tys);
        }
        _ => {}
    }
}

/// Whether an expression may stand on the left of an assignment.
fn is_place(expr: &HirExpr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Res(Res::Local(_), _)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::Index(..)
            | ExprKind::Deref(_)
    )
}

/// How an expression's value is used: moved or copied, read in place, or
/// written in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Value,
    Read,
    Write,
}

/// A captured place, the type before and after each projection, and the
/// reference it is taken by (`None`: by value).
type Capture = (CapturePlace, Vec<Ty>, Option<Mutability>);

/// The captured roots of a closure being analysed and the uses found.
struct CaptureCx<'c> {
    captured: &'c [LocalId],
    is_move: bool,
    uses: Vec<(CapturePlace, Vec<Ty>, Option<Mutability>)>,
    /// Places shiba takes whole where Rust takes parts, if taken by value.
    diverging: Vec<(CapturePlace, Span)>,
    /// captured-rooted places only mentioned.
    mentions: Vec<CapturePlace>,
}

/// The stronger capture: by value, then `&mut`, then `&`.
fn stronger(a: Option<Mutability>, b: Option<Mutability>) -> Option<Mutability> {
    match (a, b) {
        (None, _) | (_, None) => None,
        (Some(Mutability::Mut), _) | (_, Some(Mutability::Mut)) => Some(Mutability::Mut),
        _ => Some(Mutability::Not),
    }
}

/// Places of one root in field order, as Rust lays out the environment.
fn field_order(a: &CapturePlace, b: &CapturePlace) -> std::cmp::Ordering {
    for (x, y) in a.projs.iter().zip(&b.projs) {
        if let (CaptureProj::Field(x), CaptureProj::Field(y)) = (x, y) {
            if x != y {
                return x.cmp(y);
            }
        }
    }
    a.projs.len().cmp(&b.projs.len())
}

/// The place `expr` names as a closure captures it (Rust 2021): a local,
/// projected through fields and through references and `Box`es, implicit or
/// written, with the type before the first projection and after each.
/// `None` for anything else, and past an index, raw pointer or user `Deref`.
pub fn capture_path(
    ctxt: &GlobalCtxt<'_>,
    expr: &HirExpr,
    ty_of: &dyn Fn(&HirExpr) -> Option<Ty>,
    local_of: &dyn Fn(&Res) -> Option<LocalId>,
) -> Option<(CapturePlace, Vec<Ty>)> {
    let tcx = ctxt.tcx();
    let deref = |ty: Ty| match tcx.kind(ty) {
        TyKind::Ref(_, _, inner) => Some(inner),
        TyKind::Adt(id, substs) if probe::is_box(ctxt, id) => substs.ty(0),
        _ => None,
    };
    match &expr.kind {
        ExprKind::Res(res, _) => {
            let local = local_of(res)?;
            let projs = Vec::new();
            Some((CapturePlace { local, projs }, vec![ty_of(expr)?]))
        }
        ExprKind::Deref(inner) => {
            let (mut place, mut tys) = capture_path(ctxt, inner, ty_of, local_of)?;
            tys.push(deref(*tys.last()?)?);
            place.projs.push(CaptureProj::Deref);
            Some((place, tys))
        }
        ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) => {
            let (mut place, mut tys) = capture_path(ctxt, inner, ty_of, local_of)?;
            // Peel references and boxes as SIR lowering does.
            for _ in 0..8 {
                let ty = *tys.last()?;
                let index = match (&expr.kind, tcx.kind(ty)) {
                    (_, TyKind::Ref(..)) => None,
                    (ExprKind::Field(_, name), TyKind::Adt(id, _)) => ctxt
                        .adt_def(id)
                        .and_then(|adt| adt.as_struct())
                        .and_then(|variant| {
                            variant.fields.iter().position(|f| f.name == name.name)
                        }),
                    (ExprKind::TupleField(_, index), TyKind::Tuple(_)) => Some(*index as usize),
                    (ExprKind::TupleField(_, index), TyKind::Adt(id, _))
                        if !probe::is_box(ctxt, id)
                            && (ctxt.adt_def(id).and_then(|adt| adt.as_struct()))
                                .is_some_and(|only| only.kind == VariantKind::Tuple) =>
                    {
                        Some(*index as usize)
                    }
                    _ => None,
                };
                if let Some(index) = index {
                    place.projs.push(CaptureProj::Field(index as u32));
                    tys.push(ty_of(expr)?);
                    return Some((place, tys));
                }
                tys.push(deref(ty)?);
                place.projs.push(CaptureProj::Deref);
            }
            None
        }
        _ => None,
    }
}

/// The expression of a let-chain part.
fn cond_value(part: &CondPart) -> &HirExpr {
    let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
    value
}

/// What an expression writes: itself if there are no patterns, else as the
/// value they are matched with.
type Writes<'w, T> = &'w dyn Fn(&HirExpr, &[&HirPat]) -> T;

/// Whether the closure body assigns to a local it did not bind.
fn mutates_upvar(pkg: &Package, block: &HirBlock, writes: Writes<'_, bool>) -> bool {
    fn walk(pkg: &Package, expr: &HirExpr, writes: Writes<'_, bool>) -> bool {
        if writes(expr, &[]) {
            return true;
        }
        let walk = |expr: &HirExpr| walk(pkg, expr, writes);
        let walk_block = |block: &HirBlock| walk_block(pkg, block, writes);
        let part = |part: &CondPart| walk(cond_value(part)) || matched(part, writes);
        match &expr.kind {
            ExprKind::Assign(_, lhs, rhs) => walk(lhs) || walk(rhs),
            ExprKind::Unary(_, inner)
            | ExprKind::Ref(_, inner)
            | ExprKind::Deref(inner)
            | ExprKind::Try(inner)
            | ExprKind::Cast(inner, _)
            | ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _) => walk(inner),
            ExprKind::Binary(_, lhs, rhs)
            | ExprKind::Index(lhs, rhs)
            | ExprKind::ArrayRepeat(lhs, rhs) => walk(lhs) || walk(rhs),
            ExprKind::Call(callee, args) => walk(callee) || args.iter().any(walk),
            ExprKind::MethodCall(receiver, _, _, args) => walk(receiver) || args.iter().any(walk),
            ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter().any(walk),
            ExprKind::Block(block) => walk_block(block),
            ExprKind::If(cond, then, otherwise) => {
                walk(cond) || walk_block(then) || otherwise.as_ref().is_some_and(|expr| walk(expr))
            }
            ExprKind::Match(scrutinee, arms) => {
                let pats: Vec<&HirPat> = arms.iter().map(|arm| &arm.pat).collect();
                writes(scrutinee, &pats)
                    || walk(scrutinee)
                    || arms.iter().any(|arm| {
                        arm.guard.as_ref().is_some_and(|guard| walk(guard)) || walk_block(&arm.body)
                    })
            }
            ExprKind::Loop(_, block) | ExprKind::Unsafe(block) => walk_block(block),
            ExprKind::While(_, cond, block) => walk(cond) || walk_block(block),
            ExprKind::IfChain(parts, then, otherwise) => {
                parts.iter().any(part)
                    || walk_block(then)
                    || otherwise.as_ref().is_some_and(|expr| walk(expr))
            }
            ExprKind::WhileChain(_, parts, block) => parts.iter().any(part) || walk_block(block),
            ExprKind::For(_, _, iter, block) => walk(iter) || walk_block(block),
            // `writes` judges a nested closure by its captures.
            ExprKind::Closure(..) => false,
            ExprKind::Return(value) | ExprKind::Break(_, value) => {
                value.as_ref().is_some_and(|expr| walk(expr))
            }
            ExprKind::Range(start, end, _) => {
                start.as_ref().is_some_and(|expr| walk(expr))
                    || end.as_ref().is_some_and(|expr| walk(expr))
            }
            ExprKind::StructLit(_, _, fields, base) => {
                fields.iter().any(|(_, value)| walk(value))
                    || base.as_ref().is_some_and(|expr| walk(expr))
            }
            _ => false,
        }
    }

    fn walk_block(pkg: &Package, block: &HirBlock, writes: Writes<'_, bool>) -> bool {
        let walk = |expr: &HirExpr| walk(pkg, expr, writes);
        block.stmts.iter().any(|stmt| match &stmt.kind {
            StmtKind::Let(pat, _, init) => {
                (init.as_ref()).is_some_and(|init| writes(init, &[pat]) || walk(init))
            }
            StmtKind::Expr(expr) => walk(expr),
            StmtKind::Item(_) => false,
        }) || block.tail.as_ref().is_some_and(|tail| walk(tail))
    }

    fn matched(part: &CondPart, writes: Writes<'_, bool>) -> bool {
        matches!(part, CondPart::Let(pat, value) if writes(value, &[pat]))
    }

    walk_block(pkg, block, writes)
}

/// Every assignment in `block` that writes an upvar, with the
/// assignment's span, in source order. rustc reports one E0594 per place.
fn writes_upvar(
    pkg: &Package,
    block: &HirBlock,
    write: Writes<'_, Option<(CapturePlace, Span)>>,
) -> Vec<(CapturePlace, Span)> {
    /// Keep the first write of each place.
    fn note(found: Option<(CapturePlace, Span)>, out: &mut Vec<(CapturePlace, Span)>) {
        if let Some(found) = found {
            if !out.iter().any(|(place, _)| *place == found.0) {
                out.push(found);
            }
        }
    }

    fn walk(
        pkg: &Package,
        expr: &HirExpr,
        write: Writes<'_, Option<(CapturePlace, Span)>>,
        out: &mut Vec<(CapturePlace, Span)>,
    ) {
        note(write(expr, &[]), out);
        macro_rules! walk {
            ($e:expr) => {
                walk(pkg, $e, write, out)
            };
        }
        macro_rules! walk_block {
            ($b:expr) => {
                walk_block(pkg, $b, write, out)
            };
        }
        match &expr.kind {
            ExprKind::Unary(_, inner)
            | ExprKind::Ref(_, inner)
            | ExprKind::Deref(inner)
            | ExprKind::Try(inner)
            | ExprKind::Cast(inner, _)
            | ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _) => walk!(inner),
            ExprKind::Assign(_, lhs, rhs)
            | ExprKind::Binary(_, lhs, rhs)
            | ExprKind::Index(lhs, rhs)
            | ExprKind::ArrayRepeat(lhs, rhs) => {
                walk!(lhs);
                walk!(rhs);
            }
            ExprKind::Call(callee, args) => {
                walk!(callee);
                for arg in args {
                    walk!(arg);
                }
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                walk!(receiver);
                for arg in args {
                    walk!(arg);
                }
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => {
                for item in items {
                    walk!(item);
                }
            }
            ExprKind::Block(block) | ExprKind::Loop(_, block) | ExprKind::Unsafe(block) => {
                walk_block!(block);
            }
            ExprKind::If(cond, then, otherwise) => {
                walk!(cond);
                walk_block!(then);
                if let Some(otherwise) = otherwise {
                    walk!(otherwise);
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                let pats: Vec<&HirPat> = arms.iter().map(|arm| &arm.pat).collect();
                note(write(scrutinee, &pats), out);
                walk!(scrutinee);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        walk!(guard);
                    }
                    walk_block!(&arm.body);
                }
            }
            ExprKind::While(_, cond, block) => {
                walk!(cond);
                walk_block!(block);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                for part in parts {
                    if let CondPart::Let(pat, value) = part {
                        note(write(value, &[pat]), out);
                    }
                    walk!(cond_value(part));
                }
                walk_block!(then);
                if let Some(otherwise) = otherwise {
                    walk!(otherwise);
                }
            }
            ExprKind::WhileChain(_, parts, block) => {
                for part in parts {
                    if let CondPart::Let(pat, value) = part {
                        note(write(value, &[pat]), out);
                    }
                    walk!(cond_value(part));
                }
                walk_block!(block);
            }
            ExprKind::For(_, _, iter, block) => {
                walk!(iter);
                walk_block!(block);
            }
            // A nested closure's writes are its own.
            ExprKind::Closure(..) => {}
            ExprKind::Return(value) | ExprKind::Break(_, value) => {
                if let Some(value) = value {
                    walk!(value);
                }
            }
            ExprKind::Range(start, end, _) => {
                for bound in [start, end].into_iter().flatten() {
                    walk!(bound);
                }
            }
            ExprKind::StructLit(_, _, fields, base) => {
                for (_, value) in fields {
                    walk!(value);
                }
                if let Some(base) = base {
                    walk!(base);
                }
            }
            _ => {}
        }
    }

    fn walk_block(
        pkg: &Package,
        block: &HirBlock,
        write: Writes<'_, Option<(CapturePlace, Span)>>,
        out: &mut Vec<(CapturePlace, Span)>,
    ) {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Let(pat, _, Some(init)) => {
                    note(write(init, &[pat]), out);
                    walk(pkg, init, write, out);
                }
                StmtKind::Expr(expr) => walk(pkg, expr, write, out),
                _ => {}
            }
        }
        if let Some(tail) = &block.tail {
            walk(pkg, tail, write, out);
        }
    }

    let mut out = Vec::new();
    walk_block(pkg, block, write, &mut out);
    out
}

/// The integer range a type can hold: its minimum and its maximum.
/// `pointer_size` is in bytes and sizes `isize`/`usize`.
pub(crate) fn int_bounds(kind: TyKind, pointer_size: u64) -> Option<(i128, u128)> {
    let bits = pointer_size * 8;
    match kind {
        TyKind::Int(int) => Some(match int {
            IntTy::I8 => (i128::from(i8::MIN), i8::MAX as u128),
            IntTy::I16 => (i128::from(i16::MIN), i16::MAX as u128),
            IntTy::I32 => (i128::from(i32::MIN), i32::MAX as u128),
            IntTy::I64 => (i128::from(i64::MIN), i64::MAX as u128),
            IntTy::I128 => (i128::MIN, i128::MAX as u128),
            IntTy::Isize => (-(1i128 << (bits - 1)), (1u128 << (bits - 1)) - 1),
        }),
        TyKind::Uint(uint) => Some(match uint {
            UintTy::U8 => (0, u128::from(u8::MAX)),
            UintTy::U16 => (0, u128::from(u16::MAX)),
            UintTy::U32 => (0, u128::from(u32::MAX)),
            UintTy::U64 => (0, u128::from(u64::MAX)),
            UintTy::U128 => (0, u128::MAX),
            UintTy::Usize => (0, (1u128 << bits) - 1),
        }),
        _ => None,
    }
}

/// `ty` with every occurrence of `from` replaced by `to`.
fn replace_ty(tcx: &shiba_types::TyCtxt<'_>, ty: Ty, from: Ty, to: Ty) -> Ty {
    struct Replace(Ty, Ty);
    impl shiba_types::Folder for Replace {
        fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
            if ty == self.0 {
                return self.1;
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    shiba_types::Folder::fold_ty(&mut Replace(from, to), tcx, ty)
}

/// The operator as it is written, for a diagnostic.
fn binop_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

/// Whether `op` is one of `& | ^ << >>`, which the compiler lowers itself
/// rather than through a `std::ops` trait.
fn is_bit_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
    )
}

/// The trait method a binary operator calls, if its trait has one.
/// The operator a bit method stands for, when it is the deprecated spelling.
fn bit_method(name: &str) -> Option<&'static str> {
    Some(match name {
        "bit_and" => "&",
        "bit_or" => "|",
        "bit_xor" => "^",
        "bit_not" => "!",
        "shl" => "<<",
        "shr" => ">>",
        _ => return None,
    })
}

fn binop_method(op: BinOp) -> Option<&'static str> {
    Some(match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => "lt",
        BinOp::Gt => "gt",
        BinOp::Le => "le",
        BinOp::Ge => "ge",
        BinOp::And | BinOp::Or => return None,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => return None,
    })
}

/// The trait method a unary operator calls.
fn unop_method(op: UnOp) -> &'static str {
    match op {
        UnOp::Neg => "neg",
        UnOp::Not => "not",
    }
}

/// The `std::ops` struct a range expression builds.
fn range_name(start: bool, end: bool, inclusive: bool) -> &'static str {
    match (start, end, inclusive) {
        (true, true, false) => "Range",
        (true, true, true) => "RangeInclusive",
        (true, false, _) => "RangeFrom",
        (false, true, false) => "RangeTo",
        (false, true, true) => "RangeToInclusive",
        (false, false, _) => "RangeFull",
    }
}

/// OS text is `&str`/`String`, so `OsStr` habits miss.
/// The most combinations a guarded arm's binding or-patterns may have.
const MAX_GUARDED_ALTERNATIVES: usize = 256;

const OS_TEXT_NOTE: &str = "OS text is `&str`/`String` in shiba (`env::args()`, \
     `Path::file_name()`, `extension()`); an `OsStr`/`OsString` gives one with \
     `to_str()` or `to_string_lossy()`";

/// No safe pointer is made of an `unsafe fn`.
const UNSAFE_FN_NOTE: &str = "an `unsafe fn` is not a safe `fn`: call it in an `unsafe` block \
     inside a closure";

/// A `&fn(..)` parameter wants the pointer, not a borrow of one.
const FN_REF_NOTE: &str = "a function item and a non-capturing closure coerce to \
     `fn(..)` by value, not behind `&`: take `f: fn(..)` instead of `&fn(..)`";

/// The `OsStr` method a Rust habit calls on text that is already `str`.
/// Whether `block` ends in the name of a function.
fn fn_item_tail(block: &HirBlock) -> bool {
    let Some(tail) = &block.tail else {
        return false;
    };
    match &tail.kind {
        ExprKind::Res(..) => true,
        ExprKind::Block(block) | ExprKind::Unsafe(block) => fn_item_tail(block),
        ExprKind::If(_, then, _) | ExprKind::IfChain(_, then, _) => fn_item_tail(then),
        ExprKind::Match(_, arms) => arms.iter().any(|arm| fn_item_tail(&arm.body)),
        _ => false,
    }
}

fn os_text_method(tcx: &TyCtxt, name: &str, receiver: Ty) -> Option<&'static str> {
    let text = match tcx.kind(receiver) {
        TyKind::Str => true,
        TyKind::Adt(id, _) => tcx.def_name(id).as_str() == "String",
        _ => false,
    };
    (text
        && matches!(
            name,
            "to_string_lossy" | "into_string" | "as_os_str" | "to_os_string" | "into_os_string"
        ))
    .then_some(OS_TEXT_NOTE)
}

/// A `fn` pointer binds the lifetimes of its item that its inputs name
/// and no bound does.
/// The late-bound lifetimes of `id` (bound in its `fn` pointer); the
/// rest are early-bound, chosen where the item is named.
pub fn late_bound(ctxt: &GlobalCtxt<'_>, id: DefId) -> Vec<u32> {
    ctxt.fn_sig(id)
        .map(|sig| LateBound::of(ctxt, id, &sig.inputs).0)
        .unwrap_or_default()
}

struct LateBound(Vec<u32>);

impl LateBound {
    fn of(ctxt: &GlobalCtxt<'_>, id: DefId, inputs: &[Ty]) -> LateBound {
        // The lifetimes of a struct's constructor are the struct's, as those of a variant.
        if ctxt.pkg().def(id).kind == DefKind::Struct {
            return LateBound(Vec::new());
        }
        struct Named(Vec<u32>);
        impl Folder for Named {
            fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
                if let Region::Param(index) = region {
                    self.0.push(index);
                }
                region
            }
        }
        let mut named = Named(Vec::new());
        for &ty in inputs {
            named.fold_ty(ctxt.tcx(), ty);
        }
        let mut early = Named(Vec::new());
        for bound in ctxt.predicates_of(id) {
            early.fold_trait_ref(ctxt.tcx(), bound.clone());
        }
        for binding in ctxt.bindings_of(id) {
            early.fold_ty(ctxt.tcx(), binding.value);
        }
        let own = ctxt.lifetimes_above(ctxt.pkg().scope_parent(id))..ctxt.lifetimes_above(Some(id));
        let outlives = ctxt.declared_outlives(id);
        early.0.extend(ctxt.declared_static(id));
        named.0.retain(|index| {
            own.contains(index)
                && !early.0.contains(index)
                && !outlives.iter().any(|&(a, b)| a == *index || b == *index)
        });
        LateBound(named.0)
    }
}

impl Folder for LateBound {
    fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Param(index) if self.0.contains(&index) => Region::Erased,
            other => other,
        }
    }
}

/// Leaves the bound lifetimes of a `fn` pointer's inputs or output to be inferred.
struct Unnamed;

impl Folder for Unnamed {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        match tcx.kind(ty) {
            // These bind their own.
            TyKind::FnPtr(..) | TyKind::Dyn(..) => ty,
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Erased => Region::UNNAMED,
            other => other,
        }
    }
}

/// How many places in `tys` have a lifetime.
fn regions_in(tcx: &TyCtxt, tys: &[Ty]) -> usize {
    struct Count(usize);
    impl Folder for Count {
        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            self.0 += 1;
            region
        }
    }
    let mut count = Count(0);
    for &ty in tys {
        count.fold_ty(tcx, ty);
    }
    count.0
}

/// Whether two `fn` pointers of one shape bind (an erased lifetime) and
/// name a lifetime at the same place. One still to infer is either.
fn binders_differ(tcx: &TyCtxt, a: Ty, b: Ty) -> bool {
    struct Regions(Vec<Option<bool>>);
    impl Folder for Regions {
        fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
            let known = region != Region::UNNAMED;
            self.0.push(known.then_some(region == Region::Erased));
            region
        }
    }
    let (mut x, mut y) = (Regions(Vec::new()), Regions(Vec::new()));
    x.fold_ty(tcx, a);
    y.fold_ty(tcx, b);
    x.0.len() == y.0.len()
        && (x.0.iter().zip(&y.0)).any(|(x, y)| x.is_some() && y.is_some() && x != y)
}

/// `ty` with each `dyn` whose region is inferred given the region of
/// the `dyn` in the same place of `like`, or `None` when the shapes differ.
fn static_dyns(tcx: &TyCtxt<'_>, ty: Ty, like: Ty) -> Option<Ty> {
    let kind = match (tcx.kind(ty), tcx.kind(like)) {
        (TyKind::Dyn(refs, bindings, Region::Erased), TyKind::Dyn(other, _, Region::Static))
            if refs.len() == other.len() =>
        {
            TyKind::Dyn(refs, bindings, Region::Static)
        }
        (TyKind::Dyn(refs, bindings, region), TyKind::Dyn(other, _, other_region))
            if refs.len() == other.len() && region == other_region =>
        {
            TyKind::Dyn(refs, bindings, region)
        }
        (TyKind::Adt(id, substs), TyKind::Adt(other, like)) if id == other => {
            if substs.len() != like.len() {
                return None;
            }
            let mut args = Vec::with_capacity(substs.len());
            for (arg, like) in substs.0.iter().zip(&like.0) {
                args.push(match (arg, like) {
                    (GenericArg::Ty(ty), GenericArg::Ty(like)) => {
                        GenericArg::Ty(static_dyns(tcx, *ty, *like)?)
                    }
                    (GenericArg::Region(_), GenericArg::Region(_)) => *arg,
                    _ => return None,
                });
            }
            TyKind::Adt(id, Substs::new(args))
        }
        (TyKind::Tuple(items), TyKind::Tuple(other)) if items.len() == other.len() => {
            let items = items
                .iter()
                .zip(&other)
                .map(|(&ty, &like)| static_dyns(tcx, ty, like))
                .collect::<Option<Vec<_>>>()?;
            TyKind::Tuple(items)
        }
        (TyKind::Ref(region, mutability, inner), TyKind::Ref(_, other, like))
            if mutability == other =>
        {
            TyKind::Ref(region, mutability, static_dyns(tcx, inner, like)?)
        }
        _ if !has_dyn(tcx, ty) => return Some(ty),
        _ => return None,
    };
    Some(tcx.intern(kind))
}

fn has_dyn(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(tcx.kind_ref(ty), TyKind::Dyn(..)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}
