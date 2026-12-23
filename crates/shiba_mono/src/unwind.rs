//! Which instances a panic may unwind out of.
//!
//! A body may unwind when it can reach a panic: an `Assert` (an overflow
//! check only while `overflow_checks` holds), a C function that unwinds
//! ([`c_may_unwind`]), a call through a pointer or a `dyn` method, or a
//! callee or drop glue that may. The rest of the call graph is a least
//! fixpoint over the reversed edges, which is what an SCC condensation
//! computes: a cycle is non-panicking unless something in it panics.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_borrowck::{drop_method, needs_drop};
use shiba_hir::DefId;
use shiba_sir::{Body, ConstKind, Operand, Proj, Rvalue, Stmt, Terminator};
use shiba_typeck::{AdtKind, GlobalCtxt};
use shiba_types::{Substs, Ty, TyKind};

use crate::Instance;

/// Whether a panic may unwind out of the C function `symbol`: the runtime's
/// panic entry points and the calls that run Shiba code on this thread. Any
/// other C function never unwinds: a panic leaving a user `extern "c"`
/// function it calls back aborts.
#[must_use]
pub fn c_may_unwind(symbol: &str) -> bool {
    (symbol.starts_with("shiba_rt_panic") && symbol != "shiba_rt_panic_cannot_unwind")
        || matches!(symbol, "shiba_rt_thread_contain" | "shiba_rt_catch")
}

/// A callee: a function at its type arguments, or a type's drop glue.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Callee {
    Fn(DefId, Substs),
    Glue(Ty),
}

/// What one instance's code may unwind through.
enum Node {
    /// Unwinds whatever its callees do.
    Edges(Vec<Callee>),
    /// May unwind by itself, for the reason given.
    Root(&'static str),
}

/// The result: per symbol (instances and the drop glue they reach), whether
/// a panic may unwind out of it, and what its code was decided from.
#[derive(Debug, Default)]
pub struct Unwinds {
    may: FxHashMap<String, bool>,
    /// Per symbol, its callees' symbols (its code invokes or calls them).
    callees: FxHashMap<String, Vec<String>>,
    /// Per symbol that may unwind, its reason or the callee it unwinds from.
    why: FxHashMap<String, Result<&'static str, String>>,
    /// The digests an earlier build stored, for symbols not analysed here.
    stored: FxHashMap<String, u64>,
}

impl Unwinds {
    /// Whether a panic may unwind out of `symbol`; one not analysed may.
    #[must_use]
    pub fn may(&self, symbol: &str) -> bool {
        self.may.get(symbol).copied().unwrap_or(true)
    }

    /// Whether `symbol` was analysed (here or by the build `self` was read from).
    #[must_use]
    pub fn knows(&self, symbol: &str) -> bool {
        self.may.contains_key(symbol)
    }

    /// What `symbol`'s code depends on: its own verdict and its callees',
    /// in order. An incremental key holds it, so a callee that starts to
    /// panic changes its callers' keys.
    #[must_use]
    pub fn digest(&self, symbol: &str) -> u64 {
        if !self.callees.contains_key(symbol) {
            if let Some(&digest) = self.stored.get(symbol) {
                return digest;
            }
        }
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut eat = |bytes: &[u8]| {
            for byte in bytes {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        eat(&[u8::from(self.may(symbol))]);
        for callee in self.callees.get(symbol).into_iter().flatten() {
            eat(callee.as_bytes());
            eat(&[0xff, u8::from(self.may(callee))]);
        }
        hash
    }

    /// Why `symbol` may unwind: the chain of callees down to a reason.
    #[must_use]
    pub fn why(&self, symbol: &str) -> Vec<String> {
        let mut chain = vec![symbol.to_string()];
        let mut at = symbol;
        while let Some(because) = self.why.get(at) {
            match because {
                Ok(reason) => {
                    chain.push((*reason).to_string());
                    break;
                }
                Err(callee) if chain.len() < 64 => {
                    chain.push(callee.clone());
                    at = callee;
                }
                Err(_) => break,
            }
        }
        chain
    }

    /// What an incremental build keeps: per symbol its verdict and digest.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut lines: Vec<String> = self
            .may
            .keys()
            .map(|symbol| {
                format!(
                    "{symbol}\t{}\t{:016x}",
                    u8::from(self.may(symbol)),
                    self.digest(symbol)
                )
            })
            .collect();
        lines.sort_unstable();
        lines.join("\n")
    }

    /// Read what [`Unwinds::to_text`] wrote: verdicts and digests.
    #[must_use]
    pub fn from_text(text: &str) -> Option<Unwinds> {
        let mut unwinds = Unwinds::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let mut parts = line.rsplitn(3, '\t');
            let digest = u64::from_str_radix(parts.next()?, 16).ok()?;
            let may = match parts.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            let symbol = parts.next()?.to_string();
            unwinds.may.insert(symbol.clone(), may);
            unwinds.stored.insert(symbol, digest);
        }
        Some(unwinds)
    }

