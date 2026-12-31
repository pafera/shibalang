//! Assigning an rvalue to a place, walking a body's statements into edges,
//! and closing the graph over its variables.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Mutability;
use shiba_hir::{DefId, DefKind};
use shiba_sir::{AggKind, Body, CastKind, Operand, Place, Proj, Rvalue, Stmt, Terminator};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::ty::{vars_of, Var};
use super::{infer, var, Build, STATIC};
use crate::dataflow::Location;

impl Build<'_, '_> {
    pub(super) fn assign(&mut self, loc: Location, dest: &Place, rvalue: &Rvalue) {
        let tcx = self.tcx();
        let want = self.place_ty(dest);
        match rvalue {
            Rvalue::Use(operand) => {
                let have = self.given_ty(loc, 0, operand);
                // Only a `Copy` read is a copy — building the value
                // (`let r = Pin { x: s }`) must not demand `'static`.
                self.copy_operand(operand);
                self.sub(have, want);
            }
            Rvalue::UnOp(_, operand) => {
                self.copy_operand(operand);
                let have = self.operand_ty(operand);
                self.sub(have, want);
            }
            Rvalue::Repeat(operand, _) => {
                self.copy_operand(operand);
                let have = self.operand_ty(operand);
                if let TyKind::Array(item, _) = tcx.kind(want) {
                    self.sub(have, item);
                }
            }
            Rvalue::Ref(m, place) => {
                let inner = self.place_ty(place);
                let region = self.fresh();
                self.loans.insert(loc, region);
                self.reborrow(place, region);
                let have = tcx.intern(TyKind::Ref(infer(region), *m, inner));
                self.sub(have, want);
            }
            Rvalue::AddrOf(_, place) => {
                let inner = self.place_ty(place);
                if let TyKind::Ptr(m, out) = tcx.kind(want) {
                    let at = if m.is_mut() { Var::Inv } else { Var::Co };
                    if same_head(tcx, inner, out) {
                        self.relate(inner, out, at);
                    }
                }
            }
            Rvalue::BinOp(_, left, _) => {
                if matches!(tcx.kind_ref(want), TyKind::Ptr(..)) {
                    let have = self.operand_ty(left);
                    self.sub(have, want);
                }
            }
            Rvalue::Cast(kind, operand, _) => {
                let have = self.given_ty(loc, 0, operand);
                // `as` between raw pointers changes any lifetime, as in Rust, but not one that
                // a vtable is for.
                let free = match (tcx.kind(have), tcx.kind(want)) {
                    (TyKind::Ptr(..), TyKind::Ptr(_, to)) if *kind == CastKind::PtrToPtr => {
                        !matches!(tcx.kind_ref(to), TyKind::Dyn(..))
                    }
                    _ => false,
                };
                if !free {
                    self.coerce(have, want);
                }
            }
            Rvalue::Aggregate(kind, operands) => {
                for operand in operands {
                    self.copy_operand(operand);
                }
                match kind {
                    AggKind::Tuple => {
                        if let TyKind::Tuple(items) = tcx.kind(want) {
                            for (index, (operand, item)) in operands.iter().zip(items).enumerate() {
                                let have = self.given_ty(loc, index, operand);
                                self.sub(have, item);
                            }
                        }
                    }
                    AggKind::Array => {
                        if let TyKind::Array(item, _) = tcx.kind(want) {
                            for (index, operand) in operands.iter().enumerate() {
                                let have = self.given_ty(loc, index, operand);
                                self.sub(have, item);
                            }
                        }
                    }
                    AggKind::Adt(def, variant, substs) => {
                        let ty = tcx.intern(TyKind::Adt(*def, substs.clone()));
                        let ty = self.renumber(ty);
                        let TyKind::Adt(_, substs) = tcx.kind(ty) else {
                            return;
                        };
                        self.require(*def, &substs, 0);
                        let fields: Vec<Ty> = self
                            .ctxt
                            .adt_def(*def)
                            .and_then(|adt| adt.variants.get(*variant as usize))
                            .map(|v| v.fields.iter().map(|f| f.ty).collect())
                            .unwrap_or_default();
                        for (index, (operand, field)) in operands.iter().zip(fields).enumerate() {
                            let field = self.put(field, &substs);
                            let field = self.normalize(field);
                            let have = self.given_ty(loc, index, operand);
                            self.sub(have, field);
                        }
                        self.sub(ty, want);
                    }
                    AggKind::Closure(..) => {
                        if let TyKind::Closure(_, substs) = tcx.kind(want) {
                            if let Some(TyKind::Tuple(items)) = substs.ty(0).map(|ty| tcx.kind(ty))
                            {
                                for (operand, item) in operands.iter().zip(items) {
                                    let have = self.operand_ty(operand);
                                    self.sub(have, item);
                                }
                            }
                        }
                    }
                }
            }
            Rvalue::CheckedBinOp(..) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {}
        }
    }

