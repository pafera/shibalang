//! Region variables per local and call, outlives constraints from the
//! SIR and the selected impls, checked as rustc's NLL does.

mod assign;
mod build;
mod closure;
mod coerce;
mod drop_impl;
mod project;
mod prove;
mod relate;
mod solve;
mod ty;

pub(crate) use assign::{
    any_part, function_of, hides_any, hides_fn, opaque_regions, same_head, split, unsizes,
};
pub(crate) use closure::summaries;
pub use drop_impl::{check_fields, check_types};
pub(crate) use solve::solve;
pub use solve::{check_impl, check_valued};

pub(crate) use ty::Summaries;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_sir::Body;
use shiba_span::Span;
use shiba_typeck::{GlobalCtxt, ImplSource, InferCtxt};
use shiba_types::{Region, RegionVar, Substs, TraitRef, Ty, TyCtxt, TyKind};

use crate::bitset::BitSet;
use crate::dataflow::Location;
use crate::regions::ty::vars_of;

/// The lifetime every type has: `'static`.
const STATIC: u32 = 0;

#[cfg(test)]
pub(crate) use ty::variances as variance_of;

/// The constraints of one body, solved.
pub(crate) struct Solved {
    /// Per borrow, the loans in scope at each point (block, then statement).
    pub live: Vec<Vec<BitSet>>,
    /// Loans that outlive the body.
    pub escaping: BitSet,
    /// Per local whose type shows every borrow it can hold, the loans it may:
    /// the others' regions reach none its type names.
    pub holds: Vec<Option<BitSet>>,
    /// The same of what its drop may read: the borrows in its `drop_parts`.
    pub drop_holds: Vec<Option<BitSet>>,
    pub errors: Vec<(Span, String)>,
    /// Spans the checker could not relate, reported as E0805.
    pub gaps: Vec<Gap>,
}

/// A trait, its self type, type arguments and region arguments.
type Goal = (DefId, Ty, Vec<Ty>, Vec<Region>);

pub(super) struct Build<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: &'a Body,
    summaries: &'a Summaries,
    infcx: InferCtxt<'a, 'pkg>,
    kinds: FxHashMap<DefId, shiba_typeck::ClosureKind>,
    env: Vec<TraitRef>,
    env_erased: Vec<TraitRef>,
    bindings: Vec<shiba_typeck::Binding>,
    selected: FxHashMap<(DefId, Ty, Vec<Ty>), Option<ImplSource>>,
    /// What `holds` related at `proved_at`, region variables and all.
    proved: FxHashMap<Goal, Option<(DefId, Substs)>>,
    proved_at: Span,
    /// The regions of the elided lifetimes in a bound's arguments, once per
    /// statement for the same bound on the same type.
    elided: FxHashMap<(DefId, Ty, Vec<Ty>), Vec<Ty>>,
    has_regions: FxHashMap<Ty, bool>,
    has_bounds: FxHashMap<Ty, bool>,
    /// The types that `formed` looks at, each for the one before it.
    forming: Vec<Ty>,
    /// Those of one statement that it has looked at.
    formed: FxHashSet<Ty>,
    /// Whether what no impl gives may be left to a bound.
    lenient: bool,
    locals: Vec<Ty>,
    /// The lifetimes that a closure's written parameter types bind: a call picks them.
    binds: Vec<u32>,
    next: u32,
    /// Universal regions: numbered below this, and placeholders.
    universals: u32,
    placeholders: FxHashSet<u32>,
    /// An item's early-bound lifetimes, chosen where it is named: no
    /// placeholder may reach one.
    early: FxHashSet<u32>,
    /// Where each placeholder was instantiated.
    origins: FxHashMap<u32, Span>,
    known: FxHashSet<(u32, u32)>,
    edges: Vec<(u32, u32)>,
    spans: Vec<Span>,
    span: Span,
    loans: FxHashMap<Location, u32>,
    depth: u32,
    /// How many types the outermost `normalize` running has looked at.
    steps: Option<u32>,
    /// One of them had no end: no other is looked at.
    endless: bool,
    /// The associated types that `normalize` is replacing, each met in the last.
    expanding: Vec<Ty>,
    /// The one that set `endless`.
    no_end: Option<NoEnd>,
    named: u32,
    opaque: Option<DefId>,
    /// The one type, with its regions, behind each `impl Trait` the body
    /// returns: every `return` agrees on it.
    hidden: FxHashMap<u32, Ty>,
    /// Whether this is the check of an impl: typeck leaves it the bounds on the
    /// type parameters that its trait's supertraits ask for.
    of_impl: bool,
    /// Whether the bounds that `deep_env` finds are assumed too.
    deep: bool,
    /// Whether nothing was found to make a bound hold, so what it asks is not known.
    missed: bool,
    /// In the check of an impl, what it gives for the trait's item at hand.
    given: Option<Given>,
    gaps: Vec<Gap>,
    /// The fn whose declared lifetimes `describe` names, and whose
    /// arguments name an elided one.
    owner: Option<DefId>,
    /// Per type parameter, the region variable standing for it, so
    /// `T: 'r` is an outlives edge rather than a yes/no test. Numbered below
    /// `universals`, so an undeclared `T: 'r` is a demand like `'a: 'b`.
    param_vars: FxHashMap<u32, u32>,
    /// The name of each such variable, for `describe`.
    param_names: FxHashMap<u32, String>,
    /// What `describe` calls a region of a trait's item that an impl is held to.
    region_names: FxHashMap<u32, String>,
    /// Per projection (erased), or parameter `param_vars` lacks, its
    /// own variable, as `param_vars`.
    proj_vars: FxHashMap<Ty, u32>,
    /// Each projection variable's components (its parameters' and
    /// regions' variables), or `None` when one is unnamed: `P: 'r` holds if
    /// every component outlives `'r`.
    proj_parts: Vec<(u32, Option<Vec<u32>>)>,
    /// Each ADT's implied `(type parameter, lifetime)` bounds, in its
    /// own parameter positions, worked out once per body. A set, not a list:
    /// the fixpoint only ever grows it, so a cycle settles instead of
    /// flipping between two orderings of the same bounds.
    implied: FxHashMap<DefId, FxHashSet<(u32, u32)>>,
}

