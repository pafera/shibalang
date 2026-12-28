//! Loans: every borrow creates one, and checking asks which are live where.

mod checker;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Mutability;
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{DefId, DefKind};
use shiba_sir::{
    AggKind, BlockId, Body, ConstKind, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator,
};
use shiba_typeck::GlobalCtxt;
use shiba_types::{
    erase_regions, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind, UintTy,
};

use crate::bitset::BitSet;
use crate::dataflow::Location;
use crate::liveness::{Liveness, Unwinding};
use crate::places::{MovePathIndex, MovePaths};

/// The loans held by each move path at one point of the body.
type State = FxHashMap<MovePathIndex, BitSet>;

/// One borrow of one place.
#[derive(Debug, Clone)]
pub struct Loan {
    /// The place that was borrowed.
    pub place: Place,
    /// Where the borrow was created.
    pub origin: Location,
    /// Whether the borrow is mutable.
    pub mutable: bool,
    /// Where an autoref receiver's reservation becomes a real borrow.
    pub activation: Option<Location>,
    /// A guard's fake borrow, which only a write to, move out of or
    /// `&mut` of the place or a prefix of it conflicts with.
    pub shallow: bool,
    /// The place is itself a `&T`, so a closure returning it returns
    /// what it points to, not the capture.
    pub of_shared_ref: bool,
    /// The blocks the activation reaches before the borrow is made again,
    /// computed when first asked.
    pub active_in: std::cell::OnceCell<Vec<bool>>,
}

/// How loans flow through one call (SPEC §4.2).
#[derive(Debug, Default, Clone)]
struct CallFlow {
    /// Arguments whose loans the result holds.
    whole: Vec<usize>,
    /// Arguments whose referents' loans the result holds.
    inner: Vec<usize>,
    /// Whether the result holds the callee's loans: a closure's captures.
    callee: bool,
    /// Closure arguments whose captures the result may return.
    closures: Vec<usize>,
    /// Those of `closures` that return only what the variables they capture
    /// hold, never a borrow of one.
    copies: Vec<usize>,
    /// The callee is such a closure.
    copies_callee: bool,
    /// `(sink, source, whole)`: what `sink` points to takes the loans of
    /// `source` (or of its referent when `whole` is false).
    sinks: Vec<(usize, usize, bool)>,
    /// `#[stores_args]`: the loans of every argument after the receiver live
    /// in `*self` once the call returns.
    stores: bool,
    /// Closure arguments that may store their own arguments in what
    /// they capture (`fn(x) { out.push(x) }`): their captures take the
    /// loans of the call's other arguments.
    absorbs: Vec<usize>,
    /// The callee is such a closure, called directly.
    absorbs_callee: bool,
    /// The callee's signature is unknown, so `sinks` pairs every argument:
    /// param loans do not cross them.
    guessed: bool,
    /// Arguments in `whole`/`inner` whose lending loans (a drain's
    /// borrow of its container) the result does not hold.
    unlend: Vec<usize>,
    /// The result holds no `&mut` of an iterator that the first argument
    /// does (`it.by_ref().take(2).collect()`), unless the region check says so.
    items_only: bool,
}

/// The loans of one body, in creation order.
#[derive(Debug)]
pub struct Loans {
    loans: Vec<Loan>,
    origins: FxHashMap<Location, u32>,
    calls: FxHashMap<Location, CallFlow>,
    /// Places read or written whose type cannot hold a borrow, so they carry
    /// no loans.
    plain: FxHashSet<Place>,
    /// Places read through a reference: they carry what its referent holds,
    /// not the borrow itself.
    through_ref: FxHashSet<Place>,
    /// Loans an assignment ends by repointing a reference they reach through.
    kills: FxHashMap<Location, Vec<u32>>,
    /// `(sink, source, loan)`: argument `sink` is a `&mut` whose signature
    /// does not let it hold what argument `source` borrows; `loan` stands for
    /// that borrow, seeded into `source` at entry, and never conflicts.
    unrelated: Vec<(Local, Local, u32)>,
    /// Borrowed places whose last dereference is of a `&T`: the
    /// reborrow holds what that reference does, not what it was read through.
    shared_last: FxHashSet<Place>,
    /// How many references and raw pointers a place that goes through a `Box`
    /// reads through: a box's own `*` is not one.
    boxed: FxHashMap<Place, usize>,
    /// Locals holding a static's address.
    statics: Vec<Local>,
    /// Per call, the seeds its result cannot hold by its type.
    unheld_seeds: FxHashMap<Location, Vec<u32>>,
    /// Per call, the loans of the slice its result's items came from.
    copied: FxHashMap<Location, Vec<u32>>,
    /// Per call whose result holds one argument's borrow only by a
    /// lifetime its owned items do not carry (`v.drain(..)`), that argument,
    /// read off the callee's signature.
    lend_args: FxHashMap<Location, usize>,
    /// `&mut` borrows of a value that is itself an `Iterator`.
    iterators: FxHashSet<u32>,
    /// Per such call, the locals its argument's borrow is made into.
    lend_chain: FxHashMap<Location, FxHashSet<Local>>,
    /// Per such call, the loans that argument carries there; set once,
    /// from a first pass that removes nothing.
    lent: std::cell::OnceCell<FxHashMap<Location, BitSet>>,
    /// Per local, the loans the region check lets it hold (`Solved::holds`).
    holds: std::cell::OnceCell<Vec<Option<BitSet>>>,
    /// The arguments through which the body reaches a value whose
    /// `#[stores_args]` methods keep borrows (a `Scope`).
    keepers: Vec<Local>,
    /// Per `(call, argument)` of `CallFlow::unlend`, the lending calls
    /// its value is derived from.
    unlenders: FxHashMap<(Location, usize), Vec<Location>>,
    /// Places read whose type is a `&'static` reference. Such a value
    /// borrows nothing shorter, so reading one carries no loan: `Err(e) => e`
    /// out of `Result<&'a u8, &'static str>` ends the loan. Only reads count;
    /// a destination still enforces its type.
    static_reads: FxHashSet<Place>,
    /// Calls whose result is a `&'static` borrow: they lend nothing.
    static_results: FxHashSet<Location>,
    /// Calls whose result cannot point to a reference.
    ref_free_results: FxHashSet<Location>,
    /// Borrows of a field that holds no borrow, which carry only
    /// their own loan.
    plain_field_refs: FxHashSet<Location>,
    /// Locals a borrowing closure's result may reach, or whose
    /// `'static` inference chose over a shorter borrow.
    closure_results: FxHashSet<Local>,
    /// Closures over such a local.
    closures_over: FxHashSet<Local>,
    /// The signature's regions, seeded as loans after the others.
    pub(crate) universal: Option<crate::universal::Universal>,
    /// Per closure built, its captures that may store a borrow (a
    /// `&mut` to a type that may hold one): what the others borrow may be
    /// stored there by a call.
    self_stores: FxHashMap<Location, Vec<(usize, Vec<usize>)>>,
    /// Shared loans of a place with interior mutability that may hold
    /// a borrow: a store through them reaches that place.
    interior: FxHashSet<u32>,
    /// Locals whose types share their regions: values of a type with
    /// interior mutability made from one another (`channel()`'s halves, a
    /// `clone`). A borrow stored in one is stored in all.
    links: FxHashMap<Local, std::rc::Rc<Vec<Local>>>,
    /// The calls that activate a two-phase borrow.
    activations: FxHashSet<Location>,
    /// Per call, the arguments its result holds by a type parameter
    /// they share (`vec1<T>(x: T) -> Vec<T>`), through a closure that
    /// returns its parameter (`closure_flow`), or as a closure's captures;
    /// `false` when it holds only what the argument's referent does.
    direct: FxHashMap<Location, Vec<(usize, bool)>>,
}

impl Loans {
    /// Every `Ref` rvalue of `body` creates one loan.
    /// `hr`: a closure's parameter types as a higher-ranked bound
    /// declares them.
    pub fn build(
        body: &Body,
        ctxt: &GlobalCtxt<'_>,
        (owner, closure): (Option<DefId>, Option<DefId>),
        hr: Option<&[Vec<Ty>]>,
        facts: &Closures,
    ) -> Loans {
        let mut loans = Vec::new();
        let mut origins = FxHashMap::default();
        let receivers = receivers(body);
        let mut plain = FxHashSet::default();
        let mut through_ref = FxHashSet::default();
        let mut shared_last = FxHashSet::default();
        let mut boxed = FxHashMap::default();
        let (calls, direct) = flows(body, ctxt, facts);
        let links = links(body, ctxt);
        let Inferred {
            tainted: closure_results,
            over: closures_over,
            ..
        } = inferred_static(body, ctxt, facts, closure, &calls, &links);
        let mut note = |place: &Place| {
            let ty = place.ty(body, ctxt);
            if !may_borrow(ctxt.tcx(), ty) {
                plain.insert(place.clone());
                return;
            }
            if reads_through_ref(body, ctxt, place) {
                // A `&'static` read out of a borrowed place holds
                // nothing of what it was read through.
                if static_only(ctxt.tcx(), ty) && !closure_results.contains(&place.local) {
                    plain.insert(place.clone());
                    return;
                }
                through_ref.insert(place.clone());
            }
        };
        for block in body.reverse_postorder() {
            let term = &body.block(block).term;
            if let Terminator::Call {
                func, args, dest, ..
            } = term
            {
                note(dest);
                std::iter::once(func)
                    .chain(args)
                    .filter_map(operand_place)
                    .for_each(&mut note);
            }
            for statement in &body.block(block).stmts {
                let Stmt::Assign(dest, rvalue) = statement else {
                    continue;
                };
                note(dest);
                match rvalue {
                    Rvalue::Use(operand)
                    | Rvalue::Repeat(operand, _)
                    | Rvalue::Cast(_, operand, _)
                    | Rvalue::UnOp(_, operand) => {
                        operand_place(operand).into_iter().for_each(&mut note);
                    }
                    Rvalue::Aggregate(_, operands) => {
                        operands
                            .iter()
                            .filter_map(operand_place)
                            .for_each(&mut note);
                    }
                    _ => {}
                }
            }
            for (stmt, statement) in body.block(block).stmts.iter().enumerate() {
                let loc = Location { block, stmt };
                let Stmt::Assign(dest, Rvalue::Ref(mutability, place)) = statement else {
                    continue;
                };
                let mutable = *mutability == Mutability::Mut;
                if let Some(pointer) = pointers(body, ctxt, place).next() {
                    if matches!(
                        ctxt.tcx().kind_ref(pointer.ty(body, ctxt)),
                        TyKind::Ref(_, Mutability::Not, _)
                    ) {
                        shared_last.insert(place.clone());
                    }
                }
                let activation = if mutable {
                    receivers.get(&dest.local).copied()
                } else {
                    None
                };
                origins.insert(loc, loans.len() as u32);
                loans.push(Loan {
                    place: place.clone(),
                    origin: loc,
                    mutable,
                    activation,
                    shallow: body.fake_borrows.contains(&dest.local),
                    of_shared_ref: matches!(
                        ctxt.tcx().kind_ref(place.ty(body, ctxt)),
                        TyKind::Ref(_, Mutability::Not, _)
                    ),
                    active_in: std::cell::OnceCell::new(),
                });
            }
        }
        for place in through_ref
            .iter()
            .chain(loans.iter().map(|loan| &loan.place))
        {
            let steps = pointers(body, ctxt, place).count();
            if steps != derefs(place) {
                boxed.insert(place.clone(), steps);
            }
        }
        let activations = loans.iter().filter_map(|loan| loan.activation).collect();
        let unrelated = unrelated(body, ctxt, owner, &mut loans);
        let kills = kills(body, ctxt, &loans);
        let mut statics = Vec::new();
        for block in &body.blocks {
            for statement in &block.stmts {
                if let Stmt::Assign(dest, Rvalue::Use(Operand::Const(constant))) = statement {
                    if matches!(constant.kind, ConstKind::Static(_)) && dest.proj.is_empty() {
                        statics.push(dest.local);
                    }
                }
            }
        }
        let self_stores = self_stores(body, ctxt);
        let interior = (0..loans.len() as u32)
            .filter(|&index| {
                let loan: &Loan = &loans[index as usize];
                let ty = loan.place.ty(body, ctxt);
                !loan.mutable && may_borrow(ctxt.tcx(), ty) && interior(ctxt, ty)
            })
            .collect();
        let first = loans.len() as u32;
        let universal = match hr {
            Some(hr) => crate::universal::Universal::build_closure(body, ctxt, hr, first),
            None => crate::universal::Universal::build(body, ctxt, owner, first),
        };
        let short = closure.and_then(|def| facts.short(def));
        // The function a closure is in.
        let parent = closure.and_then(|def| {
            std::iter::successors(ctxt.pkg().def(def).parent, |&id| ctxt.pkg().def(id).parent)
                .find(|&id| matches!(ctxt.pkg().def(id).kind, DefKind::Fn | DefKind::AssocFn))
        });
        let universal = crate::universal::Universal::with_env(
            universal,
            body,
            ctxt,
            (closure, parent),
            first,
            short,
        );
        let unheld_seeds = universal
            .as_ref()
            .map(|universal| unheld_seeds(body, ctxt, universal, &closure_results))
            .unwrap_or_default();
        let seeds = universal.as_ref().filter(|_| closure.is_none());
        let copied = crate::copied::unheld(body, ctxt, &loans, (seeds, first as usize));
        let static_results = static_results(body, ctxt);
        let ref_free_results = ref_free_results(body, ctxt);
        let plain_field_refs = plain_field_refs(body, ctxt);
        let static_reads = static_reads(body, ctxt, &closure_results);
        if let Some(universal) = &universal {
            for seed in &universal.seeds {
                loans.push(Loan {
                    place: Place {
                        local: Local(seed.input as u32 + 1),
                        proj: vec![Proj::Deref],
                    },
                    origin: Location {
                        block: BlockId::START,
                        stmt: 0,
                    },
                    mutable: false,
                    activation: None,
                    shallow: false,
                    of_shared_ref: false,
                    active_in: std::cell::OnceCell::new(),
                });
            }
        }
        let lend_args = lend_args(body, ctxt);
        let lend_chain = lend_chain(body, ctxt, &lend_args);
        let iterators = (0..loans.len() as u32)
            .filter(|&index| {
                let loan: &Loan = &loans[index as usize];
                loan.mutable && is_iterator(ctxt, loan.place.ty(body, ctxt))
            })
            .collect();
        let unlenders = unlenders(body, &calls, &lend_args);
        Loans {
            loans,
            lend_args,
            iterators,
            lend_chain,
            lent: std::cell::OnceCell::new(),
            holds: std::cell::OnceCell::new(),
            keepers: (1..=body.arg_count)
                .map(|index| Local(index as u32))
                .filter(|&local| reaches_keeper(ctxt, body.local(local).ty))
                .collect(),
            unlenders,
            origins,
            calls,
            plain,
            through_ref,
            kills,
            unrelated,
            shared_last,
            boxed,
            statics,
            unheld_seeds,
            copied,
            static_reads,
            static_results,
            ref_free_results,
            plain_field_refs,
            closure_results,
            closures_over,
            universal,
            self_stores,
            interior,
            links,
            activations,
            direct,
        }
    }

    /// What a reference whose loan is the seed `index` points to holds.
    fn seed_inner(&self, index: u32) -> Option<&[u32]> {
        self.universal
            .as_ref()?
            .seed_of(index)
            .map(|seed| seed.inner.as_slice())
    }

    /// How many references and raw pointers `place` reads through.
    fn steps(&self, place: &Place) -> usize {
        let boxed = self.boxed.get(place).copied();
        boxed.unwrap_or_else(|| derefs(place))
    }

    /// `held` with each seed replaced by what it points to, `depth`
    /// times; other loans stay.
    fn deref_seeds(&self, held: &BitSet, depth: usize) -> BitSet {
        let mut out = held.clone();
        if self.universal.is_none() {
            return out;
        }
        for _ in 0..depth {
            let mut next = BitSet::new(self.len());
            for index in out.iter() {
                match self.seed_inner(index) {
                    Some(inner) => inner.iter().for_each(|&loan| {
                        next.insert(loan);
                    }),
                    None => {
                        next.insert(index);
                    }
                }
            }
            out = next;
        }
        out
    }

    /// Whether inference may have chosen a `'static` of `operand`, or
    /// of what a closure in it captures.
    fn inferred(&self, operand: &Operand) -> bool {
        operand_place(operand).is_some_and(|place| {
            self.closure_results.contains(&place.local) || self.closures_over.contains(&place.local)
        })
    }

    /// How many loans the body has.
    pub fn len(&self) -> usize {
        self.loans.len()
    }

    /// The loan created at `loc`, if one is.
    /// Whether the point `loc` ends loan `index`.
    pub(crate) fn killed(&self, loc: Location, index: u32) -> bool {
        self.kills.get(&loc).is_some_and(|all| all.contains(&index))
    }

    pub fn at(&self, loc: Location) -> Option<u32> {
        self.origins.get(&loc).copied()
    }

    /// The loans that stand for what an argument borrows at entry, each with
    /// that argument, and if it stands for a reference's region, that region
    /// and what the reference points to.
    pub(crate) fn of_arguments(&self) -> Vec<(u32, Local, Option<Lent>)> {
        let seeds = self.universal.iter().flat_map(|universal| {
            (universal.first..)
                .zip(&universal.seeds)
                .map(|(index, seed)| {
                    let to = seed.pointee.map(|to| (seed.region, to));
                    (index, Local(seed.input as u32 + 1), to)
                })
        });
        let markers = self
            .unrelated
            .iter()
            .map(|&(_, source, loan)| (loan, source, None));
        seeds.chain(markers).collect()
    }

    /// The loan with index `index`.
    pub fn get(&self, index: u32) -> &Loan {
        &self.loans[index as usize]
    }
}

/// The argument pairs whose signature does not let the `&mut` one hold what
/// the other borrows (SPEC §4.2: elided lifetimes are distinct), each source
/// given a param loan. A closure is skipped: its calls pair every argument.
fn unrelated(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    owner: Option<DefId>,
    loans: &mut Vec<Loan>,
) -> Vec<(Local, Local, u32)> {
    let tcx = ctxt.tcx();
    if body.arg_count < 2 || crate::places::is_env(body, Local(1)) {
        return Vec::new();
    }
    let args: Vec<Local> = (1..=body.arg_count)
        .map(|index| Local(index as u32))
        .collect();
    let tys: Vec<Ty> = args.iter().map(|&local| body.local(local).ty).collect();
    let declared = owner
        .map(|def| ctxt.declared_outlives(def))
        .unwrap_or_default();
    let mut flow = sig_flow(tcx, &tys, body.local(Local::RETURN).ty, false, &declared);
    if let Some(def) = owner {
        bound_sinks(ctxt, def, &tys, &mut flow);
    }
    let mut out = Vec::new();
    let mut given: FxHashMap<usize, u32> = FxHashMap::default();
    for (sink, &ty) in tys.iter().enumerate() {
        let TyKind::Ref(_, Mutability::Mut, inner) = tcx.kind(ty) else {
            continue;
        };
        let target = Mentions::of(tcx, inner);
        if !target.elided && !target.names_any() {
            continue;
        }
        for source in 0..tys.len() {
            if source == sink
                || !may_borrow(tcx, tys[source])
                || flow.sinks.iter().any(|&(s, f, _)| s == sink && f == source)
            {
                continue;
            }
            let loan = *given.entry(source).or_insert_with(|| {
                let local = args[source];
                let proj = match tcx.kind(tys[source]) {
                    TyKind::Ref(..) => vec![Proj::Deref],
                    _ => Vec::new(),
                };
                loans.push(Loan {
                    place: Place { local, proj },
                    origin: Location {
                        block: BlockId::START,
                        stmt: 0,
                    },
                    mutable: false,
                    activation: None,
                    shallow: false,
                    of_shared_ref: false,
                    active_in: std::cell::OnceCell::new(),
                });
                loans.len() as u32 - 1
            });
            out.push((args[sink], args[source], loan));
        }
    }
    out
}

/// Whether `place` is read through a reference: its first dereference is of
/// a `&`/`&mut`, not a `Box` or a raw pointer.
fn reads_through_ref(body: &Body, ctxt: &GlobalCtxt<'_>, place: &Place) -> bool {
    let Some(first) = place
        .proj
        .iter()
        .position(|proj| matches!(proj, Proj::Deref))
    else {
        return false;
    };
    let pointer = Place {
        local: place.local,
        proj: place.proj[..first].to_vec(),
    };
    matches!(ctxt.tcx().kind_ref(pointer.ty(body, ctxt)), TyKind::Ref(..))
}

fn operand_place(operand: &Operand) -> Option<&Place> {
    match operand {
        Operand::Copy(place) | Operand::Move(place) => Some(place),
        Operand::Const(_) => None,
    }
}

/// Where a mutable borrow of each local is activated, if it is an autoref
/// receiver: the first call, in reverse postorder, taking the local whole as
/// its first argument. A reservation may read the place until the call.
fn receivers(body: &Body) -> FxHashMap<Local, Location> {
    let mut out = FxHashMap::default();
    for block in body.reverse_postorder() {
        let Terminator::Call { args, .. } = &body.block(block).term else {
            continue;
        };
        // The index operator's `&mut` is not a two-phase borrow, as
        // Rust's `AllowTwoPhase::No` for `Index`/`IndexMut`. `v[v.len() - 1] =
        // 9` therefore takes `&mut v` before evaluating the index, which is
        // E0502 — by plain assignment and by destructuring assignment alike.
        // Only the `[]` operator, recorded by lowering; a `index` or
        // `index_mut` call the user wrote is two-phase, as in Rust.
        if body.block(block).index_call {
            continue;
        }
        let Some(Operand::Copy(place) | Operand::Move(place)) = args.first() else {
            continue;
        };
        if place.proj.is_empty() {
            out.entry(place.local)
                .or_insert_with(|| Location::terminator(body, block));
        }
    }
    out
}