    /// `impl Copy for Pin<'static>` makes a `Pin<'a>` copy only when
    /// `'a` is `'static`, which rustc reports as a plain lifetime error. Each
    /// region such an impl writes `'static` must outlive `'static` here.
    pub(super) fn copy_static(&mut self, ty: Ty) {
        for region in shiba_typeck::copy_static_regions(self.ctxt, ty, &self.env) {
            self.outlives(var(region), STATIC);
        }
    }

    /// [`Self::copy_static`] for one operand, wherever a copy may sit —
    /// a call argument, an aggregate field, a repeat, a binop. Only a `Copy`
    /// read is a copy; building the value is not.
    fn copy_operand(&mut self, operand: &Operand) {
        if matches!(operand, Operand::Copy(_)) {
            let ty = self.operand_ty(operand);
            self.copy_static(ty);
        }
    }

    /// The references a borrow of `place` reads through outlive it.
    pub(super) fn reborrow(&mut self, place: &Place, region: u32) {
        for at in (0..place.proj.len()).rev() {
            if place.proj[at] != Proj::Deref {
                continue;
            }
            let base = Place {
                local: place.local,
                proj: place.proj[..at].to_vec(),
            };
            if crate::places::box_deref(self.ctxt, self.body, &base) {
                continue;
            }
            let ty = self.place_ty(&base);
            match self.tcx().kind(ty) {
                TyKind::Ref(outer, m, _) => {
                    self.outlives(var(outer), region);
                    if m == Mutability::Not {
                        return;
                    }
                }
                TyKind::Ptr(..) => return,
                _ => {}
            }
        }
    }

    pub(super) fn walk(&mut self) {
        let body = self.body;
        // A `let`'s written type must be well-formed: `&'static &'a T` needs
        // `'a: 'static`.
        for &local in &body.annotated {
            self.span = body.local(local).span;
            let ty = self.locals[local.0 as usize];
            self.well_formed(ty, false);
        }
        for block in body.reverse_postorder() {
            let data = body.block(block);
            for (stmt, statement) in data.stmts.iter().enumerate() {
                let loc = Location { block, stmt };
                match statement {
                    Stmt::Assign(dest, rvalue) => {
                        self.span = loc.span(body);
                        match self.user_fn(loc) {
                            Some(have) => {
                                let have = self.rest(loc, 0, have);
                                let want = self.place_ty(dest);
                                self.sub(have, want);
                            }
                            None => self.assign(loc, dest, rvalue),
                        }
                    }
                    // The place's type must fit the written one.
                    Stmt::Ascribe(local, place) => {
                        self.span = loc.span(body);
                        let rvalue = Rvalue::Use(Operand::Copy(place.clone()));
                        self.assign(loc, &Place::new(*local), &rvalue);
                    }
                    _ => {}
                }
            }
            if let Terminator::Call {
                func, args, dest, ..
            } = &data.term
            {
                let at = Location::terminator(body, block);
                self.span = at.span(body);
                let callee = match self.user_fn(at) {
                    Some(callee) => callee,
                    None => self.operand_ty(func),
                };
                // An argument is a copy site too (`take(p)` twice).
                for arg in args {
                    self.copy_operand(arg);
                }
                let args = args.iter().enumerate();
                let args: Vec<Ty> = args
                    .map(|(index, arg)| self.given_ty(at, index, arg))
                    .collect();
                let out = self.place_ty(dest);
                self.call(callee, &args, out);
            }
        }
        // Whatever is dropped, here or by a callee, has been in a local.
        let mut spans = None;
        for index in 0..self.locals.len() {
            if self.bounded(body.locals[index].ty) {
                self.span = spans.get_or_insert_with(|| first_sets(body))[index];
                self.formed(self.locals[index]);
            }
        }
    }