/// The type an impl's method returns where its trait says `impl Trait`, or its
/// `type Item<'x>` is for any `'x`.
struct Given {
    trait_: DefId,
    /// The associated type's, a hidden one for `impl Trait`.
    name: shiba_ast::Symbol,
    /// The impl's, erased.
    self_ty: Ty,
    ty: Ty,
    /// What an elided region in the trait's bounds is, when not any.
    elided: Option<Region>,
}

/// Where the checker could not relate a body's lifetimes.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Gap {
    span: Span,
    /// An associated type that is a type with itself in it.
    no_end: Option<NoEnd>,
    /// The bounds of a type ask for ever larger types.
    grows: bool,
}

/// The associated type `name` of `trait_`, which has no end.
#[derive(Clone, Copy, PartialEq)]
struct NoEnd {
    trait_: DefId,
    name: shiba_ast::Symbol,
    /// A bound says what it is, not an impl.
    bound: bool,
}

/// One report per body, at each maximal span the checker could not
/// relate. A gap nests: an unrelatable call's arguments are unrelatable too,
/// so only the outermost span of each fault is reported.
pub(crate) fn gap_diagnostics(tcx: &TyCtxt<'_>, gaps: Vec<Gap>) -> Vec<shiba_diag::Diagnostic> {
    let mut found: Vec<Gap> = Vec::new();
    for gap in gaps {
        // One report of a type without an end is enough: nothing after it is looked at.
        let same = |other: &&mut Gap| {
            other.span == gap.span || (gap.no_end.is_some() && other.no_end == gap.no_end)
        };
        match found.iter_mut().find(same) {
            Some(other) => {
                other.no_end = other.no_end.or(gap.no_end);
                other.grows |= gap.grows;
            }
            None => found.push(gap),
        }
    }
    let maximal = found.iter().filter(|Gap { span, .. }| {
        !found.iter().any(|Gap { span: other, .. }| {
            other != span
                && other.file == span.file
                && other.lo <= span.lo
                && span.hi <= other.hi
                && (other.lo < span.lo || span.hi < other.hi)
        })
    });
    maximal
        .map(|gap| {
            if let Some(NoEnd {
                trait_,
                name,
                bound,
            }) = gap.no_end
            {
                let trait_ = tcx.def_name(trait_);
                if !bound {
                    let text = shiba_typeck::no_end_message(trait_, name);
                    return shiba_diag::Diagnostic::error(shiba_diag::codes::E0723, gap.span, text);
                }
                let text = format!(
                    "the bound `{trait_}<{name} = ..>` has no end: the type in it contains \
                     `{name}` again"
                );
                let note =
                    format!("replacing `{trait_}::{name}` by what the bound says never stops");
                return shiba_diag::Diagnostic::error(shiba_diag::codes::E0723, gap.span, text)
                    .with_extra("note", note);
            }
            if gap.grows {
                return shiba_diag::Diagnostic::error(
                    shiba_diag::codes::E0723,
                    gap.span,
                    "the bounds of a type here have no end: each asks for a larger type",
                )
                .with_extra(
                    "note",
                    "leave out the bound that names the type itself with more around it, or \
                     nest the type less deep",
                );
            }
            shiba_diag::Diagnostic::error(
                shiba_diag::codes::E0805,
                gap.span,
                "the compiler cannot relate these lifetimes; write their types",
            )
            .with_extra(
                "note",
                "this is a gap in the compiler's region check, not a fault in your \
                 program; please report it with the program that caused it",
            )
        })
        .collect()
}

impl Build<'_, '_> {
    /// The region variables of the type parameters `ty` mentions —
    /// `T`, `Vec<T>`, an impl's `T`. Empty for a type with no parameter.
    ///
    /// A projection is its own variable, not descended into:
    /// `<I as Iterator>::Item: 'r` is a bound on the associated type, which
    /// holds if declared or if all its components outlive `'r` (`close`).
    /// One with no variable is walked when `demand`, skipped otherwise.
    pub(super) fn params_of(&self, ty: Ty) -> Vec<u32> {
        self.params_in(ty, false)
    }

