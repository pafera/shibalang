//! Exhaustiveness and reachability of `match`.
//!
//! Maranget's usefulness algorithm, run once over the whole matrix. Each
//! column is split into the constructors its patterns tell apart (integer and
//! `char` ranges into disjoint intervals, slices into lengths), every one of
//! them is specialized, and a row that is first to reach the end of some
//! branch is reachable. [`patterns`] returns `None` only for a pattern that
//! does not fit its type; a value the model cannot enumerate (a float, a
//! string, a `const`) is an opaque constructor that never completes a column.

use std::collections::HashMap;
use std::iter;

use serde_json::Value;
use shiba_ast::Lit;
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{DefId, DefKind, HirPat, PatKind};
use shiba_span::Span;
use shiba_types::{IntTy, Ty, TyKind, UintTy};

use crate::consts::{const_int, eval_declared, ConstValue};
use crate::global::{AdtKind, GlobalCtxt};

/// The most witnesses `E0330` lists.
const LIMIT: usize = 5;

/// The surrogates, which no `char` holds.
const SURROGATES: (i128, i128) = (0xD800, 0xDFFF);

/// A pattern reduced to constructors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pat {
    /// `_`, and a binding without a sub-pattern.
    Wild,
    /// A constructor applied to its arguments.
    Ctor(Ctor, Vec<Pat>),
    /// An or-pattern below the top level.
    Or(Vec<Pat>),
}

/// The constructors a pattern can build.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ctor {
    /// `true` or `false`.
    Bool(bool),
    /// An inclusive range of an integer or `char` scrutinee.
    Int(i128, i128),
    /// A variant of an ADT, with its arity.
    Variant(DefId, usize),
    /// A tuple of `n` fields.
    Tuple(usize),
    /// A slice or array pattern: `prefix` leading and `suffix` trailing
    /// elements, with a `..` between them when `var`.
    Slice {
        prefix: usize,
        suffix: usize,
        var: bool,
    },
    /// `&pat`.
    Ref,
    /// A float, a string or a `const`; equal keys are the same value.
    Opaque(String),
}

impl Ctor {
    fn arity(&self) -> usize {
        match self {
            Ctor::Bool(_) | Ctor::Int(..) | Ctor::Opaque(_) => 0,
            Ctor::Variant(_, arity) | Ctor::Tuple(arity) => *arity,
            Ctor::Slice { prefix, suffix, .. } => prefix + suffix,
            Ctor::Ref => 1,
        }
    }
}

/// One arm of a `match`, as the algorithm sees it.
pub struct Arm {
    /// Every alternative the arm's pattern expands to.
    pub pats: Vec<Pat>,
    /// Whether the arm has a guard, which keeps it from covering anything.
    pub guarded: bool,
    pub span: Span,
}

/// The alternatives `pat` matches at type `ty`, or `None` when it does not
/// fit the type.
pub fn patterns(ctxt: &GlobalCtxt, pat: &HirPat, ty: Ty) -> Option<Vec<Pat>> {
    let tcx = ctxt.tcx();
    // The same one-level peel `Checker::check_pat` applies; the peeled
    // patterns sit under a `&` constructor at the reference's type. A string
    // literal is itself a reference and matches unpeeled, but peels to a
    // `String`; or-alternatives peel for themselves.
    let string = match pat.kind {
        PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => !is_string(ctxt, peel_refs(ctxt, ty)),
        PatKind::Lit(Lit::ByteStr(_)) => true,
        _ => false,
    };
    if let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
        if string_lit(pat) && !string {
            let wrap = |pat| Pat::Ctor(Ctor::Ref, vec![pat]);
            return Some(patterns(ctxt, pat, inner)?.into_iter().map(wrap).collect());
        }
        if !string
            && !matches!(
                pat.kind,
                PatKind::Ref(..) | PatKind::Wild | PatKind::Rest | PatKind::Or(_)
            )
        {
            let pats = patterns_at(ctxt, pat, inner)?;
            let wrap = |pat| match pat {
                Pat::Wild => Pat::Wild,
                pat => Pat::Ctor(Ctor::Ref, vec![pat]),
            };
            return Some(pats.into_iter().map(wrap).collect());
        }
    }
    patterns_at(ctxt, pat, ty)
}

fn string_lit(pat: &HirPat) -> bool {
    matches!(pat.kind, PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)))
}

/// `ty` with every reference layer peeled.
fn peel_refs(ctxt: &GlobalCtxt, ty: Ty) -> Ty {
    let mut ty = ty;
    while let TyKind::Ref(_, _, inner) = ctxt.tcx().kind(ty) {
        ty = inner;
    }
    ty
}

/// Whether `ty` is `std`'s `String`.
fn is_string(ctxt: &GlobalCtxt, ty: Ty) -> bool {
    matches!(ctxt.tcx().kind(ty), TyKind::Adt(id, _) if ctxt.lang_name(id) == Some("String"))
}

