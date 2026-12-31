//! Lifetimes of the trait's method against those of the impl's. What is not known is passed
//! over: it refuses nothing.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_types::{Folder, GenericArg, Region, RegionVar, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::facts::Facts;
use super::variances::variances;
use crate::global::GlobalCtxt;
use crate::variances::{Guess, Var};

/// A callable's parameters and result.
type Sig = (Vec<Ty>, Ty);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Node {
    Static,
    /// A lifetime of the impl's.
    Impl(u32),
    /// A lifetime of the trait method's (a mark), any for the impl's method.
    Trait(u32),
    /// A lifetime chosen at each call: the impl method's, a callable's or an impl's.
    Own(u32),
}

/// (longer, shorter).
type Edge = (Node, Node);

/// The bit of a mark for a lifetime chosen to fit.
const CHOSEN: u32 = 1 << 30;

/// Past the trait method's own marks.
const OWN_MARKS: u32 = 1 << 28;

/// Marks each lifetime of a trait method's types, so that it is told from those of the impl
/// put in place of the trait's parameters.
#[derive(Default)]
pub(super) struct Mark {
    next: u32,
    /// Inside a `fn` type or a `dyn`, which binds its own elided lifetimes.
    bound: bool,
}

impl Mark {
    /// `bound` marked; the elided lifetimes of an `Fn` bound are its own.
    pub(super) fn of_bound(&mut self, ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> TraitRef {
        let outside = std::mem::replace(&mut self.bound, calls(ctxt, bound));
        let marked = self.fold_trait_ref(ctxt.tcx(), bound.clone());
        self.bound = outside;
        marked
    }
}

impl Folder for Mark {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !names_lifetimes(tcx, ty) {
            return ty;
        }
        let bound = self.bound;
        self.bound |= matches!(tcx.kind_ref(ty), TyKind::FnPtr(..) | TyKind::Dyn(..));
        let ty = shiba_types::fold_ty(self, tcx, ty);
        self.bound = bound;
        ty
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Static => region,
            Region::Erased if self.bound => region,
            Region::Param(index) => Region::Infer(RegionVar(2 * index)),
            Region::Erased | Region::Infer(_) => {
                self.next += 1;
                Region::Infer(RegionVar(2 * self.next + 1))
            }
        }
    }
}

/// What the impl's lifetimes must outlive, and what the trait's do.
pub(super) struct Regions<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// The impl method's own lifetimes are numbered from here.
    own_from: u32,
    next: u32,
    needs: Vec<Edge>,
    given: FxHashSet<Edge>,
    variances: Guess,
}

