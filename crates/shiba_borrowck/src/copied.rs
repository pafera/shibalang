//! What `copied`/`cloned` iterators yield holds what the elements do,
//! not the borrow of the slice they are in.

use rustc_hash::FxHashMap;
use shiba_ast::Mutability;
use shiba_sir::{AggKind, Body, ConstKind, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator};
use shiba_typeck::GlobalCtxt;
use shiba_types::{Folder, Region, Ty, TyCtxt, TyKind};

use crate::dataflow::Location;
use crate::loans::{names_static, Loan};
use crate::universal::Universal;

/// Adapters that yield their receiver's items.
const SAME: &[&str] = &[
    "into_iter",
    "rev",
    "skip",
    "take",
    "step_by",
    "fuse",
    "filter",
    "take_while",
    "skip_while",
];

/// Methods whose result is made of the receiver's items.
const TAKES: &[&str] = &[
    "next",
    "next_back",
    "last",
    "nth",
    "max",
    "min",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "find",
    "collect",
];

/// The same where the closure captures nothing and a first value is constant.
const FOLDS: &[&str] = &["fold", "reduce"];

enum Def<'a> {
    Assign(Location, &'a Rvalue),
    Call(&'a Operand, &'a [Operand]),
}

struct Chains<'a, 'pkg> {
    body: &'a Body,
    ctxt: &'a GlobalCtxt<'pkg>,
    /// Each local written once, as a whole.
    defs: FxHashMap<Local, Option<Def<'a>>>,
    /// Locals borrowed mutably, or written in part, but by a `next`.
    touched: Vec<Local>,
}

/// Per call, the loans its result does not hold.
pub(crate) fn unheld(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    loans: &[Loan],
    (universal, first): (Option<&Universal>, usize),
) -> FxHashMap<Location, Vec<u32>> {
    let mut out = FxHashMap::default();
    let mut chains: Option<Chains<'_, '_>> = None;
    for block in body.reverse_postorder() {
        let Terminator::Call {
            func, args, dest, ..
        } = &body.block(block).term
        else {
            continue;
        };
        let Some(name) = method(ctxt, func) else {
            continue;
        };
        let folds = FOLDS.contains(&name);
        if !folds && !TAKES.contains(&name) {
            continue;
        }
        let chains = chains.get_or_insert_with(|| Chains::new(body, ctxt));
        if folds && !args.iter().skip(1).all(|arg| chains.constant(arg)) {
            continue;
        }
        let Some((root, elem)) = chains.root(args.first()) else {
            continue;
        };
        let ty = dest.ty(body, ctxt);
        // A `'static` here may be a shorter item's.
        if names_static(ctxt.tcx(), ty) || names_static(ctxt.tcx(), elem) {
            continue;
        }
        if !made_of(ctxt, ty, elem) {
            continue;
        }
        let held: Vec<u32> = match root {
            Root::Borrow(loc) => loans
                .iter()
                .enumerate()
                .filter(|(_, loan)| loan.origin == loc && !loan.mutable)
                // A seed's origin is the entry.
                .filter(|(index, _)| *index < first)
                .map(|(index, _)| index as u32)
                .collect(),
            Root::Param(local, pointee) => universal
                .into_iter()
                .flat_map(|universal| {
                    universal
                        .seeds
                        .iter()
                        .enumerate()
                        .filter(|(_, seed)| {
                            seed.input + 1 == local.index() && seed.pointee == Some(pointee)
                        })
                        .map(|(index, _)| universal.first + index as u32)
                })
                .collect(),
        };
        if !held.is_empty() {
            out.insert(Location::terminator(body, block), held);
        }
    }
    out
}

/// The borrow a chain iterates.
enum Root {
    /// A `&` of a local made here.
    Borrow(Location),
    /// An argument, a `&` of this type.
    Param(Local, Ty),
}