/// `patterns` once any reference has been peeled.
fn patterns_at(ctxt: &GlobalCtxt, pat: &HirPat, ty: Ty) -> Option<Vec<Pat>> {
    let tcx = ctxt.tcx();
    let leaf = |ctor| Some(vec![Pat::Ctor(ctor, Vec::new())]);
    match &pat.kind {
        PatKind::Wild | PatKind::Rest => Some(vec![Pat::Wild]),
        PatKind::Bind(_, _, _, sub) => match sub {
            Some(sub) => patterns(ctxt, sub, ty),
            None => Some(vec![Pat::Wild]),
        },
        PatKind::Lit(lit) => leaf(literal(ctxt, lit, ty)?),
        PatKind::Range(low, high, inclusive) => {
            let end = high;
            let open = |bound: &HirPat| matches!(bound.kind, PatKind::Wild);
            let edge = |bound: &HirPat, edge: fn((i128, i128)) -> i128| {
                if open(bound) {
                    domain(ctxt, ty).map(edge)
                } else {
                    bound_value(ctxt, bound, ty)
                }
            };
            match (edge(low, |all| all.0), edge(high, |all| all.1)) {
                (Some(low), Some(high)) => {
                    // Below the least value there is nothing: an empty range.
                    let last = if *inclusive || open(end) {
                        Some(high)
                    } else {
                        high.checked_sub(1)
                    };
                    leaf(last.map_or(Ctor::Int(1, 0), |last| Ctor::Int(low, last)))
                }
                _ if is_float(ctxt, ty) => {
                    let dots = if *inclusive { "..=" } else { ".." };
                    let bound = |bound: &HirPat| {
                        if open(bound) {
                            Some(String::new())
                        } else {
                            bound_key(ctxt, bound)
                        }
                    };
                    let (low, high) = (bound(low)?, bound(high)?);
                    leaf(Ctor::Opaque(format!("{low}{dots}{high}")))
                }
                _ => None,
            }
        }
        PatKind::Res(res) => {
            let id = res.def()?;
            match variant_fields(ctxt, ty, id) {
                Some(fields) if fields.is_empty() => leaf(Ctor::Variant(id, 0)),
                Some(_) => None,
                None => match ctxt.pkg().def(id).kind {
                    DefKind::Variant | DefKind::Struct => None,
                    _ => match const_int(ctxt, id, ty) {
                        Some(value) => leaf(Ctor::Int(value, value)),
                        None => leaf(Ctor::Opaque(format!("const {id:?}"))),
                    },
                },
            }
        }
        PatKind::TupleStruct(res, pats) => {
            let id = res.def()?;
            let fields = variant_fields(ctxt, ty, id)?;
            let args = with_rest(ctxt, pats, &fields)?;
            Some(vec![Pat::Ctor(Ctor::Variant(id, args.len()), args)])
        }
        PatKind::Struct(res, fields, rest) => {
            let id = res.def()?;
            let TyKind::Adt(adt, _) = tcx.kind(ty) else {
                return None;
            };
            let def = ctxt.adt_def(adt)?;
            let variant = def
                .variants
                .iter()
                .find(|variant| variant.def_id == id)?
                .clone();
            let field_tys = variant_fields(ctxt, ty, id)?;
            let mut args = Vec::with_capacity(field_tys.len());
            for (field, &field_ty) in variant.fields.iter().zip(&field_tys) {
                match fields.iter().find(|(name, _)| name.name == field.name) {
                    Some((_, pat)) => args.push(one(ctxt, pat, field_ty)?),
                    None if *rest => args.push(Pat::Wild),
                    None => return None,
                }
            }
            Some(vec![Pat::Ctor(Ctor::Variant(id, args.len()), args)])
        }
        PatKind::Tuple(pats) => {
            let TyKind::Tuple(items) = tcx.kind(ty) else {
                return None;
            };
            // `..` stands for wildcards, as in a tuple struct.
            let args = with_rest(ctxt, pats, &items)?;
            Some(vec![Pat::Ctor(Ctor::Tuple(args.len()), args)])
        }
        PatKind::Slice(pats) => {
            let (elem, len) = match tcx.kind(ty) {
                // A generic length is matched like a slice's.
                TyKind::Array(inner, len) => (inner, tcx.const_value(len).map(|len| len as usize)),
                TyKind::Slice(inner) => (inner, None),
                _ => return None,
            };
            let rests: Vec<usize> = (0..pats.len()).filter(|&i| is_rest(&pats[i])).collect();
            let ctor = match rests[..] {
                [] => Ctor::Slice {
                    prefix: pats.len(),
                    suffix: 0,
                    var: false,
                },
                [at] => Ctor::Slice {
                    prefix: at,
                    suffix: pats.len() - at - 1,
                    var: true,
                },
                _ => return None,
            };
            let fixed = ctor.arity();
            let fits = match (len, &ctor) {
                (Some(len), Ctor::Slice { var: true, .. }) => fixed <= len,
                (Some(len), _) => fixed == len,
                (None, _) => true,
            };
            if !fits {
                return None;
            }
            let args = pats
                .iter()
                .filter(|pat| !is_rest(pat))
                .map(|pat| one(ctxt, pat, elem))
                .collect::<Option<Vec<_>>>()?;
            Some(vec![Pat::Ctor(ctor, args)])
        }
        PatKind::Ref(_, sub) => {
            let TyKind::Ref(_, _, inner) = tcx.kind(ty) else {
                return None;
            };
            let arg = one(ctxt, sub, inner)?;
            Some(vec![Pat::Ctor(Ctor::Ref, vec![arg])])
        }
        PatKind::Or(alts) => {
            let mut out = Vec::new();
            for alt in alts {
                out.extend(patterns(ctxt, alt, ty)?);
            }
            Some(out)
        }
    }
}