    /// The type of the operand `index` at `loc`, without what was told of it.
    fn given_ty(&mut self, loc: Location, index: usize, operand: &Operand) -> Ty {
        let ty = self.operand_ty(operand);
        self.rest(loc, index, ty)
    }

    fn rest(&self, loc: Location, index: usize, ty: Ty) -> Ty {
        (self.refused).map_or(ty, |refused| refused.rest(self.tcx(), loc, index, ty))
    }

    /// The fn item read at `loc` as its path wrote it: the lifetimes
    /// written are the body's, the rest fresh.
    fn user_fn(&mut self, loc: Location) -> Option<Ty> {
        let &(_, _, user) = (self.body.written.iter().flat_map(|written| &written.fns))
            .find(|&&(block, stmt, _)| block == loc.block && stmt == loc.stmt)?;
        Some(self.own(user))
    }

    /// A callable of `want` is used as one of `have`: the bounds from `asked` on are those of
    /// `want`. Who calls it shows the same ones of `have` only.
    pub(super) fn note_swaps(&mut self, asked: usize, have: Ty, want: Ty, now: bool) {
        if self.edges.len() == asked || now && self.placeholders.is_empty() {
            return;
        }
        let (haves, wants) = (vars_of(self.tcx(), have), vars_of(self.tcx(), want));
        if haves.len() != wants.len() {
            return;
        }
        let at = |v: u32| (wants.iter().zip(&haves)).filter(move |pair| *pair.0 == v);
        self.noted.push(asked..self.edges.len());
        for &(long, short) in &self.edges[asked..] {
            for (_, &any) in at(short) {
                let others = at(long).map(|(_, &other)| (long, short, other, any));
                if !now {
                    self.later.extend(others.clone());
                }
                if !self.placeholders.is_empty() {
                    self.swaps.extend(others);
                }
            }
        }
    }

    /// Puts `other` in place of `short` in what `note_swaps` noted: the same bound asked
    /// elsewhere, as by the type of a call's result, stays.
    fn exchange(&mut self, new: &FxHashMap<(u32, u32), u32>) {
        for range in &self.noted {
            for edge in &mut self.edges[range.clone()] {
                if let Some(&other) = new.get(edge) {
                    edge.1 = other;
                }
            }
        }
    }

    /// `fn(&Row<'a>) -> &str` as a `fn(&Row<'b>) -> &str`, whose caller shows `'b: 'x` for the
    /// `'x` it picks: `'a: 'x` does not follow (`'b: 'a` does not give it), and is not left
    /// out, as the body of the first relies on it. Where `'x` gets out, `'a: 'b` is asked
    /// instead, which gives it. A `'b` of the body may be that, and one that the second `fn`
    /// type binds is, as `'a` is then the callee's choice.
    fn swap(&mut self) {
        let swaps = std::mem::take(&mut self.swaps);
        if swaps.is_empty() {
            return;
        }
        let edges: FxHashSet<(u32, u32)> = self.edges.iter().copied().collect();
        let mut graph = self.graph();
        let mut new: FxHashMap<(u32, u32), u32> = FxHashMap::default();
        let longs: FxHashSet<u32> = swaps.iter().map(|swap| swap.0).collect();
        // What a new edge relies on stays.
        let mut kept: FxHashSet<(u32, u32)> = FxHashSet::default();
        for (long, short, other, any) in swaps {
            let known = |long, short| long == short || self.known.contains(&(long, short));
            // Behind a `struct Sink<T>(fn(T))` it is `short: any`: `any` will do for `short`
            // when that is all it has to outlive.
            let free = |v: u32| v >= self.universals && !self.placeholders.contains(&v);
            let mut may_be = || {
                free(short)
                    && (graph.reach(short, &|_| false).iter())
                        .all(|&(to, _)| !longs.contains(&to) && (free(to) || known(any, to)))
            };
            let holds = (other == STATIC || known(other, any))
                && (known(any, short) || edges.contains(&(any, short)) || may_be());
            let (own, by) = ((long, short), (any, short));
            if !holds || new.contains_key(&own) || kept.contains(&own) || new.contains_key(&by) {
                continue;
            }
            let out = |&(to, _): &(u32, Span)| self.placeholders.contains(&to) && !known(long, to);
            if self.placeholders.contains(&other) || graph.reach(short, &|_| false).iter().any(out)
            {
                new.insert(own, other);
                kept.insert(by);
            }
        }
        self.exchange(&new);
    }

