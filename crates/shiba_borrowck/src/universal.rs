//! The regions a signature names (universal regions), and what may flow
//! into the result and into `&mut` arguments.
//!
//! Each region of an argument's type is a loan seeded into the argument at
//! entry. It never conflicts; it only travels with the value, and where a
//! value leaves the body its loans' regions must outlive a region of the
//! place it leaves to, by the bounds the signature implies (`&'a &'b T`
//! gives `'b: 'a`).

use rustc_hash::FxHashSet;
use shiba_ast::Mutability;
use shiba_hir::{DefId, DefKind};
use shiba_sir::{Body, Local, Place};
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, Region, Substs, Ty, TyCtxt, TyKind};

/// A region of the signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Static,
    Named(u32),
    /// An elided lifetime of an input, numbered from 1 in order.
    Anon(u32),
}

/// One region of one argument, seeded as a loan.
#[derive(Debug)]
pub(crate) struct Seed {
    pub region: Key,
    /// The seeds of what a reference with this region points to.
    pub inner: Vec<u32>,
    /// What a reference with this region points to; `None` for a type's
    /// lifetime argument.
    pub pointee: Option<Ty>,
    /// The argument, counted from 0.
    pub input: usize,
}

#[derive(Debug)]
pub(crate) struct Universal {
    /// The loan index of `seeds[0]`.
    pub first: u32,
    pub seeds: Vec<Seed>,
    /// Per argument, the seeds its value holds at entry.
    pub top: Vec<Vec<u32>>,
    outlives: FxHashSet<(Key, Key)>,
    /// What the result may hold; `None` leaves it unchecked (`impl Trait`).
    pub output: Option<Vec<Key>>,
    /// The arguments a caller ties the result to (SPEC §4.2).
    pub tracked: Vec<bool>,
    /// `&mut` arguments and the regions behind them.
    pub sinks: Vec<(usize, Vec<Key>)>,
    owner: Option<DefId>,
    /// A closure passed for a bound's higher-ranked `&`: its result
    /// holds none of the seeds.
    pub closure: bool,
    /// A closure body's captures: per field of the env, its place
    /// (the env itself when the body gets it by reference), the seeds its
    /// value holds at entry (input 0), and for a `&mut` the named or
    /// `'static` regions behind it (an elided one is inferred).
    pub env: Vec<(Place, Vec<u32>, Vec<Key>)>,
    /// The env is a reference, whose seed holds the captures' seeds.
    pub env_ref: bool,
    /// The seeds from this one on stand for regions inference chose:
    /// a closure's parameters', as its callers give them.
    inferred_from: u32,
    /// The regions of a closure's result as it writes them.
    pub written: Option<Vec<Key>>,
}

