//! The lifetimes of a callable against those of the `fn` type it is used as: it must take
//! what that does, not a `&'static str` for its `&str`.

use rustc_hash::FxHashSet;
use shiba_hir::DefId;
use shiba_types::{Folder, GenericArg, Region, RegionVar, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use crate::global::GlobalCtxt;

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
    /// An elided lifetime of the impl's header, or one that is not known.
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

/// The bit of a mark for a lifetime chosen to fit.
const CHOSEN: u32 = 1 << 30;

/// From here on, `unknown_region` numbers its marks: even, as those of a callable's own, and past
/// any of these.
const UNKNOWN: u32 = 1 << 26;

/// A lifetime of a callable's type that the body it is in tells, here only by its number. It fits
/// any, as the regions of the body are compared as well.
#[must_use]
pub fn unknown_region(index: u32) -> Region {
    Region::Infer(RegionVar(CHOSEN | (UNKNOWN + 2 * index)))
}

/// Collects what the lifetimes of the parameters must outlive.
pub(crate) struct Regions<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// The impl method's own lifetimes are numbered from here.
    own_from: u32,
    next: u32,
    /// (longer, shorter) that the impl needs.
    needs: Vec<(Node, Node)>,
    /// (longer, shorter) that a caller through the trait gives.
    given: FxHashSet<(Node, Node)>,
    /// The trait's and the impl's lifetime of the reference right around, which an
    /// object without one has too.
    within: Option<[Region; 2]>,
    /// The callable is a closure: an object without a lifetime in its signature has
    /// one that is still inferred.
    inferred: bool,
    /// Which side's elided object lifetime is chosen to fit, and what one stands for in
    /// a callable's result.
    objects: ([bool; 2], Option<[Region; 2]>),
}

impl Regions<'_, '_> {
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
            // Nobody's to choose, and nothing is known of it. The body tells an `UNNAMED` one.
            region if region.here_level().is_some() => Node::Any(u32::MAX),
            Region::Infer(RegionVar(mark)) if mark & CHOSEN != 0 => Node::Own(mark),
            Region::Infer(RegionVar(mark)) => Node::Trait(mark),
            Region::Param(index) if !of_trait && index >= self.own_from => Node::Own(index),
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
                self.given.insert((source, result));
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
                let both = invariant(self.ctxt, id);
                let outside = self.within.take();
                for (x, y) in xs.0.iter().zip(&ys.0) {
                    match (x, y) {
                        (GenericArg::Region(x), GenericArg::Region(y)) => {
                            self.region(*x, *y, flip, both);
                        }
                        (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                            self.relate(*x, *y, flip);
                            if both {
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
            (TyKind::Dyn(xs, _, x), TyKind::Dyn(ys, _, y)) => {
                let elided = match self.within.take() {
                    // The references are compared.
                    Some(_) if x == Region::Erased && y == Region::Erased => None,
                    Some(within) => Some(within),
                    None if self.inferred && (x == Region::Erased || y == Region::Erased) => None,
                    None => Some(match self.objects {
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
                    for (a, b) in x.substs.tys().zip(y.substs.tys()) {
                        self.relate(a, b, flip);
                        self.relate(a, b, !flip);
                    }
                }
            }
            _ => {}
        }
    }

    fn region(&mut self, want: Region, have: Region, flip: bool, both: bool) {
        let want = self.node(want, true);
        let have = self.node(have, false);
        if !flip || both {
            self.needs.push((want, have));
        }
        if flip || both {
            self.needs.push((have, want));
        }
    }

    /// Whether the trait's lifetimes give all the impl's parameters need.
    pub(crate) fn hold(&self) -> bool {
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
        self.needs.iter().all(|&(long, _)| {
            if long.chosen() || long == Node::Static {
                return true;
            }
            let known = reach(long, &mut self.given.iter().copied());
            let mut needs = self
                .needs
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
}

impl Folder for Bind<'_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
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

fn calls(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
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
        // The region check compares the others, and takes this lifetime for any.
        (TyKind::Dyn(refs, ..), _) if has_here(tcx, want) => {
            let sig =
                (refs.iter().filter(|one| calls(ctxt, one))).find_map(|one| bound_sig(ctxt, one));
            let (Some(sig), Some((have_sig, declared))) = (sig, called_sig(ctxt, have)) else {
                return false;
            };
            let closure = matches!(tcx.kind_ref(have), TyKind::Closure(..));
            !fits(ctxt, owner, (&have_sig, declared, closure), &sig)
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

/// Whether `ty` has a `Region::HERE`.
#[must_use]
pub fn has_here(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    struct Find(bool);
    impl Folder for Find {
        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            self.0 |= region.here_level().is_some();
            region
        }
    }
    if !tcx.flags(ty).intersects(TyFlags::REGION) {
        return false;
    }
    let mut find = Find(false);
    find.fold_ty(tcx, ty);
    find.0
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
        given,
        within: None,
        inferred: closure,
        objects: ([false, true], None),
    };
    regions.callable(have, want, false);
    regions.hold()
}
