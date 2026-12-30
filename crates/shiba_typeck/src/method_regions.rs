//! The lifetimes of an impl method's parameters against its trait's.
//! Callers know the trait's declaration, so the impl must take what it does:
//! not a `&'static str`, or a `&'a str` of the impl's, for the trait's `&str`.

use rustc_hash::FxHashSet;
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, HirType, Res, TypeKind};
use shiba_types::{Folder, GenericArg, Region, RegionVar, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use crate::global::GlobalCtxt;
use crate::impl_outlives::{Facts, FRESH};
use crate::variances::{variances_by, OfStd, Var};

/// A callable's parameters and result, and whether the first is a receiver
/// whose lifetime an elided one of the result stands for.
type Sig = (Vec<Ty>, Ty, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Node {
    Static,
    /// A lifetime of the impl's.
    Impl(u32),
    /// A lifetime of the trait method's (a mark), any for the impl's method.
    Trait(u32),
    /// An elided lifetime of the impl's header.
    Any(u32),
    /// A lifetime of the impl method's or a callable's, chosen at each call.
    Own(u32),
    /// An elided one.
    Fresh(u32),
}

impl Node {
    /// Whether a call chooses it to fit.
    fn chosen(self) -> bool {
        matches!(self, Node::Own(_) | Node::Fresh(_))
    }
}

/// Marks each lifetime of a trait method's signature, so that it is told from
/// those of the impl put in place of the trait's parameters.
#[derive(Default)]
pub(crate) struct Mark {
    next: u32,
    /// Inside a `fn` type, which binds its own elided lifetimes.
    bound: bool,
}

impl Mark {
    /// What `fold` gives with the lifetimes of an `Fn` bound (`calls`) its own.
    pub(crate) fn of_bound<T>(&mut self, calls: bool, fold: impl FnOnce(&mut Mark) -> T) -> T {
        let bound = std::mem::replace(&mut self.bound, calls);
        let folded = fold(self);
        self.bound = bound;
        folded
    }
}

/// The bit of a mark for a lifetime chosen to fit.
const CHOSEN: u32 = 1 << 30;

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

type Edge = (Node, Node);

/// (longer, shorter) that a caller through the trait has shown. The signatures are compared
/// by these alone.
#[derive(Default)]
struct Shown(FxHashSet<Edge>);

/// (longer, shorter) that the trait's types and the impl's header only say, by the bounds
/// that a struct declares: nobody asks a caller for them. They answer what the impl's own
/// types say, and a result that the pass by names leaves to the borrow checker.
#[derive(Default)]
struct Said(FxHashSet<Edge>);

/// Collects what the lifetimes of the parameters must outlive.
pub(crate) struct Regions<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// The impl method's own lifetimes are numbered from here.
    own_from: u32,
    next: u32,
    /// (longer, shorter) that the impl needs.
    needs: Vec<(Node, Node)>,
    /// The bounds of the impl method's own lifetimes, which its result needs too.
    declared: Vec<(Node, Node)>,
    given: Shown,
    /// What the impl's own types imply, which its body takes as given.
    implies: Vec<(Node, Node)>,
    said: Said,
    /// Each parameter's lifetimes, the trait's and the impl's.
    met: [Vec<Vec<Region>>; 2],
    /// While the result is related.
    result: Option<Output>,
    /// The trait's and the impl's lifetime of the reference right around, which an
    /// object without one has too.
    within: Option<[Region; 2]>,
    /// The callable is a closure: an object without a lifetime in its signature has
    /// one that is still inferred.
    inferred: bool,
    /// Which side's elided object lifetime is chosen to fit, and what one stands for in
    /// a callable's result.
    objects: ([bool; 2], Option<[Region; 2]>),
    /// Whether the types have all their lifetimes: each is judged by its own variance, and
    /// what `dyn` and associated types name is compared. Without it a type that is
    /// `invariant` is so in all its arguments, and what is not known is passed over.
    exact: bool,
    /// The result is one that the pass by names leaves to the borrow checker.
    left: bool,
}

/// What the lifetimes without a name are in a result.
#[derive(Clone, Copy)]
struct Output {
    /// An elided one of the trait's, and of the impl's.
    elided: [Region; 2],
    /// The `'_` of the impl's header; `None` where the impl says `Self`.
    header: Option<Region>,
}

impl<'a, 'pkg> Regions<'a, 'pkg> {
    pub(crate) fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        reference: &TraitRef,
        (wanted, method): (DefId, DefId),
        exact: bool,
    ) -> Regions<'a, 'pkg> {
        let own_from = ctxt.lifetimes_above(ctxt.pkg().scope_parent(method));
        let mut given = FxHashSet::default();
        for (long, short) in ctxt.declared_outlives(wanted) {
            given.insert((Node::Trait(2 * long), Node::Trait(2 * short)));
        }
        let mut declared = Vec::new();
        for (long, short) in ctxt.declared_outlives(method) {
            if long < own_from && short < own_from {
                given.insert((Node::Impl(long), Node::Impl(short)));
            } else {
                let node = |index| {
                    if index < own_from {
                        Node::Impl(index)
                    } else {
                        Node::Own(index)
                    }
                };
                declared.push((node(long), node(short)));
            }
        }
        // The impl's trait reference says which of its own lifetimes each
        // of the trait's is instantiated at, and they are the same lifetime —
        // `impl<'a> L<'a> for X` is `L`'s `'a` in the impl, so the two outlive
        // each other (rustc: trait arguments are invariant). `impl G<'static>`
        // instantiates it at `'static`, which is a node of its own.
        for index in 0..ctxt.generics_of(reference.trait_).lifetimes.len() {
            let of_trait = Node::Trait(2 * index as u32);
            let of_impl = match reference.substs.region(index) {
                Some(Region::Param(own)) => Node::Impl(own),
                Some(Region::Static) => Node::Static,
                _ => continue,
            };
            given.insert((of_trait, of_impl));
            given.insert((of_impl, of_trait));
        }
        let mut regions = Regions {
            ctxt,
            own_from,
            next: 0,
            needs: Vec::new(),
            declared,
            given: Shown(given),
            implies: Vec::new(),
            said: Said::default(),
            met: Default::default(),
            result: None,
            within: None,
            inferred: false,
            objects: ([false, true], None),
            exact,
            left: false,
        };
        if exact {
            let mut header = vec![reference.self_ty];
            header.extend(reference.substs.tys());
            let named = |node: &Node| matches!(node, Node::Impl(_) | Node::Static);
            let implied = regions.implied(header, true);
            (regions.said.0)
                .extend((implied.into_iter()).filter(|(long, short)| named(long) && named(short)));
        }
        regions
    }

    fn mark(&mut self, chosen: bool) -> Region {
        let next = self.fresh();
        Bind::region(next, chosen)
    }

    fn fresh(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// The node of a lifetime of the trait's side (`of_trait`) or the impl's.
    fn node(&mut self, region: Region, of_trait: bool) -> Node {
        match region {
            Region::Static => Node::Static,
            Region::Infer(RegionVar(mark)) if mark & CHOSEN != 0 => Node::Own(mark),
            Region::Infer(RegionVar(mark)) => Node::Trait(mark),
            // On the trait's side only in a bound that the impl method declares.
            Region::Param(index) if index >= self.own_from && index < FRESH => Node::Own(index),
            Region::Param(index) => Node::Impl(index),
            Region::Erased if of_trait => Node::Any(self.fresh()),
            Region::Erased => Node::Fresh(self.fresh()),
        }
    }

    /// A callable of signature `from` used as one of `to`: `to`'s elided
    /// lifetimes are its callers', `from`'s are chosen to fit (`flip`: the
    /// other way round, `to` as `from`).
    fn callable(&mut self, from: &Sig, to: &Sig, flip: bool) {
        if from.0.len() != to.0.len() {
            return;
        }
        let (from, theirs) = self.bind(from, true, !flip);
        let (to, ours) = self.bind(to, false, flip);
        let outside = (self.within.take(), self.objects);
        self.objects = ([!flip, flip], None);
        for (&a, &b) in from.0.iter().zip(&to.0) {
            self.relate(a, b, !flip);
        }
        self.objects.1 = Some([theirs, ours]);
        self.relate(from.1, to.1, flip);
        (self.within, self.objects) = outside;
    }

    /// Marks the lifetimes a `fn` type binds; an elided one of its result is
    /// one of its inputs' (SPEC §4.2).
    fn bind(&mut self, sig: &Sig, of_trait: bool, chosen: bool) -> (Sig, Region) {
        let tcx = self.ctxt.tcx();
        let mut bind = Bind {
            next: &mut self.next,
            chosen,
            elided: None,
            regions: Vec::new(),
        };
        let inputs: Vec<Ty> = sig.0.iter().map(|&ty| bind.fold_ty(tcx, ty)).collect();
        let sources = match bind.regions.first() {
            Some(&own) if sig.2 => vec![own],
            _ => bind.regions.clone(),
        };
        let result = bind.mark();
        bind.elided = Some(result);
        let output = bind.fold_ty(tcx, sig.1);
        let elided = result;
        let result = self.node(result, of_trait);
        for source in sources {
            let source = self.node(source, of_trait);
            if chosen {
                self.needs.push((source, result));
            } else {
                self.given.0.insert((source, result));
            }
        }
        ((inputs, output, sig.2), elided)
    }

    /// A `want` value is given as a `have`; `flip` in a parameter of a `fn`
    /// type, where it is the other way round.
    fn relate(&mut self, want: Ty, have: Ty, flip: bool) {
        let tcx = self.ctxt.tcx();
        // Without a lifetime in both there is nothing to compare; most types have none.
        let any =
            TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED | TyFlags::DYN | TyFlags::FN_PTR;
        if !(tcx.flags(want).intersects(any) && tcx.flags(have).intersects(any)) {
            return;
        }
        // One type, each of whose lifetimes has a name, fits itself.
        if self.exact && want == have && !tcx.flags(want).intersects(TyFlags::ERASED) {
            return;
        }
        match (tcx.kind(want), tcx.kind(have)) {
            (TyKind::Ref(x, m, a), TyKind::Ref(y, _, b)) => {
                self.region(x, y, flip, false);
                let outside = self.within.replace([x, y]);
                self.relate(a, b, flip);
                if m.is_mut() {
                    self.relate(a, b, !flip);
                }
                self.within = outside;
            }
            (TyKind::Ptr(m, a), TyKind::Ptr(_, b)) => {
                self.relate(a, b, flip);
                if m.is_mut() {
                    self.relate(a, b, !flip);
                }
            }
            (TyKind::Adt(id, xs), TyKind::Adt(other, ys)) if id == other => {
                let known = self.exact.then(|| variances_by(self.ctxt, OfStd::Each, id));
                let (mut lifetimes, mut types) = match &known {
                    Some(known) => (known.0.iter(), known.1.iter()),
                    None => ([].iter(), [].iter()),
                };
                let unknown = if self.exact || invariant(self.ctxt, id) {
                    Var::Inv
                } else {
                    Var::Co
                };
                let outside = self.within.take();
                for (x, y) in xs.0.iter().zip(&ys.0) {
                    match (x, y) {
                        (GenericArg::Region(x), GenericArg::Region(y)) => {
                            let var = lifetimes.next().copied().unwrap_or(unknown);
                            let flip = flip != (var == Var::Contra);
                            self.region(*x, *y, flip, var == Var::Inv);
                        }
                        (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                            let var = types.next().copied().unwrap_or(unknown);
                            let flip = flip != (var == Var::Contra);
                            self.relate(*x, *y, flip);
                            if var == Var::Inv {
                                self.relate(*x, *y, !flip);
                            }
                        }
                        _ => {}
                    }
                }
                self.within = outside;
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
                self.callable(&(xs, x, false), &(ys, y, false), flip);
            }
            (TyKind::Dyn(xs, of_x, x), TyKind::Dyn(ys, of_y, y)) => {
                let elided = match (self.within.take(), self.result) {
                    // The references are compared.
                    (Some(_), _) if x == Region::Erased && y == Region::Erased => None,
                    (Some(within), _) => Some(within),
                    (None, Some(result)) => Some(result.elided),
                    (None, None)
                        if self.inferred && (x == Region::Erased || y == Region::Erased) =>
                    {
                        None
                    }
                    (None, None) => Some(match self.objects {
                        (_, Some(elided)) => elided,
                        ([x, y], None) => [self.mark(x), self.mark(y)],
                    }),
                };
                if let Some([theirs, ours]) = elided {
                    let named = |region, elided| match region {
                        Region::Erased => elided,
                        _ => region,
                    };
                    self.region(named(x, theirs), named(y, ours), flip, false);
                }
                for (x, y) in xs.iter().zip(&ys) {
                    let calls = calls(self.ctxt, x);
                    if let (true, Some(x), Some(y)) =
                        (calls, bound_sig(self.ctxt, x), bound_sig(self.ctxt, y))
                    {
                        self.callable(&x, &y, flip);
                        continue;
                    }
                    for (x, y) in x.substs.0.iter().zip(&y.substs.0) {
                        match (x, y) {
                            // One without a name is not told from one that a `fn` binds.
                            (GenericArg::Region(Region::Erased), _)
                            | (_, GenericArg::Region(Region::Erased)) => {}
                            (GenericArg::Region(x), GenericArg::Region(y)) if self.exact => {
                                self.region(*x, *y, flip, true);
                            }
                            (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                                self.relate(*x, *y, flip);
                                self.relate(*x, *y, !flip);
                            }
                            _ => {}
                        }
                    }
                }
                if !self.exact {
                    return;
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
            ) if self.exact && (x, a) == (y, b) => {
                let outside = self.within.take();
                for (x, y) in xs.0.iter().zip(&ys.0) {
                    match (x, y) {
                        (GenericArg::Region(x), GenericArg::Region(y)) => {
                            self.region(*x, *y, flip, true);
                        }
                        (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                            self.relate(*x, *y, flip);
                            self.relate(*x, *y, !flip);
                        }
                        _ => {}
                    }
                }
                self.within = outside;
            }
            _ => {}
        }
    }

    fn region(&mut self, want: Region, have: Region, flip: bool, both: bool) {
        let want = match self.result {
            Some(result) if want == Region::Erased => match result.header {
                Some(header) => header,
                None => return,
            },
            _ => want,
        };
        let want = self.node(want, true);
        let have = self.node(have, false);
        if !flip || both {
            self.needs.push((want, have));
        }
        if flip || both {
            self.needs.push((have, want));
        }
    }

    /// The bounds that the well-formed `types` of one side imply.
    fn implied(&mut self, types: Vec<Ty>, of_trait: bool) -> Vec<(Node, Node)> {
        let tcx = self.ctxt.tcx();
        let any = TyFlags::REGION | TyFlags::RE_PARAM;
        if !types.iter().any(|&ty| tcx.flags(ty).intersects(any)) {
            return Vec::new();
        }
        let mut facts = Facts::default();
        facts.implied(self.ctxt, types);
        (facts.regions.into_iter())
            .map(|(long, short)| (self.node(long, of_trait), self.node(short, of_trait)))
            .collect()
    }

    /// The bounds that the references of a well-formed `ty` of the trait's side give, each of
    /// which a caller shows by having one.
    fn shown(&mut self, ty: Ty, outer: &mut Vec<Node>) {
        let tcx = self.ctxt.tcx();
        if !names_lifetimes(tcx, ty) {
            return;
        }
        let depth = outer.len();
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) => {
                let node = self.node(region, true);
                self.given
                    .0
                    .extend(outer.iter().map(|&short| (node, short)));
                outer.push(node);
            }
            TyKind::Adt(_, substs) => {
                for arg in &substs.0 {
                    if let GenericArg::Region(region) = arg {
                        let node = self.node(*region, true);
                        self.given
                            .0
                            .extend(outer.iter().map(|&short| (node, short)));
                    }
                }
            }
            TyKind::FnPtr(..) | TyKind::Dyn(..) => return,
            _ => {}
        }
        for part in ty.walk(tcx) {
            self.shown(part, outer);
        }
        outer.truncate(depth);
    }

    /// The impl's body takes what its own `have` implies as given: `&'a &'b str` says
    /// `'b: 'a`, which the trait's `want` must say too.
    fn well_formed(&mut self, want: Ty, have: Ty) {
        if self.exact {
            let said = self.implied(vec![want], true);
            self.said.0.extend(said);
            let implies = self.implied(vec![have], false);
            self.implies.extend(implies);
        }
    }

    /// The trait's parameter type `want` (marked, with the impl's types put in) and the
    /// impl's, `have`. `plain` is `want` with the associated types of other impls left, and
    /// `put` puts in what those of `have` are.
    pub(crate) fn param(&mut self, (want, plain): (Ty, Ty), have: Ty, put: &dyn Fn(Ty) -> Ty) {
        let tcx = self.ctxt.tcx();
        let have = if self.exact {
            // Before `put`: the `'_` of `Tr<'_>::Out` is not one that a `fn` type binds.
            put(Bind::fold(&mut self.next, true, None, tcx, have).0)
        } else {
            put(have)
        };
        // The marks stay as they are; only the header's `'_` gets one here.
        let same = plain == want;
        let (want, theirs) = Bind::fold(&mut self.next, false, None, tcx, want);
        let (have, ours) = Bind::fold(&mut self.next, true, None, tcx, have);
        self.met[0].push(theirs);
        self.met[1].push(ours);
        self.shown(if same { want } else { plain }, &mut Vec::new());
        self.well_formed(want, have);
        self.relate(want, have, false);
    }

    /// Whether the impl's header has a lifetime without a name.
    fn header_elides(&self, method: DefId) -> bool {
        struct Erased(bool);
        impl Folder for Erased {
            fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
                self.0 |= region == Region::Erased;
                region
            }
        }
        let tcx = self.ctxt.tcx();
        let parent = self.ctxt.pkg().def(method).parent;
        let mut find = Erased(false);
        if let Some(reference) = parent.and_then(|id| self.ctxt.impl_trait_ref(id)) {
            find.fold_ty(tcx, reference.self_ty);
            for arg in &reference.substs.0 {
                match arg {
                    GenericArg::Ty(ty) => _ = find.fold_ty(tcx, *ty),
                    GenericArg::Region(region) => _ = find.fold_region(tcx, *region),
                }
            }
        }
        find.0
    }

    /// The same for the result, after the parameters. `declared` is what the trait
    /// writes for `want`.
    pub(crate) fn result(
        &mut self,
        (method, wanted): (DefId, DefId),
        declared: Ty,
        (want, plain): (Ty, Ty),
        have: Ty,
        receiver: bool,
        put: &dyn Fn(Ty) -> Ty,
    ) {
        // The borrow checker compares what the others borrow.
        self.left = !chosen_result(self.ctxt, wanted);
        if self.left && !self.exact {
            return;
        }
        let named = !says_self(self.ctxt, method);
        self.shown(plain, &mut Vec::new());
        let projects = (self.ctxt.tcx().flags(declared)).intersects(TyFlags::PROJECTION);
        let tcx = self.ctxt.tcx();
        // What an elided lifetime of the result stands for (SPEC §4.2).
        let sources = |met: &[Vec<Region>]| match met {
            [first, rest @ ..] if receiver && rest.iter().any(|one| !one.is_empty()) => {
                first.first().copied().into_iter().collect()
            }
            _ => met.concat(),
        };
        let [theirs, ours] = std::mem::take(&mut self.met);
        // An impl for `W<'_>`: what its receiver is marked with. And an associated type of
        // another impl's has lost its lifetimes: one of the impl's own.
        let is_header = |region: &Region| matches!(region, Region::Infer(RegionVar(mark)) if *mark >= OWN_MARKS);
        let headers: Vec<Region> = (theirs.first().into_iter().flatten())
            .copied()
            .filter(is_header)
            .collect();
        let unnamed = !self.exact && self.header_elides(method);
        let header = self.mark(false);
        let sink = self.node(header, true);
        for region in headers {
            let region = self.node(region, true);
            self.given.0.insert((region, sink));
        }
        if !unnamed || projects {
            let own = (0..self.own_from).map(|index| (Node::Impl(index), sink));
            self.given.0.extend(own);
        }
        let header = (named || !unnamed).then_some(header);
        let theirs_elided = self.mark(false);
        let mut elided = Bind::fold(&mut self.next, false, None, tcx, want).1;
        elided.retain(|region| {
            matches!(region, Region::Infer(RegionVar(mark)) if mark % 2 == 1 && *mark < OWN_MARKS)
        });
        // They are all one lifetime.
        let exact = self.exact;
        for &region in elided.iter().filter(|_| exact) {
            let (one, all) = (self.node(region, true), self.node(theirs_elided, true));
            self.given.0.extend([(one, all), (all, one)]);
        }
        elided.push(theirs_elided);
        for source in sources(&theirs) {
            let source = self.node(source, true);
            for &region in &elided {
                let region = self.node(region, true);
                self.given.0.insert((source, region));
            }
        }
        let ours_elided = self.mark(true);
        let elide = |next: &mut u32, ty| Bind::fold(next, true, Some(ours_elided), tcx, ty).0;
        let have = if self.exact {
            put(elide(&mut self.next, have))
        } else {
            put(have)
        };
        let have = elide(&mut self.next, have);
        self.well_formed(want, have);
        let result = self.node(ours_elided, false);
        for source in sources(&ours) {
            let source = self.node(source, false);
            self.needs.push((source, result));
        }
        self.needs.append(&mut self.declared);
        self.result = Some(Output {
            elided: [theirs_elided, ours_elided],
            header,
        });
        self.relate(want, have, true);
        self.result = None;
    }

    /// Whether `want` holding makes the impl's bound `have` hold, the lifetimes too.
    pub(crate) fn same_bound(&mut self, want: &TraitRef, have: &TraitRef) -> bool {
        self.attempt(|regions| {
            regions.same(want.self_ty, have.self_ty);
            regions.arguments(want, have);
        })
    }

    /// The arguments of a bound that holds, `want`, for those of `have`.
    pub(crate) fn arguments(&mut self, want: &TraitRef, have: &TraitRef) {
        // What takes a `&str` takes a `&'static str`.
        if calls(self.ctxt, want) {
            if let (Some(want), Some(have)) =
                (bound_sig(self.ctxt, want), bound_sig(self.ctxt, have))
            {
                self.callable(&want, &have, false);
                return;
            }
        }
        for (x, y) in want.substs.0.iter().zip(&have.substs.0) {
            match (x, y) {
                (GenericArg::Region(x), GenericArg::Region(y)) => self.region(*x, *y, false, true),
                (GenericArg::Ty(x), GenericArg::Ty(y)) => self.same(*x, *y),
                _ => {}
            }
        }
    }

    /// `want` and `have` are one type.
    pub(crate) fn same(&mut self, want: Ty, have: Ty) {
        self.relate(want, have, false);
        self.relate(want, have, true);
    }

    /// `long` outlives `short`.
    pub(crate) fn outlives(&mut self, long: Region, short: Region) {
        let need = (self.node(long, false), self.node(short, false));
        self.needs.push(need);
    }

    /// The trait says that `long` outlives `short`.
    pub(crate) fn know(&mut self, long: Region, short: Region) {
        let given = (self.node(long, true), self.node(short, true));
        self.given.0.insert(given);
    }

    /// Whether what `need` adds holds; it is left out when not.
    pub(crate) fn attempt(&mut self, need: impl FnOnce(&mut Self)) -> bool {
        let before = self.needs.len();
        need(self);
        let holds = self.hold();
        if !holds {
            self.needs.truncate(before);
        }
        holds
    }

    /// A lifetime chosen to fit.
    pub(crate) fn choose(&mut self) -> Region {
        self.mark(true)
    }

    /// Whether a value of the type `ty` is called with what `have`, an `Fn` bound, says.
    pub(crate) fn called(&mut self, ty: Ty, have: &TraitRef) -> bool {
        let (Some((sig, declared)), Some(want)) =
            (called_sig(self.ctxt, ty), bound_sig(self.ctxt, have))
        else {
            return false;
        };
        self.attempt(|regions| {
            regions.needs.extend(declared);
            regions.callable(&sig, &want, false);
        })
    }

    /// Whether the trait's lifetimes give all the impl's parameters need, and the trait's
    /// types say what the impl's do.
    pub(crate) fn hold(&self) -> bool {
        let known = &self.given;
        (self.compared(known) || self.left && self.said_too(known, &self.said))
            && self.says(known, &self.said)
    }

    fn compared(&self, shown: &Shown) -> bool {
        self.answered(&self.needs, &shown.0)
    }

    /// Only for a result that `left` is true of: nothing else refuses less by what is said.
    fn said_too(&self, shown: &Shown, said: &Said) -> bool {
        self.answered(&self.needs, &shown.0.union(&said.0).copied().collect())
    }

    fn says(&self, shown: &Shown, said: &Said) -> bool {
        if self.implies.is_empty() {
            return true;
        }
        let needs = [&self.needs[..], &self.implies[..]].concat();
        self.answered(&needs, &shown.0.union(&said.0).copied().collect())
    }

    fn answered(&self, needs: &[Edge], given: &FxHashSet<Edge>) -> bool {
        let reach = |from: Node, edges: &mut dyn Iterator<Item = (Node, Node)>| {
            let edges: Vec<(Node, Node)> = edges.collect();
            let mut seen = vec![from];
            let mut at = 0;
            while at < seen.len() {
                for &(long, short) in &edges {
                    // A need passes on only through a lifetime to choose.
                    if long == seen[at] && !seen.contains(&short) {
                        seen.push(short);
                    }
                }
                at += 1;
            }
            seen
        };
        needs.iter().all(|&(long, _)| {
            if long.chosen() || long == Node::Static {
                return true;
            }
            let known = reach(long, &mut given.iter().copied());
            // What outlives `'static` outlives all.
            if self.exact && known.contains(&Node::Static) {
                return true;
            }
            let mut needs = needs
                .iter()
                .copied()
                .filter(|&(from, _)| from == long || from.chosen());
            reach(long, &mut needs)
                .into_iter()
                .all(|short| short.chosen() || known.contains(&short))
        })
    }
}