impl Universal {
    /// The signature regions of `body`, seeded as loans from index `first`.
    /// A closure's body has none: its parameters' regions are its caller's.
    pub(crate) fn build(
        body: &Body,
        ctxt: &GlobalCtxt<'_>,
        owner: Option<DefId>,
        first: u32,
    ) -> Option<Universal> {
        let tcx = ctxt.tcx();
        if crate::places::is_env(body, Local(1))
            || owner.is_some_and(|def| {
                !matches!(ctxt.pkg().def(def).kind, DefKind::Fn | DefKind::AssocFn)
            })
        {
            return None;
        }
        let inputs: Vec<Ty> = (1..=body.arg_count)
            .map(|index| body.local(Local(index as u32)).ty)
            .collect();
        let output_ty = body.local(Local::RETURN).ty;
        let mut out = Universal {
            first,
            seeds: Vec::new(),
            top: Vec::new(),
            outlives: FxHashSet::default(),
            output: None,
            tracked: Vec::new(),
            sinks: Vec::new(),
            owner,
            closure: false,
            env: Vec::new(),
            env_ref: false,
            inferred_from: u32::MAX,
            written: None,
        };
        let mut anon = 0;
        let mut keys_of = Vec::new();
        for (input, &ty) in inputs.iter().enumerate() {
            let mut keys = Vec::new();
            let top = out.seed(tcx, ty, input, &mut anon, &mut keys);
            out.top.push(top);
            keys_of.push(keys);
        }
        if out.seeds.is_empty() {
            return None;
        }
        // Implied bounds of the output as well, named regions only.
        out.implied(tcx, output_ty, None);
        // The bounds the item and its impl declare.
        let declared: Vec<_> = owner
            .map(|def| {
                ctxt.declared_outlives(def)
                    .into_iter()
                    .chain(ctxt.declared_self_outlives(def))
            })
            .into_iter()
            .flatten()
            .collect();
        for &(long, short) in &declared {
            out.outlives.insert((Key::Named(long), Key::Named(short)));
        }
        // `'a: 'static` too.
        let statics = owner
            .map(|def| ctxt.declared_static(def))
            .unwrap_or_default();
        for &long in &statics {
            out.outlives.insert((Key::Named(long), Key::Static));
        }
        out.close();
        out.output = output_keys(tcx, output_ty).map(|mut keys| {
            if keys.contains(&None) {
                keys.retain(Option::is_some);
                keys.extend(
                    elided(ctxt, owner, tcx, &inputs, &keys_of)
                        .into_iter()
                        .map(Some),
                );
            }
            keys.into_iter().flatten().collect()
        });
        let tied = crate::loans::tied_inputs(tcx, &inputs, output_ty, &declared);
        out.tracked = (0..inputs.len())
            .map(|index| {
                tied.contains(&index)
                    || keys_of[index]
                        .iter()
                        .any(|key| matches!(key, Key::Named(long) if statics.contains(long)))
            })
            .collect();
        for (index, &ty) in inputs.iter().enumerate() {
            // The pointee's regions: the outer reference's own is first.
            if matches!(tcx.kind_ref(ty), TyKind::Ref(_, Mutability::Mut, _))
                && keys_of[index].len() > 1
            {
                out.sinks.push((index, keys_of[index][1..].to_vec()));
            }
        }
        Some(out)
    }

    /// A closure's body, whose parameters' types the bound it is
    /// passed for declares as `hr` (one list per bound): each elided `&`
    /// there is a seed.
    pub(crate) fn build_closure(
        body: &Body,
        ctxt: &GlobalCtxt<'_>,
        hr: &[Vec<Ty>],
        first: u32,
    ) -> Option<Universal> {
        if !crate::places::is_env(body, Local(1))
            || hr.iter().any(|inputs| body.arg_count != inputs.len() + 1)
        {
            return None;
        }
        let mut out = Universal {
            first,
            seeds: Vec::new(),
            top: vec![Vec::new()],
            outlives: FxHashSet::default(),
            output: Some(vec![Key::Static]),
            tracked: vec![false; body.arg_count],
            sinks: Vec::new(),
            owner: None,
            closure: true,
            env: Vec::new(),
            env_ref: false,
            inferred_from: u32::MAX,
            written: None,
        };
        let mut anon = 0;
        for index in 0..body.arg_count - 1 {
            let ty = body.local(Local(index as u32 + 2)).ty;
            let declared: Vec<Ty> = hr.iter().map(|inputs| inputs[index]).collect();
            let top = out.seed_hr(ctxt.tcx(), &declared, ty, index + 1, &mut anon);
            out.top.push(top);
        }
        (!out.seeds.is_empty()).then_some(out)
    }

