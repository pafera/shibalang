//! The lifetimes of an impl method's parameters against its trait's.
//! Callers know the trait's declaration, so the impl must take what it does:
//! not a `&'static str`, or a `&'a str` of the impl's, for the trait's `&str`.

use rustc_hash::FxHashSet;
use shiba_hir::DefId;
use shiba_types::{Folder, GenericArg, Region, RegionVar, TraitRef, Ty, TyCtxt, TyKind};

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

/// The bit of a mark for a lifetime chosen to fit.
const CHOSEN: u32 = 1 << 30;

impl Folder for Mark {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let bound = self.bound;
        self.bound |= matches!(tcx.kind(ty), TyKind::FnPtr(..) | TyKind::Dyn(..));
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
}

impl<'a, 'pkg> Regions<'a, 'pkg> {
    pub(crate) fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        wanted: DefId,
        method: DefId,
    ) -> Regions<'a, 'pkg> {
        let own_from = ctxt.lifetimes_above(ctxt.pkg().def(method).parent);
        let mut given = FxHashSet::default();
        for (long, short) in ctxt.declared_outlives(wanted) {
            given.insert((Node::Trait(2 * long), Node::Trait(2 * short)));
        }
        for (long, short) in ctxt.declared_outlives(method) {
            if long < own_from && short < own_from {
                given.insert((Node::Impl(long), Node::Impl(short)));
            }
        }
        // The impl's trait reference says which of its own lifetimes each
        // of the trait's is instantiated at, and they are the same lifetime —
        // `impl<'a> L<'a> for X` is `L`'s `'a` in the impl, so the two outlive
        // each other (rustc: trait arguments are invariant). `impl G<'static>`
        // instantiates it at `'static`, which is a node of its own.
        if let Some(parent) = ctxt.pkg().def(method).parent {
            if let Some(reference) = ctxt.impl_trait_ref(parent) {
                for index in 0..ctxt.generics_of(reference.trait_).lifetimes.len() {
                    let (of_trait, of_impl) = match reference.substs.region(index) {
                        Some(Region::Param(own)) => {
                            (Node::Trait(2 * index as u32), Node::Impl(own))
                        }
                        Some(Region::Static) => (Node::Trait(2 * index as u32), Node::Static),
                        _ => continue,
                    };
                    given.insert((of_trait, of_impl));
                    given.insert((of_impl, of_trait));
                }
            }
        }
        Regions {
            ctxt,
            own_from,
            next: 0,
            needs: Vec::new(),
            given,
        }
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
        let from = self.bind(from, true, !flip);
        let to = self.bind(to, false, flip);
        for (&a, &b) in from.0.iter().zip(&to.0) {
            self.relate(a, b, !flip);
        }
        self.relate(from.1, to.1, flip);
    }

    /// Marks the lifetimes a `fn` type binds; an elided one of its result is
    /// one of its inputs' (SPEC §4.2).
    fn bind(&mut self, sig: &Sig, of_trait: bool, chosen: bool) -> Sig {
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
        let result = self.node(result, of_trait);
        for source in sources {
            let source = self.node(source, of_trait);
            if chosen {
                self.needs.push((source, result));
            } else {
                self.given.insert((source, result));
            }
        }
        (inputs, output, sig.2)
    }

    /// A `want` value is given as a `have`; `flip` in a parameter of a `fn`
    /// type, where it is the other way round.
    fn relate(&mut self, want: Ty, have: Ty, flip: bool) {
        let tcx = self.ctxt.tcx();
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
                let both = invariant(self.ctxt, id);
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
            (TyKind::Dyn(xs, ..), TyKind::Dyn(ys, ..)) => {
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

    /// The bounds a well-formed `ty` of the trait's side gives.
    fn implied(&mut self, ty: Ty, outer: &mut Vec<Node>) {
        let tcx = self.ctxt.tcx();
        let depth = outer.len();
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) => {
                let node = self.node(region, true);
                self.given.extend(outer.iter().map(|&short| (node, short)));
                outer.push(node);
            }
            TyKind::Adt(_, substs) => {
                for arg in &substs.0 {
                    if let GenericArg::Region(region) = arg {
                        let node = self.node(*region, true);
                        self.given.extend(outer.iter().map(|&short| (node, short)));
                    }
                }
            }
            TyKind::FnPtr(..) | TyKind::Dyn(..) => return,
            _ => {}
        }
        for part in ty.walk(tcx) {
            self.implied(part, outer);
        }
        outer.truncate(depth);
    }

    /// The trait's parameter type `want` (marked, with the impl's types put
    /// in) and the impl's, `have`.
    pub(crate) fn param(&mut self, want: Ty, have: Ty) {
        self.implied(want, &mut Vec::new());
        self.relate(want, have, false);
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
                return true;
            }
            // A std type not listed above is judged by its fields like
            // any other, so one that holds a raw pointer is invariant.
            if OWNS_POINTEE.iter().any(|(owns, _)| *owns == name) {
                continue;
            }
        }
        let Some(adt) = ctxt.adt_def(id) else {
            return true;
        };
        let mut types: Vec<Ty> = adt
            .variants
            .iter()
            .flat_map(|variant| variant.fields.iter().map(|field| field.ty))
            .collect();
        while let Some(ty) = types.pop() {
            match tcx.kind(ty) {
                TyKind::Ref(_, m, _) | TyKind::Ptr(m, _) if m.is_mut() => return true,
                TyKind::FnPtr(..) | TyKind::Dyn(..) | TyKind::Projection { .. } => return true,
                TyKind::Adt(inner, _) => stack.push(inner),
                _ => {}
            }
            types.extend(ty.walk(tcx));
        }
    }
    false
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

impl Bind<'_> {
    fn mark(&mut self) -> Region {
        *self.next += 1;
        // Past the trait method's own marks.
        let mark = (1 << 28) + 2 * *self.next + 1;
        Region::Infer(RegionVar(if self.chosen { mark | CHOSEN } else { mark }))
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
                !fits(ctxt, owner, &sig, declared, &(inputs, output, false))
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
    have: &Sig,
    declared: Vec<(Node, Node)>,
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
    };
    regions.callable(have, want, false);
    regions.hold()
}