impl<'a, 'pkg> Chains<'a, 'pkg> {
    fn new(body: &'a Body, ctxt: &'a GlobalCtxt<'pkg>) -> Self {
        let mut defs: FxHashMap<Local, Option<Def<'a>>> = FxHashMap::default();
        let mut touched = Vec::new();
        let mut borrows: FxHashMap<Local, Local> = FxHashMap::default();
        let mut write = |dest: &Place, def: Def<'a>, touched: &mut Vec<Local>| {
            if dest.proj.is_empty() {
                let again = defs.contains_key(&dest.local);
                defs.insert(dest.local, (!again).then_some(def));
            } else {
                touched.push(dest.local);
            }
        };
        for block in body.reverse_postorder() {
            for (stmt, value) in body.block(block).stmts.iter().enumerate() {
                let Stmt::Assign(dest, rvalue) = value else {
                    continue;
                };
                write(
                    dest,
                    Def::Assign(Location { block, stmt }, rvalue),
                    &mut touched,
                );
                match rvalue {
                    Rvalue::Ref(Mutability::Mut, place) => {
                        if dest.proj.is_empty() && place.proj.is_empty() {
                            borrows.insert(dest.local, place.local);
                        } else {
                            touched.push(place.local);
                            touched.extend(borrows.get(&place.local));
                        }
                    }
                    Rvalue::AddrOf(_, place) => {
                        touched.push(place.local);
                        touched.extend(borrows.get(&place.local));
                    }
                    Rvalue::Use(operand) => touched.extend(borrows_used(&borrows, operand)),
                    Rvalue::Aggregate(_, operands) => {
                        for operand in operands {
                            touched.extend(borrows_used(&borrows, operand));
                        }
                    }
                    Rvalue::Cast(_, operand, _) => touched.extend(borrows_used(&borrows, operand)),
                    _ => {}
                }
            }
            if let Terminator::Call {
                func, args, dest, ..
            } = &body.block(block).term
            {
                write(dest, Def::Call(func, args), &mut touched);
                let next = method(ctxt, func)
                    .is_some_and(|name| TAKES.contains(&name) || FOLDS.contains(&name));
                for arg in &args[usize::from(next).min(args.len())..] {
                    touched.extend(borrows_used(&borrows, arg));
                }
            }
        }
        Chains {
            body,
            ctxt,
            defs,
            touched,
        }
    }

    /// What the iterator `receiver` of the method `name` iterates, and the
    /// element type, when it yields copies of them.
    fn root(&self, receiver: Option<&Operand>) -> Option<(Root, Ty)> {
        let mut local = whole(receiver?)?;
        if let Some(Def::Assign(_, Rvalue::Ref(Mutability::Mut, place))) = self.def(local) {
            local = place.proj.is_empty().then_some(place.local)?;
        }
        let mut copied = false;
        for _ in 0..32 {
            if self.touched.contains(&local) {
                return None;
            }
            match self.def(local)? {
                Def::Assign(_, Rvalue::Use(operand)) => local = whole(operand)?,
                Def::Call(func, args) => {
                    let name = method(self.ctxt, func)?;
                    let receiver = args.first()?;
                    if name == "iter" && copied {
                        return self.slice(receiver);
                    }
                    if matches!(name, "copied" | "cloned") && !copied {
                        copied = true;
                    } else if !SAME.contains(&name) {
                        return None;
                    }
                    local = whole(receiver)?;
                }
                Def::Assign(..) => return None,
            }
        }
        None
    }

    /// The borrow `operand`, a `&` of a slice, array or `Vec`, is.
    fn slice(&self, operand: &Operand) -> Option<(Root, Ty)> {
        let tcx = self.ctxt.tcx();
        let mut local = whole(operand)?;
        let TyKind::Ref(_, Mutability::Not, held) = tcx.kind(self.body.local(local).ty) else {
            return None;
        };
        let elem = match tcx.kind(held) {
            TyKind::Slice(elem) | TyKind::Array(elem, _) => elem,
            TyKind::Adt(_, substs) if is_std(self.ctxt, held, &["Vec"]) => substs.ty(0)?,
            _ => return None,
        };
        for _ in 0..32 {
            if self.touched.contains(&local) {
                return None;
            }
            if local.index() >= 1 && local.index() <= self.body.arg_count {
                let TyKind::Ref(_, Mutability::Not, pointee) = tcx.kind(self.body.local(local).ty)
                else {
                    return None;
                };
                return (!self.defs.contains_key(&local))
                    .then_some((Root::Param(local, pointee), elem));
            }
            match self.def(local)? {
                Def::Assign(_, Rvalue::Use(operand) | Rvalue::Cast(_, operand, _)) => {
                    local = whole(operand)?;
                }
                Def::Assign(loc, Rvalue::Ref(Mutability::Not, place)) => {
                    match place.proj.split_first() {
                        Some((Proj::Deref, rest))
                            if rest.iter().all(|proj| matches!(proj, Proj::Field(..))) =>
                        {
                            local = place.local;
                        }
                        _ if !place.proj.contains(&Proj::Deref) => {
                            return Some((Root::Borrow(*loc), elem))
                        }
                        _ => return None,
                    }
                }
                // `Vec` to slice.
                Def::Call(func, args)
                    if matches!(method(self.ctxt, func), Some("deref" | "as_slice")) =>
                {
                    let next = whole(args.first()?)?;
                    let TyKind::Ref(_, _, inner) = tcx.kind(self.body.local(next).ty) else {
                        return None;
                    };
                    if !is_std(self.ctxt, inner, &["Vec"]) {
                        return None;
                    }
                    local = next;
                }
                _ => return None,
            }
        }
        None
    }

    /// Whether `operand` is a constant or a closure that captures nothing.
    fn constant(&self, operand: &Operand) -> bool {
        let Some(local) = whole(operand) else {
            return matches!(operand, Operand::Const(_));
        };
        match self.def(local) {
            Some(Def::Assign(_, Rvalue::Use(operand) | Rvalue::Cast(_, operand, _))) => {
                matches!(operand, Operand::Const(_))
            }
            Some(Def::Assign(_, Rvalue::Aggregate(AggKind::Closure(..), captures))) => {
                captures.is_empty()
            }
            _ => false,
        }
    }

    fn def(&self, local: Local) -> Option<&Def<'a>> {
        self.defs.get(&local)?.as_ref()
    }
}