    /// Seed each region of a closure body's captures, which the body
    /// cannot see the loans of, so a capture's borrow is not taken for
    /// `'static`. `base` is the universal of a higher-ranked closure;
    /// `parent` the function the closure is in, whose bounds hold.
    pub(crate) fn with_env(
        base: Option<Universal>,
        body: &Body,
        ctxt: &GlobalCtxt<'_>,
        (closure, parent): (Option<DefId>, Option<DefId>),
        first: u32,
        short: Option<&crate::loans::Short>,
    ) -> Option<Universal> {
        let tcx = ctxt.tcx();
        if !crate::places::is_env(body, Local(1)) {
            return base;
        }
        let mut env = body.local(Local(1)).ty;
        let by_ref = matches!(tcx.kind_ref(env), TyKind::Ref(..));
        if let TyKind::Ref(_, _, inner) = tcx.kind(env) {
            env = inner;
        }
        let fed = short.is_some_and(|short| short.params);
        let fields = match tcx.kind(env) {
            TyKind::Tuple(fields) => fields,
            _ if fed => Vec::new(),
            _ => return base,
        };
        let mut out = base.unwrap_or_else(|| {
            let output_ty = body.local(Local::RETURN).ty;
            Universal {
                first,
                seeds: Vec::new(),
                top: vec![Vec::new(); body.arg_count],
                outlives: FxHashSet::default(),
                // Only a written result type is checked: an inferred one
                // may carry the caller's `'static` (`unwrap_or_else(fn() { id })`
                // on an `Option<&'static str>`), which Rust's variance relaxes.
                output: closure
                    .filter(|&def| written_ret(ctxt, def))
                    .and_then(|_| output_keys(tcx, output_ty))
                    .and_then(|keys| keys.into_iter().collect::<Option<Vec<Key>>>()),
                tracked: vec![true; body.arg_count],
                sinks: Vec::new(),
                owner: parent,
                closure: false,
                env: Vec::new(),
                env_ref: false,
                inferred_from: u32::MAX,
                written: None,
            }
        });
        let mut anon = out
            .seeds
            .iter()
            .filter_map(|seed| match seed.region {
                Key::Anon(index) => Some(index),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let mut all = Vec::new();
        for (index, &ty) in fields.iter().enumerate() {
            let mut keys = Vec::new();
            let mut top = out.seed(tcx, ty, 0, &mut anon, &mut keys);
            // What inference chose `'static` for holds a seed too.
            if short.is_some_and(|short| short.fields.contains(&index)) {
                top.extend(out.seed(tcx, erase_static(tcx, ty), 0, &mut anon, &mut Vec::new()));
            }
            let behind: Vec<Key> = match tcx.kind(ty) {
                TyKind::Ref(_, Mutability::Mut, _) => keys
                    .iter()
                    .skip(1)
                    .copied()
                    .filter(|key| !matches!(key, Key::Anon(_)))
                    .collect(),
                _ => Vec::new(),
            };
            all.extend(&top);
            let place = if by_ref {
                Place::new(Local(1))
            } else {
                Place::new(Local(1)).field(index as u32)
            };
            if !top.is_empty() || !behind.is_empty() {
                out.env.push((place, top, behind));
            }
        }
        if out.seeds.is_empty() && !fed {
            return None;
        }
        // A by-reference env: one seed, which points to the captures'.
        if by_ref && !out.seeds.is_empty() {
            anon += 1;
            let seed = out.push(Key::Anon(anon), all, 0, Some(env));
            out.top[0] = vec![seed];
            out.env_ref = true;
        }
        out.written = closure
            .filter(|&def| fed && written_ret(ctxt, def))
            .and_then(|_| output_keys(tcx, body.local(Local::RETURN).ty))
            .map(|keys| keys.into_iter().flatten().collect());
        // The parameters of a closure called with such a value.
        out.inferred_from = first + out.seeds.len() as u32;
        if fed {
            for index in 2..=body.arg_count {
                let ty = body.local(Local(index as u32)).ty;
                let top = out.seed(
                    tcx,
                    erase_static(tcx, ty),
                    index - 1,
                    &mut anon,
                    &mut Vec::new(),
                );
                out.top[index - 1].extend(top);
            }
        }
        if let Some(parent) = parent {
            let self_outlives = ctxt.declared_self_outlives(parent);
            for (long, short) in ctxt
                .declared_outlives(parent)
                .into_iter()
                .chain(self_outlives)
            {
                out.outlives.insert((Key::Named(long), Key::Named(short)));
            }
            if let Some(sig) = ctxt.fn_sig(parent) {
                for &input in &sig.inputs {
                    out.implied(tcx, input, None);
                }
            }
        }
        out.close();
        Some(out)
    }

    /// Seed the regions of `ty` that any of `declared` (one per
    /// bound) elides.
    fn seed_hr(
        &mut self,
        tcx: &TyCtxt<'_>,
        declared: &[Ty],
        ty: Ty,
        input: usize,
        anon: &mut u32,
    ) -> Vec<u32> {
        let kinds: Vec<TyKind> = declared.iter().map(|&want| tcx.kind(want)).collect();
        match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => {
                let mut erased = false;
                let mut wants = Vec::new();
                for kind in &kinds {
                    if let TyKind::Ref(region, _, want) = kind {
                        erased |= *region == Region::Erased;
                        wants.push(*want);
                    }
                }
                let mut held = self.seed_hr(tcx, &wants, inner, input, anon);
                if erased {
                    *anon += 1;
                    let seed = self.push(Key::Anon(*anon), held.clone(), input, Some(inner));
                    held.push(seed);
                }
                held
            }
            TyKind::Adt(id, args) => {
                let wants: Vec<&Substs> = kinds
                    .iter()
                    .filter_map(|kind| match kind {
                        TyKind::Adt(want, substs) if *want == id => Some(substs),
                        _ => None,
                    })
                    .collect();
                let mut held = Vec::new();
                for (index, arg) in args.0.iter().enumerate() {
                    if let GenericArg::Ty(arg) = arg {
                        let parts: Vec<Ty> = wants
                            .iter()
                            .filter_map(|substs| match substs.0.get(index) {
                                Some(GenericArg::Ty(want)) => Some(*want),
                                _ => None,
                            })
                            .collect();
                        held.extend(self.seed_hr(tcx, &parts, *arg, input, anon));
                    }
                }
                // A lifetime argument the bound elides (`Wrap<'_>`).
                let mut out = held.clone();
                for (index, arg) in args.0.iter().enumerate() {
                    let erased = matches!(arg, GenericArg::Region(_))
                        && wants.iter().any(|substs| {
                            substs.0.get(index) == Some(&GenericArg::Region(Region::Erased))
                        });
                    if erased {
                        *anon += 1;
                        out.push(self.push(Key::Anon(*anon), held.clone(), input, None));
                    }
                }
                out
            }
            TyKind::Tuple(tys) => {
                let mut out = Vec::new();
                for (index, &ty) in tys.iter().enumerate() {
                    let parts: Vec<Ty> = kinds
                        .iter()
                        .filter_map(|kind| match kind {
                            TyKind::Tuple(wants) => wants.get(index).copied(),
                            _ => None,
                        })
                        .collect();
                    out.extend(self.seed_hr(tcx, &parts, ty, input, anon));
                }
                out
            }
            TyKind::Slice(inner) | TyKind::Array(inner, _) => {
                let parts: Vec<Ty> = kinds
                    .iter()
                    .filter_map(|kind| match kind {
                        TyKind::Slice(want) | TyKind::Array(want, _) => Some(*want),
                        _ => None,
                    })
                    .collect();
                self.seed_hr(tcx, &parts, inner, input, anon)
            }
            _ => Vec::new(),
        }
    }

    /// Seed the regions of `ty`, an argument's type or a part of it, and
    /// record the bounds its references imply. Returns the seeds a value of
    /// `ty` holds; `keys` collects its regions, outermost first.
    fn seed(
        &mut self,
        tcx: &TyCtxt<'_>,
        ty: Ty,
        input: usize,
        anon: &mut u32,
        keys: &mut Vec<Key>,
    ) -> Vec<u32> {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, inner) => {
                let key = key(region, anon);
                keys.push(key);
                let mut below = Vec::new();
                let held = if matches!(tcx.kind_ref(inner), TyKind::Dyn(..)) {
                    below.push(
                        dyn_key(tcx, inner, true)
                            .unwrap_or_else(|| self::key(Region::Erased, anon)),
                    );
                    // The object's own region is a region the reference
                    // holds, so `&'a (dyn Tr + 'b)` implies `'b: 'a`.
                    if let TyKind::Dyn(_, _, Region::Param(index)) = tcx.kind(inner) {
                        below.push(Key::Named(index));
                    }
                    Vec::new()
                } else {
                    self.seed(tcx, inner, input, anon, &mut below)
                };
                for &part in &below {
                    self.outlives.insert((part, key));
                }
                keys.extend(below);
                let mut out = held.clone();
                if key != Key::Static {
                    out.push(self.push(key, held, input, Some(inner)));
                }
                out
            }
            TyKind::Adt(_, substs) => {
                let regions: Vec<Key> = substs
                    .0
                    .iter()
                    .filter_map(|arg| match arg {
                        GenericArg::Region(region) => Some(key(*region, anon)),
                        GenericArg::Ty(_) => None,
                    })
                    .collect();
                keys.extend(&regions);
                let mut held = Vec::new();
                for arg in substs.tys() {
                    held.extend(self.seed(tcx, arg, input, anon, keys));
                }
                let mut out = held.clone();
                for region in regions {
                    if region != Key::Static {
                        out.push(self.push(region, held.clone(), input, None));
                    }
                }
                out
            }
            TyKind::Tuple(items) => items
                .iter()
                .flat_map(|&item| self.seed(tcx, item, input, anon, keys))
                .collect(),
            TyKind::Array(item, _) | TyKind::Slice(item) => self.seed(tcx, item, input, anon, keys),
            TyKind::Dyn(..) => {
                keys.push(match dyn_key(tcx, ty, false) {
                    Some(key) => key,
                    None => key(Region::Erased, anon),
                });
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn push(&mut self, region: Key, inner: Vec<u32>, input: usize, pointee: Option<Ty>) -> u32 {
        self.seeds.push(Seed {
            region,
            inner,
            pointee,
            input,
        });
        self.first + self.seeds.len() as u32 - 1
    }

    /// The bounds the references of `ty` imply between named regions.
    fn implied(&mut self, tcx: &TyCtxt<'_>, ty: Ty, outer: Option<Key>) {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, inner) => {
                let Region::Param(index) = region else {
                    return self.implied(tcx, inner, None);
                };
                let key = Key::Named(index);
                if let Some(outer) = outer {
                    self.outlives.insert((key, outer));
                }
                let mut below = Vec::new();
                regions_in(tcx, inner, &mut below);
                for part in below {
                    if let Region::Param(index) = part {
                        self.outlives.insert((Key::Named(index), key));
                    }
                }
                self.implied(tcx, inner, Some(key));
            }
            _ => {
                for child in ty.walk(tcx) {
                    self.implied(tcx, child, outer);
                }
            }
        }
    }