/// std type names whose fields make them invariant whatever they hold: a lock,
/// a guard, a cell, or a channel end may change or be changed through `&`, so
/// their arguments' lifetimes neither shrink nor grow. One list, read by both
/// `invariant` and the audit test.
pub const INVARIANT_BY_NAME: &[&str] = &[
    "Cell",
    "UnsafeCell",
    "Mutex",
    "RwLock",
    "Once",
    "Mut",
    "Guard",
    "Drain",
    "Entry",
    "Sender",
    "Receiver",
    "Scope",
];

/// std types whose `*mut` is an owning pointer: they own what they point to,
/// so they are covariant in their arguments, as Rust's are (`Unique<T>` and
/// `NonNull<T>` are `PhantomData<T>` for variance). Every other std type is
/// judged by its fields like any other, so a new one holding a raw pointer is
/// invariant until it is listed here with why its covariance is sound.
/// Each entry's variance was checked against rustc; `JoinHandle<T>` and
/// `Peekable<I>` are **not** here because rustc reports both invariant.
pub const OWNS_POINTEE: &[(&str, &str)] = &[
    ("Vec", "owns its T; Rust's Vec<T> is covariant"),
    ("VecDeque", "owns its T; Rust's VecDeque<T> is covariant"),
    ("Box", "owns its T; Rust's Box<T> is covariant"),
    ("Rc", "owns its T; Rust's Rc<T> is covariant"),
    ("Arc", "owns its T; Rust's Arc<T> is covariant"),
    ("Weak", "owns its T; Rust's Weak<T> is covariant"),
    ("Map", "owns its K, V; Rust's HashMap is covariant in both"),
    (
        "Ref",
        "owns its borrow; Rust's Ref<'a, T> is covariant in both",
    ),
];