impl<'a, 'pkg> Regions<'a, 'pkg> {
    pub(super) fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        reference: &TraitRef,
        (wanted, method): (DefId, DefId),
    ) -> Regions<'a, 'pkg> {
        let own_from = ctxt.lifetimes_above(ctxt.pkg().scope_parent(method));
        let mut regions = Regions {
            ctxt,
            own_from,
            next: 0,
            needs: Vec::new(),
            given: FxHashSet::default(),
            variances: Guess::default(),
        };
        for (long, short) in ctxt.declared_outlives(wanted) {
            (regions.given).insert((Node::Trait(2 * long), Node::Trait(2 * short)));
        }
        for (long, short) in ctxt.declared_outlives(method) {
            let edge = (
                regions.node(Region::Param(long)),
                regions.node(Region::Param(short)),
            );
            if long < own_from && short < own_from {
                regions.given.insert(edge);
            } else {
                regions.needs.push(edge);
            }
        }
        // `impl<'a> L<'a> for X` is `L`'s `'a` in the impl: the two are one lifetime.
        for index in 0..ctxt.generics_of(reference.trait_).lifetimes.len() {
            if let Some(of_impl) = reference.substs.region(index) {
                if of_impl != Region::Erased {
                    let of_trait = Node::Trait(2 * index as u32);
                    let of_impl = regions.node(of_impl);
                    regions
                        .given
                        .extend([(of_trait, of_impl), (of_impl, of_trait)]);
                }
            }
        }
        regions
    }

    /// The trait's types, marked and with the impl's put in, say what a well-formed type does.
    pub(super) fn implied(&mut self, types: Vec<Ty>) {
        let mut facts = Facts::default();
        facts.implied(self.ctxt, types);
        for (long, short) in facts.regions {
            self.know(long, short);
        }
    }

    /// A parameter of the impl's, `have`, takes the trait's, `want`.
    pub(super) fn param(&mut self, want: Ty, have: Ty) {
        let have = self.bind(&[have], true).remove(0);
        self.relate(want, have, false);
    }

    /// A `have` value is given where the trait says `want`.
    pub(super) fn gives(&mut self, have: Ty, want: Ty) {
        self.relate(want, have, true);
    }

    fn mark(&mut self, chosen: bool) -> Region {
        self.next += 1;
        let mark = OWN_MARKS + 2 * self.next + 1;
        Region::Infer(RegionVar(if chosen { mark | CHOSEN } else { mark }))
    }

    fn node(&self, region: Region) -> Node {
        match region {
            Region::Static => Node::Static,
            Region::Infer(RegionVar(mark)) if mark & CHOSEN != 0 => Node::Own(mark),
            Region::Infer(RegionVar(mark)) => Node::Trait(mark),
            Region::Param(index) if index >= self.own_from => Node::Own(index),
            Region::Param(index) => Node::Impl(index),
            Region::Erased => unreachable!("passed over in `region`"),
        }
    }

    /// Each elided lifetime of `types` marked.
    fn bind(&mut self, types: &[Ty], chosen: bool) -> Vec<Ty> {
        let tcx = self.ctxt.tcx();
        let mut put = Put(|| self.mark(chosen));
        types.iter().map(|&ty| put.fold_ty(tcx, ty)).collect()
    }

    /// A callable of signature `from` used as one of `to`: `to`'s elided lifetimes are its
    /// callers', `from`'s are chosen to fit (`flip`: the other way round, `to` as `from`).
    fn callable(&mut self, from: &Sig, to: &Sig, flip: bool) {
        if from.0.len() != to.0.len() {
            return;
        }
        let from = self.signature(from, !flip);
        let to = self.signature(to, flip);
        for (&a, &b) in from.0.iter().zip(&to.0) {
            self.relate(a, b, !flip);
        }
        self.relate(from.1, to.1, flip);
    }

    /// Marks the lifetimes that a `fn` type binds; an elided one of its result is one of its
    /// inputs' (SPEC §4.2).
    fn signature(&mut self, sig: &Sig, chosen: bool) -> Sig {
        let tcx = self.ctxt.tcx();
        let inputs = self.bind(&sig.0, chosen);
        let result = self.mark(chosen);
        let output = Put(|| result).fold_ty(tcx, sig.1);
        let mut sources = Vec::new();
        for &input in &inputs {
            super::variances::regions_of(tcx, input, &mut sources);
        }
        for source in sources {
            if source == Region::Erased || source == Region::Static {
                continue;
            }
            let edge = (self.node(source), self.node(result));
            if chosen {
                self.needs.push(edge);
            } else {
                self.given.insert(edge);
            }
        }
        (inputs, output)
    }

    /// A `want` value is given as a `have`; `flip` in a parameter of a `fn` type, where it is
    /// the other way round.
    fn relate(&mut self, want: Ty, have: Ty, flip: bool) {
        let tcx = self.ctxt.tcx();
        let any =
            TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED | TyFlags::DYN | TyFlags::FN_PTR;
        if !(tcx.flags(want).intersects(any) && tcx.flags(have).intersects(any)) {
            return;
        }
        // One type, each of whose lifetimes has a name, fits itself.
        if want == have && !tcx.flags(want).intersects(TyFlags::ERASED) {
            return;
        }
        match (tcx.kind(want), tcx.kind(have)) {
            (TyKind::Ref(x, m, a), TyKind::Ref(y, _, b)) => {
                self.region(x, y, flip, false);
                self.relate(a, b, flip);
                if m.is_mut() {
                    self.relate(a, b, !flip);
                }
            }
            (TyKind::Ptr(m, a), TyKind::Ptr(_, b)) => {
                self.relate(a, b, flip);
                if m.is_mut() {
                    self.relate(a, b, !flip);
                }
            }
            (TyKind::Adt(id, xs), TyKind::Adt(other, ys)) if id == other => {
                let known = variances(self.ctxt, &mut self.variances, id);
                let (mut lifetimes, mut types) = (known.0.into_iter(), known.1.into_iter());
                for (x, y) in xs.0.iter().zip(&ys.0) {
                    match (x, y) {
                        (GenericArg::Region(x), GenericArg::Region(y)) => {
                            let var = lifetimes.next().unwrap_or(Var::Inv);
                            let flip = flip != (var == Var::Contra);
                            self.region(*x, *y, flip, var == Var::Inv);
                        }
                        (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                            let var = types.next().unwrap_or(Var::Inv);
                            let flip = flip != (var == Var::Contra);
                            self.relate(*x, *y, flip);
                            if var == Var::Inv {
                                self.relate(*x, *y, !flip);
                            }
                        }
                        _ => {}
                    }
                }
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                for (x, y) in xs.into_iter().zip(ys) {
                    self.relate(x, y, flip);
                }
            }
            (TyKind::Array(x, _), TyKind::Array(y, _)) | (TyKind::Slice(x), TyKind::Slice(y)) => {
                self.relate(x, y, flip);
            }
            (TyKind::FnPtr(xs, x), TyKind::FnPtr(ys, y)) => {
                self.callable(&(xs, x), &(ys, y), flip);
            }
            (TyKind::Dyn(xs, of_x, x), TyKind::Dyn(ys, of_y, y)) => {
                // One left out stands for the reference's around it, or for `'static`.
                self.region(x, y, flip, false);
                for (x, y) in xs.iter().zip(&ys) {
                    if let (true, Some(x), Some(y)) = (
                        calls(self.ctxt, x),
                        bound_sig(self.ctxt, x),
                        bound_sig(self.ctxt, y),
                    ) {
                        self.callable(&x, &y, flip);
                        continue;
                    }
                    self.invariant(&x.substs.0, &y.substs.0, flip);
                }
                // `Item = &'a str`; what an `Fn` gives is compared above.
                for (name, x) in &of_x {
                    let Some((_, y)) = of_y.iter().find(|(other, _)| other == name) else {
                        continue;
                    };
                    let unnamed = |ty| tcx.flags(ty).intersects(TyFlags::ERASED);
                    if !unnamed(*x) && !unnamed(*y) {
                        self.relate(*x, *y, flip);
                        self.relate(*x, *y, !flip);
                    }
                }
            }
            // One of a type parameter: what it is may hold its lifetimes in any way.
            (
                TyKind::Projection {
                    trait_: x,
                    substs: xs,
                    name: a,
                },
                TyKind::Projection {
                    trait_: y,
                    substs: ys,
                    name: b,
                },
            ) if (x, a) == (y, b) => self.invariant(&xs.0, &ys.0, flip),
            _ => {}
        }
    }

    fn invariant(&mut self, want: &[GenericArg], have: &[GenericArg], flip: bool) {
        for (x, y) in want.iter().zip(have) {
            match (x, y) {
                (GenericArg::Region(x), GenericArg::Region(y)) => self.region(*x, *y, flip, true),
                (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                    self.relate(*x, *y, flip);
                    self.relate(*x, *y, !flip);
                }
                _ => {}
            }
        }
    }

    fn region(&mut self, want: Region, have: Region, flip: bool, both: bool) {
        if want == Region::Erased || have == Region::Erased {
            return;
        }
        let (want, have) = (self.node(want), self.node(have));
        if want == have {
            return;
        }
        if !flip || both {
            self.needs.push((want, have));
        }
        if flip || both {
            self.needs.push((have, want));
        }
    }

    /// Whether `want` holding makes the impl's bound `have` hold, the lifetimes too.
    pub(super) fn same_bound(&mut self, want: &TraitRef, have: &TraitRef) -> bool {
        self.attempt(|regions| {
            regions.same(want.self_ty, have.self_ty);
            regions.arguments(want, have);
        })
    }

    /// The arguments of a bound that holds, `want`, for those of `have`.
    pub(super) fn arguments(&mut self, want: &TraitRef, have: &TraitRef) {
        // What takes a `&str` takes a `&'static str`.
        if calls(self.ctxt, want) {
            if let (Some(want), Some(have)) =
                (bound_sig(self.ctxt, want), bound_sig(self.ctxt, have))
            {
                self.callable(&want, &have, false);
                return;
            }
        }
        self.invariant(&want.substs.0, &have.substs.0, false);
    }

    /// `want` and `have` are one type.
    pub(super) fn same(&mut self, want: Ty, have: Ty) {
        self.relate(want, have, false);
        self.relate(want, have, true);
    }

    /// `long` has to outlive `short`.
    pub(super) fn outlives(&mut self, long: Region, short: Region) {
        self.region(long, short, false, false);
    }

    /// The trait says that `long` outlives `short`.
    pub(super) fn know(&mut self, long: Region, short: Region) {
        if long != Region::Erased && short != Region::Erased {
            let edge = (self.node(long), self.node(short));
            self.given.insert(edge);
        }
    }

    /// Whether what `need` adds holds; it is left out when not.
    pub(super) fn attempt(&mut self, need: impl FnOnce(&mut Self)) -> bool {
        let before = self.needs.len();
        need(self);
        let holds = self.hold();
        if !holds {
            self.needs.truncate(before);
        }
        holds
    }

    /// A lifetime chosen to fit.
    pub(super) fn choose(&mut self) -> Region {
        self.mark(true)
    }

    /// Whether the `fn` type `ty` is called with what `have`, an `Fn` bound, says.
    pub(super) fn called(&mut self, ty: Ty, have: &TraitRef) -> bool {
        let TyKind::FnPtr(inputs, output) = self.ctxt.tcx().kind(ty) else {
            return true;
        };
        let Some(want) = bound_sig(self.ctxt, have) else {
            return true;
        };
        self.attempt(|regions| regions.callable(&(inputs, output), &want, false))
    }

    /// Whether what is given answers all that is needed.
    pub(super) fn hold(&self) -> bool {
        type Edges = FxHashMap<Node, Vec<Node>>;
        let chosen = |node: Node| matches!(node, Node::Own(_));
        let by_long = |edges: &mut dyn Iterator<Item = &Edge>| {
            let mut all = Edges::default();
            for &(long, short) in edges {
                all.entry(long).or_default().push(short);
            }
            all
        };
        let reach = |from: Node, edges: &Edges, through: &dyn Fn(Node) -> bool| {
            let mut seen = FxHashSet::from_iter([from]);
            let mut stack = vec![from];
            while let Some(at) = stack.pop() {
                if at != from && !through(at) {
                    continue;
                }
                let next = edges.get(&at).into_iter().flatten();
                stack.extend(next.filter(|&&short| seen.insert(short)));
            }
            seen
        };
        let given = by_long(&mut self.given.iter());
        let needs = by_long(&mut self.needs.iter());
        needs.keys().all(|&long| {
            if chosen(long) || long == Node::Static {
                return true;
            }
            let known = reach(long, &given, &|_| true);
            // What outlives `'static` outlives all. A need passes on only through a lifetime
            // to choose.
            known.contains(&Node::Static)
                || (reach(long, &needs, &chosen).iter())
                    .all(|&short| chosen(short) || known.contains(&short))
        })
    }
}