/// The blocks reached from the activation `at` without passing `origin`, where
/// the next iteration of a loop reserves the borrow afresh.
fn active_blocks(body: &Body, at: Location, origin: Location) -> Vec<bool> {
    let mut seen = vec![false; body.blocks.len()];
    let mut stack = vec![at.block];
    while let Some(block) = stack.pop() {
        crate::tally(1);
        for next in body.successors(block) {
            if !seen[next.index()] {
                seen[next.index()] = true;
                if next != origin.block {
                    stack.push(next);
                }
            }
        }
    }
    seen
}

/// The loans each assignment kills: overwriting a reference ends the loans
/// taken through it, as NLL does (`cur = &mut node.next`).
fn kills(body: &Body, ctxt: &GlobalCtxt<'_>, loans: &[Loan]) -> FxHashMap<Location, Vec<u32>> {
    let mut by_local: FxHashMap<Local, Vec<u32>> = FxHashMap::default();
    for (index, loan) in loans.iter().enumerate() {
        if loan.place.proj.contains(&Proj::Deref) {
            by_local
                .entry(loan.place.local)
                .or_default()
                .push(index as u32);
        }
    }
    let mut out = FxHashMap::default();
    if by_local.is_empty() {
        return out;
    }
    for block in body.reverse_postorder() {
        let data = body.block(block);
        let dests = data
            .stmts
            .iter()
            .enumerate()
            .filter_map(|(stmt, statement)| match statement {
                Stmt::Assign(dest, _) => Some((Location { block, stmt }, dest)),
                _ => None,
            })
            .chain(match &data.term {
                Terminator::Call { dest, .. } => Some((Location::terminator(body, block), dest)),
                _ => None,
            });
        for (loc, dest) in dests {
            let Some(candidates) = by_local.get(&dest.local) else {
                continue;
            };
            let killed: Vec<u32> = candidates
                .iter()
                .copied()
                .filter(|&index| {
                    let place = &loans[index as usize].place;
                    place.proj.starts_with(&dest.proj) && repoints(body, ctxt, dest, place)
                })
                .collect();
            if !killed.is_empty() {
                out.insert(loc, killed);
            }
        }
    }
    out
}

/// The region of a reference in an argument's type, and what it points to.
pub(crate) type Lent = (crate::universal::Key, Ty);

/// How many `*`s `place` has.
fn derefs(place: &Place) -> usize {
    let derefs = place.proj.iter().filter(|&proj| *proj == Proj::Deref);
    derefs.count()
}

/// The references and raw pointers `place` reads through, the last first. A
/// `Box` is not one: it is part of the place that holds it.
pub(crate) fn pointers<'p>(
    body: &'p Body,
    ctxt: &'p GlobalCtxt<'_>,
    place: &'p Place,
) -> impl Iterator<Item = Place> + 'p {
    (0..place.proj.len())
        .rev()
        .filter(|&at| place.proj[at] == Proj::Deref)
        .map(|at| Place {
            local: place.local,
            proj: place.proj[..at].to_vec(),
        })
        .filter(|pointer| !crate::places::box_deref(ctxt, body, pointer))
}

/// Whether writing `place` only repoints a reference that `borrowed`
/// reaches through, which leaves the old referent borrowed but intact.
fn repoints(body: &Body, ctxt: &GlobalCtxt<'_>, place: &Place, borrowed: &Place) -> bool {
    let start = place.proj.len();
    let Some(at) = borrowed.proj[start.min(borrowed.proj.len())..]
        .iter()
        .position(|proj| matches!(proj, Proj::Deref))
    else {
        return false;
    };
    let pointer = Place {
        local: borrowed.local,
        proj: borrowed.proj[..start + at].to_vec(),
    };
    let tcx = ctxt.tcx();
    match tcx.kind(pointer.ty(body, ctxt)) {
        TyKind::Ref(..) => true,
        // A `Box`'s pointer owns its target: overwriting the box frees it.
        TyKind::Ptr(..) => !crate::places::box_deref(ctxt, body, &pointer),
        _ => false,
    }
}

/// The function item each local is assigned, so a call through a local still
/// names its callee.
fn callees(body: &Body) -> FxHashMap<Local, DefId> {
    let mut out = FxHashMap::default();
    for block in body.reverse_postorder() {
        for statement in &body.block(block).stmts {
            let Stmt::Assign(dest, rvalue) = statement else {
                continue;
            };
            // `let p: fn(..) = f` is a cast, not a plain use, and a call
            // through `p` must still read `f`'s signature: guessing lends
            // every argument's loans to the result.
            let constant = match rvalue {
                Rvalue::Use(Operand::Const(constant))
                | Rvalue::Cast(_, Operand::Const(constant), _) => constant,
                _ => continue,
            };
            if let ConstKind::FnItem(def, _) = &constant.kind {
                out.insert(dest.local, *def);
            }
        }
    }
    out
}

/// Whether a value of `ty` may hold a borrow: a reference, a type with a
/// lifetime argument, a type parameter, an associated type, an opaque type, a closure or a
/// trait object.
pub(crate) fn may_borrow(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            // A `RefCell` guard borrows its cell.
            TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut") => {
                return true;
            }
            TyKind::Ref(..)
            | TyKind::Param(..)
            | TyKind::Projection { .. }
            | TyKind::Opaque(..)
            | TyKind::Dyn(..) => {
                return true;
            }
            TyKind::Adt(_, substs) | TyKind::Closure(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(_))) =>
            {
                return true;
            }
            TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether every borrow `ty` can hold is `'static`: its references are
/// `&'static`, and it names no type parameter, `dyn`, closure or opaque type.
fn static_only(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    static_or_params(tcx, ty, false)
}

/// As `static_only`, but a type parameter is allowed too: it cannot
/// name a region of the body, so a value of `ty` holds no local's loan.
fn holds_no_local(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    static_or_params(tcx, ty, true)
}

fn static_or_params(tcx: &TyCtxt<'_>, ty: Ty, params: bool) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(Region::Static, _, _) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            TyKind::Param(..) if params => continue,
            TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut") => {
                return false;
            }
            TyKind::Adt(_, substs)
                if substs.0.iter().any(
                    |arg| matches!(arg, GenericArg::Region(region) if *region != Region::Static),
                ) =>
            {
                return false;
            }
            TyKind::Ref(..)
            | TyKind::Param(..)
            | TyKind::Opaque(..)
            | TyKind::Dyn(..)
            | TyKind::Closure(..)
            | TyKind::Projection { .. }
            | TyKind::Infer(_) => return false,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// Whether the callee `def` may keep the closure it takes as input
/// `index` somewhere the call's result or another argument reaches: its type
/// parameter is named by another input or by the output, or a `T: 'a` bound
/// lets it live in a value of a named lifetime (`mk<'a, G: Fn() + 'a>(g: G) ->
/// Box<dyn Fn() + 'a>` stores `g` without naming `G` in its output). A closure
/// whose own result is a `'static` dyn lends its captures only to such a callee.
fn may_keep(ctxt: &GlobalCtxt<'_>, def: Option<DefId>, index: usize) -> bool {
    let tcx = ctxt.tcx();
    let Some(def) = def else {
        return true;
    };
    let Some(sig) = ctxt.fn_sig(def) else {
        return true;
    };
    let Some(&param) = sig.inputs.get(index) else {
        return true;
    };
    if !matches!(tcx.kind_ref(param), TyKind::Param(..)) {
        return true;
    }
    let names = |ty: Ty| {
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            if ty == param {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    };
    names(sig.output)
        || sig
            .inputs
            .iter()
            .enumerate()
            .any(|(at, &ty)| at != index && names(ty))
        || std::iter::successors(Some(def), |&id| ctxt.pkg().scope_parent(id)).any(|id| {
            ctxt.generics_of(id)
                .type_outlives
                .iter()
                .any(|(_, lifetime)| lifetime.is_some())
        })
}

/// The function an operand names.
fn fn_item(func: &Operand) -> Option<DefId> {
    match func {
        Operand::Const(constant) => match &constant.kind {
            ConstKind::FnItem(def, _) => Some(*def),
            _ => None,
        },
        Operand::Copy(_) | Operand::Move(_) => None,
    }
}

/// Whether the callee `def` can do no more with the closure it takes as
/// input `index` than call or drop it: it may not keep it, and the only
/// bounds that name its type are the `Fn` traits and markers. Through any
/// other trait (`F: IntoHook<'a>`) it could be stored.
fn only_calls_input(ctxt: &GlobalCtxt<'_>, def: Option<DefId>, index: usize) -> bool {
    if may_keep(ctxt, def, index) {
        return false;
    }
    let tcx = ctxt.tcx();
    let Some((def, param)) = def.and_then(|def| Some((def, *ctxt.fn_sig(def)?.inputs.get(index)?)))
    else {
        return false;
    };
    std::iter::successors(Some(def), |&id| ctxt.pkg().scope_parent(id)).all(|id| {
        ctxt.predicates_of(id).iter().all(|bound| {
            let mut stack: Vec<Ty> = vec![bound.self_ty];
            stack.extend(bound.substs.0.iter().filter_map(|arg| match arg {
                GenericArg::Ty(ty) => Some(*ty),
                GenericArg::Region(_) => None,
            }));
            let mut names = false;
            while let Some(ty) = stack.pop() {
                names |= ty == param;
                stack.extend(ty.walk(tcx));
            }
            !names
                || bound.self_ty == param
                    && matches!(
                        ctxt.lang_name(bound.trait_),
                        Some("Fn" | "FnMut" | "FnOnce" | "Send" | "Sync" | "Sized")
                    )
        })
    })
}

/// Whether `ty` names a `dyn` bound by `'static` and no other borrow:
/// no reference but `&'static`, lifetime argument, type parameter, closure,
/// opaque type or `dyn` with another region.
fn static_dyn_only(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    let mut seen = false;
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            // The trait's own arguments and bindings, not its `Self`.
            TyKind::Dyn(refs, bindings, Region::Static) => {
                seen = true;
                let parts = (refs.iter().flat_map(|r| r.substs.tys()))
                    .chain(bindings.iter().map(|&(_, ty)| ty));
                if elided_is_higher(tcx, &refs) {
                    // Those that name no other lifetime hold nothing.
                    stack.extend(parts.filter(|&ty| {
                        let part = Mentions::within(tcx, ty, true);
                        part.elided || !part.only_static
                    }));
                } else {
                    stack.extend(parts);
                }
                continue;
            }
            TyKind::Ref(Region::Static, _, _) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut") => {
                return false;
            }
            TyKind::Adt(_, substs)
                if substs.0.iter().any(
                    |arg| matches!(arg, GenericArg::Region(region) if *region != Region::Static),
                ) =>
            {
                return false;
            }
            TyKind::Ref(..)
            | TyKind::Param(..)
            | TyKind::Opaque(..)
            | TyKind::Dyn(..)
            | TyKind::Closure(..)
            | TyKind::Projection { .. }
            | TyKind::Infer(_) => return false,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    seen
}

/// Whether every borrow a value of `ty` holds must be `'static`: a
/// `&'static` (its referent outlives it), or a type holding only `'static`
/// borrows.
fn needs_static(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    matches!(tcx.kind_ref(ty), TyKind::Ref(Region::Static, _, _))
        || (static_only(tcx, ty) && may_borrow(tcx, ty))
}