/// Whether a value of the type `id` may change behind `&`, or holds a `&mut`,
/// a `fn` type or a `dyn`: its arguments' lifetimes then neither shrink nor
/// grow (a `Vec<&'static T>` is also a `Vec<&'a T>`, a `Cell` is not).
pub fn invariant(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    ctxt.invariant(id, || find_invariant(ctxt, id))
}

/// [`invariant`], and whether it stays so: not when a type it reaches is not lowered yet.
fn find_invariant(ctxt: &GlobalCtxt<'_>, id: DefId) -> (bool, bool) {
    let tcx = ctxt.tcx();
    let mut seen = FxHashSet::default();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let name = tcx.def_name(id);
        if crate::export::in_std(ctxt, id) {
            let name = name.as_str();
            if INVARIANT_BY_NAME.iter().any(|part| name.contains(part)) {
                return (true, true);
            }
            // A std type not listed above is judged by its fields like
            // any other, so one that holds a raw pointer is invariant.
            if OWNS_POINTEE.iter().any(|(owns, _)| *owns == name) {
                continue;
            }
        }
        let Some(adt) = ctxt.adt_def(id) else {
            return (true, false);
        };
        let mut types: Vec<Ty> = adt
            .variants
            .iter()
            .flat_map(|variant| variant.fields.iter().map(|field| field.ty))
            .collect();
        while let Some(ty) = types.pop() {
            match tcx.kind(ty) {
                TyKind::Ref(_, m, _) | TyKind::Ptr(m, _) if m.is_mut() => return (true, true),
                TyKind::FnPtr(..) | TyKind::Dyn(..) | TyKind::Projection { .. } => {
                    return (true, true)
                }
                TyKind::Adt(inner, _) => stack.push(inner),
                _ => {}
            }
            types.extend(ty.walk(tcx));
        }
    }
    (false, true)
}