    /// Fold `other`'s verdicts and callees in, `other` winning.
    pub fn merge(&mut self, other: Unwinds) {
        self.may.extend(other.may);
        self.callees.extend(other.callees);
        self.why.extend(other.why);
        self.stored.extend(other.stored);
    }

    /// How many analysed symbols cannot unwind, of how many.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.may.values().filter(|may| !**may).count(),
            self.may.len(),
        )
    }
}

/// Which of `instances` (with `symbols`, in order) and the drop glue they
/// reach a panic may unwind out of. A callee not among them is looked up in
/// `known` (what an earlier build found), else assumed to unwind.
#[must_use]
pub fn may_unwind(
    ctxt: &GlobalCtxt<'_>,
    package: &str,
    instances: &[Instance],
    symbols: &[String],
    overflow_checks: bool,
    known: Option<&Unwinds>,
) -> Unwinds {
    let mut names: Vec<String> = Vec::with_capacity(instances.len());
    let mut by_symbol: FxHashMap<String, usize> = FxHashMap::default();
    let mut by_key: FxHashMap<Callee, usize> = FxHashMap::default();
    let mut nodes: Vec<Node> = Vec::with_capacity(instances.len());
    for (instance, symbol) in instances.iter().zip(symbols) {
        if by_symbol.contains_key(symbol) {
            continue;
        }
        let at = names.len();
        by_symbol.insert(symbol.clone(), at);
        names.push(symbol.clone());
        match instance {
            Instance::Fn { def, substs, .. } => {
                by_key.insert(Callee::Fn(*def, substs.clone()), at);
            }
            Instance::DropGlue(ty) => {
                by_key.insert(Callee::Glue(*ty), at);
            }
            Instance::Vtable(..) => {}
        }
        nodes.push(match instance {
            // Its landing pad aborts.
            Instance::Fn { def, .. } if crate::cannot_unwind(ctxt, *def) => Node::Edges(Vec::new()),
            Instance::Fn { body, .. } => body_node(ctxt, body, overflow_checks),
            Instance::DropGlue(ty) => Node::Edges(glue_edges(ctxt, *ty)),
            Instance::Vtable(..) => Node::Edges(Vec::new()),
        });
    }
    // Each edge's node, by key, then by symbol (two keys may name one
    // symbol); glue a body drops through that mono did not list is added.
    // A callee in neither is `Err` with its symbol.
    let mut resolved: Vec<Vec<Result<usize, String>>> = Vec::with_capacity(nodes.len());
    let mut at = 0;
    while at < nodes.len() {
        let edges = match &nodes[at] {
            Node::Edges(edges) => edges.clone(),
            Node::Root(_) => Vec::new(),
        };
        let mut found = Vec::with_capacity(edges.len());
        for callee in edges {
            if let Some(&node) = by_key.get(&callee) {
                found.push(Ok(node));
                continue;
            }
            let symbol = match &callee {
                Callee::Fn(def, substs) => crate::symbol(ctxt, package, *def, substs),
                Callee::Glue(ty) => Instance::DropGlue(*ty).symbol(ctxt, package),
            };
            let node = match (by_symbol.get(&symbol), &callee) {
                (Some(&node), _) => node,
                (None, Callee::Glue(ty)) => {
                    let node = names.len();
                    by_symbol.insert(symbol.clone(), node);
                    names.push(symbol);
                    nodes.push(Node::Edges(glue_edges(ctxt, *ty)));
                    node
                }
                (None, Callee::Fn(..)) => {
                    found.push(Err(symbol));
                    continue;
                }
            };
            by_key.insert(callee, node);
            found.push(Ok(node));
        }
        resolved.push(found);
        at += 1;
    }
    let mut may = vec![false; nodes.len()];
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut callees: FxHashMap<String, Vec<String>> = FxHashMap::default();
    let mut work = Vec::new();
    let mut because: Vec<Option<Result<usize, &'static str>>> = vec![None; nodes.len()];
    for (at, node) in nodes.iter().enumerate() {
        match node {
            Node::Root(reason) => {
                callees.insert(names[at].clone(), Vec::new());
                because[at] = Some(Err(*reason));
                may[at] = true;
                work.push(at);
                continue;
            }
            Node::Edges(_) => {}
        }
        let mut named = Vec::with_capacity(resolved[at].len());
        for callee in &resolved[at] {
            match callee {
                Ok(callee) => {
                    callers[*callee].push(at);
                    named.push(names[*callee].clone());
                }
                Err(symbol) => {
                    let quiet = known.is_some_and(|known| known.may.get(symbol) == Some(&false));
                    // Not in this build: assume it may.
                    if !quiet && !may[at] {
                        because[at] = Some(Err("a callee not in this build"));
                        may[at] = true;
                        work.push(at);
                    }
                    named.push(symbol.clone());
                }
            }
        }
        callees.insert(names[at].clone(), named);
    }
    while let Some(at) = work.pop() {
        for &caller in &callers[at] {
            if !may[caller] {
                because[caller] = Some(Ok(at));
                may[caller] = true;
                work.push(caller);
            }
        }
    }
    let why = names
        .iter()
        .zip(because)
        .filter_map(|(name, because)| {
            let because = match because? {
                Ok(callee) => Err(names[callee].clone()),
                Err(reason) => Ok(reason),
            };
            Some((name.clone(), because))
        })
        .collect();
    let mut may: FxHashMap<String, bool> = names.into_iter().zip(may).collect();
    // The callees `known` answered for, so a digest reads them.
    if let Some(known) = known {
        for callee in callees.values().flatten() {
            if !may.contains_key(callee) {
                if let Some(&value) = known.may.get(callee) {
                    may.insert(callee.clone(), value);
                }
            }
        }
    }
    Unwinds {
        may,
        callees,
        why,
        stored: FxHashMap::default(),
    }
}