fn whole(operand: &Operand) -> Option<Local> {
    match operand {
        Operand::Copy(place) | Operand::Move(place) if place.proj.is_empty() => Some(place.local),
        _ => None,
    }
}

fn borrows_used(borrows: &FxHashMap<Local, Local>, operand: &Operand) -> Option<Local> {
    match operand {
        Operand::Copy(place) | Operand::Move(place) => borrows.get(&place.local).copied(),
        Operand::Const(_) => None,
    }
}

/// The name of the std function `func` calls.
fn method(ctxt: &GlobalCtxt<'_>, func: &Operand) -> Option<&'static str> {
    let Operand::Const(constant) = func else {
        return None;
    };
    let ConstKind::FnItem(def, _) = &constant.kind else {
        return None;
    };
    shiba_typeck::in_std(ctxt, *def).then(|| ctxt.tcx().def_name(*def).as_str())
}

fn is_std(ctxt: &GlobalCtxt<'_>, ty: Ty, names: &[&str]) -> bool {
    matches!(ctxt.tcx().kind(ty), TyKind::Adt(def, _)
        if shiba_typeck::in_std(ctxt, def)
            && names.contains(&ctxt.tcx().def_name(def).as_str()))
}

/// Whether all `ty` borrows is in parts of type `elem`.
fn made_of(ctxt: &GlobalCtxt<'_>, ty: Ty, elem: Ty) -> bool {
    struct Erase;
    impl Folder for Erase {
        fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
            Region::Erased
        }
    }
    let tcx = ctxt.tcx();
    if Erase.fold_ty(tcx, ty) == Erase.fold_ty(tcx, elem) {
        return true;
    }
    match tcx.kind(ty) {
        TyKind::Adt(_, substs) if is_std(ctxt, ty, &["Option", "Vec"]) => {
            substs.tys().all(|ty| made_of(ctxt, ty, elem))
        }
        _ => false,
    }
}