/// `pat` as one pattern, an or-pattern when it has several alternatives.
fn one(ctxt: &GlobalCtxt, pat: &HirPat, ty: Ty) -> Option<Pat> {
    let mut alts = patterns(ctxt, pat, ty)?;
    if alts.len() == 1 {
        alts.pop()
    } else {
        Some(Pat::Or(alts))
    }
}

/// `..` or `name @ ..` inside a slice pattern.
fn is_rest(pat: &HirPat) -> bool {
    match &pat.kind {
        PatKind::Rest => true,
        PatKind::Bind(_, _, _, Some(sub)) => matches!(sub.kind, PatKind::Rest),
        _ => false,
    }
}

/// The fields of a tuple-struct pattern, a `..` standing for wildcards.
fn with_rest(ctxt: &GlobalCtxt, pats: &[HirPat], tys: &[Ty]) -> Option<Vec<Pat>> {
    let rests: Vec<usize> = (0..pats.len())
        .filter(|&i| matches!(pats[i].kind, PatKind::Rest))
        .collect();
    let (head, tail) = match rests[..] {
        [] if pats.len() == tys.len() => (pats, &[][..]),
        [at] if pats.len() - 1 <= tys.len() => (&pats[..at], &pats[at + 1..]),
        _ => return None,
    };
    let mut out = Vec::with_capacity(tys.len());
    for (pat, &ty) in head.iter().zip(tys) {
        out.push(one(ctxt, pat, ty)?);
    }
    out.extend(iter::repeat_n(
        Pat::Wild,
        tys.len() - head.len() - tail.len(),
    ));
    for (pat, &ty) in tail.iter().zip(&tys[tys.len() - tail.len()..]) {
        out.push(one(ctxt, pat, ty)?);
    }
    Some(out)
}

/// The constructor a literal pattern stands for at `ty`.
fn literal(ctxt: &GlobalCtxt, lit: &Lit, ty: Ty) -> Option<Ctor> {
    if let Some(value) = int_value(ctxt, lit, ty) {
        return Some(Ctor::Int(value, value));
    }
    match lit {
        Lit::Bool(value) => {
            matches!(ctxt.tcx().kind_ref(ty), TyKind::Bool).then_some(Ctor::Bool(*value))
        }
        Lit::Int { .. } | Lit::Float { .. } if is_float(ctxt, ty) => Some(Ctor::Opaque(key(lit))),
        Lit::Int { .. } | Lit::NegInt { .. } | Lit::Float { .. } | Lit::Char(_) => None,
        Lit::Str(_) | Lit::RawStr(_) | Lit::ByteStr(_) => Some(Ctor::Opaque(key(lit))),
    }
}

/// A `u128` as an `i128`, in the same order.
pub(crate) fn shifted(value: u128) -> i128 {
    (value ^ (1 << 127)) as i128
}

/// The value an integer literal has at an integer type, or a `char` literal
/// at `char`.
fn int_value(ctxt: &GlobalCtxt, lit: &Lit, ty: Ty) -> Option<i128> {
    match (lit, ctxt.tcx().kind(ty)) {
        (Lit::Int { value, .. }, TyKind::Uint(UintTy::U128)) => Some(shifted(*value)),
        (Lit::Int { value, .. }, TyKind::Int(_) | TyKind::Uint(_)) => Some(*value as i128),
        (Lit::NegInt { value, .. }, TyKind::Int(_) | TyKind::Uint(_)) => {
            Some((*value as i128).wrapping_neg())
        }
        (Lit::Char(value), TyKind::Char) => Some(*value as i128),
        _ => None,
    }
}

/// The value of a range bound, a literal or a constant, at an integer or `char` type.
fn bound_value(ctxt: &GlobalCtxt, pat: &HirPat, ty: Ty) -> Option<i128> {
    match &pat.kind {
        PatKind::Lit(lit) => int_value(ctxt, lit, ty),
        PatKind::Res(res) => const_int(ctxt, res.def()?, ty),
        _ => None,
    }
}