/// The lifetimes of the signature that `ty` names (`&'a str`,
/// `Vec<&'a T>`, `Wrap<'a>`); `None` when it names none, or for an elided
/// outer `&` (see `behind_elided`). Other parts (elided, `dyn`, closures)
/// do not exempt the rest.
fn outlived(tcx: &TyCtxt<'_>, ty: Ty) -> Option<Vec<crate::universal::Key>> {
    use crate::universal::Key;
    if behind_elided(tcx, ty).0 > 0 {
        return None;
    }
    let mut keys = Vec::new();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(Region::Param(index), _, _) => keys.push(Key::Named(index)),
            TyKind::Adt(_, substs) | TyKind::Closure(_, substs) | TyKind::Opaque(_, _, substs) => {
                for arg in &substs.0 {
                    if let GenericArg::Region(Region::Param(index)) = arg {
                        keys.push(Key::Named(*index));
                    }
                }
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    keys.sort_by_key(|key| match key {
        Key::Named(index) => *index,
        _ => u32::MAX,
    });
    keys.dedup();
    (!keys.is_empty()).then_some(keys)
}

/// How many elided `&` wrap `ty`, and what they point to.
fn behind_elided(tcx: &TyCtxt<'_>, mut ty: Ty) -> (usize, Ty) {
    let mut count = 0;
    while let TyKind::Ref(Region::Erased | Region::Infer(_), _, inner) = tcx.kind(ty) {
        ty = inner;
        count += 1;
    }
    (count, ty)
}

/// The calls whose result is a `&'static` borrow. Such a result cannot
/// hold any input's loan, so binding it ends the loan rather than tying it to
/// the argument (`Err(e) => e` out of `Result<&'a u8, &'static str>`).
/// Only when the callee's signature writes the `'static`: one a type
/// parameter got by inference (`unwrap_or_else(fn() { s.as_str() })` on an
/// `Option<&'static str>`) may still hold a closure's captures.
fn static_results(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashSet<Location> {
    let tcx = ctxt.tcx();
    let mut out = FxHashSet::default();
    for block in body.reverse_postorder() {
        let Terminator::Call { func, dest, .. } = &body.block(block).term else {
            continue;
        };
        if matches!(
            tcx.kind_ref(dest.ty(body, ctxt)),
            TyKind::Ref(Region::Static, _, _)
        ) && declared_static(body, ctxt, func)
        {
            out.insert(Location::terminator(body, block));
        }
    }
    out
}

/// Whether a value of `target` may hold a borrow (or a type we cannot see).
pub(crate) fn may_hold_borrow(tcx: &TyCtxt<'_>, target: Ty) -> bool {
    let mut stack = vec![target];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut") => {
                return true;
            }
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(_))) =>
            {
                return true;
            }
            TyKind::Ref(..)
            | TyKind::Ptr(..)
            | TyKind::Param(..)
            | TyKind::Dyn(..)
            | TyKind::Opaque(..)
            | TyKind::Projection { .. }
            | TyKind::Closure(..)
            | TyKind::Infer(_)
            | TyKind::Error => return true,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The `&` and `&mut` of a field place (or one in an enum's
/// variant), through no `*`, of a type that holds no borrow.
fn plain_field_refs(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashSet<Location> {
    let tcx = ctxt.tcx();
    let mut out = FxHashSet::default();
    for block in body.reverse_postorder() {
        for (stmt, statement) in body.block(block).stmts.iter().enumerate() {
            let Stmt::Assign(_, Rvalue::Ref(_, place)) = statement else {
                continue;
            };
            if !place.proj.is_empty()
                && place.proj.iter().all(|proj| {
                    matches!(proj, Proj::Field(..) | Proj::Downcast(..))
                        || (*proj == Proj::Deref && plain_base(body, ctxt, place))
                })
                && place
                    .proj
                    .iter()
                    .any(|proj| matches!(proj, Proj::Field(..)))
                && !may_hold_borrow(tcx, place.ty(body, ctxt))
            {
                out.insert(Location { block, stmt });
            }
        }
    }
    out
}

/// `place` is a field read through the leading `*` of a reference the
/// source itself wrote (`let r = &o; r.1`), so it holds none of the owner's
/// other loans. A `&mut` reference and a `Box` deref are the same.
/// A `Deref::deref` result is not: its local is written by a call, and
/// `&(*guard).x` still holds what `guard` does.
fn plain_base(body: &Body, ctxt: &GlobalCtxt<'_>, place: &Place) -> bool {
    if place
        .proj
        .iter()
        .filter(|proj| matches!(proj, Proj::Deref))
        .count()
        != 1
    {
        return false;
    }
    let base = body.local(place.local).ty;
    match ctxt.tcx().kind(base) {
        // `Box`/`Rc`/`Arc` deref through a field (`Box`'s pointer), so the
        // `*` is not leading. Nothing here is a call result.
        TyKind::Adt(id, _) => {
            matches!(ctxt.tcx().def_name(id).as_str(), "Box" | "Rc" | "Arc")
        }
        // A reference's `*` must lead, and its local must not be a
        // `Deref::deref` temp (written by a call).
        TyKind::Ref(..) => {
            place.proj[0] == Proj::Deref
                && body.blocks.iter().all(|block| {
                    !matches!(
                        &block.term,
                        Terminator::Call { dest, .. } if dest.local == place.local
                    )
                })
        }
        _ => false,
    }
}

/// The calls whose result cannot point to a reference: a borrow of a
/// `&T` place (a closure's capture of a `&str` parameter) is not in it, as
/// `find_map` giving `Option<&'a Key>`.
fn ref_free_results(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashSet<Location> {
    let tcx = ctxt.tcx();
    let open = |target: Ty| may_hold_borrow(tcx, target);
    let mut out = FxHashSet::default();
    for block in body.reverse_postorder() {
        let Terminator::Call { dest, .. } = &body.block(block).term else {
            continue;
        };
        if ref_targets(tcx, dest.ty(body, ctxt))
            .is_some_and(|targets| !targets.into_iter().any(open))
        {
            out.insert(Location::terminator(body, block));
        }
    }
    out
}

/// The places read whose type is a `&'static` reference, or owns a `dyn` that
/// is `'static` and no other borrow, and whose value came from a call that
/// returns one. Such a read carries no loan, so binding the `'static` part of a
/// result ends it (`Err(e) => e` out of `Result<&'a u8, &'static str>` or
/// `Result<&'a u8, Box<dyn Error>>`).
///
/// A `&'static` place that a cast or a `Ref` made is not here: `let (x, _):
/// (&'static str, i32) = (local.as_str(), 1)` coerces a shorter borrow and
/// still holds it, and a destination of that type still enforces
/// it.
fn static_reads(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    tainted: &FxHashSet<Local>,
) -> FxHashSet<Place> {
    let tcx = ctxt.tcx();
    // The locals a call writes. A `&'static` place projected out of one is
    // `'static` by the callee's own signature, whatever the rest of the
    // result holds: `get(&w)` gives `Result<&'a u8, &'static str>`, so the
    // `Err` field borrows nothing while the `Ok` field borrows `w`.
    let mut from_call: FxHashSet<Local> = FxHashSet::default();
    for block in body.reverse_postorder() {
        if let Terminator::Call { dest, .. } = &body.block(block).term {
            from_call.insert(dest.local);
        }
    }
    from_call.retain(|local| !tainted.contains(local));
    let is_static = |place: &Place| {
        let ty = place.ty(body, ctxt);
        matches!(tcx.kind_ref(ty), TyKind::Ref(Region::Static, _, _)) || static_dyn_only(tcx, ty)
    };
    // A projection of such a local is one too, so a match binding of the
    // `Err` arm is covered. Iterated to a fixpoint: the arms of a `match` are
    // laid out before the binding they read.
    loop {
        let mut grew = false;
        for block in body.reverse_postorder() {
            for statement in &body.block(block).stmts {
                let Stmt::Assign(dest, rvalue) = statement else {
                    continue;
                };
                let source = match rvalue {
                    Rvalue::Use(Operand::Copy(place) | Operand::Move(place)) => Some(place.local),
                    // A cast to `dyn` hides what the value borrows.
                    Rvalue::Cast(_, Operand::Copy(place) | Operand::Move(place), _) => {
                        is_static(place).then_some(place.local)
                    }
                    _ => None,
                };
                if source.is_some_and(|local| from_call.contains(&local))
                    && !tainted.contains(&dest.local)
                    && from_call.insert(dest.local)
                {
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }
    let mut out = FxHashSet::default();
    let mut note = |operand: &Operand| {
        let place = match operand {
            Operand::Copy(place) | Operand::Move(place) => place,
            Operand::Const(_) => return,
        };
        if !from_call.contains(&place.local) {
            return;
        }
        if is_static(place) {
            out.insert(place.clone());
        }
    };
    for block in body.reverse_postorder() {
        let term = &body.block(block).term;
        if let Terminator::Call { func, args, .. } = term {
            std::iter::once(func).chain(args).for_each(&mut note);
        }
        for statement in &body.block(block).stmts {
            let Stmt::Assign(_, rvalue) = statement else {
                continue;
            };
            match rvalue {
                Rvalue::Use(operand)
                | Rvalue::Repeat(operand, _)
                | Rvalue::Cast(_, operand, _)
                | Rvalue::UnOp(_, operand) => note(operand),
                Rvalue::Aggregate(_, operands) => operands.iter().for_each(&mut note),
                Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                    note(left);
                    note(right);
                }
                _ => {}
            }
        }
    }
    out
}

/// What a package's closures do with borrows shorter than their types
/// say, and what they return.
#[derive(Debug, Default)]
pub struct Closures {
    /// `closure_returns` of each closure.
    pub(crate) returns: FxHashMap<DefId, u64>,
    short: FxHashMap<DefId, Short>,
    /// What each closure's body needs of the regions its type names.
    pub(crate) summaries: crate::regions::Summaries,
}

/// Where a closure meets borrows shorter than its types say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Short {
    /// Captures whose `'static` is inference's.
    pub fields: std::collections::BTreeSet<usize>,
    /// Its parameters' `'static` may be.
    pub params: bool,
    /// The parameters whose borrows its `'static` result may hold.
    leaks: u64,
    /// It stores a shorter borrow in what it captures.
    stores: bool,
}

impl Closures {
    /// The facts of the `closures` of the function `body`.
    pub fn new(ctxt: &GlobalCtxt<'_>, body: &Body, closures: &[(DefId, Body)]) -> Closures {
        let mut out = Closures {
            returns: closures
                .iter()
                .map(|(closure, body)| (*closure, closure_returns(ctxt, body)))
                .filter(|&(_, bits)| bits != 0)
                .collect(),
            short: FxHashMap::default(),
            summaries: crate::regions::summaries(ctxt, closures),
        };
        if closures.is_empty() {
            return out;
        }
        let bodies: Vec<(Option<DefId>, &Body)> = std::iter::once((None, body))
            .chain(closures.iter().map(|(def, body)| (Some(*def), body)))
            .collect();
        let flows: Vec<_> = bodies
            .iter()
            .map(|(_, body)| (flows(body, ctxt, &out).0, links(body, ctxt)))
            .collect();
        loop {
            let before = out.short.clone();
            for (&(def, body), (calls, links)) in bodies.iter().zip(&flows) {
                let inferred = inferred_static(body, ctxt, &out, def, calls, links);
                note_short(body, ctxt, &mut out, &inferred);
                if let Some(def) = def {
                    let leaks = closure_taint(ctxt, body, Some(&inferred.tainted)) & !CAPTURES;
                    let stores = inferred.stored.contains(&Local(1));
                    if leaks != 0 || stores {
                        let short = out.short.entry(def).or_default();
                        short.leaks |= leaks;
                        short.stores |= stores;
                    }
                }
            }
            if out.short == before {
                return out;
            }
        }
    }

    /// Whether the closure `have`, as the `fn` type `want`, returns a shorter
    /// borrow than the result's `'static`.
    pub(crate) fn leaks_as(&self, tcx: &TyCtxt<'_>, want: Ty, have: Ty) -> bool {
        matches!((tcx.kind(want), tcx.kind(have)),
            (TyKind::FnPtr(_, output), TyKind::Closure(def, _))
                if names_static(tcx, output) && self.short(def).is_some_and(|s| s.leaks != 0))
    }

    pub(crate) fn short(&self, def: DefId) -> Option<&Short> {
        self.short.get(&def)
    }
}

/// The locals whose `'static` inference may have chosen.
#[derive(Debug, Default)]
struct Inferred {
    tainted: FxHashSet<Local>,
    /// Those tainted by a store: what they borrow or are made from is too.
    stored: FxHashSet<Local>,
    /// Closures (or what holds one) over a tainted capture.
    over: FxHashSet<Local>,
}

/// The closures `body` builds over, or calls with, a tainted value.
fn note_short(body: &Body, ctxt: &GlobalCtxt<'_>, out: &mut Closures, inferred: &Inferred) {
    let tcx = ctxt.tcx();
    let holds = |operand: &Operand| {
        operand_place(operand).is_some_and(|place| {
            inferred.tainted.contains(&place.local) || inferred.over.contains(&place.local)
        })
    };
    let tainted = |operand: &Operand| {
        operand_place(operand).is_some_and(|place| inferred.tainted.contains(&place.local))
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            if let Stmt::Assign(_, Rvalue::Aggregate(AggKind::Closure(def, _), operands)) = stmt {
                for (index, _) in operands.iter().enumerate().filter(|(_, o)| holds(o)) {
                    out.short.entry(*def).or_default().fields.insert(index);
                }
            }
        }
        let Terminator::Call { func, args, .. } = &block.term else {
            continue;
        };
        let formal = instantiated(body, ctxt, func);
        let short: Vec<bool> = args
            .iter()
            .enumerate()
            .map(|(index, arg)| {
                let want = formal.as_ref().and_then(|(inputs, _)| inputs.get(index));
                tainted(arg)
                    || operand_place(arg)
                        .zip(want)
                        .is_some_and(|(place, &want)| weaker(tcx, want, place.ty(body, ctxt)))
            })
            .collect();
        for (index, arg) in args.iter().enumerate() {
            if !short
                .iter()
                .enumerate()
                .any(|(other, &s)| s && other != index)
            {
                continue;
            }
            let mut stack: Vec<Ty> = operand_place(arg)
                .map(|place| place.ty(body, ctxt))
                .into_iter()
                .collect();
            while let Some(ty) = stack.pop() {
                if let TyKind::Closure(def, _) = tcx.kind(ty) {
                    out.short.entry(def).or_default().params = true;
                }
                stack.extend(ty.walk(tcx));
            }
        }
    }
}

/// The locals that may hold a borrowing closure's captures through a
/// call's result (or are made from one): a `'static` in their type may be
/// inference's (`unwrap_or_else(fn() { s.as_str() })` on an
/// `Option<&'static str>`), not the callee's. Or any shorter borrow
/// whose `'static` inference chose (`lookup(q).unwrap_or(s.as_str())`,
/// `if c { "a" } else { s.as_str() }`, a `push` into a `Vec` of literals).
fn inferred_static(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    facts: &Closures,
    closure: Option<DefId>,
    calls: &FxHashMap<Location, CallFlow>,
    links: &FxHashMap<Local, std::rc::Rc<Vec<Local>>>,
) -> Inferred {
    let tcx = ctxt.tcx();
    let Inferred {
        mut tainted,
        mut stored,
        mut over,
    } = Inferred::default();
    if let Some(short) = closure.and_then(|def| facts.short(def)) {
        if !short.fields.is_empty() {
            tainted.insert(Local(1));
        }
        if short.params {
            tainted.extend(
                (2..=body.arg_count as u32)
                    .map(Local)
                    .filter(|&local| names_static(tcx, body.local(local).ty)),
            );
        }
    }
    let cache: std::cell::RefCell<FxHashMap<Ty, bool>> = std::cell::RefCell::default();
    // Whether a closure in `ty` may return a capture or a shorter borrow.
    let gives = |ty: Ty| {
        if let Some(&known) = cache.borrow().get(&ty) {
            return known;
        }
        let mut stack = vec![ty];
        let mut found = false;
        while let Some(ty) = stack.pop() {
            if let TyKind::Closure(def, _) = tcx.kind(ty) {
                found |= facts
                    .returns
                    .get(&def)
                    .is_some_and(|bits| bits & CAPTURES != 0)
                    || facts.short(def).is_some_and(|short| short.leaks != 0);
            }
            stack.extend(ty.walk(tcx));
        }
        cache.borrow_mut().insert(ty, found);
        found
    };
    let holds = |operand: &Operand, tainted: &FxHashSet<Local>| {
        operand_place(operand)
            .is_some_and(|place| tainted.contains(&place.local) || gives(place.ty(body, ctxt)))
    };
    // Whether `operand` is (or may be) shorter than `want` says.
    let short = |operand: &Operand, want: Ty, tainted: &FxHashSet<Local>| {
        holds(operand, tainted)
            || operand_place(operand).is_some_and(|place| weaker(tcx, want, place.ty(body, ctxt)))
    };
    let mut bound_short: FxHashMap<BlockId, Vec<usize>> = FxHashMap::default();
    loop {
        let before = (tainted.len(), stored.len(), over.len());
        for block in body.reverse_postorder() {
            for stmt in &body.block(block).stmts {
                let Stmt::Assign(dest, rvalue) = stmt else {
                    continue;
                };
                let ty = dest.ty(body, ctxt);
                let from = match rvalue {
                    Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => {
                        short(operand, ty, &tainted)
                    }
                    Rvalue::Repeat(operand, _) => match tcx.kind(ty) {
                        TyKind::Array(item, _) => short(operand, item, &tainted),
                        _ => holds(operand, &tainted),
                    },
                    Rvalue::Aggregate(AggKind::Closure(..), _) => false,
                    Rvalue::Aggregate(kind, operands) => {
                        let fields = aggregate_fields(ctxt, kind, ty);
                        operands
                            .iter()
                            .enumerate()
                            .any(|(index, operand)| match fields(index) {
                                Some(want) => short(operand, want, &tainted),
                                None => holds(operand, &tainted),
                            })
                    }
                    Rvalue::Ref(_, place) => {
                        tainted.contains(&place.local)
                            || matches!(tcx.kind(ty), TyKind::Ref(_, _, inner)
                                if weaker(tcx, inner, place.ty(body, ctxt)))
                    }
                    _ => false,
                };
                // `static_let` checks what a written `'static` type takes,
                // `static_store` what a `'static` field does.
                let checked = if dest.proj.is_empty() {
                    body.annotated.contains(&dest.local) && needs_static(tcx, ty)
                } else {
                    static_only(tcx, ty)
                        && matches!(rvalue, Rvalue::Use(_) | Rvalue::Cast(..) | Rvalue::Ref(..))
                };
                if from && !checked && may_borrow(tcx, ty) {
                    tainted.insert(dest.local);
                }
                let sources: Vec<&Place> = match rvalue {
                    Rvalue::Use(operand)
                    | Rvalue::Cast(_, operand, _)
                    | Rvalue::Repeat(operand, _) => operand_place(operand).into_iter().collect(),
                    Rvalue::Aggregate(_, operands) => {
                        operands.iter().filter_map(operand_place).collect()
                    }
                    Rvalue::Ref(_, place) => vec![place],
                    _ => Vec::new(),
                };
                let (builds, stores) = match rvalue {
                    Rvalue::Aggregate(AggKind::Closure(def, _), _) => {
                        (true, facts.short(*def).is_some_and(|short| short.stores))
                    }
                    _ => (false, false),
                };
                if sources.iter().any(|place| {
                    over.contains(&place.local) || (builds && tainted.contains(&place.local))
                }) && may_borrow(tcx, ty)
                {
                    over.insert(dest.local);
                }
                if stores || stored.contains(&dest.local) {
                    stored.extend(
                        sources
                            .into_iter()
                            .filter(|place| may_borrow(tcx, place.ty(body, ctxt)))
                            .map(|place| place.local),
                    );
                }
            }
            let Terminator::Call {
                func, args, dest, ..
            } = &body.block(block).term
            else {
                continue;
            };
            let dest_ty = dest.ty(body, ctxt);
            let open = names_static(tcx, dest_ty) && !declared_static(body, ctxt, func);
            let mut operands = std::iter::once(func).chain(args);
            let held = operands
                .clone()
                .filter_map(operand_place)
                .any(|place| over.contains(&place.local));
            if held && keeps_closure(tcx, dest_ty) {
                over.insert(dest.local);
            }
            // A `dyn`'s closure is unknown.
            if open
                && (operands.any(|operand| holds(operand, &tainted))
                    || (held
                        && std::iter::once(func)
                            .chain(args)
                            .filter_map(operand_place)
                            .any(|place| hides_closure(tcx, place.ty(body, ctxt)))))
            {
                tainted.insert(dest.local);
            }
            let Some(flow) = calls.get(&Location::terminator(body, block)) else {
                continue;
            };
            if !open && flow.sinks.is_empty() && !stored.contains(&dest.local) {
                continue;
            }
            let formal = instantiated(body, ctxt, func);
            let bound = bound_short
                .entry(block)
                .or_insert_with(|| short_bindings(ctxt, func));
            let lends = |index: usize, tainted: &FxHashSet<Local>| {
                let Some(arg) = args.get(index) else {
                    return false;
                };
                if bound.contains(&index) {
                    return true;
                }
                match formal.as_ref().and_then(|(inputs, _)| inputs.get(index)) {
                    Some(&want) => short(arg, want, tainted),
                    None => holds(arg, tainted),
                }
            };
            let lent = || flow.whole.iter().chain(&flow.inner).chain(&flow.closures);
            let inferred = || {
                formal
                    .as_ref()
                    .is_some_and(|&(_, output)| weaker(tcx, dest_ty, output))
            };
            if open && (inferred() || lent().any(|&index| lends(index, &tainted))) {
                tainted.insert(dest.local);
            }
            for &(sink, source, _) in &flow.sinks {
                let Some(place) = args.get(sink).and_then(operand_place) else {
                    continue;
                };
                if names_static(tcx, place.ty(body, ctxt)) && lends(source, &tainted) {
                    stored.insert(place.local);
                }
            }
            if stored.contains(&dest.local) {
                for place in lent().filter_map(|&index| operand_place(args.get(index)?)) {
                    if may_borrow(tcx, place.ty(body, ctxt)) {
                        stored.insert(place.local);
                    }
                }
            }
        }
        for local in stored.clone() {
            stored.extend(links.get(&local).into_iter().flat_map(|all| all.iter()));
        }
        tainted.extend(&stored);
        if (tainted.len(), stored.len(), over.len()) == before {
            return Inferred {
                tainted,
                stored,
                over,
            };
        }
    }
}

/// Whether a value of `ty` may hold a closure.
fn keeps_closure(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(tcx.kind_ref(ty), TyKind::Closure(..)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    hides_closure(tcx, ty)
}

/// Whether a value of `ty` may hold a closure its type does not name.
fn hides_closure(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(
            tcx.kind_ref(ty),
            TyKind::Dyn(..) | TyKind::Opaque(..) | TyKind::Param(..)
        ) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The field types of an aggregate of type `ty`.
pub(crate) fn aggregate_fields<'a>(
    ctxt: &'a GlobalCtxt<'_>,
    kind: &'a AggKind,
    ty: Ty,
) -> impl Fn(usize) -> Option<Ty> + 'a {
    let tcx = ctxt.tcx();
    move |index| match (kind, tcx.kind(ty)) {
        (AggKind::Adt(def, variant, _), TyKind::Adt(_, substs)) => ctxt
            .adt_def(*def)?
            .variants
            .get(*variant as usize)?
            .fields
            .get(index)
            .map(|field| ctxt.field_ty(field, &substs)),
        (_, TyKind::Tuple(items)) => items.get(index).copied(),
        (_, TyKind::Array(item, _)) => Some(item),
        _ => None,
    }
}

/// The parameter and result types of the callee `func` as instantiated.
pub(crate) fn instantiated(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    func: &Operand,
) -> Option<(Vec<Ty>, Ty)> {
    let tcx = ctxt.tcx();
    let (def, substs) = match func {
        Operand::Const(constant) => match &constant.kind {
            ConstKind::FnItem(def, substs) => (*def, substs.clone()),
            _ => return None,
        },
        Operand::Copy(place) | Operand::Move(place) => match tcx.kind(place.ty(body, ctxt)) {
            TyKind::FnDef(def, substs) => (def, substs),
            TyKind::FnPtr(inputs, output) => return Some((inputs, output)),
            TyKind::Closure(def, _) => {
                let (_, inputs, output) = ctxt.closure_info(def)?;
                return Some((inputs, output));
            }
            _ => return None,
        },
    };
    let sig = ctxt.fn_sig(def)?;
    let inputs = sig.inputs.iter().map(|&input| substs.subst(tcx, input));
    Some((inputs.collect(), substs.subst(tcx, sig.output)))
}

/// The arguments of a call of `func` whose type gives an associated
/// type a shorter borrow than the callee's bound says (`I: IntoIterator<Item
/// = T>` with `T = &'static str`; typeck equates them up to regions).
fn short_bindings(ctxt: &GlobalCtxt<'_>, func: &Operand) -> Vec<usize> {
    let tcx = ctxt.tcx();
    let Operand::Const(constant) = func else {
        return Vec::new();
    };
    let ConstKind::FnItem(def, substs) = &constant.kind else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for binding in ctxt.bindings_of(*def) {
        let param = binding.bound.self_ty;
        let value = substs.subst(tcx, binding.value);
        if !names_static(tcx, value) {
            continue;
        }
        let data = ctxt.pkg().def(binding.assoc);
        let Some(bound) = binding.reference(ctxt) else {
            continue;
        };
        let of = std::iter::once(param).chain(bound.substs.tys());
        let of = of.map(|ty| GenericArg::Ty(substs.subst(tcx, ty))).collect();
        let projection = ctxt.projection(bound.trait_, of, data.name);
        let infcx = shiba_typeck::InferCtxt::new(tcx);
        let closures = FxHashMap::default();
        let have = shiba_typeck::Solver::new(ctxt, &infcx, &closures).normalize(projection, &[]);
        if !weaker(tcx, value, have) {
            continue;
        }
        let Some(sig) = ctxt.fn_sig(*def) else {
            continue;
        };
        out.extend(sig.inputs.iter().enumerate().filter_map(|(index, &input)| {
            let mut stack = vec![input];
            while let Some(ty) = stack.pop() {
                if ty == param {
                    return Some(index);
                }
                stack.extend(ty.walk(tcx));
            }
            None
        }));
    }
    out
}

/// Whether `want` names a `'static` where `have` does not (`have` may
/// hold a shorter borrow than `want` says).
fn weaker(tcx: &TyCtxt<'_>, want: Ty, have: Ty) -> bool {
    if want == have {
        return false;
    }
    match (tcx.kind(want), tcx.kind(have)) {
        (TyKind::Ref(x, _, a), TyKind::Ref(y, _, b)) => {
            (x == Region::Static && y != Region::Static) || weaker(tcx, a, b)
        }
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y && xs.0.len() == ys.0.len() => {
            xs.0.iter().zip(&ys.0).any(|pair| match pair {
                (GenericArg::Region(x), GenericArg::Region(y)) => {
                    *x == Region::Static && *y != Region::Static
                }
                (GenericArg::Ty(x), GenericArg::Ty(y)) => weaker(tcx, *x, *y),
                _ => true,
            })
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) if xs.len() == ys.len() => {
            xs.iter().zip(&ys).any(|(&x, &y)| weaker(tcx, x, y))
        }
        (TyKind::Array(x, _) | TyKind::Slice(x), TyKind::Array(y, _) | TyKind::Slice(y)) => {
            weaker(tcx, x, y)
        }
        // What typeck resolved it to.
        (_, TyKind::Projection { .. }) => false,
        _ => names_static(tcx, want) && may_borrow(tcx, have) && !static_only(tcx, have),
    }
}

/// Whether `ty` is (a reference to) a closure whose result may hold
/// its captures (`CAPTURES` in `closure_returns`).
fn returns_captures(tcx: &TyCtxt<'_>, mut ty: Ty, returns: &FxHashMap<DefId, u64>) -> bool {
    while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
        ty = inner;
    }
    matches!(tcx.kind(ty), TyKind::Closure(def, _)
        if returns.get(&def).is_some_and(|bits| bits & CAPTURES != 0))
}

/// Whether `ty` is (a reference to) a closure whose result holds no
/// borrow of a variable it captures; `false` when that is not known.
fn copies_captures(tcx: &TyCtxt<'_>, mut ty: Ty, facts: &Closures) -> bool {
    while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
        ty = inner;
    }
    matches!(tcx.kind(ty), TyKind::Closure(def, _)
        if (facts.summaries.get(&def)).is_some_and(|summary| !summary.lends_captures(tcx)))
}

/// Whether the callee's own signature holds only `'static` borrows.
fn declared_static(body: &Body, ctxt: &GlobalCtxt<'_>, func: &Operand) -> bool {
    let tcx = ctxt.tcx();
    match func {
        Operand::Const(constant) => match constant.kind {
            ConstKind::FnItem(def, _) => ctxt
                .fn_sig(def)
                .is_some_and(|sig| static_only(tcx, sig.output)),
            _ => false,
        },
        Operand::Copy(place) | Operand::Move(place) => {
            matches!(tcx.kind(place.ty(body, ctxt)), TyKind::FnPtr(_, output)
                if static_only(tcx, output))
        }
    }
}

/// Whether `ty` names `'static` (a bare type parameter of the body's
/// function can hold nothing of this frame).
pub(crate) fn names_static(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(Region::Static, _, _) => return true,
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(Region::Static))) =>
            {
                return true;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// A call whose result's type names no region still holds the captures
/// of a closure that returns them: inference may have made it `'static`.
fn captured_flow(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    term: &Terminator,
    returns: &FxHashMap<DefId, u64>,
    flow: &mut CallFlow,
) {
    let tcx = ctxt.tcx();
    let Terminator::Call {
        func, args, dest, ..
    } = term
    else {
        return;
    };
    let ty = dest.ty(body, ctxt);
    if !names_static(tcx, ty) || names_region(tcx, ty) || declared_static(body, ctxt, func) {
        return;
    }
    let captures = |operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) => {
            returns_captures(tcx, place.ty(body, ctxt), returns)
        }
        Operand::Const(_) => false,
    };
    flow.callee |= captures(func);
    flow.closures = (0..args.len())
        .filter(|&index| captures(&args[index]))
        .collect();
}

/// Per call, the seeds its result's type rules out: none when it names
/// no region but `'static` (a `T` holds the caller's, never one named here),
/// else those whose referent no reference in it can point to.
fn unheld_seeds(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    universal: &crate::universal::Universal,
    closure_results: &FxHashSet<Local>,
) -> FxHashMap<Location, Vec<u32>> {
    let tcx = ctxt.tcx();
    let deref = ctxt.lang_item("Deref");
    let mut out = FxHashMap::default();
    for block in body.reverse_postorder() {
        let Terminator::Call { dest, .. } = &body.block(block).term else {
            continue;
        };
        // Its type's `'static` may be inference's.
        if closure_results.contains(&dest.local) {
            continue;
        }
        let ty = dest.ty(body, ctxt);
        let targets = if holds_regions(tcx, ty) {
            match ref_targets(tcx, ty) {
                Some(targets) => targets,
                None => continue,
            }
        } else {
            Vec::new()
        };
        let unheld: Vec<u32> = universal
            .seeds
            .iter()
            .enumerate()
            .filter(|(_, seed)| {
                // A lifetime argument's seed: ruled out only when the
                // result holds no region at all.
                let Some(pointee) = seed.pointee else {
                    return targets.is_empty();
                };
                !targets
                    .iter()
                    .any(|&target| may_point_to(ctxt, deref, target, pointee))
            })
            .map(|(index, _)| universal.first + index as u32)
            .collect();
        if !unheld.is_empty() {
            out.insert(Location::terminator(body, block), unheld);
        }
    }
    out
}

/// The referents of the references in `ty`, `None` when a part of it may
/// hold a borrow of anything (a type with a lifetime argument, a closure).
fn ref_targets(tcx: &TyCtxt<'_>, ty: Ty) -> Option<Vec<Ty>> {
    let mut out = Vec::new();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => {
                out.push(inner);
                continue;
            }
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(_))) =>
            {
                return None;
            }
            TyKind::Closure(..)
            | TyKind::Opaque(..)
            | TyKind::Projection { .. }
            | TyKind::Dyn(..)
            | TyKind::Infer(_)
            | TyKind::Error => return None,
            TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    Some(out)
}

