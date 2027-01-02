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
use shiba_hir::{DefId, DefKind};
use shiba_sir::Body;
use shiba_span::Span;
use shiba_typeck::{GlobalCtxt, ImplSource, InferCtxt};
use shiba_types::{Layers, Region, RegionVar, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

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
    /// Per local whose type hides some borrow it can hold (a closure), those the regions it does
    /// name show that its drop may read.
    pub drop_hidden: FxHashMap<shiba_sir::Local, BitSet>,
    pub errors: Vec<(Span, String)>,
    /// Spans the checker could not relate, reported as E0805.
    pub gaps: Vec<Gap>,
}

/// A trait, its self type, type arguments and region arguments.
type Goal = (DefId, Ty, Vec<Ty>, Vec<Region>);

pub(super) struct Build<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: &'a Body,
    /// What `check_fn_types` told of a constant.
    refused: Option<&'a crate::Refused>,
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
    /// What `auto_holds` is asking.
    auto_asked: rustc_hash::FxHashSet<(DefId, Ty)>,
    /// What it still has to ask.
    auto_next: Vec<(DefId, Ty)>,
    /// The regions of the elided lifetimes in a bound's arguments, once per
    /// statement for the same bound on the same type.
    elided: FxHashMap<(DefId, Ty, Vec<Ty>), Vec<Ty>>,
    has_regions: FxHashMap<Ty, bool>,
    has_bounds: FxHashMap<Ty, bool>,
    /// Whether `formed` is at work.
    forming: bool,
    /// `normalize` goes into a `dyn` too.
    in_dyns: bool,
    /// Those of one statement that it has looked at.
    formed: FxHashSet<Ty>,
    /// Each region that a struct or enum asks another to outlive, where, and which it is.
    asked: Vec<(Span, u32, DefId)>,
    /// The associated type for which a parameter's variable was asked, and where.
    owed: FxHashMap<(Span, u32), Ty>,
    /// Whether what no impl gives may be left to a bound.
    lenient: bool,
    locals: Vec<Ty>,
    /// The lifetimes that a closure's written parameter types bind: a call picks them.
    binds: Vec<u32>,
    next: u32,
    /// The `fn` types around the part that `normalize` looks at.
    layers: Layers,
    /// Universal regions: numbered below this, and placeholders.
    universals: u32,
    placeholders: FxHashSet<u32>,
    /// The `Self` of the trait impl whose method the body is, and how many lifetimes the impl
    /// has, while the signature is read.
    impl_self: Option<(Ty, u32)>,
    /// An item's early-bound lifetimes, chosen where it is named: no
    /// placeholder may reach one.
    early: FxHashSet<u32>,
    /// Where each placeholder was instantiated.
    origins: FxHashMap<u32, Span>,
    known: FxHashSet<(u32, u32)>,
    /// `(long, short, other, any)`: what a call asks, `long: short`, holds as well when
    /// `long: other`, `other: any` and `any: short` do. See `Build::swap`.
    swaps: Vec<(u32, u32, u32, u32)>,
    /// The same of a callable that is not called here. See `Build::leave_to_caller`.
    later: Vec<(u32, u32, u32, u32)>,
    /// The edges that these two are of.
    noted: Vec<std::ops::Range<usize>>,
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
            Some(other) => other.no_end = other.no_end.or(gap.no_end),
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

    /// `owed_by`, with the associated types in a `dyn` that are known replaced: where
    /// `I::Item` is `u8`, a `dyn Fn(I::Item)` owes nothing for `I`.
    pub(super) fn owes(&mut self, ty: Ty) -> Vec<u32> {
        let before = std::mem::replace(&mut self.in_dyns, true);
        let ty = self.normalize(ty);
        self.in_dyns = before;
        if self.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
            self.note_owed(ty);
        }
        self.owed_by(ty)
    }

    /// Keeps which associated types in `ty` owe their components, for an error to name.
    fn note_owed(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut stack = vec![ty];
        while let Some(part) = stack.pop() {
            if matches!(tcx.kind_ref(part), TyKind::Projection { .. }) {
                if !self.proj_vars.contains_key(&ty::erase(tcx, part)) {
                    for v in self.owed_by(part) {
                        self.owed.entry((self.span, v)).or_insert(part);
                    }
                }
                continue;
            }
            stack.extend(free_parts(tcx, part));
        }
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

/// Whether `region`, in a type of this body, is one that a `fn` type around it binds.
fn is_bound(region: Region) -> bool {
    region == Region::Erased || region.is_unknown()
}

fn var(region: Region) -> u32 {
    match region {
        Region::Infer(RegionVar(var)) if !region.is_unknown() => var,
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

    /// `v` as a `where` clause writes it, and whether the function itself declares it.
    fn bound_name(&self, v: u32) -> Option<(String, bool)> {
        if v == STATIC {
            return Some(("'static".to_string(), false));
        }
        let own = self.owner?;
        if let Some(name) = self.param_names.get(&v) {
            let first = self.ctxt.generics_of(own).offset;
            let ours = (self.param_vars.iter()).any(|(&at, &var)| var == v && at >= first);
            return Some((name.clone(), ours));
        }
        if v > self.named {
            return None;
        }
        let above = self.ctxt.lifetimes_above(self.ctxt.pkg().scope_parent(own));
        // A `'_` of the header cannot be written in a bound.
        let name = (self.ctxt.lifetime_name(own, v - 1)).filter(|name| name.as_str() != "_")?;
        Some((format!("'{name}"), v > above))
    }

    /// The error at `span` that `long` does not outlive `short`, if a struct or an enum
    /// declares that it does: which one, and what to write.
    fn declared_need(&self, long: u32, short: u32, span: Span) -> Option<String> {
        if self.placeholders.contains(&short) {
            return None;
        }
        let same = |&&(at, to, _): &&(Span, u32, DefId)| at == span && to == short;
        let what = self.tcx().def_name(self.asked.iter().find(same)?.2);
        if let Some((bound, place)) = self.bound(long, short, span) {
            return Some(format!(
                "`{what}` needs `{bound}`: add `where {bound}` to this {place}"
            ));
        }
        Some(match self.bound_name(long) {
            _ if short == STATIC => {
                format!("`{what}` needs a lifetime here to be `'static`: write `'static` for it")
            }
            Some((name, _)) if long != STATIC => {
                let long = self.owed_name(long, span).unwrap_or(name);
                let new = self.unused_name();
                format!(
                    "`{what}` needs `{long}` to outlive a lifetime that has no name here: name it, \
                     as `{new}`, and add `where {long}: {new}` to this function"
                )
            }
            _ => format!(
                "`{what}` needs one lifetime here to outlive another: give both a name, and \
                 add `where 'long: 'short` with those names"
            ),
        })
    }

    /// The bound that `long` outlives `short`, asked at `span`, if it can be written, and
    /// what to write it on.
    fn bound(&self, long: u32, short: u32, span: Span) -> Option<(String, &'static str)> {
        let ((long_name, ours), (short, too)) = (self.bound_name(long)?, self.bound_name(short)?);
        let long = self.owed_name(long, span).unwrap_or(long_name);
        let pkg = self.ctxt.pkg();
        let kind = |id: DefId| pkg.def(id).kind;
        let place = match kind(self.owner?) {
            DefKind::Struct => "struct",
            DefKind::Enum => "enum",
            DefKind::Impl => "impl",
            _ if !(ours || too)
                && (pkg.def(self.owner?).parent).is_some_and(|id| kind(id) == DefKind::Impl) =>
            {
                "impl"
            }
            _ => "function",
        };
        Some((format!("{long}: {short}"), place))
    }

    /// The associated type that asks `v`, the variable of a parameter, at `span`.
    fn owed_name(&self, v: u32, span: Span) -> Option<String> {
        let ty = *self.owed.get(&(span, v))?;
        let tcx = self.tcx();
        match tcx.kind(ty) {
            TyKind::Projection { substs, name, .. } => match tcx.kind(substs.ty(0)?) {
                TyKind::Param(_, of) => Some(format!("{of}::{name}")),
                _ => Some(ty.display(tcx).to_string()),
            },
            _ => None,
        }
    }

    /// A name for a lifetime that none here has.
    fn unused_name(&self) -> String {
        let taken = |name: &String| {
            (0..self.named).any(|at| {
                (self.owner.and_then(|own| self.ctxt.lifetime_name(own, at)))
                    .is_some_and(|other| format!("'{other}") == *name)
            })
        };
        (('a'..='z')
            .map(|c| format!("'{c}"))
            .find(|name| !taken(name)))
        .unwrap_or_else(|| "'long".to_string())
    }

    /// Whether `v` is a lifetime of a method that a trait declares: a bound on it is the trait's.
    fn of_trait(&self, v: u32) -> bool {
        let own = self.owner.and_then(|own| self.ctxt.pkg().def(own).parent);
        let Some(id) = own.filter(|&id| self.ctxt.impl_trait_ref(id).is_some()) else {
            return false;
        };
        v != STATIC && v > self.ctxt.lifetimes_above(Some(id))
    }

    /// That `from` does not outlive `to`, as asked at `span`, and the bound that is missing.
    fn too_short(&self, from: u32, to: u32, span: Span) -> String {
        let long = match self.owed_name(from, span) {
            Some(name) => format!("the type `{name}`"),
            None => self.describe(from),
        };
        let short = if to < self.universals {
            self.describe(to)
        } else {
            "any lifetime a call may pick".to_string()
        };
        // A lifetime of a function is seldom meant to be longer.
        let advice = (self.bound(from, to, span))
            .filter(|&(_, place)| {
                place != "function" || (self.param_names.contains_key(&from) && !self.of_trait(to))
            })
            .map_or_else(String::new, |(bound, place)| {
                format!("; add `where {bound}` to this {place}")
            });
        format!("lifetime may not live long enough: {long} must outlive {short}{advice}")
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