/// [`key`] for a float range bound, a literal or a constant.
fn bound_key(ctxt: &GlobalCtxt, pat: &HirPat) -> Option<String> {
    match &pat.kind {
        PatKind::Lit(lit) => Some(key(lit)),
        PatKind::Res(res) => match eval_declared(ctxt, res.def()?).ok()? {
            ConstValue::Float(value) => Some(format!("{value:?}")),
            _ => None,
        },
        _ => None,
    }
}

fn is_float(ctxt: &GlobalCtxt, ty: Ty) -> bool {
    matches!(ctxt.tcx().kind_ref(ty), TyKind::Float(_))
}

/// The identity of an opaque literal: equal values give equal keys.
fn key(lit: &Lit) -> String {
    match lit {
        Lit::Float { value, .. } => format!("{value:?}"),
        Lit::Int { value, .. } => format!("{:?}", *value as f64),
        Lit::NegInt { value, .. } => format!("{:?}", -(*value as f64)),
        Lit::Str(text) | Lit::RawStr(text) => format!("{text:?}"),
        Lit::ByteStr(bytes) => format!("b{bytes:?}"),
        Lit::Char(value) => format!("{value:?}"),
        Lit::Bool(value) => value.to_string(),
    }
}

/// The field types of the variant `id` of the ADT `ty`, with the ADT's
/// arguments put in place.
fn variant_fields(ctxt: &GlobalCtxt, ty: Ty, id: DefId) -> Option<Vec<Ty>> {
    let tcx = ctxt.tcx();
    let TyKind::Adt(adt, substs) = tcx.kind(ty) else {
        return None;
    };
    let def = ctxt.adt_def(adt)?;
    let variant = def.variants.iter().find(|variant| variant.def_id == id)?;
    Some(
        variant
            .fields
            .iter()
            .map(|field| ctxt.field_ty(field, &substs))
            .collect(),
    )
}

/// Whether `pat` matches every value of `ty` (`Ok(x) | Err(x)`).
pub fn exhaustive(ctxt: &GlobalCtxt, pat: &HirPat, ty: Ty) -> bool {
    let Some(pats) = patterns(ctxt, pat, ty) else {
        return false;
    };
    let rows = (pats.iter().enumerate())
        .map(|(id, pat)| Row {
            pats: vec![pat],
            id,
            guarded: false,
        })
        .collect();
    let mut cx = Usefulness {
        ctxt,
        useful: vec![false; pats.len()],
    };
    cx.compute(rows, &[ty]).is_empty()
}

/// Report `E0330` for a value no arm matches and `W0001` for a dead arm.
pub fn check_match(
    ctxt: &GlobalCtxt,
    arms: &[Arm],
    scrutinee: Ty,
    span: Span,
    sink: &mut ErrorSink,
) {
    let mut rows = Vec::new();
    let mut owners = Vec::new();
    for (index, arm) in arms.iter().enumerate() {
        for pat in &arm.pats {
            rows.push(Row {
                pats: vec![pat],
                id: owners.len(),
                guarded: arm.guarded,
            });
            owners.push(index);
        }
    }
    let mut cx = Usefulness {
        ctxt,
        useful: vec![false; owners.len()],
    };
    let witnesses = cx.compute(rows, &[scrutinee]);
    let mut reachable = vec![false; arms.len()];
    for (id, &arm) in owners.iter().enumerate() {
        reachable[arm] |= cx.useful[id];
    }
    for (arm, reachable) in arms.iter().zip(reachable) {
        if !reachable {
            sink.warning(
                codes::W0001,
                arm.span,
                "this arm is unreachable: earlier arms cover its patterns",
            );
        }
    }
    let mut missing: Vec<String> = Vec::new();
    for witness in &witnesses {
        let text = render(ctxt, &witness[0], Some(scrutinee));
        if missing.len() < LIMIT && !missing.contains(&text) {
            missing.push(text);
        }
    }
    if missing.is_empty() {
        return;
    }
    let at = Span::new(
        span.file,
        span.hi.saturating_sub(1),
        span.hi.saturating_sub(1),
    );
    let mut text = String::new();
    for pattern in &missing {
        text.push_str(&format!("    {pattern} => {{ todo() }}\n"));
    }
    let diag = Diagnostic::error(codes::E0330, span, "non-exhaustive match")
        .with_extra("missing", Value::from(missing))
        .with_fix(Fix::insert(at, text));
    sink.emit(diag);
}

/// The `_` every wildcard row is padded with.
static WILD: Pat = Pat::Wild;

/// A row of the matrix: one alternative of one arm.
struct Row<'p> {
    pats: Vec<&'p Pat>,
    /// The alternative, an index into `Usefulness::useful`.
    id: usize,
    guarded: bool,
}

/// The constructors a column is split into.
struct Split {
    ctors: Vec<Ctor>,
    /// How many of `ctors` are the type's own; the rest are opaque values.
    own: usize,
    /// Whether some value lies outside every constructor of the type.
    infinite: bool,
    /// Whether the type's own constructors are sorted disjoint intervals.
    ints: bool,
}