/// Whether a reference to `target` may be one to `pointee`, or reached
/// through one: the same type up to regions, an unsized or unknown target,
/// or a pointee with `Deref`.
fn may_point_to(ctxt: &GlobalCtxt<'_>, deref: Option<DefId>, target: Ty, pointee: Ty) -> bool {
    let tcx = ctxt.tcx();
    let open = |ty: Ty| {
        matches!(
            tcx.kind_ref(ty),
            TyKind::Str
                | TyKind::Slice(_)
                | TyKind::Dyn(..)
                | TyKind::Param(..)
                | TyKind::Projection { .. }
                | TyKind::Opaque(..)
                | TyKind::Infer(_)
                | TyKind::Error
        )
    };
    let unknown = matches!(
        tcx.kind_ref(pointee),
        TyKind::Dyn(..)
            | TyKind::Param(..)
            | TyKind::Projection { .. }
            | TyKind::Opaque(..)
            | TyKind::Infer(_)
            | TyKind::Error
    );
    if open(target) || unknown || same_shape(tcx, target, pointee) {
        return true;
    }
    match tcx.kind(pointee) {
        TyKind::Adt(id, _) => {
            deref.is_some_and(|deref| !ctxt.impls_of_trait_for(deref, id).is_empty())
                || reaches(ctxt, target, pointee, true)
        }
        TyKind::Ref(..) | TyKind::Array(..) => true,
        // What a `&` element points to is held by that `&`'s own
        // region (`iter().cloned()` of `&[&'a T]` gives `&'a T`).
        TyKind::Slice(item) if matches!(tcx.kind_ref(item), TyKind::Ref(_, Mutability::Not, _)) => {
            match tcx.kind(target) {
                TyKind::Array(want, _) => same_shape(tcx, want, item),
                _ => same_shape(tcx, target, item),
            }
        }
        _ => reaches(ctxt, target, pointee, true),
    }
}