    /// `x: fn(&'a V<'b>)` used as itself relies on `'b: 'a`, which its caller shows, not the body
    /// it is in. Where that is missing, the lifetimes of the two types are asked to fit instead,
    /// as in `swap`; if that does not hold either, nothing changes.
    pub(super) fn leave_to_caller(&mut self, graph: Graph) -> Graph {
        let later = std::mem::take(&mut self.later);
        if later.is_empty() {
            return graph;
        }
        let mut graph = graph;
        let missing = |build: &Self, graph: &mut Graph| {
            let mut found: FxHashSet<(u32, u32)> = FxHashSet::default();
            for from in 1..build.universals {
                let reached = graph.reach(from, &|_| false).into_iter().map(|to| to.0);
                found.extend(reached.map(|to| (from, to)).filter(|&(from, to)| {
                    let asked = to < build.universals || build.placeholders.contains(&to);
                    asked && to != from && !build.known.contains(&(from, to))
                }));
            }
            found
        };
        let before = missing(self, &mut graph);
        if before.is_empty() {
            return graph;
        }
        let edges: FxHashSet<(u32, u32)> = self.edges.iter().copied().collect();
        let mut new: FxHashMap<(u32, u32), u32> = FxHashMap::default();
        // What a new edge relies on stays.
        let mut kept: FxHashSet<(u32, u32)> = FxHashSet::default();
        for (long, short, other, any) in later {
            let (own, by) = ((long, short), (any, short));
            if (any == short || any == STATIC || edges.contains(&by))
                && !kept.contains(&own)
                && !new.contains_key(&by)
                && !new.contains_key(&own)
            {
                new.insert(own, other);
                kept.insert(by);
            }
        }
        let old = self.edges.clone();
        self.exchange(&new);
        let mut changed = self.graph();
        let after = missing(self, &mut changed);
        if after.len() < before.len() && after.is_subset(&before) {
            return changed;
        }
        self.edges = old;
        graph
    }

    pub(super) fn solve(&mut self) -> Graph {
        self.swap();
        self.graph()
    }

    fn graph(&self) -> Graph {
        let mut graph = Graph {
            starts: vec![0; self.next as usize + 1],
            targets: vec![0; self.edges.len()],
            spans: vec![self.body.span; self.edges.len()],
            seen: vec![0; self.next as usize],
            epoch: 0,
        };
        for &(long, _) in &self.edges {
            graph.starts[long as usize + 1] += 1;
        }
        for index in 1..graph.starts.len() {
            graph.starts[index] += graph.starts[index - 1];
        }
        let mut at = graph.starts.clone();
        for (&(long, short), &span) in self.edges.iter().zip(&self.spans) {
            let slot = &mut at[long as usize];
            graph.targets[*slot] = short;
            graph.spans[*slot] = span;
            *slot += 1;
        }
        graph
    }