struct Usefulness<'a, 'g> {
    ctxt: &'a GlobalCtxt<'g>,
    /// Whether each alternative is first to match some value.
    useful: Vec<bool>,
}

impl Usefulness<'_, '_> {
    /// Mark the rows that are first to match some value, and return values
    /// (at most `LIMIT`) that no unguarded row matches.
    fn compute(&mut self, rows: Vec<Row<'_>>, tys: &[Ty]) -> Vec<Vec<Pat>> {
        let mut rows = expand_or(rows);
        // Leading rows of wildcards match everything left.
        let mut skip = 0;
        for row in &rows {
            if !row.pats.iter().all(|pat| matches!(pat, Pat::Wild)) {
                break;
            }
            self.useful[row.id] = true;
            if !row.guarded {
                return Vec::new();
            }
            skip += 1;
        }
        rows.drain(..skip);
        let Some((&ty, rest)) = tys.split_first() else {
            return vec![Vec::new()];
        };
        if !rows.iter().any(|row| matches!(row.pats[0], Pat::Ctor(..))) {
            if self.uninhabited(ty) {
                return Vec::new();
            }
            let witnesses = self.compute(default(&rows), rest);
            return witnesses
                .into_iter()
                .map(|witness| prepend(Pat::Wild, witness))
                .collect();
        }
        let mut split = self.split(ty, &rows);
        // The rows with a constructor head, by the split constructor they cover.
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); split.ctors.len()];
        let mut extras: HashMap<Ctor, usize> = HashMap::new();
        let mut wilds = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let Pat::Ctor(head, _) = row.pats[0] else {
                wilds.push(index);
                continue;
            };
            let covered = covered(&split, head);
            if !covered.is_empty() {
                for at in covered {
                    buckets[at].push(index);
                }
            } else if !matches!(head, Ctor::Int(..) | Ctor::Slice { .. }) {
                let at = *extras.entry(head.clone()).or_insert_with(|| {
                    split.ctors.push(head.clone());
                    buckets.push(Vec::new());
                    split.ctors.len() - 1
                });
                buckets[at].push(index);
            }
        }
        let missing = buckets[..split.own].iter().any(Vec::is_empty);
        let defaults = if missing || split.infinite {
            self.compute(default(&rows), rest)
        } else {
            Vec::new()
        };
        let mut witnesses = Vec::new();
        for (ctor, bucket) in split.ctors.iter().zip(&buckets) {
            let arity = ctor.arity();
            if bucket.is_empty() {
                for witness in defaults.iter().take(LIMIT - witnesses.len()) {
                    let head = Pat::Ctor(ctor.clone(), vec![Pat::Wild; arity]);
                    push(&mut witnesses, prepend(head, witness.clone()));
                }
                continue;
            }
            let Some(arg_tys) = arg_tys(self.ctxt, ctor, ty) else {
                continue;
            };
            let specialized = merge(bucket, &wilds)
                .map(|index| specialize(&rows[index], ctor))
                .collect();
            let found = self.compute(specialized, &joined(&arg_tys, rest));
            for witness in found {
                let args = witness[..arity].to_vec();
                let head = Pat::Ctor(ctor.clone(), args);
                push(&mut witnesses, prepend(head, witness[arity..].to_vec()));
            }
        }
        if split.infinite {
            for witness in defaults {
                push(&mut witnesses, prepend(Pat::Wild, witness));
            }
        }
        witnesses
    }

    /// The constructors the first column of `rows` is split into.
    fn split(&self, ty: Ty, rows: &[Row]) -> Split {
        let ctxt = self.ctxt;
        let heads = rows.iter().filter_map(|row| match row.pats[0] {
            Pat::Ctor(ctor, _) => Some(ctor),
            _ => None,
        });
        let mut ints = false;
        let (ctors, infinite) = match ctxt.tcx().kind(ty) {
            TyKind::Bool => (vec![Ctor::Bool(true), Ctor::Bool(false)], false),
            // A `String` matched by its text is as open as a `&str`.
            TyKind::Adt(..) if is_string(ctxt, ty) => (Vec::new(), true),
            TyKind::Adt(id, _) => match ctxt.adt_def(id) {
                Some(adt) => {
                    let ctors = adt.variants.iter();
                    let ctors =
                        ctors.map(|variant| Ctor::Variant(variant.def_id, variant.fields.len()));
                    (ctors.collect(), false)
                }
                None => (Vec::new(), true),
            },
            TyKind::Tuple(items) => (vec![Ctor::Tuple(items.len())], false),
            TyKind::Ref(..) => (vec![Ctor::Ref], false),
            TyKind::Array(_, len) => match ctxt.tcx().const_value(len) {
                Some(len) => {
                    let ctor = Ctor::Slice {
                        prefix: len as usize,
                        suffix: 0,
                        var: false,
                    };
                    (vec![ctor], false)
                }
                None => (lengths(heads), false),
            },
            TyKind::Slice(_) => (lengths(heads), false),
            TyKind::Never => (Vec::new(), false),
            _ => match domain(ctxt, ty) {
                Some(domain) => {
                    ints = true;
                    let char = matches!(ctxt.tcx().kind_ref(ty), TyKind::Char);
                    (intervals(domain, char, heads), false)
                }
                None => (Vec::new(), true),
            },
        };
        Split {
            own: ctors.len(),
            ctors,
            infinite,
            ints,
        }
    }

    /// Whether `ty` has no constructor at all.
    fn uninhabited(&self, ty: Ty) -> bool {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Never => true,
            TyKind::Adt(id, _) => self
                .ctxt
                .adt_def(id)
                .is_some_and(|adt| adt.kind == AdtKind::Enum && adt.variants.is_empty()),
            _ => false,
        }
    }
}