    /// Close the bounds under transitivity.
    fn close(&mut self) {
        loop {
            let pairs: Vec<(Key, Key)> = self.outlives.iter().copied().collect();
            let mut grew = false;
            for &(a, b) in &pairs {
                for &(c, d) in &pairs {
                    if b == c && a != d {
                        grew |= self.outlives.insert((a, d));
                    }
                }
            }
            if !grew {
                return;
            }
        }
    }

    /// Whether `a: b` holds by the signature.
    pub(crate) fn outlives(&self, a: Key, b: Key) -> bool {
        a == b || a == Key::Static || self.outlives.contains(&(a, b))
    }

    pub(crate) fn seed_of(&self, loan: u32) -> Option<&Seed> {
        loan.checked_sub(self.first)
            .and_then(|index| self.seeds.get(index as usize))
    }

    /// Whether loan `index` is the seed of a region inference chose.
    pub(crate) fn inferred(&self, index: u32) -> bool {
        index >= self.inferred_from
    }

    /// How a diagnostic names `key`.
    pub(crate) fn name(&self, ctxt: &GlobalCtxt<'_>, key: Key) -> String {
        match key {
            Key::Static => "'static".to_string(),
            Key::Anon(index) => format!("'{index}"),
            Key::Named(index) => match self.owner.and_then(|def| ctxt.lifetime_name(def, index)) {
                Some(name) => format!("'{}", name.as_str()),
                None => shiba_types::DisplayRegion(Region::Param(index)).to_string(),
            },
        }
    }
}