/// Whether two types are the same but for their regions.
fn same_shape(tcx: &TyCtxt<'_>, a: Ty, b: Ty) -> bool {
    if a == b {
        return true;
    }
    match (tcx.kind(a), tcx.kind(b)) {
        (TyKind::Ref(_, _, x), TyKind::Ref(_, _, y)) => same_shape(tcx, x, y),
        (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => {
            x == y && xs.tys().zip(ys.tys()).all(|(x, y)| same_shape(tcx, x, y))
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(&ys).all(|(&x, &y)| same_shape(tcx, x, y))
        }
        (TyKind::Array(x, _), TyKind::Array(y, _)) | (TyKind::Slice(x), TyKind::Slice(y)) => {
            same_shape(tcx, x, y)
        }
        (TyKind::Infer(_) | TyKind::Error, _) | (_, TyKind::Infer(_) | TyKind::Error) => true,
        _ => false,
    }
}

/// Whether a value of `ty` may hold a region other than `'static` that
/// the signature names: a reference, a lifetime argument, a closure, an
/// `impl Trait`, a projection or a closure's `dyn` without `'static`.
fn holds_regions(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) if region != Region::Static => return true,
            TyKind::Adt(_, substs)
                if substs.0.iter().any(
                    |arg| matches!(arg, GenericArg::Region(region) if *region != Region::Static),
                ) =>
            {
                return true;
            }
            TyKind::Closure(..) | TyKind::Opaque(..) | TyKind::Projection { .. } => return true,
            TyKind::Dyn(refs, _, region) => {
                let named = |name: &str| {
                    refs.iter()
                        .any(|reference| tcx.def_name(reference.trait_).as_str() == name)
                };
                if (named("Fn") || named("FnMut") || named("FnOnce")) && region != Region::Static {
                    return true;
                }
                continue;
            }
            TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The boxed `dyn` of `target` when it must be `'static`: a `Box<dyn Trait>`
/// whose region is `'static`, other than a closure's (`dyn Fn…`, E0748).
pub fn static_dyn(tcx: &TyCtxt<'_>, target: Ty) -> Option<Ty> {
    let TyKind::Adt(id, substs) = tcx.kind(target) else {
        return None;
    };
    if !matches!(tcx.def_name(id).as_str(), "Box" | "Arc" | "Rc") {
        return None;
    }
    let inner = substs.ty(0)?;
    let TyKind::Dyn(refs, _, Region::Static) = tcx.kind(inner) else {
        return None;
    };
    let closure = refs.iter().any(|reference| {
        matches!(
            tcx.def_name(reference.trait_).as_str(),
            "Fn" | "FnMut" | "FnOnce"
        )
    });
    (!closure).then_some(inner)
}

/// Whether a value of `ty` may hold a borrow that is not `'static`. A type
/// parameter does not count here; mono checks it once substituted.
pub fn borrows_nonstatic(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let not_static =
        |arg: &GenericArg| matches!(arg, GenericArg::Region(region) if *region != Region::Static);
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(region, _, _) if region != Region::Static => return true,
            TyKind::Adt(_, substs) | TyKind::Closure(_, substs)
                if substs.0.iter().any(not_static) =>
            {
                return true;
            }
            // An owned `dyn` is `'static` itself (or a closure's, tracked).
            TyKind::Dyn(..) | TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether an elided lifetime in the arguments of a `dyn` of `refs` is any
/// lifetime, given at each call (`dyn Fn(&[u8])`), so that the value holds no
/// borrow of it.
fn elided_is_higher(tcx: &TyCtxt<'_>, refs: &[TraitRef]) -> bool {
    refs.iter().any(|reference| {
        matches!(
            tcx.def_name(reference.trait_).as_str(),
            "Fn" | "FnMut" | "FnOnce"
        )
    })
}

/// What a signature type mentions that a borrow can travel by.
#[derive(Default)]
struct Mentions {
    /// Named lifetimes on the outermost reference, or in a type's arguments
    /// when it is not behind one.
    named_outer: Vec<u32>,
    /// Named lifetimes reached through a reference or a pointer.
    named_behind: Vec<u32>,
    /// Type parameters outside any reference.
    owned: Vec<u32>,
    /// Type parameters behind a reference.
    behind: Vec<u32>,
    /// Whether an elided lifetime appears, or a type with a lifetime argument.
    elided: bool,
    /// Whether any lifetime appears.
    any: bool,
    /// Whether the only lifetimes are `'static`.
    only_static: bool,
}

impl Mentions {
    fn of(tcx: &TyCtxt<'_>, ty: Ty) -> Mentions {
        Mentions::within(tcx, ty, false)
    }

    /// As `of`; `higher` in the arguments of a `dyn Fn`, whose elided lifetimes
    /// are none of the value's.
    fn within(tcx: &TyCtxt<'_>, ty: Ty, higher: bool) -> Mentions {
        let mut out = Mentions {
            only_static: true,
            ..Mentions::default()
        };
        let mut stack = vec![(ty, false, higher)];
        while let Some((ty, behind, higher)) = stack.pop() {
            let mut below = behind;
            let mut higher = higher;
            match tcx.kind(ty) {
                TyKind::Ref(region, _, _) => {
                    if !(higher && region == Region::Erased) {
                        out.region(region, behind);
                    }
                    below = true;
                }
                TyKind::Adt(_, substs) | TyKind::Closure(_, substs) => {
                    for arg in &substs.0 {
                        if let GenericArg::Region(region) = arg {
                            if !(higher && *region == Region::Erased) {
                                out.region(*region, behind);
                            }
                        }
                    }
                    // std's `RefCell` guards borrow the cell, though
                    // their type names no lifetime.
                    if let TyKind::Adt(id, _) = tcx.kind(ty) {
                        if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut")
                            && !substs
                                .0
                                .iter()
                                .any(|arg| matches!(arg, GenericArg::Region(_)))
                        {
                            out.region(Region::Erased, behind);
                        }
                    }
                }
                TyKind::Ptr(..) => below = true,
                // A `dyn` that names `Static` says so itself; otherwise an
                // owned `dyn` is `'static` (`Box<dyn Error>`), as in Rust,
                // except a closure's that names a lifetime; behind
                // a reference the reference's lifetime covers it.
                TyKind::Dyn(refs, _, region) => {
                    if !behind {
                        out.region(region, behind);
                    }
                    higher = elided_is_higher(tcx, &refs);
                }
                TyKind::Param(index, _) if behind => out.behind.push(index),
                TyKind::Param(index, _) => out.owned.push(index),
                _ => {}
            }
            stack.extend(ty.walk(tcx).map(|child| (child, below, higher)));
        }
        out
    }

    fn region(&mut self, region: Region, behind: bool) {
        self.any = true;
        match region {
            Region::Static => return,
            Region::Param(index) if behind => self.named_behind.push(index),
            Region::Param(index) => self.named_outer.push(index),
            Region::Erased | Region::Infer(_) => self.elided = true,
        }
        self.only_static = false;
    }

    fn named(&self) -> impl Iterator<Item = &u32> {
        self.named_outer.iter().chain(&self.named_behind)
    }

    /// Whether a lifetime is named at all.
    fn names_any(&self) -> bool {
        !self.named_outer.is_empty() || !self.named_behind.is_empty()
    }

    /// Whether any of `regions` is one of `self`'s named lifetimes.
    fn names(&self, regions: &[u32]) -> bool {
        regions
            .iter()
            .any(|region| self.named().any(|own| own == region))
    }

    fn params(&self) -> impl Iterator<Item = &u32> {
        self.owned.iter().chain(&self.behind)
    }

    /// Whether `self` names a lifetime or a type parameter `other` does.
    fn shares(&self, other: &Mentions) -> bool {
        self.named()
            .any(|region| other.named().any(|own| own == region))
            || self
                .params()
                .any(|param| other.params().any(|p| p == param))
    }
}

/// How loans flow through each call of `body`, and the arguments its result
/// holds by its type (`Loans::direct`).
#[allow(clippy::type_complexity)]
fn flows(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    facts: &Closures,
) -> (
    FxHashMap<Location, CallFlow>,
    FxHashMap<Location, Vec<(usize, bool)>>,
) {
    let mut calls = FxHashMap::default();
    let mut direct = FxHashMap::default();
    let callees = callees(body);
    let returns = &facts.returns;
    for block in body.reverse_postorder() {
        let term = &body.block(block).term;
        if let Some(mut flow) = call_flow(body, ctxt, &callees, term) {
            captured_flow(body, ctxt, term, returns, &mut flow);
            let mut held = closure_flow(body, ctxt, term, returns, &mut flow);
            held.extend(flow.closures.iter().map(|&index| (index, true)));
            if let Terminator::Call { func, args, .. } = term {
                let copies = |operand: &Operand| match operand {
                    Operand::Copy(place) | Operand::Move(place) => {
                        copies_captures(ctxt.tcx(), place.ty(body, ctxt), facts)
                    }
                    Operand::Const(_) => false,
                };
                flow.copies_callee = copies(func);
                flow.copies = (flow.closures.iter().copied())
                    .filter(|&index| {
                        copies(&args[index]) && only_calls_input(ctxt, fn_item(func), index)
                    })
                    .collect();
            }
            held.extend(
                direct_args(ctxt, term)
                    .into_iter()
                    .map(|index| (index, true)),
            );
            if !held.is_empty() {
                direct.insert(Location::terminator(body, block), held);
            }
            calls.insert(Location::terminator(body, block), flow);
        }
    }
    (calls, direct)
}

/// How loans flow through the call `term`: read off the callee's signature by
/// the elision rules of SPEC §4.2 when it is known, and from every argument
/// that may hold a borrow when the callee is a closure or a `fn` value.
fn call_flow(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    callees: &FxHashMap<Local, DefId>,
    term: &Terminator,
) -> Option<CallFlow> {
    let Terminator::Call {
        func, args, dest, ..
    } = term
    else {
        return None;
    };
    let tcx = ctxt.tcx();
    let def = match func {
        Operand::Const(constant) => match &constant.kind {
            ConstKind::FnItem(def, _) => Some(*def),
            _ => None,
        },
        Operand::Copy(place) | Operand::Move(place) if place.proj.is_empty() => {
            callees.get(&place.local).copied()
        }
        _ => None,
    };
    let arg_tys: Vec<Ty> = args
        .iter()
        .map(|arg| match arg {
            Operand::Copy(place) | Operand::Move(place) => place.ty(body, ctxt),
            Operand::Const(constant) => constant.ty,
        })
        .collect();
    // A call through a `fn` pointer carries its signature in the
    // operand's type, which names the result's `'static` even when the callee
    // itself was never resolved: guessing would lend every argument's loan to
    // the result.
    let pointer = match func {
        Operand::Copy(place) | Operand::Move(place) => match tcx.kind(place.ty(body, ctxt)) {
            TyKind::FnPtr(inputs, output) => Some((inputs, output)),
            _ => None,
        },
        Operand::Const(_) => None,
    };
    let mut flow = if let Some((inputs, output)) = pointer {
        let declared = def
            .map(|def| ctxt.declared_outlives(def))
            .unwrap_or_default();
        sig_flow(tcx, &inputs, output, false, &declared)
    } else if let Some(sig) = def.and_then(|def| ctxt.fn_sig(def)) {
        let declared = def
            .map(|def| ctxt.declared_outlives(def))
            .unwrap_or_default();
        let linked = def.is_some_and(|def| linked(ctxt, def));
        let mut flow = sig_flow(tcx, &sig.inputs, sig.output, linked, &declared);
        // A `&` argument tied to the result only by a bound
        // lends it what it points to; whether the impl chosen ties the
        // reference's own region is the region check's to decide:
        // `Vec::from(&[a, b])` holds `a` and `b`, not the array temporary.
        if linked {
            let own = sig_flow(tcx, &sig.inputs, sig.output, false, &declared);
            let shared = |index: usize| {
                !own.whole.contains(&index)
                    && matches!(
                        tcx.kind_ref(arg_tys[index]),
                        TyKind::Ref(_, Mutability::Not, _)
                    )
            };
            let demoted: Vec<usize> = flow.whole.iter().copied().filter(|&i| shared(i)).collect();
            flow.whole.retain(|index| !demoted.contains(index));
            for index in demoted {
                if !flow.inner.contains(&index) {
                    flow.inner.push(index);
                }
            }
        }
        // A closure the result does not hold, whose own result holds no
        // borrow, lends nothing (`iter().find(fn(t) { t.name == n })`).
        let lends = |index: usize| {
            let TyKind::Closure(closure, _) = tcx.kind(arg_tys[index]) else {
                return true;
            };
            let Some(&param) = sig.inputs.get(index) else {
                return true;
            };
            if !matches!(tcx.kind_ref(param), TyKind::Param(..)) {
                return true;
            }
            let mut stack = vec![sig.output];
            while let Some(ty) = stack.pop() {
                if ty == param {
                    return true;
                }
                stack.extend(ty.walk(tcx));
            }
            ctxt.closure_info(closure)
                .is_none_or(|(_, _, output)| may_borrow(tcx, output))
        };
        flow.whole.retain(|&index| lends(index));
        flow.inner.retain(|&index| lends(index));
        // An argument of a parameter type whose associated type is
        // what a `&mut` argument holds (`extend<I: IntoIterator<Item = T>>`
        // on `&mut Vec<T>`) may be stored there.
        let bindings = def.map(|def| ctxt.bindings_of(def)).unwrap_or_default();
        for (sink, &ty) in sig.inputs.iter().enumerate() {
            let TyKind::Ref(_, Mutability::Mut, inner) = tcx.kind(ty) else {
                continue;
            };
            let target = Mentions::of(tcx, inner);
            for (source, &input) in sig.inputs.iter().enumerate() {
                if source == sink
                    || !may_borrow(tcx, arg_tys[source])
                    || flow.sinks.iter().any(|&(s, o, _)| s == sink && o == source)
                {
                    continue;
                }
                let params = Mentions::of(tcx, input);
                // A trait's `&mut self` may hold the trait's parameters
                // (`Self: Extend<A>`).
                let trait_self = sink == 0
                    && def
                        .and_then(|def| ctxt.pkg().def(def).parent)
                        .is_some_and(|parent| {
                            ctxt.pkg().def(parent).kind == shiba_hir::DefKind::Trait
                        });
                let tied = bindings.iter().any(|binding| {
                    matches!(tcx.kind(binding.bound.self_ty), TyKind::Param(index, _)
                        if params.owned.contains(&index) || params.behind.contains(&index))
                        && Mentions::of(tcx, binding.value)
                            .params()
                            .any(|p| trait_self || target.params().any(|own| own == p))
                });
                if tied {
                    flow.sinks.push((sink, source, true));
                }
            }
        }
        if let Some(def) = def {
            bound_sinks(ctxt, def, &sig.inputs, &mut flow);
        }
        flow
    } else {
        let borrowing: Vec<usize> = (0..args.len())
            .filter(|&index| may_borrow(tcx, arg_tys[index]))
            .collect();
        let mut flow = CallFlow {
            whole: borrowing.clone(),
            callee: true,
            guessed: true,
            ..CallFlow::default()
        };
        for sink in 0..args.len() {
            for &source in &borrowing {
                if source != sink {
                    flow.sinks.push((sink, source, true));
                }
            }
        }
        flow
    };
    // Only a `&mut` of something that can hold a borrow takes one.
    flow.sinks
        .retain(|&(sink, _, _)| match tcx.kind(arg_tys[sink]) {
            TyKind::Ref(_, Mutability::Mut, inner) => may_borrow(tcx, inner),
            TyKind::Ref(_, Mutability::Not, inner) => {
                may_borrow(tcx, inner) && interior(ctxt, inner)
            }
            _ => false,
        });
    flow.stores = def.is_some_and(|def| has_stores_args(ctxt, def));
    flow.absorbs = (0..args.len())
        .filter(|&index| absorbs(ctxt, arg_tys[index]))
        .collect();
    flow.absorbs_callee = absorbs(
        ctxt,
        match func {
            Operand::Copy(place) | Operand::Move(place) => place.ty(body, ctxt),
            Operand::Const(constant) => constant.ty,
        },
    );
    // A closure argument's result may hold its captures: `unwrap_or_else(||
    // s.as_str())` holds `s`'s loan.
    flow.closures = (0..args.len())
        .filter(|&index| {
            // A closure whose result holds no borrow lends nothing
            // (`find(fn(t) { t.name == n })`).
            let TyKind::Closure(closure, _) = tcx.kind(arg_tys[index]) else {
                return false;
            };
            let returns = ctxt.closure_info(closure).is_none_or(|(_, _, output)| {
                may_borrow(tcx, output)
                    && (!static_dyn_only(tcx, output) || may_keep(ctxt, def, index))
            });
            returns && may_borrow(tcx, arg_tys[index]) && !flow.whole.contains(&index)
        })
        .collect();
    // A value whose type names no lifetime cannot hold a reference to a local:
    // a bare type parameter is chosen by the caller and can name no region of
    // this frame, so `fn with<R, F>(&self, f: F) -> R where F: FnOnce(&T) -> R`
    // does not return the guard's borrow. Sinks are untouched: a `&mut`
    // argument still takes the loan whether or not the result can.
    let dest_ty = dest.ty(body, ctxt);
    if !may_borrow(tcx, dest_ty) || !names_region(tcx, dest_ty) {
        flow.whole.clear();
        flow.inner.clear();
        flow.closures.clear();
        flow.callee = false;
    }
    flow.items_only = def.is_some_and(|def| iterator_method(ctxt, def))
        && !holds_lender(tcx, dest_ty)
        && arg_tys
            .first()
            .is_some_and(|&ty| only_lends_iterators(ctxt, ty));
    // Through a linked call, a lender's own borrow (a drain's `&mut v`)
    // does not reach a result or sink that holds no lender; loans the items
    // hold are other loans and still flow.
    if def.is_some_and(|def| linked(ctxt, def)) && !holds_lender(tcx, dest_ty) {
        let sinks_ok = flow
            .sinks
            .iter()
            .all(|&(sink, _, _)| !holds_lender(tcx, arg_tys[sink]));
        let sources = flow.sinks.iter().map(|&(_, source, _)| source);
        flow.unlend = flow
            .whole
            .iter()
            .chain(&flow.inner)
            .copied()
            .chain(sources.filter(|_| sinks_ok))
            .collect();
    }
    Some(flow)
}

/// The arguments that `def` may store by a bound: `F: 'a` lets it put an `F`
/// in the `Box<dyn Tr + 'a>` that another argument holds, though no type names
/// both.
fn bound_sinks(ctxt: &GlobalCtxt<'_>, def: DefId, inputs: &[Ty], flow: &mut CallFlow) {
    let bounds = ctxt.declared_param_outlives(def);
    if bounds.is_empty() {
        return;
    }
    let tcx = ctxt.tcx();
    let declared = ctxt.declared_outlives(def);
    let ins: Vec<Mentions> = inputs.iter().map(|&ty| Mentions::of(tcx, ty)).collect();
    let sinks: Vec<(usize, Mentions)> = (inputs.iter().enumerate())
        .filter_map(|(at, &ty)| match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => Some((at, Mentions::of(tcx, inner))),
            _ => None,
        })
        .collect();
    for (source, input) in ins.iter().enumerate() {
        // The lifetimes the argument outlives, by its bounds and theirs.
        let mut shorts: Vec<u32> = (bounds.iter())
            .filter(|(param, _)| input.params().any(|own| own == param))
            .map(|&(_, short)| short)
            .collect();
        let mut at = 0;
        while let Some(&long) = shorts.get(at) {
            for &(_, short) in declared.iter().filter(|&&(l, _)| l == long) {
                if !shorts.contains(&short) {
                    shorts.push(short);
                }
            }
            at += 1;
        }
        for &(sink, ref held) in &sinks {
            if sink != source
                && held.names(&shorts)
                && !flow.sinks.iter().any(|&(s, o, _)| s == sink && o == source)
            {
                flow.sinks.push((sink, source, !input.owned.is_empty()));
            }
        }
    }
}

/// Whether `ty` may hold a lender itself or a lifetime-carrying data type,
/// opaque or generic value (items' own lifetimes, behind `&` or `dyn`, are not).
fn holds_lender(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Opaque(..)
            | TyKind::Closure(..)
            | TyKind::Projection { .. }
            | TyKind::Infer(_) => return true,
            TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Ref" | "RefMut") => {
                return true;
            }
            TyKind::Adt(_, substs)
                if substs.0.iter().any(
                    |arg| matches!(arg, GenericArg::Region(region) if *region != Region::Static),
                ) =>
            {
                return true;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether `ty` is a data type that implements `Iterator`.
fn is_iterator(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let TyKind::Adt(id, _) = ctxt.tcx().kind(ty) else {
        return false;
    };
    ctxt.first_named("Iterator", DefKind::Trait)
        .is_some_and(|iterator| !ctxt.impls_of_trait_for(iterator, id).is_empty())
}

/// Whether `def` is a method of `Iterator` or of its adapters' trait, or an
/// implementation's.
fn iterator_method(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let Some(parent) = ctxt.pkg().def(def).parent else {
        return false;
    };
    let parent = (ctxt.impl_trait_ref(parent)).map_or(parent, |of| of.trait_);
    ["Iterator", "IterExt"]
        .iter()
        .any(|name| ctxt.first_named(name, DefKind::Trait) == Some(parent))
}

/// Whether the only borrows `ty` names are `&mut` of iterators; what a closure
/// captures is not looked at.
fn only_lends_iterators(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(_, Mutability::Mut, inner) if is_iterator(ctxt, inner) => continue,
            TyKind::Closure(..) => continue,
            TyKind::Ref(..)
            | TyKind::Dyn(..)
            | TyKind::Opaque(..)
            | TyKind::Projection { .. }
            | TyKind::Infer(_) => return false,
            TyKind::Adt(_, substs)
                if (substs.0.iter()).any(|arg| matches!(arg, GenericArg::Region(_))) =>
            {
                return false;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// Whether every lifetime parameter of `id` occurs only under a
/// `PhantomData` in its fields.
fn phantom_regions(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    let tcx = ctxt.tcx();
    let Some(adt) = ctxt.adt_def(id) else {
        return false;
    };
    let mut stack: Vec<Ty> = adt
        .variants
        .iter()
        .flat_map(|variant| variant.fields.iter().map(|field| field.ty))
        .collect();
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Adt(inner, _) if tcx.def_name(inner).as_str() == "PhantomData" => continue,
            TyKind::Ref(Region::Param(_), ..) | TyKind::Dyn(_, _, Region::Param(_)) => {
                return false;
            }
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(Region::Param(_)))) =>
            {
                return false;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// The calls whose result is a data type that holds one argument's
/// borrow only by a lifetime parameter its items do not carry (`v.drain(..)`),
/// with that argument: the one whose `&` type, in the callee's signature, has
/// the lifetime the result's phantom parameter has.
fn lend_args(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashMap<Location, usize> {
    let tcx = ctxt.tcx();
    let mut out = FxHashMap::default();
    for block in body.reverse_postorder() {
        let Terminator::Call { func, .. } = &body.block(block).term else {
            continue;
        };
        let Operand::Const(constant) = func else {
            continue;
        };
        let ConstKind::FnItem(def, _) = &constant.kind else {
            continue;
        };
        let Some(sig) = ctxt.fn_sig(*def) else {
            continue;
        };
        let TyKind::Adt(id, substs) = tcx.kind(sig.output) else {
            continue;
        };
        let lent: Vec<u32> = substs
            .0
            .iter()
            .filter_map(|arg| match arg {
                GenericArg::Region(Region::Param(index)) => Some(*index),
                _ => None,
            })
            .collect();
        if lent.is_empty() || !lender_ok(ctxt, id) {
            continue;
        }
        let holders: Vec<usize> = sig
            .inputs
            .iter()
            .enumerate()
            .filter(|&(_, &input)| {
                matches!(tcx.kind(input), TyKind::Ref(Region::Param(index), ..) if lent.contains(&index))
            })
            .map(|(index, _)| index)
            .collect();
        if let [only] = holders[..] {
            out.insert(Location::terminator(body, block), only);
        }
    }
    out
}

/// `ty` is `&T`, or an `Option`/`Result` whose first argument is.
fn wraps_ref(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    match tcx.kind(ty) {
        TyKind::Ref(..) => true,
        TyKind::Adt(id, substs) if matches!(tcx.def_name(id).as_str(), "Option" | "Result") => {
            matches!(substs.0.first(), Some(GenericArg::Ty(inner)) if wraps_ref(tcx, *inner))
        }
        _ => false,
    }
}

/// Whether `ty` names region parameter `r`.
fn names_region_param(tcx: &TyCtxt<'_>, ty: Ty, r: u32) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(Region::Param(index), ..) | TyKind::Dyn(_, _, Region::Param(index))
                if index == r =>
            {
                return true;
            }
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(Region::Param(i)) if *i == r)) =>
            {
                return true;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The call passes its first argument's borrow on to its result: the
/// result is `&'r T`, `Option<&'r T>` or `Result<&'r T, E>` (`E` not naming
/// `'r`) and `'r` is the outer lifetime of the first input alone; or it is
/// `unwrap`/`expect` of such an `Option`/`Result`.
fn follows_call(body: &Body, ctxt: &GlobalCtxt<'_>, term: &Terminator) -> bool {
    let tcx = ctxt.tcx();
    let Terminator::Call {
        func, args, dest, ..
    } = term
    else {
        return false;
    };
    let Operand::Const(constant) = func else {
        return false;
    };
    let ConstKind::FnItem(def, _) = &constant.kind else {
        return false;
    };
    if matches!(tcx.def_name(*def).as_str(), "unwrap" | "expect") {
        let arg = match args.first() {
            Some(Operand::Copy(place) | Operand::Move(place)) => place.ty(body, ctxt),
            _ => return false,
        };
        return matches!(tcx.kind_ref(arg), TyKind::Adt(..))
            && wraps_ref(tcx, arg)
            && matches!(tcx.kind_ref(dest.ty(body, ctxt)), TyKind::Ref(..));
    }
    let Some(sig) = ctxt.fn_sig(*def) else {
        return false;
    };
    let mut out = sig.output;
    if let TyKind::Adt(id, substs) = tcx.kind(out) {
        let name = tcx.def_name(id);
        if !matches!(name.as_str(), "Option" | "Result") {
            return iterator_call(ctxt, sig, id, &substs.0);
        }
        let mut tys = substs.0.iter().filter_map(|arg| match arg {
            GenericArg::Ty(ty) => Some(*ty),
            GenericArg::Region(_) => None,
        });
        match (name.as_str(), tys.next()) {
            ("Option", Some(inner)) => out = inner,
            ("Result", Some(inner)) => {
                out = inner;
                if let TyKind::Ref(Region::Param(r), ..) = tcx.kind(inner) {
                    if tys.any(|err| names_region_param(tcx, err, r)) {
                        return false;
                    }
                }
            }
            _ => return false,
        }
    }
    let TyKind::Ref(region, out_mut, out_inner) = tcx.kind(out) else {
        return false;
    };
    let first = sig.inputs.first().map(|&input| tcx.kind(input));
    // A shared borrow in and a unique one out is not a pass-through.
    // `fn tie<'a>(v: &'a Vec<i32>) -> &'a mut Vec<&'a i32>` lets the result's
    // `&'a` items outlive the `&mut` that was meant to bound them, so
    // `tie(&v).drain(..).collect()` followed by `v.push(4)` is rustc's E0502.
    let shared_in_unique_out =
        out_mut.is_mut() && matches!(first, Some(TyKind::Ref(_, Mutability::Not, _)));
    if shared_in_unique_out {
        return false;
    }
    // A result whose pointee itself names the tied region (`Vec<&'a i32>`) is
    // the same hole by another spelling: the items keep `'a`, not the borrow.
    if let Region::Param(r) = region {
        if names_region_param(tcx, out_inner, r) {
            return false;
        }
    }
    match (region, first) {
        // `next(&mut self) -> Option<&'a mut T>` of an `Iter<'a>`.
        (Region::Param(r), Some(TyKind::Ref(_, _, inner)))
            if matches!(tcx.kind(inner), TyKind::Adt(_, substs)
                if substs.0.iter().any(|arg| matches!(arg, GenericArg::Region(Region::Param(i)) if *i == r)))
                && sig
                    .inputs
                    .iter()
                    .skip(1)
                    .all(|&input| !names_region_param(tcx, input, r)) =>
        {
            true
        }
        // Elided: the output takes the receiver's lifetime.
        (Region::Erased, Some(TyKind::Ref(Region::Erased, ..))) => true,
        (Region::Param(r), Some(TyKind::Ref(Region::Param(i), ..))) if r == i => sig
            .inputs
            .iter()
            .skip(1)
            .all(|&input| !names_region_param(tcx, input, r)),
        _ => false,
    }
}

/// A call returning an `Iterator` type whose every lifetime is the
/// first input's outer reference lifetime and no other input's (`iter_mut()`).
fn iterator_call(
    ctxt: &GlobalCtxt<'_>,
    sig: &shiba_typeck::FnSig,
    id: DefId,
    substs: &[GenericArg],
) -> bool {
    let tcx = ctxt.tcx();
    let regions: Vec<Region> = substs
        .iter()
        .filter_map(|arg| match arg {
            GenericArg::Region(region) => Some(*region),
            GenericArg::Ty(_) => None,
        })
        .collect();
    // Only a unique borrow passes its loan on to an iterator's items.
    // `iter_mut` takes `&mut self`; a shared receiver's `Item` holds a shared
    // borrow, which does not keep the source lent past the iterator.
    let Some(&TyKind::Ref(outer, Mutability::Mut, _)) =
        sig.inputs.first().map(|&input| tcx.kind(input)).as_ref()
    else {
        return false;
    };
    let tied = !regions.is_empty()
        && regions.iter().all(|&region| match (region, outer) {
            (Region::Erased, Region::Erased) => true,
            (Region::Param(a), Region::Param(b)) => {
                a == b
                    && sig
                        .inputs
                        .iter()
                        .skip(1)
                        .all(|&input| !names_region_param(tcx, input, a))
            }
            _ => false,
        });
    let Some(iterator) = ctxt.first_named("Iterator", DefKind::Trait) else {
        return false;
    };
    tied && !ctxt.impls_of_trait_for(iterator, id).is_empty()
}

/// `local` is the result of a call [`follows_call`] passes a borrow on
/// through (`let r = tie(&mut v)`, `let it = v.iter_mut()`), or a borrow `&v`.
fn followed_local(body: &Body, ctxt: &GlobalCtxt<'_>, local: Local) -> bool {
    let mut seen = vec![local];
    let mut stack = vec![local];
    while let Some(local) = stack.pop() {
        for block in &body.blocks {
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Assign(dest, Rvalue::Ref(..))
                        if dest.local == local && dest.proj.is_empty() =>
                    {
                        return true;
                    }
                    Stmt::Assign(dest, Rvalue::Use(Operand::Copy(src) | Operand::Move(src)))
                        if dest.local == local
                            && src.proj.is_empty()
                            && !seen.contains(&src.local) =>
                    {
                        seen.push(src.local);
                        stack.push(src.local);
                    }
                    _ => {}
                }
            }
            if let Terminator::Call { dest, .. } = &block.term {
                if dest.local == local
                    && dest.proj.is_empty()
                    && follows_call(body, ctxt, &block.term)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Per lending call, the locals its lent argument is made from: copies
/// of it, and a reference-returning call's receiver (`deref_mut`, `index_mut`).
fn lend_chain(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    lend_args: &FxHashMap<Location, usize>,
) -> FxHashMap<Location, FxHashSet<Local>> {
    let mut out = FxHashMap::default();
    for (&loc, &index) in lend_args {
        let Terminator::Call { args, .. } = &body.block(loc.block).term else {
            continue;
        };
        let Some(Operand::Copy(place) | Operand::Move(place)) = args.get(index) else {
            continue;
        };
        let mut made = FxHashSet::default();
        made.insert(place.local);
        let mut stack = vec![place.local];
        while let Some(local) = stack.pop() {
            for block in &body.blocks {
                if let Terminator::Call { args, dest, .. } = &block.term {
                    if dest.local == local
                        && dest.proj.is_empty()
                        && follows_call(body, ctxt, &block.term)
                    {
                        if let Some(Operand::Copy(src) | Operand::Move(src)) = args.first() {
                            if made.insert(src.local) {
                                stack.push(src.local);
                            }
                        }
                    }
                }
                for stmt in &block.stmts {
                    // A reborrow `&mut *r` passes on `r`'s borrow.
                    if let Stmt::Assign(dest, Rvalue::Ref(_, src)) = stmt {
                        if dest.local == local
                            && (matches!(src.proj.first(), Some(Proj::Deref))
                                || (src.proj.is_empty() && followed_local(body, ctxt, src.local)))
                            && made.insert(src.local)
                        {
                            stack.push(src.local);
                        }
                    }
                    if let Stmt::Assign(
                        dest,
                        Rvalue::Use(Operand::Copy(src) | Operand::Move(src)),
                    ) = stmt
                    {
                        if dest.local == local && src.proj.is_empty() && made.insert(src.local) {
                            stack.push(src.local);
                        }
                    }
                }
            }
        }
        out.insert(loc, made);
    }
    out
}

/// Per call argument that `call_flow` unlends, the lending calls its
/// value derives from, through the locals the calls and assignments pass on.
fn unlenders(
    body: &Body,
    calls: &FxHashMap<Location, CallFlow>,
    lend_args: &FxHashMap<Location, usize>,
) -> FxHashMap<(Location, usize), Vec<Location>> {
    let mut out = FxHashMap::default();
    if lend_args.is_empty() {
        return out;
    }
    let mut from: FxHashMap<Local, Vec<Local>> = FxHashMap::default();
    let mut lenders: FxHashMap<Local, Vec<Location>> = FxHashMap::default();
    let used = |operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) => Some(place.local),
        Operand::Const(_) => None,
    };
    for (index, block) in body.blocks.iter().enumerate() {
        for stmt in &block.stmts {
            let Stmt::Assign(dest, rvalue) = stmt else {
                continue;
            };
            let sources: Vec<Local> = match rvalue {
                Rvalue::Use(op)
                | Rvalue::UnOp(_, op)
                | Rvalue::Cast(_, op, _)
                | Rvalue::Repeat(op, _) => used(op).into_iter().collect(),
                Rvalue::BinOp(_, a, b) | Rvalue::CheckedBinOp(_, a, b) => {
                    used(a).into_iter().chain(used(b)).collect()
                }
                Rvalue::Aggregate(_, ops) => ops.iter().filter_map(used).collect(),
                Rvalue::Ref(_, place)
                | Rvalue::AddrOf(_, place)
                | Rvalue::Len(place)
                | Rvalue::Discriminant(place) => vec![place.local],
            };
            from.entry(dest.local).or_default().extend(sources);
        }
        if let Terminator::Call {
            func, args, dest, ..
        } = &block.term
        {
            let loc = Location::terminator(body, BlockId(index as u32));
            let sources = used(func).into_iter().chain(args.iter().filter_map(used));
            from.entry(dest.local).or_default().extend(sources);
            if lend_args.contains_key(&loc) {
                lenders.entry(dest.local).or_default().push(loc);
            }
        }
    }
    for (&loc, flow) in calls {
        if flow.unlend.is_empty() {
            continue;
        }
        let Terminator::Call { args, .. } = &body.block(loc.block).term else {
            continue;
        };
        for &index in &flow.unlend {
            let Some(Operand::Copy(place) | Operand::Move(place)) = args.get(index) else {
                continue;
            };
            let mut seen = FxHashSet::default();
            let mut stack = vec![place.local];
            let mut found = Vec::new();
            while let Some(local) = stack.pop() {
                if !seen.insert(local) {
                    continue;
                }
                found.extend(lenders.get(&local).into_iter().flatten().copied());
                stack.extend(from.get(&local).into_iter().flatten().copied());
            }
            out.insert((loc, index), found);
        }
    }
    out
}

/// A lender's lifetime parameters sit only under `PhantomData`, and its
/// `Iterator` impls' `Item` names none of its lifetimes: the items are owned.
fn lender_ok(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    let tcx = ctxt.tcx();
    if !phantom_regions(ctxt, id) {
        return false;
    }
    let Some(iterator) = ctxt.first_named("Iterator", DefKind::Trait) else {
        return false;
    };
    let impls = ctxt.impls_of_trait_for(iterator, id);
    !impls.is_empty()
        && impls.iter().all(|&imp| {
            let Some(item) = ctxt.impl_assoc_ty(imp, shiba_ast::Symbol::intern("Item")) else {
                return false;
            };
            let mut stack = vec![item];
            while let Some(ty) = stack.pop() {
                match tcx.kind(ty) {
                    TyKind::Ref(Region::Param(_), ..) | TyKind::Dyn(_, _, Region::Param(_)) => {
                        return false;
                    }
                    TyKind::Adt(_, substs)
                        if substs
                            .0
                            .iter()
                            .any(|arg| matches!(arg, GenericArg::Region(Region::Param(_)))) =>
                    {
                        return false;
                    }
                    _ => {}
                }
                stack.extend(ty.walk(tcx));
            }
            true
        })
}

/// The bit of `closure_returns` for the closure's captures.
const CAPTURES: u64 = 1 << 63;

/// The parameters (bit `i` for the closure's `i`th) whose borrows the
/// closure `body` may return, by what its statements and calls pass on.
/// `CAPTURES` when it may return what it captures, unless that is
/// `'static` as a field or a callee declares it.
fn closure_returns(ctxt: &GlobalCtxt<'_>, body: &Body) -> u64 {
    closure_taint(ctxt, body, None)
}

/// [`closure_returns`]; with `tainted`, only what a place not typed
/// `'static` holds, or one of `tainted`.
fn closure_taint(ctxt: &GlobalCtxt<'_>, body: &Body, tainted: Option<&FxHashSet<Local>>) -> u64 {
    let tcx = ctxt.tcx();
    if !crate::places::is_env(body, Local(1)) {
        return 0;
    }
    let mut taint = vec![0u64; body.locals.len()];
    for (index, slot) in taint
        .iter_mut()
        .enumerate()
        .take(body.arg_count.min(64) + 1)
        .skip(2)
    {
        if may_borrow(tcx, body.local(Local(index as u32)).ty) {
            *slot = 1 << (index - 2);
        }
    }
    taint[1] |= CAPTURES;
    // What a place's type lets it hold of the captures.
    let seen = |place: &Place, bits: u64| {
        let ty = place.ty(body, ctxt);
        if tainted.is_some_and(|set| !set.contains(&place.local) && static_only(tcx, ty)) {
            0
        } else if !may_borrow(tcx, ty) || field_static(body, ctxt, place) {
            bits & !CAPTURES
        } else {
            bits
        }
    };
    let callees = callees(body);
    let of = |taint: &[u64], operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) => seen(place, taint[place.local.index()]),
        Operand::Const(_) => 0,
    };
    loop {
        let mut grew = false;
        for block in &body.blocks {
            for stmt in &block.stmts {
                let Stmt::Assign(dest, rvalue) = stmt else {
                    continue;
                };
                let bits = match rvalue {
                    Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => of(&taint, operand),
                    Rvalue::Ref(_, place) => taint[place.local.index()],
                    Rvalue::Aggregate(_, operands) => operands
                        .iter()
                        .fold(0, |bits, operand| bits | of(&taint, operand)),
                    _ => 0,
                };
                let slot = &mut taint[dest.local.index()];
                if *slot | bits != *slot {
                    *slot |= bits;
                    grew = true;
                }
                // What a store through a `&mut` puts in its referent.
                if let Rvalue::Ref(Mutability::Mut, place) = rvalue {
                    let held = taint[dest.local.index()] & CAPTURES;
                    let slot = &mut taint[place.local.index()];
                    grew |= *slot | held != *slot;
                    *slot |= held;
                }
            }
            let Terminator::Call {
                func, args, dest, ..
            } = &block.term
            else {
                continue;
            };
            // Any argument's captures may reach the result and the `&mut`s.
            if std::iter::once(func)
                .chain(args)
                .any(|operand| of(&taint, operand) & CAPTURES != 0)
            {
                let sinks = args.iter().filter_map(|arg| match arg {
                    Operand::Copy(place) | Operand::Move(place)
                        if matches!(
                            tcx.kind_ref(place.ty(body, ctxt)),
                            TyKind::Ref(_, Mutability::Mut, _)
                        ) =>
                    {
                        Some(place.local)
                    }
                    _ => None,
                });
                let result = (may_borrow(tcx, dest.ty(body, ctxt))
                    && !declared_static(body, ctxt, func))
                .then_some(dest.local);
                for local in sinks.chain(result) {
                    let slot = &mut taint[local.index()];
                    grew |= *slot & CAPTURES == 0;
                    *slot |= CAPTURES;
                }
            }
            let Some(flow) = call_flow(body, ctxt, &callees, &block.term) else {
                continue;
            };
            let mut bits = 0;
            for &index in flow.whole.iter().chain(&flow.inner) {
                if let Some(arg) = args.get(index) {
                    bits |= of(&taint, arg);
                }
            }
            bits &= !CAPTURES;
            let slot = &mut taint[dest.local.index()];
            if *slot | bits != *slot {
                *slot |= bits;
                grew = true;
            }
        }
        if !grew {
            return taint[Local::RETURN.index()];
        }
    }
}

/// Whether `place` is a field its type's definition declares to hold
/// only `'static` borrows.
fn field_static(body: &Body, ctxt: &GlobalCtxt<'_>, place: &Place) -> bool {
    let Some((Proj::Field(index), base)) = place.proj.split_last() else {
        return false;
    };
    let (variant, base) = match base.split_last() {
        Some((Proj::Downcast(variant), base)) => (*variant as usize, base),
        _ => (0, base),
    };
    let base = Place {
        local: place.local,
        proj: base.to_vec(),
    };
    let TyKind::Adt(id, _) = ctxt.tcx().kind(base.ty(body, ctxt)) else {
        return false;
    };
    ctxt.adt_def(id)
        .and_then(|adt| adt.variants.get(variant)?.fields.get(*index as usize))
        .is_some_and(|field| static_only(ctxt.tcx(), field.ty))
}

/// The arguments of the call `term` whose declared type shares an
/// owned type parameter with its result's (`vec1<T>(x: T) -> Vec<T>`).
fn direct_args(ctxt: &GlobalCtxt<'_>, term: &Terminator) -> Vec<usize> {
    let tcx = ctxt.tcx();
    let Terminator::Call {
        func: Operand::Const(constant),
        args,
        ..
    } = term
    else {
        return Vec::new();
    };
    let ConstKind::FnItem(def, _) = &constant.kind else {
        return Vec::new();
    };
    let Some(sig) = ctxt.fn_sig(*def) else {
        return Vec::new();
    };
    let out = Mentions::of(tcx, sig.output);
    sig.inputs
        .iter()
        .enumerate()
        .filter(|&(index, &input)| {
            index < args.len()
                && Mentions::of(tcx, input)
                    .owned
                    .iter()
                    .any(|param| out.owned.contains(param))
        })
        .map(|(index, _)| index)
        .collect()
}

/// A closure argument that returns (a borrow of) its parameter `i`
/// (`closure_returns`) gives the result what the call's arguments feed that
/// parameter: those whose declared types name a type parameter of the
/// bound's input `i` (`Some(s.as_str()).map(fn(x) { x })` holds `s`).
/// Returns each argument it feeds, `true` when whole, whether or not `flow`
/// had it already.
fn closure_flow(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    term: &Terminator,
    returns: &FxHashMap<DefId, u64>,
    flow: &mut CallFlow,
) -> Vec<(usize, bool)> {
    let mut fed_args = Vec::new();
    let tcx = ctxt.tcx();
    let Terminator::Call {
        func: Operand::Const(constant),
        args,
        dest,
        ..
    } = term
    else {
        return fed_args;
    };
    let ConstKind::FnItem(def, substs) = &constant.kind else {
        return fed_args;
    };
    let dest_ty = dest.ty(body, ctxt);
    if returns.is_empty() || !may_borrow(tcx, dest_ty) || !names_region(tcx, dest_ty) {
        return fed_args;
    }
    let Some(sig) = ctxt.fn_sig(*def) else {
        return fed_args;
    };
    let params_of = |ty: Ty| {
        let mut out = Vec::new();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            if let TyKind::Param(index, _) = tcx.kind(ty) {
                out.push(index);
            }
            stack.extend(ty.walk(tcx));
        }
        out
    };
    for bound in std::iter::successors(Some(*def), |&id| ctxt.pkg().scope_parent(id))
        .flat_map(|id| ctxt.predicates_of(id))
    {
        if !matches!(
            ctxt.lang_name(bound.trait_),
            Some("Fn" | "FnMut" | "FnOnce")
        ) {
            continue;
        }
        let mut self_ty = substs.subst(tcx, bound.self_ty);
        while let TyKind::Ref(_, _, inner) = tcx.kind(self_ty) {
            self_ty = inner;
        }
        let TyKind::Closure(closure, _) = tcx.kind(self_ty) else {
            continue;
        };
        let bits = returns.get(&closure).copied().unwrap_or(0);
        let Some(args_ty) = bound.substs.tys().next() else {
            continue;
        };
        let inputs = match tcx.kind(args_ty) {
            TyKind::Tuple(items) => items,
            TyKind::Unit => Vec::new(),
            _ => vec![args_ty],
        };
        let returned: Vec<Ty> = inputs
            .iter()
            .enumerate()
            .filter(|&(index, _)| index < 64 && bits & (1 << index) != 0)
            .map(|(_, &ty)| ty)
            .collect();
        let fed: Vec<u32> = returned.iter().flat_map(|&ty| params_of(ty)).collect();
        if fed.is_empty() {
            continue;
        }
        // A parameter the closure gets only behind the bound's own
        // (higher-ranked) `&`: what it returns of it is a `T`, not the
        // borrow. Behind a named lifetime (`FnOnce(&'a T)`) it may be.
        let hr_only = |param: u32| {
            returned
                .iter()
                .all(|&ty| only_behind_elided(tcx, ty, param, false))
        };
        for (index, &input) in sig.inputs.iter().enumerate() {
            if index >= args.len() {
                continue;
            }
            // Fed whole (`self: Option<T>`), the argument's own loans; fed
            // behind a reference (`&self` of `Mutex<T>`) and to the closure
            // behind a higher-ranked one (`&mut T`), only what its referent
            // holds: the closure returns a `T` moved out, not the borrow.
            let mentions = Mentions::of(tcx, input);
            let behind: Vec<u32> = mentions
                .behind
                .iter()
                .copied()
                .filter(|p| fed.contains(p))
                .collect();
            let whole = mentions.owned.iter().any(|p| fed.contains(p))
                || behind.iter().any(|&p| !hr_only(p));
            if whole {
                if !flow.whole.contains(&index) {
                    flow.whole.push(index);
                }
                flow.inner.retain(|&inner| inner != index);
                fed_args.push((index, true));
            } else if !behind.is_empty() {
                if !flow.whole.contains(&index) && !flow.inner.contains(&index) {
                    flow.inner.push(index);
                }
                fed_args.push((index, false));
            }
        }
    }
    fed_args
}

/// Whether every occurrence of type parameter `param` in `ty` is behind a
/// reference whose lifetime is elided (`behind`: already under one).
fn only_behind_elided(tcx: &TyCtxt<'_>, ty: Ty, param: u32, behind: bool) -> bool {
    match tcx.kind(ty) {
        TyKind::Param(index, _) => index != param || behind,
        TyKind::Ref(region, _, inner) => {
            only_behind_elided(tcx, inner, param, behind || region == Region::Erased)
        }
        _ => ty
            .walk(tcx)
            .into_iter()
            .all(|child| only_behind_elided(tcx, child, param, behind)),
    }
}

/// Whether `ty` names a lifetime anywhere, or hides one: a reference, a type
/// with a lifetime argument, a trait object, or an opaque type whose hidden
/// type may.
fn names_region(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    if Mentions::of(tcx, ty).any {
        return true;
    }
    holds_opaque(tcx, ty)
}

/// Whether `ty` is or holds an `impl Trait`.
fn holds_opaque(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(tcx.kind_ref(ty), TyKind::Opaque(..)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether `def`'s type parameters are related by more than their names: a
/// trait's method (`From::from`, `collect`, `into`: `Self` and the trait's
/// parameters meet in the impl chosen) or a bound naming another parameter
/// (`S: Into<Vec<T>>`). Its flow then treats them as one.
fn linked(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let tcx = ctxt.tcx();
    let pkg = ctxt.pkg();
    if pkg
        .def(def)
        .parent
        .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait)
    {
        return true;
    }
    let has_param = |ty: Ty| {
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            if matches!(tcx.kind_ref(ty), TyKind::Param(..)) {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    };
    std::iter::successors(Some(def), |&id| pkg.scope_parent(id)).any(|id| {
        ctxt.predicates_of(id).iter().any(|bound| {
            // Comparing or printing a value moves none of it; a closure's
            // result is its own (`unwrap_or_else(fn() { x })`, as before).
            let observes = matches!(
                tcx.def_name(bound.trait_).as_str(),
                "PartialEq"
                    | "PartialOrd"
                    | "Eq"
                    | "Ord"
                    | "Hash"
                    | "Debug"
                    | "Display"
                    | "Fn"
                    | "FnMut"
                    | "FnOnce"
            );
            !observes
                && has_param(bound.self_ty)
                && bound
                    .substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Ty(ty) if has_param(*ty)))
        })
    })
}

/// The flow a signature implies: the output borrows from the inputs it shares
/// a named lifetime or a type parameter with, and an elided lifetime in it
/// from the only input with one, or else a `&self`/`&mut self` receiver.
fn sig_flow(
    tcx: &TyCtxt<'_>,
    inputs: &[Ty],
    output: Ty,
    one_param: bool,
    declared: &[(u32, u32)],
) -> CallFlow {
    let mentions = |ty: Ty| {
        let mut out = Mentions::of(tcx, ty);
        if one_param {
            out.owned
                .iter_mut()
                .chain(&mut out.behind)
                .for_each(|p| *p = 0);
        }
        out
    };
    let mut out = mentions(output);
    // A lifetime the signature implies outlives one of the result's
    // (`x: &'a &'b T` gives `'b: 'a`) may be returned as it.
    // And so may one a bound declares (`'b: 'a`).
    let mut implied = implied_named(tcx, inputs.iter().copied().chain([output]));
    implied.extend_from_slice(declared);
    let mut grew = true;
    while grew {
        grew = false;
        for &(long, short) in &implied {
            if out.named().any(|&own| own == short) && !out.named().any(|&own| own == long) {
                out.named_outer.push(long);
                grew = true;
            }
        }
    }
    let ins: Vec<Mentions> = inputs.iter().map(|&ty| mentions(ty)).collect();
    let mut flow = CallFlow::default();
    for (index, input) in ins.iter().enumerate() {
        // A lifetime the input shares through its outer reference ties the
        // result to the argument's loan; one reached only through that
        // reference ties it to the referent's, so a temporary receiver's own
        // borrow stays behind (`Path::new(text).components()`).
        let outer = out.names(&input.named_outer);
        let named = outer || out.names(&input.named_behind);
        let owned = input
            .owned
            .iter()
            .any(|param| out.params().any(|p| p == param));
        let behind = input
            .behind
            .iter()
            .any(|param| out.params().any(|p| p == param));
        if outer || owned {
            flow.whole.push(index);
        } else if named || behind {
            flow.inner.push(index);
        }
    }
    // A `-> impl Trait` may hold whatever any argument lends it.
    if holds_opaque(tcx, output) {
        flow.whole = (0..inputs.len())
            .filter(|&index| may_borrow(tcx, inputs[index]))
            .collect();
        flow.inner.clear();
    }
    if out.elided {
        let refs: Vec<usize> = (0..ins.len())
            .filter(|&index| ins[index].any && !ins[index].only_static)
            .collect();
        let receiver = matches!(
            inputs.first().map(|&ty| tcx.kind(ty)),
            Some(TyKind::Ref(..))
        );
        let chosen = match refs[..] {
            [only] => vec![only],
            [0, ..] if receiver => vec![0],
            _ => refs,
        };
        for index in chosen {
            if !flow.whole.contains(&index) {
                flow.whole.push(index);
            }
        }
        flow.inner.retain(|index| !flow.whole.contains(index));
    }
    for (sink, &ty) in inputs.iter().enumerate() {
        let TyKind::Ref(_, mutability, inner) = tcx.kind(ty) else {
            continue;
        };
        let target = Mentions::of(tcx, inner);
        for (source, input) in inputs.iter().map(|&ty| Mentions::of(tcx, ty)).enumerate() {
            if source == sink {
                continue;
            }
            // A `&Foo<T>` stores only a `T` it is given whole; the call
            // keeps it if `Foo<T>` may change behind `&`.
            if mutability == Mutability::Not {
                if input
                    .named_outer
                    .iter()
                    .any(|r| target.named().any(|own| own == r))
                    || input
                        .owned
                        .iter()
                        .any(|p| target.params().any(|own| own == p))
                {
                    flow.sinks.push((sink, source, true));
                }
                continue;
            }
            // A type with an (elided) lifetime takes what a named one carries.
            let lifetime = target.elided && input.names_any();
            // A lifetime declared to outlive one of the target's.
            let declared_into = input.named_outer.iter().any(|&long| {
                declared
                    .iter()
                    .any(|&(l, short)| l == long && target.named().any(|&own| own == short))
            });
            // A lifetime shared only behind the input's reference
            // (`y: &mut &'a T` into `x: &mut &'a T`) carries what it points
            // to, not the reference itself.
            if input
                .named_outer
                .iter()
                .any(|region| target.named().any(|own| own == region))
                || input
                    .owned
                    .iter()
                    .any(|param| target.params().any(|p| p == param))
                || lifetime
                || declared_into
            {
                flow.sinks.push((sink, source, true));
            } else if input.shares(&target) {
                flow.sinks.push((sink, source, false));
            }
        }
    }
    flow
}

/// The inputs a caller ties the result to.
pub(crate) fn tied_inputs(
    tcx: &TyCtxt<'_>,
    inputs: &[Ty],
    output: Ty,
    declared: &[(u32, u32)],
) -> Vec<usize> {
    let flow = sig_flow(tcx, inputs, output, false, declared);
    flow.whole.into_iter().chain(flow.inner).collect()
}

/// `(long, short)` for each named lifetime inside a `&'short` of
/// `tys`: the reference's type outlives it.
fn implied_named(tcx: &TyCtxt<'_>, tys: impl Iterator<Item = Ty>) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut stack: Vec<Ty> = tys.collect();
    while let Some(ty) = stack.pop() {
        if let TyKind::Ref(Region::Param(short), _, inner) = tcx.kind(ty) {
            let mut below = vec![inner];
            while let Some(ty) = below.pop() {
                let regions: Vec<Region> = match tcx.kind(ty) {
                    TyKind::Ref(region, _, _) => vec![region],
                    // A `dyn`'s own region is part of the type, so
                    // `&'a (dyn Tr + 'b)` implies `'b: 'a`, as rustc's
                    // well-formedness of `&'a T` does.
                    TyKind::Dyn(_, _, region) => vec![region],
                    TyKind::Adt(_, substs) => substs
                        .0
                        .iter()
                        .filter_map(|arg| match arg {
                            GenericArg::Region(region) => Some(*region),
                            GenericArg::Ty(_) => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                for region in regions {
                    if let Region::Param(long) = region {
                        if long != short {
                            out.push((long, short));
                        }
                    }
                }
                below.extend(ty.walk(tcx));
            }
        }
        stack.extend(ty.walk(tcx));
    }
    out
}

/// Check every borrow and access of `body` against the loans live at it.
pub(crate) fn check(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    paths: &MovePaths,
    // Dropping liveness, then liveness as NLL sees it.
    // And what a panic drops where.
    (live, unmoved, unwinding): (&Liveness, Option<&Liveness>, &Unwinding),
    // The item's own body, or the closure's whose body it is.
    (owner, closure): (Option<DefId>, Option<DefId>),
    hr: Option<&[Vec<Ty>]>,
    facts: &Closures,
) -> (ErrorSink, Vec<(shiba_span::Span, String)>, Vec<Diagnostic>) {
    let loans = Loans::build(body, ctxt, (owner, closure), hr, facts);
    let nll = unmoved.map(|live| {
        crate::regions::solve(ctxt, body, (owner, closure), &facts.summaries, &loans, live)
    });
    if let Some(nll) = &nll {
        let _ = loans.holds.set(nll.holds.clone());
    }
    let before = states(body, paths, &loans, &Pruner::new(body, &loans, live));
    let escaping = (1..=body.arg_count)
        .map(|index| Local(index as u32))
        .filter(|&local| holds_ref(ctxt.tcx(), body.local(local).ty))
        .collect();
    let mut checker = LoanChecker {
        body,
        ctxt,
        paths,
        loans: &loans,
        live,
        before: &before,
        escaping,
        reported: Vec::new(),
        regions: Vec::new(),
        reserved_reported: Vec::new(),
        deferred: Vec::new(),
        owner,
        closure,
        nll,
        unwinding,
        suspects: None,
        drop_paths: std::cell::RefCell::default(),
        sink: ErrorSink::new(),
    };
    checker.run();
    // A span the region check could not relate is an error, not a pass.
    let gaps = checker
        .nll
        .as_mut()
        .map(|nll| std::mem::take(&mut nll.gaps))
        .unwrap_or_default();
    for diag in crate::regions::gap_diagnostics(ctxt.tcx(), gaps) {
        checker.sink.emit(diag);
    }
    // The region errors go last, so a line the loan check already
    // reported is not reported twice. `check_body_full` emits them.
    let errors = checker
        .nll
        .as_mut()
        .map(|nll| std::mem::take(&mut nll.errors))
        .unwrap_or_default();
    (checker.sink, errors, checker.deferred)
}

/// The loans the `&mut` arguments of `body` hold at `loc`, which may
/// lie past the body (a test hook for `escaping_loans`).
#[cfg(test)]
pub(crate) fn escaping_at(body: &Body, ctxt: &GlobalCtxt<'_>, loc: Location) -> usize {
    let paths = MovePaths::build(body, ctxt);
    let live = crate::liveness::liveness(body);
    let loans = Loans::build(body, ctxt, (None, None), None, &Closures::default());
    let before = states(body, &paths, &loans, &Pruner::new(body, &loans, &live));
    let checker = LoanChecker {
        body,
        ctxt,
        paths: &paths,
        loans: &loans,
        live: &live,
        before: &before,
        escaping: (1..=body.arg_count)
            .map(|index| Local(index as u32))
            .collect(),
        reported: Vec::new(),
        regions: Vec::new(),
        reserved_reported: Vec::new(),
        deferred: Vec::new(),
        owner: None,
        closure: None,
        nll: None,
        unwinding: &Unwinding::default(),
        suspects: None,
        drop_paths: std::cell::RefCell::default(),
        sink: ErrorSink::new(),
    };
    checker.escaping_loans(loc).iter().count()
}

/// Whether `def` is a `#[stores_args]` method: one whose call stores what its
/// arguments borrow in `*self` (std's `Scope::spawn`).
pub(crate) fn has_stores_args(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    ctxt.pkg()
        .def(def)
        .attrs
        .iter()
        .any(|attr| attr.name.name.as_str() == "stores_args")
}

/// Whether the type `def` has a `#[stores_args]` method.
pub(crate) fn keeps_args(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let keeps = |&method: &DefId| has_stores_args(ctxt, method);
    (ctxt.inherent_impls_of(def).iter()).any(|&id| ctxt.pkg().children(id).iter().any(keeps))
}

/// Whether `ty` is or refers to a type with a `#[stores_args]` method.
fn reaches_keeper(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(tcx.kind_ref(ty), TyKind::Adt(def, _) if keeps_args(ctxt, *def)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether `ty` holds a reference anywhere: a loan stored through one outlives
/// the body. A `&mut` takes a loan by assignment; a shared one only through
/// `#[stores_args]`, which is what `Scope::spawn` is.
fn holds_ref(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if matches!(tcx.kind_ref(ty), TyKind::Ref(..)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Drops the loans of locals no later point can observe, so a state holds
/// what is live rather than every borrow made so far.
struct Pruner<'a> {
    live: &'a Liveness,
    /// Locals whose loans stay: arguments, the return place, locals a loan
    /// reaches into (a reference may read or store through them), and locals
    /// written in part, which liveness counts dead before the write though
    /// the rest of the value is read after it.
    pinned: Vec<bool>,
}

impl<'a> Pruner<'a> {
    fn new(body: &Body, loans: &Loans, live: &'a Liveness) -> Pruner<'a> {
        let mut pinned: Vec<bool> = (0..body.locals.len())
            .map(|index| index <= body.arg_count)
            .collect();
        for loan in &loans.loans {
            if loan.mutable || !loan.place.proj.contains(&Proj::Deref) {
                pinned[loan.place.local.index()] = true;
            }
        }
        for block in &body.blocks {
            let dests = block
                .stmts
                .iter()
                .filter_map(|statement| match statement {
                    Stmt::Assign(dest, _) => Some(dest),
                    _ => None,
                })
                .chain(match &block.term {
                    Terminator::Call { dest, .. } => Some(dest),
                    _ => None,
                });
            for dest in dests {
                if !dest.proj.is_empty() && !dest.proj.contains(&Proj::Deref) {
                    pinned[dest.local.index()] = true;
                }
            }
        }
        Pruner { live, pinned }
    }

    /// Remove what no point from `loc` on reads.
    fn prune(&self, paths: &MovePaths, loc: Location, state: &mut State) {
        state.retain(|&path, _| {
            let local = paths.place(path).local;
            self.pinned[local.index()] || self.live.is_live(local, loc)
        });
    }
}

/// Which loans each path holds before each point of each block.
fn states(body: &Body, paths: &MovePaths, loans: &Loans, pruner: &Pruner<'_>) -> Vec<Vec<State>> {
    let first = solve(body, paths, loans, pruner);
    if loans.lend_args.is_empty() || loans.unlenders.is_empty() {
        return first;
    }
    // What each lending call's argument carries, from a pass that
    // removed nothing; the second pass removes it where a result drops it.
    let mut lent = FxHashMap::default();
    for (&loc, &index) in &loans.lend_args {
        let Terminator::Call { args, .. } = &body.block(loc.block).term else {
            continue;
        };
        if let (Some(arg), Some(state)) = (args.get(index), first[loc.block.index()].get(loc.stmt))
        {
            // Only the borrow made for this call's argument is lent.
            let made = loans.lend_chain.get(&loc).cloned().unwrap_or_default();
            let mut lent_seeds = Vec::new();
            let mut own = operand_loans(paths, loans, state, arg);
            let all = own.clone();
            for index in all.iter() {
                let origin = loans.get(index).origin;
                let made_here = match body.block(origin.block).stmts.get(origin.stmt) {
                    Some(Stmt::Assign(dest, Rvalue::Ref(_, place)))
                        if made.contains(&dest.local) =>
                    {
                        // Reborrowing through a parameter reference lends that
                        // reference's own region too.
                        let param =
                            place.local.index() >= 1 && place.local.index() <= body.arg_count;
                        if let (Some(universal), true, Some(Proj::Deref)) =
                            (&loans.universal, param, place.proj.first())
                        {
                            for &seed in universal
                                .top
                                .get(place.local.index() - 1)
                                .into_iter()
                                .flatten()
                            {
                                if all.contains(seed) {
                                    lent_seeds.push(seed);
                                }
                            }
                        }
                        true
                    }
                    _ => false,
                };
                if !made_here {
                    own.remove(index);
                }
            }
            for seed in lent_seeds {
                own.insert(seed);
            }
            lent.insert(loc, own);
        }
    }
    let _ = loans.lent.set(lent);
    solve(body, paths, loans, pruner)
}

fn solve(body: &Body, paths: &MovePaths, loans: &Loans, pruner: &Pruner<'_>) -> Vec<Vec<State>> {
    let count = body.blocks.len();
    let predecessors = body.predecessors();
    let mut entry: Vec<State> = vec![State::default(); count];
    let mut exit = entry.clone();
    let mut queued = vec![true; count];
    let mut worklist = body.reverse_postorder();
    worklist.reverse();
    let mut seed = State::default();
    for &(_, source, loan) in &loans.unrelated {
        if let Some(path) = paths.root(source) {
            let mut held = BitSet::new(loans.len());
            held.insert(loan);
            add(paths, loans, &mut seed, path, &held);
        }
    }
    if let Some(universal) = &loans.universal {
        for (input, top) in universal.top.iter().enumerate() {
            let Some(path) = paths.root(Local(input as u32 + 1)) else {
                continue;
            };
            let mut held = BitSet::new(loans.len());
            for &loan in top {
                held.insert(loan);
            }
            if !held.is_empty() {
                add(paths, loans, &mut seed, path, &held);
            }
        }
        // Each capture holds its own seeds.
        for (place, top, _) in universal.env.iter().filter(|_| !universal.env_ref) {
            let Some(path) = paths.path_of(place) else {
                continue;
            };
            let mut held = BitSet::new(loans.len());
            for &loan in top {
                held.insert(loan);
            }
            if !held.is_empty() {
                add(paths, loans, &mut seed, path, &held);
            }
        }
    }
    while let Some(block) = worklist.pop() {
        queued[block.index()] = false;
        let mut state = State::default();
        if block == BlockId::START {
            state.clone_from(&seed);
        }
        for &pred in &predecessors[block.index()] {
            join(&mut state, &exit[pred.index()]);
        }
        entry[block.index()].clone_from(&state);
        let points = body.block(block).stmts.len();
        for stmt in 0..=points {
            let loc = Location { block, stmt };
            pruner.prune(paths, loc, &mut state);
            transfer(body, paths, loans, loc, &mut state);
        }
        if state == exit[block.index()] {
            continue;
        }
        exit[block.index()] = state;
        for next in body.successors(block) {
            if !queued[next.index()] {
                queued[next.index()] = true;
                worklist.push(next);
            }
        }
    }
    let mut before = Vec::with_capacity(count);
    for (index, entry) in entry.iter().enumerate() {
        let block = BlockId(index as u32);
        let points = body.block(block).stmts.len();
        let mut state = entry.clone();
        let mut recorded = Vec::with_capacity(points + 1);
        for stmt in 0..=points {
            let loc = Location { block, stmt };
            pruner.prune(paths, loc, &mut state);
            crate::tally(state.len());
            recorded.push(state.clone());
            transfer(body, paths, loans, loc, &mut state);
        }
        before.push(recorded);
    }
    before
}

fn join(state: &mut State, other: &State) {
    for (&path, held) in other {
        match state.get_mut(&path) {
            Some(into) => {
                into.union(held);
            }
            None => {
                state.insert(path, held.clone());
            }
        }
    }
}

fn transfer(body: &Body, paths: &MovePaths, loans: &Loans, loc: Location, state: &mut State) {
    let block = body.block(loc.block);
    let Some(stmt) = block.stmts.get(loc.stmt) else {
        match &block.term {
            Terminator::Call {
                func, args, dest, ..
            } => {
                let mut held = BitSet::new(loans.len());
                if let Some(flow) = loans.calls.get(&loc) {
                    // What a closure's result holds of its captures: of a
                    // `&T` place, or when the closure `copies`, what the
                    // place holds; of any other, its own borrow.
                    let captured = |state: &State, closure: &Operand, copies: bool| {
                        let mut held = BitSet::new(loans.len());
                        for index in operand_loans(paths, loans, state, closure).iter() {
                            let loan = loans.get(index);
                            let plain = !loan.place.proj.contains(&Proj::Deref);
                            if loan.of_shared_ref || copies && plain {
                                let base = base_path(paths, &loan.place);
                                held.union(&path_loans(paths, loans, state, base));
                            } else {
                                held.insert(index);
                            }
                        }
                        held
                    };
                    if flow.callee && flow.copies_callee {
                        held.union(&captured(state, func, true));
                    } else if flow.callee {
                        held.union(&operand_loans(paths, loans, state, func));
                    }
                    let carried_by = |state: &State, index: usize, arg: &Operand| {
                        let mut carried = operand_loans(paths, loans, state, arg);
                        let lenders = loans.unlenders.get(&(loc, index));
                        for lender in lenders.into_iter().flatten() {
                            if let Some(lent) = loans.lent.get().and_then(|lent| lent.get(lender)) {
                                for loan in lent.iter() {
                                    carried.remove(loan);
                                }
                            }
                        }
                        carried
                    };
                    let items_of = |index: usize, mut carried: BitSet| {
                        if flow.items_only && index == 0 {
                            for &loan in &loans.iterators {
                                carried.remove(loan);
                            }
                        }
                        carried
                    };
                    for &index in &flow.whole {
                        if let Some(arg) = args.get(index) {
                            held.union(&items_of(index, carried_by(state, index, arg)));
                        }
                    }
                    for &index in &flow.inner {
                        let Some(arg) = args.get(index) else {
                            continue;
                        };
                        let carried = carried_by(state, index, arg);
                        let inner = referent_loans(paths, loans, state, &carried);
                        held.union(&items_of(index, inner));
                    }
                    for index in &flow.closures {
                        if let Some(arg) = args.get(*index) {
                            held.union(&captured(state, arg, flow.copies.contains(index)));
                        }
                    }
                    for &(sink, source_index, whole) in &flow.sinks {
                        let (Some(sink), Some(source)) = (args.get(sink), args.get(source_index))
                        else {
                            continue;
                        };
                        let mut carried = carried_by(state, source_index, source);
                        if !whole {
                            carried = referent_loans(paths, loans, state, &carried);
                        }
                        if flow.guessed {
                            for &(_, _, loan) in &loans.unrelated {
                                carried.remove(loan);
                            }
                        }
                        if let Operand::Copy(place) | Operand::Move(place) = sink {
                            store_through(paths, loans, state, place, &carried);
                        }
                    }
                    // What the other arguments borrow may reach the
                    // closure's arguments and be stored in its captures.
                    for &closure in &flow.absorbs {
                        let Some(Operand::Copy(place) | Operand::Move(place)) = args.get(closure)
                        else {
                            continue;
                        };
                        let mut carried = BitSet::new(loans.len());
                        for (index, arg) in args.iter().enumerate() {
                            if index != closure {
                                carried.union(&operand_loans(paths, loans, state, arg));
                            }
                        }
                        absorb(paths, loans, state, place, &carried);
                    }
                    if flow.absorbs_callee {
                        if let Operand::Copy(place) | Operand::Move(place) = func {
                            let mut carried = BitSet::new(loans.len());
                            for arg in args {
                                carried.union(&operand_loans(paths, loans, state, arg));
                            }
                            absorb(paths, loans, state, place, &carried);
                        }
                    }
                    // `#[stores_args]`: what the other arguments borrow is
                    // stored in `*self`, so it lives as long as `self` does.
                    if flow.stores {
                        if let Some(Operand::Copy(receiver) | Operand::Move(receiver)) =
                            args.first()
                        {
                            let mut carried = BitSet::new(loans.len());
                            for arg in args.iter().skip(1) {
                                carried.union(&operand_loans(paths, loans, state, arg));
                            }
                            store_through(paths, loans, state, &receiver.deref(), &carried);
                            // The receiver may be a copy: the body got the
                            // `Scope` itself from an argument.
                            for &local in &loans.keepers {
                                if let Some(path) = paths.root(local) {
                                    add(paths, loans, state, path, &carried);
                                }
                            }
                        }
                    }
                }
                consume(paths, state, func);
                for arg in args {
                    consume(paths, state, arg);
                }
                // A result holds no region its type cannot: the callee
                // was checked so.
                let copied = loans.copied.get(&loc);
                for &index in loans
                    .unheld_seeds
                    .get(&loc)
                    .into_iter()
                    .chain(copied)
                    .flatten()
                {
                    held.remove(index);
                }
                // A call whose result is a `&'static` borrow lends
                // nothing, whatever its other inputs are tied to: `Err(e) => e`
                // out of `Result<&'a u8, &'static str>` borrows nothing.
                if loans.static_results.contains(&loc) {
                    held = BitSet::new(loans.len());
                }
                if loans.ref_free_results.contains(&loc) {
                    for index in held.clone().iter() {
                        if loans.get(index).of_shared_ref {
                            held.remove(index);
                        }
                    }
                }
                set(state, paths, loans, dest, held);
                kill(loans, loc, state);
            }
            Terminator::Drop { place, .. } => {
                if let Some(path) = paths.path_of(place) {
                    for path in paths.subtree(path) {
                        state.remove(&path);
                    }
                }
            }
            Terminator::Goto(_)
            | Terminator::Return
            | Terminator::Unreachable
            | Terminator::SwitchInt(..)
            | Terminator::Assert { .. } => {}
        }
        return;
    };
    let Stmt::Assign(dest, rvalue) = stmt else {
        return;
    };
    let mut held = BitSet::new(loans.len());
    match rvalue {
        Rvalue::Ref(_, place) => {
            if let Some(index) = loans.at(loc) {
                held.insert(index);
            }
            // A reborrow keeps the loans of what it borrows through; through
            // a shared reference last, only what that reference holds.
            // A field whose type holds no borrow inherits none.
            let through = if loans.plain_field_refs.contains(&loc) {
                BitSet::new(loans.len())
            } else {
                path_loans(paths, loans, state, base_path(paths, place))
            };
            let derefs = loans.steps(place);
            let depth = if derefs > 0 && loans.shared_last.contains(place) {
                derefs - 1
            } else {
                0
            };
            held.union(&loans.deref_seeds(&through, depth));
        }
        Rvalue::Use(operand) => {
            // `p = <aggregate temp>` copies each field's loans, so a
            // field that holds no borrow does not inherit one from its sibling.
            let place = match operand {
                Operand::Move(place) | Operand::Copy(place) => Some(place),
                Operand::Const(_) => None,
            };
            if place.is_some_and(|place| copy_fields(state, paths, loans, dest, place)) {
                kill(loans, loc, state);
                return;
            }
            take_operand(paths, loans, state, operand, &mut held);
        }
        Rvalue::Repeat(operand, _) | Rvalue::Cast(_, operand, _) | Rvalue::UnOp(_, operand) => {
            take_operand(paths, loans, state, operand, &mut held);
        }
        Rvalue::Aggregate(kind, operands) => {
            // Each field's loans are its own, so `("k", s).0` borrows
            // nothing of `s`. Read them before `take_operand` consumes them.
            let mut per = Vec::with_capacity(operands.len());
            for operand in operands {
                per.push(operand_loans(paths, loans, state, operand));
            }
            // A closure may store what one capture borrows through
            // another, a `&mut`: the place that one borrows takes the loans.
            for (sink, sources) in loans.self_stores.get(&loc).into_iter().flatten() {
                let sink = *sink;
                let mut carried = BitSet::new(loans.len());
                for &index in sources {
                    carried.union(&operand_loans(paths, loans, state, &operands[index]));
                }
                if carried.is_empty() {
                    continue;
                }
                let targets: Vec<MovePathIndex> =
                    operand_loans(paths, loans, state, &operands[sink])
                        .iter()
                        .filter(|&index| loans.get(index).mutable)
                        .filter_map(|index| base_path(paths, &loans.get(index).place))
                        .collect();
                for path in targets {
                    add(paths, loans, state, path, &carried);
                }
            }
            for operand in operands {
                take_operand(paths, loans, state, operand, &mut held);
            }
            if set_fields(state, paths, loans, dest, kind, &per) {
                kill(loans, loc, state);
                return;
            }
        }
        Rvalue::BinOp(..)
        | Rvalue::CheckedBinOp(..)
        | Rvalue::AddrOf(..)
        | Rvalue::Len(_)
        | Rvalue::Discriminant(_) => {}
    }
    set(state, paths, loans, dest, held);
    kill(loans, loc, state);
}

/// The fields of `place`, by their projection.
fn field_places(paths: &MovePaths, place: &Place) -> Option<Vec<Place>> {
    let path = paths.path_of(place)?;
    let mut out: Vec<Place> = paths
        .descendants(path)
        .map(|path| paths.place(path).clone())
        .filter(|field| {
            let rest = &field.proj[place.proj.len()..];
            matches!(rest, [Proj::Field(_) | Proj::ConstIndex(_)])
                || matches!(
                    rest,
                    [Proj::Downcast(_), Proj::Field(_) | Proj::ConstIndex(_)]
                )
        })
        .collect();
    if out.is_empty() {
        return None;
    }
    let key = |place: &Place| match place.proj.last() {
        Some(&Proj::Field(index)) => {
            // An enum's payloads belong to their own variant, so
            // `Ok`'s field 0 and `Err`'s field 0 are different fields.
            let variant = match place.proj.get(place.proj.len().wrapping_sub(2)) {
                Some(&Proj::Downcast(variant)) => variant + 1,
                _ => 0,
            };
            (variant, 0u32, index)
        }
        Some(&Proj::ConstIndex(index)) => (0, 1, u32::try_from(index).unwrap_or(u32::MAX)),
        _ => (0, 2, 0),
    };
    out.sort_by_key(key);
    Some(out)
}

/// `dest = src` between aggregates of the same shape copies each
/// field's loans, so a field that holds no borrow does not inherit one. A
/// field is matched by its projection, not by position: an enum's `Ok` and
/// `Err` payloads both sit at field 0.
fn copy_fields(
    state: &mut State,
    paths: &MovePaths,
    loans: &Loans,
    dest: &Place,
    src: &Place,
) -> bool {
    if loans.plain.contains(dest) || loans.plain.contains(src) {
        return false;
    }
    let (Some(fields), Some(sources)) = (field_places(paths, dest), field_places(paths, src))
    else {
        return false;
    };
    let key = |place: &Place, from: usize| -> Option<(u32, u32, u32)> {
        let rest = place.proj.get(from..)?;
        let (variant, rest) = match rest {
            [Proj::Downcast(variant), field] => (*variant + 1, std::slice::from_ref(field)),
            _ => (0, rest),
        };
        match rest {
            [Proj::Field(index)] => Some((variant, 0, *index)),
            [Proj::ConstIndex(index)] => {
                Some((variant, 1, u32::try_from(*index).unwrap_or(u32::MAX)))
            }
            _ => None,
        }
    };
    let mut pairs = Vec::with_capacity(sources.len());
    for source in &sources {
        let Some(want) = key(source, src.proj.len()) else {
            return false;
        };
        let Some(field) = fields
            .iter()
            .find(|field| key(field, dest.proj.len()) == Some(want))
        else {
            return false;
        };
        pairs.push((field.clone(), source.clone()));
    }
    let held: Vec<BitSet> = pairs
        .iter()
        .map(|(_, source)| path_loans(paths, loans, state, paths.path_of(source)))
        .collect();
    for source in &sources {
        if let Some(path) = paths.path_of(source) {
            for path in paths.subtree(path) {
                state.remove(&path);
            }
        }
    }
    // What the old value borrowed goes with it.
    if let Some(path) = paths.path_of(dest) {
        for path in paths.subtree(path) {
            state.remove(&path);
        }
    }
    for ((field, _), held) in pairs.iter().zip(&held) {
        let Some(path) = paths.path_of(field) else {
            continue;
        };
        if !held.is_empty() {
            state.insert(path, held.clone());
        }
    }
    true
}

/// Store each of an aggregate's fields' loans under its own path of
/// `dest`, returning whether every field had one. Without that, the union at
/// `dest` is all the state can hold and the caller falls back to `set`.
/// `path_loans` reads a place's descendants too, so the whole still carries
/// the union.
fn set_fields(
    state: &mut State,
    paths: &MovePaths,
    loans: &Loans,
    dest: &Place,
    kind: &AggKind,
    fields: &[BitSet],
) -> bool {
    if loans.plain.contains(dest) {
        return false;
    }
    let Some(root) = paths.path_of(dest) else {
        return false;
    };
    // An enum's field sits behind its variant's `Downcast`; a struct's does
    // not, so try both shapes and keep whichever is a path.
    let downcast = match kind {
        AggKind::Adt(_, variant, _) => Some(Proj::Downcast(*variant)),
        _ => None,
    };
    let mut found = Vec::with_capacity(fields.len());
    for index in 0..fields.len() {
        let proj = match kind {
            AggKind::Array => Proj::ConstIndex(index as u64),
            _ => Proj::Field(index as u32),
        };
        let mut place = dest.clone();
        place.proj.push(proj);
        let with = downcast.map(|downcast| {
            let mut place = dest.clone();
            place.proj.push(downcast);
            place.proj.push(proj);
            place
        });
        match paths
            .path_of(&place)
            .or_else(|| with.as_ref().and_then(|place| paths.path_of(place)))
        {
            Some(path) => found.push(path),
            None => return false,
        }
    }
    for path in paths.subtree(root) {
        state.remove(&path);
    }
    for (&path, field) in found.iter().zip(fields) {
        if !field.is_empty() {
            state.insert(path, field.clone());
        }
    }
    true
}

/// End the loans the assignment at `loc` kills.
fn kill(loans: &Loans, loc: Location, state: &mut State) {
    let Some(killed) = loans.kills.get(&loc) else {
        return;
    };
    state.retain(|_, held| {
        for &index in killed {
            held.remove(index);
        }
        !held.is_empty()
    });
}

/// The longest prefix of `place` that is a move path: the place itself, or
/// what a dereference or index reads through.
fn base_path(paths: &MovePaths, place: &Place) -> Option<MovePathIndex> {
    (0..=place.proj.len()).rev().find_map(|len| {
        paths.path_of(&Place {
            local: place.local,
            proj: place.proj[..len].to_vec(),
        })
    })
}

/// The loans held by `path`, its ancestors and everything below it.
fn path_loans(
    paths: &MovePaths,
    loans: &Loans,
    state: &State,
    path: Option<MovePathIndex>,
) -> BitSet {
    let mut out = BitSet::new(loans.len());
    let Some(path) = path else {
        return out;
    };
    for path in paths.ancestors(path).into_iter().chain(paths.subtree(path)) {
        if let Some(held) = state.get(&path) {
            out.union(held);
        }
    }
    out
}

/// The loans an operand carries.
fn operand_loans(paths: &MovePaths, loans: &Loans, state: &State, operand: &Operand) -> BitSet {
    match operand {
        Operand::Copy(place) | Operand::Move(place) if loans.through_ref.contains(place) => {
            let pointer = path_loans(paths, loans, state, base_path(paths, place));
            let mut out = BitSet::new(loans.len());
            for index in pointer.iter() {
                if let Some(inner) = loans.seed_inner(index) {
                    for &loan in inner {
                        out.insert(loan);
                    }
                    continue;
                }
                let place = &loans.get(index).place;
                let borrowed = path_loans(paths, loans, state, base_path(paths, place));
                let derefs = loans.steps(place);
                out.union(&loans.deref_seeds(&borrowed, derefs));
            }
            // Each further dereference reads what a seed points to.
            let derefs = loans.steps(place);
            loans.deref_seeds(&out, derefs.saturating_sub(1))
        }
        Operand::Copy(place) | Operand::Move(place) if !loans.plain.contains(place) => {
            // A `&'static` value read out of a place borrows nothing
            // shorter than `'static`, whatever the place it was read from.
            if loans.static_reads.contains(place) {
                return BitSet::new(loans.len());
            }
            path_loans(paths, loans, state, base_path(paths, place))
        }
        Operand::Copy(_) | Operand::Move(_) => BitSet::new(loans.len()),
        Operand::Const(_) => BitSet::new(loans.len()),
    }
}

/// The loans stored in the places the loans in `carried` borrow. A place
/// behind a pointer is skipped: what the pointer itself borrows is not
/// stored in its referent.
fn referent_loans(paths: &MovePaths, loans: &Loans, state: &State, carried: &BitSet) -> BitSet {
    let mut out = BitSet::new(loans.len());
    for index in carried.iter() {
        if let Some(inner) = loans.seed_inner(index) {
            for &loan in inner {
                out.insert(loan);
            }
            continue;
        }
        let place = &loans.get(index).place;
        if place.proj.iter().any(|proj| matches!(proj, Proj::Deref)) {
            continue;
        }
        out.union(&path_loans(paths, loans, state, base_path(paths, place)));
    }
    out
}

/// A move consumes the loans its source held.
fn consume(paths: &MovePaths, state: &mut State, operand: &Operand) {
    let Operand::Move(place) = operand else {
        return;
    };
    if let Some(path) = paths.path_of(place) {
        for path in paths.subtree(path) {
            state.remove(&path);
        }
    }
}

/// Move the loans an operand carries into `out`, consuming the source of a
/// move.
fn take_operand(
    paths: &MovePaths,
    loans: &Loans,
    state: &mut State,
    operand: &Operand,
    out: &mut BitSet,
) {
    out.union(&operand_loans(paths, loans, state, operand));
    consume(paths, state, operand);
}

/// Whether `ty` is (a reference to) a closure that takes a borrowing
/// argument and captures a place that may store one: a `&mut` or owned value
/// that may hold a borrow, or a shared one with interior mutability.
fn absorbs(ctxt: &GlobalCtxt<'_>, mut ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
        ty = inner;
    }
    let TyKind::Closure(def, _) = tcx.kind(ty) else {
        return false;
    };
    let Some((_, params, _)) = ctxt.closure_info(def) else {
        return false;
    };
    if !params.iter().any(|&param| may_borrow(tcx, param)) {
        return false;
    }
    let Some(env) = ctxt.closure_env(def) else {
        return false;
    };
    let captures = match tcx.kind(env) {
        TyKind::Tuple(items) => items,
        _ => vec![env],
    };
    captures
        .iter()
        .enumerate()
        .any(|(index, &capture)| match tcx.kind(capture) {
            TyKind::Ref(_, Mutability::Mut, inner) => {
                let others = captures.iter().enumerate().filter(|&(i, _)| i != index);
                let others = others.map(|(_, &ty)| ty).chain(params.iter().copied());
                may_borrow(tcx, inner) && !only_calls(ctxt, inner, others)
            }
            TyKind::Ref(_, Mutability::Not, inner) => {
                may_borrow(tcx, inner) && interior(ctxt, inner)
            }
            _ => may_borrow(tcx, capture),
        })
}

/// Whether `ty` is a closure that a closure holding a `&mut` to it can
/// store no borrow in: its calls store none, and nothing in `others`, the
/// holder's other captures and parameters, may be or make a closure to
/// assign to it.
fn only_calls(ctxt: &GlobalCtxt<'_>, ty: Ty, others: impl Iterator<Item = Ty>) -> bool {
    let tcx = ctxt.tcx();
    if !matches!(tcx.kind_ref(ty), TyKind::Closure(..)) || absorbs(ctxt, ty) {
        return false;
    }
    let mut stack: Vec<Ty> = others.collect();
    while let Some(ty) = stack.pop() {
        if matches!(
            tcx.kind_ref(ty),
            TyKind::Closure(..)
                | TyKind::Opaque(..)
                | TyKind::Dyn(..)
                | TyKind::FnPtr(..)
                | TyKind::Param(..)
                | TyKind::Projection { .. }
                | TyKind::Infer(_)
        ) {
            return false;
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// Per closure aggregate, each capture that is a `&mut` to a type that
/// may hold a borrow, with the other captures whose borrows it may hold.
fn self_stores(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
) -> FxHashMap<Location, Vec<(usize, Vec<usize>)>> {
    let tcx = ctxt.tcx();
    let mut out = FxHashMap::default();
    for block in body.reverse_postorder() {
        for (stmt, statement) in body.block(block).stmts.iter().enumerate() {
            let Stmt::Assign(_, Rvalue::Aggregate(AggKind::Closure(..), operands)) = statement
            else {
                continue;
            };
            if operands.len() < 2 {
                continue;
            }
            let ty_of = |operand: &Operand| match operand {
                Operand::Copy(place) | Operand::Move(place) if place.proj.is_empty() => {
                    Some(body.local(place.local).ty)
                }
                _ => None,
            };
            let mut sinks = Vec::new();
            for (index, operand) in operands.iter().enumerate() {
                let Some(TyKind::Ref(_, Mutability::Mut, inner)) =
                    ty_of(operand).map(|ty| tcx.kind(ty))
                else {
                    continue;
                };
                // A `T` cannot take a local's loan (`OnceCell::set`).
                if !may_borrow(tcx, inner) || holds_no_local(tcx, inner) {
                    continue;
                }
                // An operand whose type is not known counts as a closure.
                let others = operands.iter().enumerate().filter(|&(i, _)| i != index);
                let others: Option<Vec<Ty>> = others.map(|(_, operand)| ty_of(operand)).collect();
                if others.is_some_and(|others| only_calls(ctxt, inner, others.into_iter())) {
                    continue;
                }
                let targets = ref_targets(tcx, inner);
                let sources: Vec<usize> = (operands.iter().enumerate())
                    .filter(|&(other, _)| other != index)
                    .filter(|(_, operand)| {
                        let Some(ty) = ty_of(operand) else {
                            return true;
                        };
                        let TyKind::Ref(_, _, pointee) = tcx.kind(ty) else {
                            return may_borrow(tcx, ty);
                        };
                        may_borrow(tcx, pointee)
                            || targets.as_ref().is_none_or(|targets| {
                                targets
                                    .iter()
                                    .any(|&target| reaches(ctxt, target, pointee, false))
                            })
                    })
                    .map(|(other, _)| other)
                    .collect();
                if !sources.is_empty() {
                    sinks.push((index, sources));
                }
            }
            if !sinks.is_empty() {
                out.insert(Location { block, stmt }, sinks);
            }
        }
    }
    out
}

/// Whether a reference to `target` may be taken into a value of
/// `pointee`. `false` only when no type it is made of (type arguments
/// and fields) can be, or hold, a `target`; anything of this package, open,
/// or without a definition can. A raw pointer reaches anything, but for a
/// closure's stores (`!raw`) only what its type names (a `Vec<i32>` lends no
/// `&str`, `rust_habits` 111).
fn reaches(ctxt: &GlobalCtxt<'_>, target: Ty, pointee: Ty, raw: bool) -> bool {
    let tcx = ctxt.tcx();
    let pkg = ctxt.pkg();
    let std_def = |mut id: DefId| {
        while let Some(parent) = pkg.def(id).parent {
            if pkg.def(parent).parent.is_none() {
                break;
            }
            id = parent;
        }
        pkg.def(id).name.as_str() == "std"
    };
    // A `[T; N]` or `[T]` may be part of a run of `T`s, or one `T`.
    let mut wants = vec![target];
    while let Some(TyKind::Array(item, _) | TyKind::Slice(item)) =
        wants.last().map(|&ty| tcx.kind(ty))
    {
        wants.push(item);
    }
    if matches!(tcx.kind_ref(target), TyKind::Str) {
        wants.push(tcx.intern(TyKind::Uint(UintTy::U8)));
    }
    let byte = |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Uint(UintTy::U8));
    let mut seen = FxHashSet::default();
    let mut stack = vec![pointee];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        if wants.iter().any(|&want| same_shape(tcx, want, ty)) {
            return true;
        }
        match tcx.kind(ty) {
            TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Char
            | TyKind::Unit
            | TyKind::Never
            | TyKind::Const(_)
            | TyKind::FnDef(..) => {}
            // `as_bytes`.
            TyKind::Str => {
                if wants.iter().any(|&want| byte(want)) {
                    return true;
                }
            }
            TyKind::Tuple(items) => stack.extend(items),
            TyKind::Array(item, _) | TyKind::Slice(item) | TyKind::Ref(_, _, item) => {
                stack.push(item);
            }
            TyKind::Ptr(_, item) if !raw => stack.push(item),
            TyKind::Adt(id, substs) if std_def(id) => {
                let Some(adt) = ctxt.adt_def(id) else {
                    return true;
                };
                stack.extend(substs.tys());
                for field in adt.variants.iter().flat_map(|variant| &variant.fields) {
                    stack.push(ctxt.field_ty(field, &substs));
                }
            }
            _ => return true,
        }
    }
    false
}

/// Whether a value of `ty` may change behind a shared reference:
/// by structure, as `frozen`, but a type parameter counts as frozen.
fn interior(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    #[derive(Clone, Copy)]
    struct Interior(bool);
    ctxt.memo(ty, || Interior(find_interior(ctxt, ty))).0
}

/// How many types [`find_interior`] looks at. Only one that holds itself at larger and larger
/// types has as many (`struct E<T>(Option<Box<E<Vec<T>>>>)`). It counts as one that may change,
/// which allows less.
const MAX_TYPES: usize = 1 << 18;

fn find_interior(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let mut seen = FxHashSet::default();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        if seen.len() > MAX_TYPES {
            return true;
        }
        match tcx.kind(ty) {
            TyKind::Ref(..) | TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::FnDef(..) => {}
            TyKind::Tuple(tys) => stack.extend(tys),
            TyKind::Array(ty, _) | TyKind::Slice(ty) => stack.push(ty),
            TyKind::Adt(def, substs) => {
                let pkg = ctxt.pkg();
                let module = pkg
                    .def(def)
                    .parent
                    .map(|parent| pkg.def(parent).name.as_str());
                if matches!(module, Some("cell" | "atomic"))
                    || matches!(module, Some("sync") if tcx.def_name(def).as_str() != "Arc")
                {
                    return true;
                }
                // `Arc<Mutex<_>>`: the pointee is in a type argument.
                stack.extend(substs.tys());
                let Some(adt) = ctxt.adt_def(def) else {
                    continue;
                };
                for variant in &adt.variants {
                    for field in &variant.fields {
                        stack.push(ctxt.field_ty(field, &substs));
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// `held` reaches the closure `place` and every place its loans borrow.
fn absorb(paths: &MovePaths, loans: &Loans, state: &mut State, place: &Place, held: &BitSet) {
    if held.is_empty() {
        return;
    }
    let Some(base) = base_path(paths, place) else {
        return;
    };
    let pointees: Vec<MovePathIndex> = path_loans(paths, loans, state, Some(base))
        .iter()
        .filter_map(|index| base_path(paths, &loans.get(index).place))
        .collect();
    add(paths, loans, state, base, held);
    for path in pointees {
        add(paths, loans, state, path, held);
    }
}

/// Groups of locals of types with interior mutability that may hold a
/// borrow, made from one another by a move, a borrow, an aggregate or a
/// call: their types share one region, so what one stores the others hold.
fn links(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashMap<Local, std::rc::Rc<Vec<Local>>> {
    let tcx = ctxt.tcx();
    let cache: std::cell::RefCell<FxHashMap<Ty, bool>> = std::cell::RefCell::default();
    let shared_ty = |ty: Ty| {
        if let Some(&known) = cache.borrow().get(&ty) {
            return known;
        }
        let mut inner = ty;
        while let TyKind::Ref(_, _, pointee) = tcx.kind(inner) {
            inner = pointee;
        }
        let known = may_borrow(tcx, inner) && interior(ctxt, inner);
        cache.borrow_mut().insert(ty, known);
        known
    };
    let by_local: Vec<bool> = body.locals.iter().map(|decl| shared_ty(decl.ty)).collect();
    if !by_local.iter().any(|&shared| shared) {
        return FxHashMap::default();
    }
    let shared = |place: &Place| {
        if place.proj.is_empty() {
            by_local[place.local.index()]
        } else {
            shared_ty(place.ty(body, ctxt))
        }
    };
    let mut parent: Vec<usize> = (0..body.locals.len()).collect();
    fn find(parent: &mut [usize], mut at: usize) -> usize {
        while parent[at] != at {
            parent[at] = parent[parent[at]];
            at = parent[at];
        }
        at
    }
    let mut any = false;
    let mut union = |a: Local, b: Local| {
        let (a, b) = (find(&mut parent, a.index()), find(&mut parent, b.index()));
        if a != b {
            parent[a] = b;
            any = true;
        }
    };
    fn place_of(operand: &Operand) -> Option<&Place> {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => Some(place),
            Operand::Const(_) => None,
        }
    }
    for block in &body.blocks {
        for statement in &block.stmts {
            let Stmt::Assign(dest, rvalue) = statement else {
                continue;
            };
            let mut link = |source: &Place| {
                if shared(source) {
                    union(dest.local, source.local);
                }
            };
            match rvalue {
                Rvalue::Ref(_, place) => link(place),
                Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => {
                    place_of(operand).into_iter().for_each(&mut link);
                }
                Rvalue::Aggregate(_, operands) => {
                    operands.iter().filter_map(place_of).for_each(&mut link);
                }
                _ => {}
            }
        }
        if let Terminator::Call { args, dest, .. } = &block.term {
            if shared(dest) {
                for source in args.iter().filter_map(place_of) {
                    if shared(source) {
                        union(dest.local, source.local);
                    }
                }
            }
        }
    }
    let mut out = FxHashMap::default();
    if !any {
        return out;
    }
    let mut groups: FxHashMap<usize, Vec<Local>> = FxHashMap::default();
    for index in 0..body.locals.len() {
        let root = find(&mut parent, index);
        groups.entry(root).or_default().push(Local(index as u32));
    }
    for group in groups.into_values().filter(|group| group.len() > 1) {
        let group = std::rc::Rc::new(group);
        for &local in group.iter() {
            out.insert(local, group.clone());
        }
    }
    out
}

/// Add `held` to the loans of `path`.
fn add(paths: &MovePaths, loans: &Loans, state: &mut State, path: MovePathIndex, held: &BitSet) {
    let mut held = held.clone();
    may_hold(paths, loans, path, &mut held);
    let held = &held;
    match state.get_mut(&path) {
        Some(into) => {
            into.union(held);
        }
        None => {
            state.insert(path, held.clone());
        }
    }
}

/// Remove from `held` what the region check says `path` cannot hold.
fn may_hold(paths: &MovePaths, loans: &Loans, path: MovePathIndex, held: &mut BitSet) {
    let local = paths.place(path).local;
    let holds = loans.holds.get().and_then(|all| all.get(local.index()));
    if let Some(Some(holds)) = holds {
        held.intersect(holds);
    }
}

/// Store `held` through the pointer `place` holds: the pointer and every
/// place it mutably borrows take the loans.
fn store_through(
    paths: &MovePaths,
    loans: &Loans,
    state: &mut State,
    place: &Place,
    held: &BitSet,
) {
    if held.is_empty() {
        return;
    }
    let Some(base) = base_path(paths, place) else {
        return;
    };
    let mut pointees: Vec<MovePathIndex> = path_loans(paths, loans, state, Some(base))
        .iter()
        .filter(|&index| loans.get(index).mutable || loans.interior.contains(&index))
        .filter_map(|index| base_path(paths, &loans.get(index).place))
        .collect();
    // On through a guard (`RefMut`) to the cell it borrows.
    let mut next = 0;
    while next < pointees.len() {
        let path = pointees[next];
        next += 1;
        for index in path_loans(paths, loans, state, Some(path)).iter() {
            if !loans.get(index).mutable && !loans.interior.contains(&index) {
                continue;
            }
            if let Some(cell) = base_path(paths, &loans.get(index).place) {
                if !pointees.contains(&cell) && cell != base {
                    pointees.push(cell);
                }
            }
        }
    }
    // And to every value sharing the target's regions.
    if !loans.links.is_empty() {
        for path in std::iter::once(base).chain(pointees.clone()) {
            let Some(group) = loans.links.get(&paths.place(path).local) else {
                continue;
            };
            for &local in group.iter() {
                if let Some(root) = paths.root(local) {
                    if root != base && !pointees.contains(&root) {
                        pointees.push(root);
                    }
                }
            }
        }
    }
    add(paths, loans, state, base, held);
    for path in pointees {
        add(paths, loans, state, path, held);
    }
}

/// Write `held` into `place`, dropping whatever the place held before. A
/// write through a dereference or an index stores into what is behind it.
fn set(state: &mut State, paths: &MovePaths, loans: &Loans, place: &Place, mut held: BitSet) {
    if loans.plain.contains(place) {
        held = BitSet::new(loans.len());
    }
    let Some(path) = paths.path_of(place) else {
        store_through(paths, loans, state, place, &held);
        return;
    };
    may_hold(paths, loans, path, &mut held);
    for path in paths.subtree(path) {
        state.remove(&path);
    }
    if !held.is_empty() {
        state.insert(path, held);
    }
}

struct LoanChecker<'a, 'pkg> {
    body: &'a Body,
    ctxt: &'a GlobalCtxt<'pkg>,
    paths: &'a MovePaths,
    loans: &'a Loans,
    live: &'a Liveness,
    before: &'a Vec<Vec<State>>,
    /// Arguments that hold a `&mut`: what they take outlives the body.
    escaping: Vec<Local>,
    /// Loans already reported as outliving their local.
    reported: Vec<u32>,
    /// Signature regions already reported.
    regions: Vec<crate::universal::Key>,
    /// two-phase borrows reported at their reservation.
    reserved_reported: Vec<u32>,
    /// A region-only loan's report waits for the closure holding it.
    deferred: Vec<Diagnostic>,
    owner: Option<DefId>,
    /// The closure whose body this is.
    closure: Option<DefId>,
    nll: Option<crate::regions::Solved>,
    unwinding: &'a Unwinding,
    /// What `LoanChecker::suspects` found, once asked.
    suspects: Option<FxHashMap<Local, BitSet>>,
    /// Per move path, whether a drop of its type may read a borrow, once asked.
    drop_paths: std::cell::RefCell<FxHashMap<MovePathIndex, bool>>,
    sink: ErrorSink,
}

/// Where the named lifetime `key` of `def` is declared.
fn lifetime_span(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    key: crate::universal::Key,
) -> Option<shiba_span::Span> {
    let crate::universal::Key::Named(index) = key else {
        return None;
    };
    let pkg = ctxt.pkg();
    let mut current = Some(def);
    while let Some(id) = current {
        let parent = pkg.scope_parent(id);
        let generics = match pkg.item(id) {
            Some(shiba_hir::ItemKind::Fn(sig)) => Some(&sig.generics),
            Some(shiba_hir::ItemKind::Impl(imp)) => Some(&imp.generics),
            _ => None,
        };
        if let Some(own) = index.checked_sub(ctxt.lifetimes_above(parent)) {
            return generics?
                .lifetimes
                .get(own as usize)
                .map(|lifetime| lifetime.span);
        }
        current = parent;
    }
    None
}

/// `place` with each `*box` spelled `*box.0`, as field access lowers it.
fn box_pointer(body: &Body, ctxt: &GlobalCtxt<'_>, place: &Place) -> Place {
    let tcx = ctxt.tcx();
    let mut out = Place {
        local: place.local,
        proj: Vec::with_capacity(place.proj.len()),
    };
    for proj in &place.proj {
        if matches!(proj, Proj::Deref)
            && matches!(tcx.kind(out.ty(body, ctxt)), TyKind::Adt(id, _) if tcx.def_name(id).as_str() == "Box")
        {
            out.proj.push(Proj::Field(0));
        }
        out.proj.push(*proj);
    }
    out
}

/// Whether an access of `place` reaches a shallow borrow of `borrowed`: it
/// is the place or a prefix of it.
fn shallow_overlaps(place: &Place, borrowed: &Place) -> bool {
    place.local == borrowed.local && proj_prefix(&borrowed.proj, &place.proj)
}

/// Whether `prefix` is a prefix of `proj`, where a runtime index matches
/// every index of the same array, as in Rust.
fn proj_prefix(proj: &[Proj], prefix: &[Proj]) -> bool {
    prefix.len() <= proj.len()
        && proj.iter().zip(prefix).all(|(a, b)| {
            a == b
                || matches!(
                    (a, b),
                    (Proj::Index(_), Proj::Index(_) | Proj::ConstIndex(_))
                        | (Proj::ConstIndex(_), Proj::Index(_))
                )
        })
}

/// Whether two places overlap. A dereference matches only the same
/// dereference: what a reference points to is not tracked in v0.1, so
/// `*p` and `*q` never conflict even when they alias. `*box` and
/// `*box.0` are the same place.
fn overlaps(body: &Body, ctxt: &GlobalCtxt<'_>, a: &Place, b: &Place) -> bool {
    let prefix =
        |a: &Place, b: &Place| proj_prefix(&a.proj, &b.proj) || proj_prefix(&b.proj, &a.proj);
    if a.local != b.local {
        return false;
    }
    if prefix(a, b) {
        return true;
    }
    let derefs = |p: &Place| p.proj.contains(&Proj::Deref);
    (derefs(a) || derefs(b)) && prefix(&box_pointer(body, ctxt, a), &box_pointer(body, ctxt, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(local: u32, proj: Vec<Proj>) -> Place {
        Place {
            local: Local(local),
            proj,
        }
    }

    #[test]
    fn proj_prefix_matches_fields_and_runtime_indices() {
        let field = [Proj::Field(0)];
        let indexed = [Proj::Index(Local(3))];
        let const_indexed = [Proj::ConstIndex(2)];
        // A prefix of the same projection, including the whole place.
        assert!(proj_prefix(&field, &field));
        assert!(proj_prefix(&field, &[]));
        // The longer projection is not a prefix of the shorter one.
        assert!(!proj_prefix(&[], &field));
        // A runtime index matches a constant index and vice versa (Rust's
        // `proj_prefix` rules), as both name an element of the array.
        assert!(proj_prefix(&indexed, &const_indexed));
        assert!(proj_prefix(&const_indexed, &indexed));
        // Different fields or lengths do not match.
        assert!(!proj_prefix(&[Proj::Field(0)], &[Proj::Field(1)]));
        assert!(!proj_prefix(
            &[Proj::Field(0)],
            &[Proj::Field(0), Proj::Field(1)]
        ));
        // A constant index only matches the same constant.
        assert!(!proj_prefix(&[Proj::ConstIndex(1)], &[Proj::ConstIndex(2)]));
    }

    #[test]
    fn shallow_overlap_is_a_prefix_of_the_same_local() {
        let borrowed = place(1, vec![Proj::Field(0)]);
        // The borrowed place itself and its prefixes reach it.
        assert!(shallow_overlaps(&place(1, vec![Proj::Field(0)]), &borrowed));
        assert!(shallow_overlaps(&place(1, vec![]), &borrowed));
        // A field below it does not: a shallow borrow covers only the
        // place and its prefixes.
        assert!(!shallow_overlaps(
            &place(1, vec![Proj::Field(0), Proj::Field(1)]),
            &borrowed
        ));
        // Another field or another local is unrelated.
        assert!(!shallow_overlaps(
            &place(1, vec![Proj::Field(2)]),
            &borrowed
        ));
        assert!(!shallow_overlaps(
            &place(2, vec![Proj::Field(0)]),
            &borrowed
        ));
    }

    #[test]
    fn operand_place_reads_copy_and_move_only() {
        let p = place(4, vec![Proj::Field(3)]);
        assert_eq!(
            operand_place(&Operand::Copy(p.clone())).map(|q| (q.local, q.proj.clone())),
            Some((Local(4), vec![Proj::Field(3)]))
        );
        assert_eq!(
            operand_place(&Operand::Move(p.clone())).map(|q| (q.local, q.proj.clone())),
            Some((Local(4), vec![Proj::Field(3)]))
        );
        // A place with no projection is still a place.
        assert_eq!(
            operand_place(&Operand::Move(place(0, vec![]))).map(|q| q.local),
            Some(Local(0))
        );
    }
}