/// The type's own constructors of `split` that `head` covers.
fn covered(split: &Split, head: &Ctor) -> Vec<usize> {
    let own = &split.ctors[..split.own];
    if let (true, Ctor::Int(low, high)) = (split.ints, head) {
        let bounds = |ctor: &Ctor| match ctor {
            Ctor::Int(low, high) => (*low, *high),
            _ => unreachable!("an integer split holds intervals"),
        };
        let start = own.partition_point(|ctor| bounds(ctor).1 < *low);
        return (start..own.len())
            .take_while(|&at| bounds(&own[at]).0 <= *high)
            .collect();
    }
    (0..own.len())
        .filter(|&at| covers(head, &own[at]))
        .collect()
}

/// Whether every value of the split constructor `ctor` matches `head`.
fn covers(head: &Ctor, ctor: &Ctor) -> bool {
    match (head, ctor) {
        (Ctor::Int(low, high), Ctor::Int(start, end)) => low <= start && end <= high,
        (
            Ctor::Slice {
                prefix,
                suffix,
                var,
            },
            Ctor::Slice {
                prefix: at_least,
                suffix: tail,
                var: open,
            },
        ) => match (var, open) {
            (false, false) => prefix == at_least && *tail == 0,
            (false, true) => false,
            (true, false) => prefix + suffix <= at_least + tail,
            (true, true) => prefix <= at_least && suffix <= tail,
        },
        _ => head == ctor,
    }
}

/// Lengths `0..n` one by one, then every longer slice as one constructor,
/// where `n` exceeds every fixed length and fits every `..` pattern.
fn lengths<'p>(heads: impl Iterator<Item = &'p Ctor>) -> Vec<Ctor> {
    let mut fixed = 0;
    let (mut prefix, mut suffix) = (0, 0);
    for head in heads {
        match head {
            Ctor::Slice {
                prefix: p,
                suffix: s,
                var: true,
            } => {
                prefix = prefix.max(*p);
                suffix = suffix.max(*s);
            }
            Ctor::Slice { prefix: p, .. } => fixed = fixed.max(p + 1),
            _ => {}
        }
    }
    let len = fixed.max(prefix + suffix);
    let mut out: Vec<Ctor> = (0..len)
        .map(|n| Ctor::Slice {
            prefix: n,
            suffix: 0,
            var: false,
        })
        .collect();
    out.push(Ctor::Slice {
        prefix: len - suffix,
        suffix,
        var: true,
    });
    out
}

/// `domain` cut at every range boundary in `heads`, so each interval lies
/// wholly inside or outside every range.
fn intervals<'p>(
    (min, max): (i128, i128),
    char: bool,
    heads: impl Iterator<Item = &'p Ctor>,
) -> Vec<Ctor> {
    let mut starts = vec![min];
    if char {
        starts.extend([SURROGATES.0, SURROGATES.1 + 1]);
    }
    for head in heads {
        if let Ctor::Int(low, high) = *head {
            if low > high {
                continue;
            }
            if low > min && low <= max {
                starts.push(low);
            }
            if high >= min && high < max {
                starts.push(high + 1);
            }
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut out = Vec::with_capacity(starts.len());
    for (at, &low) in starts.iter().enumerate() {
        let high = starts.get(at + 1).map_or(max, |next| next - 1);
        if !(char && low == SURROGATES.0) {
            out.push(Ctor::Int(low, high));
        }
    }
    out
}

/// Rows whose head is an or-pattern, one per alternative.
fn expand_or(rows: Vec<Row>) -> Vec<Row> {
    if !rows
        .iter()
        .any(|row| matches!(row.pats.first(), Some(Pat::Or(_))))
    {
        return rows;
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut stack: Vec<Row> = Vec::new();
    for row in rows {
        stack.push(row);
        while let Some(row) = stack.pop() {
            let Some(Pat::Or(alts)) = row.pats.first().copied() else {
                out.push(row);
                continue;
            };
            for alt in alts.iter().rev() {
                let mut pats = row.pats.clone();
                pats[0] = alt;
                stack.push(Row {
                    pats,
                    id: row.id,
                    guarded: row.guarded,
                });
            }
        }
    }
    out
}

/// `row` once its head takes the split constructor `ctor`, which it covers.
fn specialize<'p>(row: &Row<'p>, ctor: &Ctor) -> Row<'p> {
    let arity = ctor.arity();
    let mut pats = Vec::with_capacity(arity + row.pats.len() - 1);
    match row.pats[0] {
        Pat::Ctor(
            Ctor::Slice {
                prefix,
                suffix,
                var: true,
            },
            args,
        ) => {
            pats.extend(&args[..*prefix]);
            pats.extend(iter::repeat_n(&WILD, arity - prefix - suffix));
            pats.extend(&args[*prefix..]);
        }
        Pat::Ctor(_, args) => pats.extend(args),
        _ => pats.extend(iter::repeat_n(&WILD, arity)),
    }
    pats.extend_from_slice(&row.pats[1..]);
    Row {
        pats,
        id: row.id,
        guarded: row.guarded,
    }
}

/// The rows whose head is a wildcard, without it.
fn default<'p>(rows: &[Row<'p>]) -> Vec<Row<'p>> {
    rows.iter()
        .filter(|row| matches!(row.pats[0], Pat::Wild))
        .map(|row| Row {
            pats: row.pats[1..].to_vec(),
            id: row.id,
            guarded: row.guarded,
        })
        .collect()
}