/// Puts a lifetime in place of each elided one, but for those that a `fn` type binds.
pub(super) struct Put<F>(pub(super) F);

impl<F: FnMut() -> Region> Folder for Put<F> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        match tcx.kind_ref(ty) {
            _ if !tcx.flags(ty).intersects(TyFlags::ERASED) => ty,
            TyKind::FnPtr(..) | TyKind::Dyn(..) => ty,
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Erased => (self.0)(),
            _ => region,
        }
    }
}

/// Whether `ty` names a lifetime, written or left out. Long types mostly do not.
pub(super) fn names_lifetimes(tcx: &TyCtxt, ty: Ty) -> bool {
    tcx.flags(ty)
        .intersects(TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED)
}

/// The signature an `Fn`-family bound names.
fn bound_sig(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> Option<Sig> {
    let mut tys = bound.substs.tys();
    let (args, output) = (tys.next()?, tys.next()?);
    let inputs = match ctxt.tcx().kind(args) {
        TyKind::Tuple(items) => items,
        TyKind::Unit => Vec::new(),
        _ => vec![args],
    };
    Some((inputs, output))
}

pub(super) fn calls(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
    matches!(
        ctxt.lang_name(bound.trait_),
        Some("Fn" | "FnMut" | "FnOnce")
    )
}