/// Marks what a `fn` type binds.
struct Bind<'a> {
    next: &'a mut u32,
    chosen: bool,
    /// What an elided lifetime of the result is.
    elided: Option<Region>,
    /// The lifetimes met so far, but `'static`.
    regions: Vec<Region>,
}

/// Past the trait method's own marks.
const OWN_MARKS: u32 = 1 << 28;

impl Bind<'_> {
    fn mark(&mut self) -> Region {
        *self.next += 1;
        Bind::region(*self.next, self.chosen)
    }

    fn region(number: u32, chosen: bool) -> Region {
        let mark = OWN_MARKS + 2 * number + 1;
        Region::Infer(RegionVar(if chosen { mark | CHOSEN } else { mark }))
    }

    /// `ty` with its elided lifetimes marked, and all it names.
    fn fold(
        next: &mut u32,
        chosen: bool,
        elided: Option<Region>,
        tcx: &TyCtxt,
        ty: Ty,
    ) -> (Ty, Vec<Region>) {
        let mut bind = Bind {
            next,
            chosen,
            elided,
            regions: Vec::new(),
        };
        let ty = bind.fold_ty(tcx, ty);
        (ty, bind.regions)
    }
}

/// Whether the result of `method` is written with `Self`.
pub(crate) fn says_self(ctxt: &GlobalCtxt<'_>, method: DefId) -> bool {
    (ctxt.pkg().fn_sig(method)).is_some_and(|sig| has_self(&sig.output))
}