/// Two ascending lists of row indices merged, keeping the rows in order.
fn merge<'a>(left: &'a [usize], right: &'a [usize]) -> impl Iterator<Item = usize> + 'a {
    let (mut i, mut j) = (0, 0);
    iter::from_fn(move || {
        let next = match (left.get(i), right.get(j)) {
            (Some(&a), Some(&b)) if a < b => a,
            (_, Some(&b)) => b,
            (Some(&a), None) => a,
            (None, None) => return None,
        };
        if left.get(i) == Some(&next) {
            i += 1;
        } else {
            j += 1;
        }
        Some(next)
    })
}

/// Add `witness` unless `LIMIT` are already found.
fn push(witnesses: &mut Vec<Vec<Pat>>, witness: Vec<Pat>) {
    if witnesses.len() < LIMIT {
        witnesses.push(witness);
    }
}

/// The types of a constructor's arguments, or `None` when the constructor does
/// not fit `ty`.
fn arg_tys(ctxt: &GlobalCtxt, ctor: &Ctor, ty: Ty) -> Option<Vec<Ty>> {
    let tcx = ctxt.tcx();
    match ctor {
        Ctor::Bool(_) | Ctor::Int(..) | Ctor::Opaque(_) => Some(Vec::new()),
        Ctor::Ref => match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => Some(vec![inner]),
            _ => None,
        },
        Ctor::Tuple(arity) => match tcx.kind(ty) {
            TyKind::Tuple(items) if items.len() == *arity => Some(items),
            _ => None,
        },
        Ctor::Slice { .. } => match tcx.kind(ty) {
            TyKind::Array(inner, _) | TyKind::Slice(inner) => Some(vec![inner; ctor.arity()]),
            _ => None,
        },
        Ctor::Variant(id, arity) => {
            let fields = variant_fields(ctxt, ty, *id)?;
            (fields.len() == *arity).then_some(fields)
        }
    }
}

/// The values `ty` can hold, when it is an integer or a `char`.
fn domain(ctxt: &GlobalCtxt, ty: Ty) -> Option<(i128, i128)> {
    let bits = ctxt.pointer_size() * 8;
    match ctxt.tcx().kind(ty) {
        TyKind::Int(int) => Some(match int {
            IntTy::I8 => (i128::from(i8::MIN), i128::from(i8::MAX)),
            IntTy::I16 => (i128::from(i16::MIN), i128::from(i16::MAX)),
            IntTy::I32 => (i128::from(i32::MIN), i128::from(i32::MAX)),
            IntTy::I64 => (i128::from(i64::MIN), i128::from(i64::MAX)),
            IntTy::I128 => (i128::MIN, i128::MAX),
            IntTy::Isize => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
        }),
        TyKind::Uint(uint) => Some(match uint {
            UintTy::U8 => (0, i128::from(u8::MAX)),
            UintTy::U16 => (0, i128::from(u16::MAX)),
            UintTy::U32 => (0, i128::from(u32::MAX)),
            UintTy::U64 => (0, i128::from(u64::MAX)),
            UintTy::U128 => (i128::MIN, i128::MAX),
            UintTy::Usize => (0, (1i128 << bits) - 1),
        }),
        TyKind::Char => Some((0, char::MAX as i128)),
        _ => None,
    }
}

/// `pat` in front of `rest`.
fn prepend(pat: Pat, rest: Vec<Pat>) -> Vec<Pat> {
    let mut out = Vec::with_capacity(rest.len() + 1);
    out.push(pat);
    out.extend(rest);
    out
}

/// Two vectors one after the other.
fn joined<T: Clone>(first: &[T], second: &[T]) -> Vec<T> {
    let mut out = Vec::with_capacity(first.len() + second.len());
    out.extend_from_slice(first);
    out.extend_from_slice(second);
    out
}