/// Whether closure `def` writes its result type (`fn() -> T { .. }`).
fn written_ret(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    use shiba_hir::visit::{walk, Visitor};
    use shiba_hir::{ExprKind, HirExpr, Package};
    struct Find<'hir> {
        pkg: &'hir Package,
        def: DefId,
        found: Option<bool>,
    }
    impl<'hir> Visitor<'hir> for Find<'hir> {
        fn package(&self) -> Option<&'hir Package> {
            Some(self.pkg)
        }
        fn walk_expr(&mut self, expr: &'hir HirExpr) {
            if self.found.is_some() {
                return;
            }
            if let ExprKind::Closure(_, _, ret, def) = &expr.kind {
                if *def == self.def {
                    self.found = Some(ret.is_some());
                    return;
                }
            }
            walk::expr(self, expr);
        }
    }
    let pkg = ctxt.pkg();
    let Some(body) = std::iter::successors(pkg.def(def).parent, |&id| pkg.def(id).parent)
        .find_map(|id| pkg.bodies.get(&id))
    else {
        return false;
    };
    let mut find = Find {
        pkg,
        def,
        found: None,
    };
    find.walk_body(body);
    find.found.unwrap_or(false)
}

/// `ty` with each `'static` elided (inference chose it) and each
/// closure replaced by what it captures.
fn erase_static(tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
    struct Erase;
    impl shiba_types::Folder for Erase {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            match tcx.kind(ty) {
                TyKind::Closure(_, substs) => match substs.ty(0) {
                    Some(env) => self.fold_ty(tcx, env),
                    None => ty,
                },
                _ => shiba_types::fold_ty(self, tcx, ty),
            }
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            match region {
                Region::Static => Region::Erased,
                _ => region,
            }
        }
    }
    shiba_types::Folder::fold_ty(&mut Erase, tcx, ty)
}