/// Whether `ty` is written with `Self`.
pub(crate) fn has_self(ty: &HirType) -> bool {
    struct Find(bool);
    impl<'hir> Visitor<'hir> for Find {
        fn walk_type(&mut self, ty: &'hir HirType) {
            self.0 |= matches!(ty.kind, TypeKind::Res(Res::SelfTy, _));
            walk::ty(self, ty);
        }
    }
    let mut find = Find(false);
    find.walk_type(ty);
    find.0
}

/// Whether the trait's `method` gives a result that the impl chooses a part of: `Self`, a
/// parameter, an associated type or a lifetime of the trait's. Or one with a `'static`
/// part: `Option<&(dyn Error + 'static)>` borrows what `Option<&dyn Error>` does.
pub fn chosen_result(ctxt: &GlobalCtxt<'_>, method: DefId) -> bool {
    let tcx = ctxt.tcx();
    let Some(sig) = ctxt.fn_sig(method) else {
        return false;
    };
    let above = ctxt.lifetimes_above(ctxt.pkg().scope_parent(method));
    let is_traits = |region| match region {
        Region::Param(index) => index < above,
        other => other == Region::Static,
    };
    let mut stack = vec![sig.output];
    while let Some(ty) = stack.pop() {
        let chosen = match tcx.kind(ty) {
            TyKind::Param(..) | TyKind::Projection { .. } | TyKind::Opaque(..) => true,
            TyKind::Ref(region, _, _) | TyKind::Dyn(_, _, region) => is_traits(region),
            TyKind::Adt(_, substs) => (substs.0.iter())
                .any(|arg| matches!(arg, GenericArg::Region(region) if is_traits(*region))),
            _ => false,
        };
        if chosen {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether `ty` names a lifetime, written or left out. Long types mostly do not.
fn names_lifetimes(tcx: &TyCtxt, ty: Ty) -> bool {
    tcx.flags(ty)
        .intersects(TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED)
}

impl Folder for Bind<'_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !names_lifetimes(tcx, ty) {
            return ty;
        }
        match tcx.kind(ty) {
            // Its elided lifetimes are its own.
            TyKind::FnPtr(..) | TyKind::Dyn(..) => ty,
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        let region = match (region, self.elided) {
            (Region::Erased, Some(elided)) => elided,
            (Region::Erased, None) => self.mark(),
            _ => region,
        };
        if region != Region::Static {
            self.regions.push(region);
        }
        region
    }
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
    Some((inputs, output, false))
}

/// The signature a value of the type `ty` is called with, its item's own
/// lifetimes marked as chosen, and the bounds it declares on them.
fn called_sig(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<(Sig, Vec<(Node, Node)>)> {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::FnPtr(inputs, output) => Some(((inputs, output, false), Vec::new())),
        TyKind::Closure(def, _) => {
            let (_, inputs, output) = ctxt.closure_info(def)?;
            Some(((inputs, output, false), Vec::new()))
        }
        TyKind::FnDef(def, substs) => {
            struct Own;
            impl Folder for Own {
                fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
                    match region {
                        Region::Param(index) => Region::Infer(RegionVar(CHOSEN | (2 * index))),
                        _ => region,
                    }
                }
            }
            let sig = ctxt.fn_sig(def)?;
            let put = |ty: Ty| substs.subst(tcx, Own.fold_ty(tcx, ty));
            let inputs: Vec<Ty> = sig.inputs.iter().map(|&ty| put(ty)).collect();
            let own = |index: u32| Node::Own(CHOSEN | (2 * index));
            let declared = ctxt.declared_outlives(def);
            Some((
                (inputs, put(sig.output), sig.has_self),
                declared
                    .into_iter()
                    .map(|(long, short)| (own(long), own(short)))
                    .collect(),
            ))
        }
        TyKind::Dyn(refs, ..) => {
            let bound = refs.iter().find(|bound| calls(ctxt, bound))?;
            Some((bound_sig(ctxt, bound)?, Vec::new()))
        }
        TyKind::Ref(_, _, inner) => called_sig(ctxt, inner),
        _ => None,
    }
}