    /// `params_of` for a demand: an unknown projection owes its components.
    pub(super) fn owed_by(&self, ty: Ty) -> Vec<u32> {
        self.params_in(ty, true)
    }

    fn params_in(&self, ty: Ty, demand: bool) -> Vec<u32> {
        let tcx = self.tcx();
        let mut out = Vec::new();
        let mut stack = vec![ty];
        while let Some(part) = stack.pop() {
            let var = match tcx.kind(part) {
                TyKind::Param(index, _) => (self.param_vars.get(&index))
                    .or_else(|| self.proj_vars.get(&part))
                    .copied(),
                TyKind::Projection { .. } => {
                    let var = self.proj_vars.get(&ty::erase(tcx, part)).copied();
                    if var.is_none() && demand {
                        stack.extend(free_parts(tcx, part));
                    }
                    if let Some(var) = var.filter(|var| !out.contains(var)) {
                        out.push(var);
                    }
                    continue;
                }
                _ => None,
            };
            if let Some(var) = var.filter(|var| !out.contains(var)) {
                out.push(var);
            }
            // A closure outlives what it captures does, not its function's parameters.
            if let TyKind::Closure(_, substs) = tcx.kind_ref(part) {
                stack.extend(substs.ty(0));
                continue;
            }
            stack.extend(free_parts(tcx, part));
        }
        out
    }
}

/// The types `ty` mentions, less a `dyn`'s own `Self`: the object
/// binds it, so it is no parameter of the body (as in `free()("abc")`).
pub(super) fn free_parts(tcx: &shiba_types::TyCtxt<'_>, ty: Ty) -> Vec<Ty> {
    match tcx.kind_ref(ty) {
        TyKind::Dyn(refs, bindings, _) => (refs.iter())
            .flat_map(|reference| reference.substs.tys())
            .chain(bindings.iter().map(|&(_, value)| value))
            .collect(),
        _ => ty.walk(tcx).collect(),
    }
}

impl Build<'_, '_> {
    /// A span the checker could not relate, reported as E0805.
    fn gap(&mut self) {
        self.gaps.push(Gap {
            span: self.span,
            no_end: None,
            grows: false,
        });
    }

    /// The type the checker had to make an error, unless it
    /// already was one.
    fn error_ty(&mut self, from: Ty) -> Ty {
        if !from.has_error(self.tcx()) {
            self.gap();
        }
        self.tcx().error()
    }
}

pub(super) fn infer(var: u32) -> Region {
    Region::Infer(RegionVar(var))
}

fn var(region: Region) -> u32 {
    match region {
        Region::Infer(RegionVar(var)) => var,
        _ => STATIC,
    }
}

impl Build<'_, '_> {
    /// A region as an error names it.
    fn describe(&self, v: u32) -> String {
        if v == STATIC {
            return "'static".to_string();
        }
        // A type parameter's own variable.
        if let Some(name) = self.param_names.get(&v) {
            return format!("the type `{name}`");
        }
        if let Some(name) = self.region_names.get(&v) {
            return name.clone();
        }
        if v <= self.named {
            // The name the source wrote, as rustc prints it.
            if let Some(name) = self
                .owner
                .and_then(|def| self.ctxt.lifetime_name(def, v - 1))
            {
                return format!("'{name}");
            }
            return "a lifetime of the signature".to_string();
        }
        if self.placeholders.contains(&v) {
            return "any lifetime the callee picks".to_string();
        }
        if v < self.universals {
            // An elided lifetime of the signature has no name, so it is
            // named by the argument whose type holds it, as rustc's "this
            // parameter takes on the lifetime of ..." does.
            for index in 1..=self.body.arg_count {
                if vars_of(self.tcx(), self.locals[index]).contains(&v) {
                    if let Some(name) = self.body.local(shiba_sir::Local(index as u32)).name {
                        return format!("the lifetime of `{name}`");
                    }
                }
            }
            return "an elided lifetime of the signature".to_string();
        }
        "a borrow in this body".to_string()
    }

    /// `SHIBA_DUMP_REGIONS=1`: the body's locals, placeholders and edges, on stderr.
    fn dump(&self) {
        if std::env::var_os("SHIBA_DUMP_REGIONS").is_none() {
            return;
        }
        let tcx = self.ctxt.tcx();
        eprintln!(
            "regions: body {:?} named={} universals={} vars={}",
            self.body.span, self.named, self.universals, self.next
        );
        for (index, ty) in self.locals.iter().enumerate() {
            eprintln!("  _{index}: {}", ty.display(tcx));
        }
        let mut placeholders: Vec<u32> = self.placeholders.iter().copied().collect();
        placeholders.sort_unstable();
        for p in placeholders {
            eprintln!("  placeholder '?{p} from {:?}", self.origins.get(&p));
        }
        for (&(long, short), span) in self.edges.iter().zip(&self.spans) {
            eprintln!("  '?{long}: '?{short} at {span:?}");
        }
    }
}