/// `pat` at `ty` in SPEC syntax, for the `missing` list.
fn render(ctxt: &GlobalCtxt, pat: &Pat, ty: Option<Ty>) -> String {
    let (ctor, args) = match pat {
        Pat::Wild => return "_".to_string(),
        Pat::Or(alts) => {
            let alts: Vec<String> = alts.iter().map(|alt| render(ctxt, alt, ty)).collect();
            return alts.join(" | ");
        }
        Pat::Ctor(ctor, args) => (ctor, args),
    };
    let arg_tys = ty.and_then(|ty| arg_tys(ctxt, ctor, ty));
    let rendered = |range: std::ops::Range<usize>| -> Vec<String> {
        range
            .map(|at| {
                let ty = arg_tys.as_ref().and_then(|tys| tys.get(at).copied());
                render(ctxt, &args[at], ty)
            })
            .collect()
    };
    match ctor {
        Ctor::Bool(value) => value.to_string(),
        Ctor::Int(low, high) => render_range(ctxt, *low, *high, ty),
        Ctor::Variant(id, _) => {
            let name = variant_path(ctxt, *id);
            match variant_kind(ctxt, *id) {
                Some(shiba_hir::VariantKind::Unit) => name,
                Some(shiba_hir::VariantKind::Struct) => format!("{name} {{ .. }}"),
                _ => format!("{name}({})", rendered(0..args.len()).join(", ")),
            }
        }
        Ctor::Tuple(_) => format!("({})", rendered(0..args.len()).join(", ")),
        Ctor::Slice {
            prefix,
            suffix,
            var,
        } => {
            let mut items = rendered(0..*prefix);
            if *var {
                items.push("..".to_string());
            }
            items.extend(rendered(*prefix..prefix + suffix));
            format!("[{}]", items.join(", "))
        }
        // `&_` is any reference, as when only string literals were matched.
        Ctor::Ref if args[0] == Pat::Wild => "_".to_string(),
        Ctor::Ref => format!("&{}", rendered(0..1).join("")),
        Ctor::Opaque(_) => "_".to_string(),
    }
}

/// An interval of an integer or `char` type: `_` for the whole domain.
fn render_range(ctxt: &GlobalCtxt, low: i128, high: i128, ty: Option<Ty>) -> String {
    let char = ty.is_some_and(|ty| matches!(ctxt.tcx().kind_ref(ty), TyKind::Char));
    if ty.and_then(|ty| domain(ctxt, ty)) == Some((low, high)) {
        return "_".to_string();
    }
    let show = |value: i128| {
        if char {
            char_literal(value)
        } else {
            match ty.map(|ty| ctxt.tcx().kind(ty)) {
                Some(TyKind::Uint(UintTy::U128)) => (value as u128 ^ (1 << 127)).to_string(),
                _ => value.to_string(),
            }
        }
    };
    if low == high {
        show(low)
    } else {
        format!("{}..={}", show(low), show(high))
    }
}

/// A `char` literal, escaped as SPEC's lexer reads it back.
fn char_literal(value: i128) -> String {
    let Some(c) = u32::try_from(value).ok().and_then(char::from_u32) else {
        return value.to_string();
    };
    let body = match c {
        '\n' => "\\n".to_string(),
        '\t' => "\\t".to_string(),
        '\0' => "\\0".to_string(),
        '\\' => "\\\\".to_string(),
        '\'' => "\\'".to_string(),
        '"' => "\"".to_string(),
        c if c.escape_debug().count() > 1 => format!("\\u{{{:x}}}", c as u32),
        c => c.to_string(),
    };
    format!("'{body}'")
}

/// The path a variant is written with: `Shape::Empty`, or `Point` for a struct.
fn variant_path(ctxt: &GlobalCtxt, id: DefId) -> String {
    let name = ctxt.tcx().def_name(id).to_string();
    let Some(parent) = ctxt.pkg().def(id).parent else {
        return name;
    };
    let enum_ = ctxt
        .adt_def(parent)
        .is_some_and(|adt| adt.kind == AdtKind::Enum);
    // The prelude names `Some`, `None`, `Ok` and `Err` bare.
    let prelude = ["Option", "Result"]
        .iter()
        .any(|lang| ctxt.lang_item(lang) == Some(parent));
    if enum_ && !prelude {
        format!("{}::{name}", ctxt.tcx().def_name(parent))
    } else {
        name
    }
}

/// Whether a variant is unit, tuple or struct shaped.
fn variant_kind(ctxt: &GlobalCtxt, id: DefId) -> Option<shiba_hir::VariantKind> {
    if let Some(adt) = ctxt.adt_def(id) {
        return adt.variants.first().map(|variant| variant.kind);
    }
    let parent = ctxt.pkg().def(id).parent?;
    let adt = ctxt.adt_def(parent)?;
    let variant = adt.variants.iter().find(|variant| variant.def_id == id)?;
    Some(variant.kind)
}