pub(crate) fn calls(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
    matches!(
        ctxt.lang_name(bound.trait_),
        Some("Fn" | "FnMut" | "FnOnce")
    )
}

/// Whether a `fn` type in `want` promises more than the callable in its
/// place in `have`: takes less (`fn(&'static str)` as `fn(&str)`), or a
/// result that lasts longer (`fn(&str) -> &str` as `fn(&str) -> &'static str`).
pub fn strengthens(ctxt: &GlobalCtxt<'_>, owner: Option<DefId>, want: Ty, have: Ty) -> bool {
    let tcx = ctxt.tcx();
    if want == have {
        return false;
    }
    match (tcx.kind(want), tcx.kind(have)) {
        (TyKind::FnPtr(inputs, output), _) => {
            called_sig(ctxt, have).is_some_and(|(sig, declared)| {
                let closure = matches!(tcx.kind_ref(have), TyKind::Closure(..));
                !fits(
                    ctxt,
                    owner,
                    (&sig, declared, closure),
                    &(inputs, output, false),
                )
            })
        }
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y => xs
            .tys()
            .zip(ys.tys())
            .any(|(x, y)| strengthens(ctxt, owner, x, y)),
        (TyKind::Ref(_, _, x), TyKind::Ref(_, _, y))
        | (TyKind::Array(x, _) | TyKind::Slice(x), TyKind::Array(y, _) | TyKind::Slice(y)) => {
            strengthens(ctxt, owner, x, y)
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => xs
            .iter()
            .zip(&ys)
            .any(|(&x, &y)| strengthens(ctxt, owner, x, y)),
        _ => false,
    }
}

/// Whether a callable of signature `have` may be used as `want`.
fn fits(
    ctxt: &GlobalCtxt<'_>,
    owner: Option<DefId>,
    (have, declared, closure): (&Sig, Vec<(Node, Node)>, bool),
    want: &Sig,
) -> bool {
    // The bounds the caller declares on its own lifetimes hold.
    let mut given = FxHashSet::default();
    if let Some(owner) = owner {
        for (long, short) in ctxt.declared_outlives(owner) {
            given.insert((Node::Impl(long), Node::Impl(short)));
        }
        for long in ctxt.declared_static(owner) {
            given.insert((Node::Impl(long), Node::Static));
        }
    }
    let mut regions = Regions {
        ctxt,
        own_from: u32::MAX,
        next: 0,
        needs: declared,
        declared: Vec::new(),
        given: Shown(given),
        met: Default::default(),
        result: None,
        within: None,
        inferred: closure,
        objects: ([false, true], None),
        exact: true,
        left: false,
        implies: Vec::new(),
        said: Said::default(),
    };
    regions.callable(have, want, false);
    regions.hold()
}