    /// Each lifetime that a closure's parameters bind and its body needs to outlive one from
    /// outside: a call picks it, so nothing says that it does. `output` is the result's.
    pub(super) fn escapes(&self, graph: &mut Graph, output: Vec<u32>) -> Vec<(u32, u32, Span)> {
        let mut out = Vec::new();
        for &from in &self.binds {
            let found = graph.reach(from, &|_| false).into_iter().find(|&(to, _)| {
                let outside = to < self.universals && !output.contains(&to);
                to != from
                    && !self.known.contains(&(from, to))
                    && (outside || self.placeholders.contains(&to))
            });
            out.extend(found.map(|(to, span)| (from, to, span)));
        }
        out
    }

    /// Which lifetimes that a `fn` type or a bound `F: Fn(&T) -> &U` binds `from` outlives: it
    /// has to outlive a `v` of the body, and who calls the `F` shows `v: any`. Not by way of
    /// another such one, as two that are equal would show each other.
    pub(super) fn shown(&self, graph: &mut Graph, from: u32) -> FxHashSet<u32> {
        if self.placeholders.is_empty() {
            return FxHashSet::default();
        }
        let own = |v: u32| self.placeholders.contains(&v);
        let reached = graph.reach(from, &own).into_iter().map(|to| to.0);
        let longs: FxHashSet<u32> = reached.filter(|&v| v != from && !own(v)).collect();
        (self.known.iter())
            .filter(|(long, any)| own(*any) && longs.contains(long))
            .map(|&(_, any)| any)
            .collect()
    }

    pub(super) fn close(&mut self) {
        loop {
            let pairs: Vec<(u32, u32)> = self.known.iter().copied().collect();
            let mut by: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
            for &(a, b) in &pairs {
                by.entry(a).or_default().push(b);
            }
            let mut grew = false;
            for &(a, b) in &pairs {
                for &c in by.get(&b).into_iter().flatten() {
                    // Nor do two of the body's lifetimes meet through one
                    // that a `fn` type binds.
                    let own = |v| self.placeholders.contains(&v);
                    if a != c && (!own(b) || own(a) || own(c)) {
                        grew |= self.known.insert((a, c));
                    }
                }
            }
            // `P: 'r` when every component of `P` outlives `'r`.
            for (pv, parts) in &self.proj_parts {
                let Some(parts) = parts else { continue };
                let mut parts = parts.iter().filter(|&&c| c != STATIC);
                let Some(&first) = parts.next() else {
                    grew |= self.known.insert((*pv, STATIC));
                    continue;
                };
                let mut common: Vec<u32> = by.get(&first).cloned().unwrap_or_default();
                common.push(first);
                for &c in parts {
                    common.retain(|&x| x == c || self.known.contains(&(c, x)));
                }
                for x in common {
                    if x != *pv {
                        grew |= self.known.insert((*pv, x));
                    }
                }
            }
            if !grew {
                return;
            }
        }
    }
}

pub(super) struct Graph {
    starts: Vec<usize>,
    targets: Vec<u32>,
    spans: Vec<Span>,
    seen: Vec<u32>,
    epoch: u32,
}

/// Where each local first gets its value as a whole, or is declared.
fn first_sets(body: &Body) -> Vec<Span> {
    let mut spans: Vec<Span> = body.locals.iter().map(|local| local.span).collect();
    let mut seen = vec![false; spans.len()];
    let mut set = |place: &Place, at: Location| {
        let index = place.local.0 as usize;
        if place.proj.is_empty() && !std::mem::replace(&mut seen[index], true) {
            spans[index] = at.span(body);
        }
    };
    for block in body.reverse_postorder() {
        let data = body.block(block);
        for (stmt, statement) in data.stmts.iter().enumerate() {
            if let Stmt::Assign(dest, _) = statement {
                set(dest, Location { block, stmt });
            }
        }
        if let Terminator::Call { dest, .. } = &data.term {
            set(dest, Location::terminator(body, block));
        }
    }
    spans
}