/// A body's callees, or `Root` when it may unwind by itself.
fn body_node(ctxt: &GlobalCtxt<'_>, body: &Body, overflow_checks: bool) -> Node {
    // The constant each local is assigned, as codegen finds a callee.
    let mut consts: FxHashMap<u32, &ConstKind> = FxHashMap::default();
    let mut checked: FxHashSet<u32> = FxHashSet::default();
    let mut overflow: FxHashSet<u32> = FxHashSet::default();
    for stmt in body.blocks.iter().flat_map(|block| &block.stmts) {
        let Stmt::Assign(place, value) = stmt else {
            continue;
        };
        if !place.proj.is_empty() {
            continue;
        }
        match value {
            Rvalue::Use(Operand::Const(constant)) => {
                consts.entry(place.local.0).or_insert(&constant.kind);
            }
            Rvalue::CheckedBinOp(..) => {
                checked.insert(place.local.0);
            }
            _ => {}
        }
    }
    if !overflow_checks {
        // `overflow = move temp.1` of a `CheckedBinOp`: always `false`.
        for stmt in body.blocks.iter().flat_map(|block| &block.stmts) {
            if let Stmt::Assign(place, Rvalue::Use(Operand::Move(from) | Operand::Copy(from))) =
                stmt
            {
                if place.proj.is_empty()
                    && checked.contains(&from.local.0)
                    && matches!(from.proj[..], [Proj::Field(1)])
                {
                    overflow.insert(place.local.0);
                }
            }
        }
    }
    let local_of = |operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) if place.proj.is_empty() => Some(place.local.0),
        _ => None,
    };
    let mut edges = Vec::new();
    for block in &body.blocks {
        match &block.term {
            Terminator::Assert { cond, expected, .. } => {
                let folded = !*expected && local_of(cond).is_some_and(|l| overflow.contains(&l));
                if !folded {
                    return Node::Root("an assertion");
                }
            }
            Terminator::Call { func, .. } => {
                let kind = match func {
                    Operand::Const(constant) => Some(&constant.kind),
                    _ => local_of(func).and_then(|l| consts.get(&l).copied()),
                };
                let Some(ConstKind::FnItem(def, substs)) = kind else {
                    // A `dyn` method or a function pointer.
                    return Node::Root("an indirect call");
                };
                let data = ctxt.pkg().def(*def);
                let intrinsic = ctxt
                    .fn_sig(*def)
                    .and_then(|sig| sig.abi)
                    .is_some_and(|abi| abi.as_str() == "shiba-intrinsic");
                if intrinsic {
                    if data.name.as_str() == "drop_in_place" {
                        let Some(ty) = substs.ty(0) else {
                            return Node::Root("an untyped drop");
                        };
                        match ctxt.tcx().kind(ty) {
                            TyKind::Dyn(..) | TyKind::Slice(_) | TyKind::Str => {
                                return Node::Root("a `dyn` drop");
                            }
                            _ if needs_drop(ctxt, ty) => {
                                edges.push(Callee::Glue(ty));
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                if data.kind == shiba_hir::DefKind::ExternFn {
                    if c_may_unwind(&crate::symbol(ctxt, "", *def, substs)) {
                        return Node::Root("a runtime panic");
                    }
                    continue;
                }
                edges.push(Callee::Fn(*def, substs.clone()));
            }
            Terminator::Drop { place, .. } => {
                let ty = place.ty(body, ctxt);
                if needs_drop(ctxt, ty) {
                    edges.push(Callee::Glue(ty));
                }
            }
            Terminator::Goto(_)
            | Terminator::SwitchInt(..)
            | Terminator::Return
            | Terminator::Unreachable => {}
        }
    }
    Node::Edges(edges)
}

/// The `Drop::drop` methods `ty`'s glue calls, as backends walk it.
fn glue_edges(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Vec<Callee> {
    let mut edges = Vec::new();
    let mut seen = FxHashSet::default();
    walk(ctxt, ty, &mut seen, &mut edges);
    edges
}

fn walk(ctxt: &GlobalCtxt<'_>, ty: Ty, seen: &mut FxHashSet<Ty>, edges: &mut Vec<Callee>) {
    if !seen.insert(ty) || !needs_drop(ctxt, ty) {
        return;
    }
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Adt(def, substs) => {
            if let Some(method) = drop_method(ctxt, def) {
                edges.push(Callee::Fn(method, substs.clone()));
            }
            let Some(adt) = ctxt.adt_def(def) else {
                return;
            };
            let variants = match adt.kind {
                AdtKind::Struct(_) => &adt.variants[..adt.variants.len().min(1)],
                AdtKind::Enum => &adt.variants[..],
            };
            for variant in variants {
                for field in &variant.fields {
                    walk(ctxt, ctxt.field_ty(field, &substs), seen, edges);
                }
            }
        }
        TyKind::Tuple(items) => {
            for item in items.iter().copied() {
                walk(ctxt, item, seen, edges);
            }
        }
        TyKind::Array(inner, _) => walk(ctxt, inner, seen, edges),
        TyKind::Closure(_, substs) => {
            if let Some(env) = substs.ty(0) {
                walk(ctxt, env, seen, edges);
            }
        }
        _ => {}
    }
}