fn key(region: Region, anon: &mut u32) -> Key {
    match region {
        Region::Static => Key::Static,
        Region::Param(index) => Key::Named(index),
        Region::Erased | Region::Infer(_) => {
            *anon += 1;
            Key::Anon(*anon)
        }
    }
}

fn regions_in(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Region>) {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) => out.push(region),
            TyKind::Adt(_, substs) => out.extend(substs.0.iter().filter_map(|arg| match arg {
                GenericArg::Region(region) => Some(*region),
                GenericArg::Ty(_) => None,
            })),
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
}

/// The regions of the result type, `None` for an elided one; `None` overall
/// when the result is (or holds) an `impl Trait`.
fn output_keys(tcx: &TyCtxt<'_>, ty: Ty) -> Option<Vec<Option<Key>>> {
    let mut out = Vec::new();
    let mut stack = vec![(ty, false)];
    let named = |region: Region| match region {
        Region::Static => Some(Key::Static),
        Region::Param(index) => Some(Key::Named(index)),
        Region::Erased | Region::Infer(_) => None,
    };
    while let Some((ty, behind)) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Opaque(..) => return None,
            TyKind::Ref(region, _, _) => out.push(named(region)),
            TyKind::Adt(_, substs) => out.extend(substs.0.iter().filter_map(|arg| match arg {
                GenericArg::Region(region) => Some(named(*region)),
                GenericArg::Ty(_) => None,
            })),
            TyKind::Dyn(..) => out.push(dyn_key(tcx, ty, behind)),
            _ => {}
        }
        let behind = matches!(tcx.kind_ref(ty), TyKind::Ref(..));
        stack.extend(ty.walk(tcx).map(|part| (part, behind)));
    }
    Some(out)
}

/// A `dyn`'s region. Behind a reference, `'static` unless it is a closure's
/// not `'static` (the reference's covers it); owned, its own region, `None`
/// if elided (`Box<dyn Tr + '_>`).
fn dyn_key(tcx: &TyCtxt<'_>, ty: Ty, behind: bool) -> Option<Key> {
    let TyKind::Dyn(refs, _, region) = tcx.kind(ty) else {
        return None;
    };
    if !behind {
        return match region {
            Region::Static => Some(Key::Static),
            Region::Param(index) => Some(Key::Named(index)),
            Region::Erased | Region::Infer(_) => None,
        };
    }
    let named = |name: &str| {
        refs.iter()
            .any(|reference| tcx.def_name(reference.trait_).as_str() == name)
    };
    let closure = named("Fn") || named("FnMut") || named("FnOnce");
    (region == Region::Static || !closure).then_some(Key::Static)
}

/// What an elided lifetime of the result stands for, by SPEC §4.2: the
/// receiver's reference, else every region of the one input that has any
/// (else of each).
fn elided(
    ctxt: &GlobalCtxt<'_>,
    owner: Option<DefId>,
    tcx: &TyCtxt<'_>,
    inputs: &[Ty],
    keys_of: &[Vec<Key>],
) -> Vec<Key> {
    let refs: Vec<usize> = (0..inputs.len())
        .filter(|&index| keys_of[index].iter().any(|&key| key != Key::Static))
        .collect();
    let method = owner.is_none_or(|def| {
        ctxt.pkg().def(def).parent.is_some_and(|parent| {
            matches!(ctxt.pkg().def(parent).kind, DefKind::Impl | DefKind::Trait)
        })
    });
    if refs.first() == Some(&0)
        && refs.len() > 1
        && method
        && matches!(
            inputs.first().map(|&ty| tcx.kind(ty)),
            Some(TyKind::Ref(..))
        )
    {
        return keys_of[0].first().copied().into_iter().collect();
    }
    refs.iter()
        .flat_map(|&index| keys_of[index].iter().copied())
        .collect()
}