impl Graph {
    /// What `from` must outlive, with where; `block` is not passed.
    pub(super) fn reach(&mut self, from: u32, block: &dyn Fn(u32) -> bool) -> Vec<(u32, Span)> {
        self.epoch += 1;
        let mut out = vec![(from, Span::dummy())];
        self.seen[from as usize] = self.epoch;
        let mut at = 0;
        while at < out.len() {
            let (node, _) = out[at];
            at += 1;
            if at > 1 && block(node) {
                continue;
            }
            for index in self.starts[node as usize]..self.starts[node as usize + 1] {
                let next = self.targets[index];
                if self.seen[next as usize] != self.epoch {
                    self.seen[next as usize] = self.epoch;
                    out.push((next, self.spans[index]));
                }
            }
        }
        out
    }
}

pub(crate) fn opaque_regions(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<u32>) {
    any_part(tcx, ty, |part| {
        if let TyKind::Opaque(_, _, substs) = tcx.kind_ref(part) {
            out.extend(substs.region(0).map(var));
        }
        false
    });
}

/// Whether `test` holds for `ty` or a type in it. One that is there many times is asked once.
pub(crate) fn any_part(tcx: &TyCtxt<'_>, ty: Ty, mut test: impl FnMut(Ty) -> bool) -> bool {
    let mut seen = FxHashSet::default();
    let mut open = vec![ty];
    while let Some(ty) = open.pop() {
        if seen.insert(ty) {
            if test(ty) {
                return true;
            }
            open.extend(ty.walk(tcx));
        }
    }
    false
}

/// Whether `ty` has a `fn` type or a `dyn`, whose own regions `vars_of` leaves out.
pub(crate) fn hides_fn(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    tcx.flags(ty).intersects(TyFlags::FN_PTR | TyFlags::DYN)
}

/// Whether a value of `ty` may hold a borrow. Each kind is listed, as one that is missed
/// here is not checked.
pub(crate) fn hides_any(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    any_part(tcx, ty, |part| match tcx.kind_ref(part) {
        TyKind::Adt(_, substs) => (substs.0.iter()).any(|arg| matches!(arg, GenericArg::Region(_))),
        TyKind::Ref(..)
        | TyKind::Dyn(..)
        | TyKind::FnPtr(..)
        | TyKind::FnDef(..)
        | TyKind::Closure(..)
        | TyKind::Opaque(..)
        | TyKind::Projection { .. }
        | TyKind::Param(..) => true,
        // Their parts are looked at too.
        TyKind::Tuple(_) | TyKind::Array(..) | TyKind::Slice(_) | TyKind::Ptr(..) => false,
        TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Bool
        | TyKind::Char
        | TyKind::Str
        | TyKind::Unit
        | TyKind::Never
        | TyKind::Const(_)
        | TyKind::Infer(_)
        | TyKind::Error => false,
    })
}

pub(crate) fn unsizes(tcx: &TyCtxt<'_>, p: Ty, q: Ty) -> bool {
    match (tcx.kind_ref(p), tcx.kind_ref(q)) {
        (_, TyKind::Dyn(..)) => true,
        (TyKind::Adt(x, _), TyKind::Adt(y, _)) => x != y,
        _ => false,
    }
}

pub(crate) fn same_head(tcx: &TyCtxt<'_>, p: Ty, q: Ty) -> bool {
    match (tcx.kind_ref(p), tcx.kind_ref(q)) {
        (TyKind::Adt(x, _), TyKind::Adt(y, _)) => x == y,
        (x, y) => std::mem::discriminant(x) == std::mem::discriminant(y),
    }
}

pub(crate) fn split(tcx: &TyCtxt<'_>, bound: &TraitRef) -> Option<(Vec<Ty>, Ty)> {
    let mut tys = bound.substs.tys();
    let (args, output) = (tys.next()?, tys.next()?);
    let inputs = match tcx.kind(args) {
        TyKind::Tuple(items) => items,
        TyKind::Unit => Vec::new(),
        _ => vec![args],
    };
    Some((inputs, output))
}

/// The function or constant a closure is in.
pub(crate) fn function_of(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<DefId> {
    std::iter::successors(ctxt.pkg().def(def).parent, |&id| ctxt.pkg().def(id).parent).find(|&id| {
        matches!(
            ctxt.pkg().def(id).kind,
            DefKind::Fn | DefKind::AssocFn | DefKind::Const | DefKind::AssocConst | DefKind::Static
        )
    })
}
