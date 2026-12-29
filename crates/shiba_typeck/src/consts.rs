//! Constant evaluation: the value of a `const` or `static` initializer, built
//! from literals, other constants, `-`, `!`, arithmetic, `&&`/`||`, array,
//! tuple, struct and enum literals (and `..base`), `&[..]`, functions, fields
//! of other constants and constant indexing of a constant array. One that
//! calls a `const fn` is interpreted (`interp`).

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;

use shiba_ast::{AssignOp, BinOp, Lit, Mutability, Symbol, UnOp};
use shiba_diag::{codes, Code};
use shiba_hir::{DefId, DefKind, ExprKind, HirExpr, HirId, ItemKind, PrimTy, Res};
use shiba_span::Span;
use shiba_types::{FloatTy, Folder, GenericArg, IntTy, Region, Substs, Ty, TyCtxt, TyKind, UintTy};

use crate::global::AdtKind;
use crate::infer::TypeckResults;
use crate::GlobalCtxt;

/// The value of a constant.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
    /// An integer's two's-complement bits.
    Int(u128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(Symbol),
    /// A `&[u8]`, or a `&str` longer than [`LONG_STR`], kept out of the
    /// interner.
    Bytes(std::sync::Arc<[u8]>),
    /// `[a, b, c]` or `[x; N]`, element by element.
    Array(Vec<ConstValue>),
    /// `[x; N]` of more than [`REPEAT_MIN`] elements.
    Repeat(Box<ConstValue>, usize),
    /// A tuple, struct or enum variant: the variant's index (0 but for an
    /// enum) and its fields in declaration order.
    Adt(u32, Vec<ConstValue>),
    /// A `&'static [T]` (`T` not `u8`), element by element.
    Slice(Vec<ConstValue>),
    /// The address of a non-generic function.
    Fn(DefId),
    /// `&V` as a `&dyn Trait`: the value, its concrete type and the `dyn`
    /// type, so a pointer to an emitted copy plus that type's vtable.
    Dyn(Box<ConstValue>, Ty, Ty),
}

/// The length above which a string literal is not interned, which never
/// frees: an `include_str` in a resident session would grow it each edit.
pub const LONG_STR: usize = 4096;

/// The longest `[x; N]` held element by element.
const REPEAT_MIN: usize = 64;
/// The most elements a constant may hold one by one (about 64 bytes each).
const ELEMENT_LIMIT: u64 = 1 << 22;
/// The most elements an array constant may stand for.
const REPEAT_LIMIT: u64 = 1 << 28;

impl ConstValue {
    /// How many elements this holds in memory.
    fn held(&self) -> u64 {
        match self {
            ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items) => {
                (items.iter()).fold(1, |sum: u64, item| sum.saturating_add(item.held()))
            }
            ConstValue::Repeat(item, _) | ConstValue::Dyn(item, ..) => 1 + item.held(),
            _ => 1,
        }
    }

    /// Replace each type this names: a constant of an impl names the impl's parameters.
    pub fn map_tys(&mut self, map: &mut dyn FnMut(Ty) -> Ty) {
        match self {
            ConstValue::Dyn(inner, source, object) => {
                *source = map(*source);
                *object = map(*object);
                inner.map_tys(map);
            }
            ConstValue::Repeat(item, _) => item.map_tys(map),
            ConstValue::Array(items) | ConstValue::Slice(items) | ConstValue::Adt(_, items) => {
                for item in items {
                    item.map_tys(map);
                }
            }
            _ => {}
        }
    }

    /// Whether this holds no pointer.
    fn plain(&self) -> bool {
        match self {
            ConstValue::Int(_)
            | ConstValue::Float(_)
            | ConstValue::Bool(_)
            | ConstValue::Char(_) => true,
            ConstValue::Adt(_, items) | ConstValue::Array(items) => {
                items.iter().all(ConstValue::plain)
            }
            ConstValue::Repeat(item, _) => item.plain(),
            _ => false,
        }
    }

    /// How many elements this stands for.
    fn expanded(&self) -> u64 {
        match self {
            ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items) => {
                (items.iter()).fold(1, |sum: u64, item| sum.saturating_add(item.expanded()))
            }
            ConstValue::Repeat(item, len) => item.expanded().saturating_mul(*len as u64),
            ConstValue::Dyn(item, ..) => item.expanded(),
            _ => 1,
        }
    }
}

/// `[item; len]`, element by element if it is short.
fn repeat(item: ConstValue, len: usize, zst: bool, span: Span) -> Result<ConstValue, ConstError> {
    // A zero-sized element takes no bytes, so only its count is held.
    if zst {
        return Ok(ConstValue::Repeat(Box::new(item), len));
    }
    // A pointer is written out for each element.
    let limit = if item.plain() {
        REPEAT_LIMIT
    } else {
        ELEMENT_LIMIT
    };
    if item.expanded().saturating_mul(len as u64) > limit {
        return Err(error(codes::E0729, span, TOO_LONG));
    }
    if len <= REPEAT_MIN && item.held().saturating_mul(len as u64) <= ELEMENT_LIMIT {
        return Ok(ConstValue::Array(vec![item; len]));
    }
    Ok(ConstValue::Repeat(Box::new(item), len))
}

/// Whether `ty` has no bytes: `()`, a field-less struct, and tuples and
/// arrays of those. Enums never count (a tag is a byte).
fn zero_sized(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Unit => true,
        TyKind::Tuple(tys) => tys.iter().all(|&ty| zero_sized(ctxt, ty)),
        TyKind::Array(inner, _) => zero_sized(ctxt, inner),
        TyKind::Adt(adt, _) => ctxt.adt_def(adt).is_some_and(|def| {
            matches!(def.kind, AdtKind::Struct(_))
                && def.variants.len() == 1
                && def.variants[0].fields.is_empty()
        }),
        _ => false,
    }
}

/// `[item; len]` element by element.
pub(crate) fn elements_of(
    item: ConstValue,
    len: usize,
    span: Span,
) -> Result<Vec<ConstValue>, ConstError> {
    if item.held().saturating_mul(len as u64) > ELEMENT_LIMIT {
        return Err(error(codes::E0729, span, TOO_LONG));
    }
    Ok(vec![item; len])
}

/// `value` with no `Repeat` in it.
pub(crate) fn expand(value: ConstValue, span: Span) -> Result<ConstValue, ConstError> {
    if value.expanded() > ELEMENT_LIMIT {
        return Err(error(codes::E0729, span, TOO_LONG));
    }
    let all = |items: Vec<ConstValue>| -> Result<Vec<ConstValue>, ConstError> {
        items.into_iter().map(|item| expand(item, span)).collect()
    };
    Ok(match value {
        ConstValue::Repeat(item, len) => ConstValue::Array(vec![expand(*item, span)?; len]),
        ConstValue::Array(items) => ConstValue::Array(all(items)?),
        ConstValue::Slice(items) => ConstValue::Slice(all(items)?),
        ConstValue::Adt(variant, items) => ConstValue::Adt(variant, all(items)?),
        ConstValue::Dyn(inner, from, to) => {
            ConstValue::Dyn(Box::new(expand(*inner, span)?), from, to)
        }
        value => value,
    })
}

const TOO_LONG: &str = "this constant holds too many elements";

/// Why a constant has no value.
#[derive(Debug, Clone)]
pub struct ConstError {
    pub code: Code,
    pub span: Span,
    pub message: String,
    pub note: Option<&'static str>,
    /// It has one at each type of its impl or trait, but none of its own.
    pub waits: bool,
}

/// Where a value built at run time goes.
pub(crate) const LAZY_NOTE: &str =
    "a value built at run time goes in `static NAME: LazyLock<T> = LazyLock::new(build)`";

/// Each constant's value and each `const fn`'s typeck results, computed once
/// per context.
#[derive(Default)]
pub(crate) struct Cache {
    /// With the arguments of the impl or trait it is read at, if any.
    values: Mutex<FxHashMap<(DefId, Substs), Result<ConstValue, ConstError>>>,
    pub(crate) bodies: Mutex<FxHashMap<DefId, Option<Arc<TypeckResults>>>>,
    /// By first variant.
    pub(crate) tags: Mutex<FxHashMap<DefId, Arc<crate::discr::Tags>>>,
}

thread_local! {
    /// The constants being evaluated on this thread, innermost last.
    static EVALUATING: RefCell<Vec<(DefId, Substs)>> = const { RefCell::new(Vec::new()) };
}

/// Whether this thread is evaluating a constant.
pub(crate) fn evaluating() -> bool {
    EVALUATING.with(|stack| !stack.borrow().is_empty())
}

/// The value of the `const` or `static` `def`.
///
/// # Errors
/// When it has none. A trait's const has none of its own: see [`eval_const_at`].
pub fn eval_const(ctxt: &GlobalCtxt<'_>, def: DefId) -> Result<ConstValue, ConstError> {
    if in_trait(ctxt, def) {
        return Err(waits(ctxt.pkg().def(def).span));
    }
    eval_declared(ctxt, def)
}

/// The value of the constant `def` as declared, a trait's default included.
///
/// # Errors
/// When it has none, or it depends on a parameter of its impl or trait.
pub fn eval_declared(ctxt: &GlobalCtxt<'_>, def: DefId) -> Result<ConstValue, ConstError> {
    eval(ctxt, def, Substs::empty())
}

/// Whether the constant `def` has a value, or one at each type of its impl or trait.
#[must_use]
pub fn has_value(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    eval_declared(ctxt, def).map_or_else(|error| error.waits, |_| true)
}

/// The value of the associated const `def` read at `substs`, the arguments of
/// its impl, or of its trait and then `Self`, whose impl gives the value.
///
/// # Errors
/// When it has none, or `substs` do not settle it.
pub fn eval_const_at(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    substs: &Substs,
) -> Result<ConstValue, ConstError> {
    let (def, substs) = if in_trait(ctxt, def) {
        select_const(ctxt, def, substs)?
    } else {
        (def, substs.clone())
    };
    match eval_declared(ctxt, def) {
        Err(error) if error.waits => eval(ctxt, def, substs),
        value => value.map(|mut value| {
            value.map_tys(&mut |ty| substs.subst(ctxt.tcx(), ty));
            value
        }),
    }
}

/// Whether the constant `def` waits for its types and is more than a read of
/// another, so that some types may give it an error.
#[must_use]
pub fn may_fail_at(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let Some(ItemKind::Const(item)) = ctxt.pkg().item(def) else {
        return false;
    };
    (item.value.as_ref()).is_some_and(|value| !matches!(value.kind, ExprKind::Res(..)))
        && eval_declared(ctxt, def).is_err_and(|error| error.waits)
}

/// The const the trait's const `def` at `substs` is, and its own arguments:
/// the impl's, or the trait's when the impl keeps the default.
fn select_const(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    substs: &Substs,
) -> Result<(DefId, Substs), ConstError> {
    let (tcx, pkg) = (ctxt.tcx(), ctxt.pkg());
    let data = pkg.def(def);
    let infcx = crate::infer::InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = crate::solve::Solver::new(ctxt, &infcx, &closures);
    let substs = Substs::new(
        (substs.0.iter())
            .map(|arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(solver.normalize(*ty, &[])),
                region @ GenericArg::Region(_) => *region,
            })
            .collect(),
    );
    let trait_ = data.parent.expect("a trait's const");
    let own = ctxt.generics_of(trait_).params.len();
    let tys: Vec<Ty> = substs.tys().collect();
    let Some(&self_ty) = tys.get(own) else {
        return Err(waits(data.span));
    };
    let reference = shiba_types::TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(tys[..own].iter().map(|&ty| GenericArg::Ty(ty)).collect()),
    };
    match solver.select(&reference, &[]) {
        Ok(crate::solve::ImplSource::Impl(imp, args)) => {
            let given = (pkg.children(imp).iter().copied()).find(|&child| {
                let item = pkg.def(child);
                item.kind == DefKind::AssocConst && item.name == data.name
            });
            Ok(given.map_or((def, substs), |given| (given, args)))
        }
        _ if tys.iter().any(|&ty| is_open(tcx, ty)) => Err(waits(data.span)),
        _ => Ok((def, substs)),
    }
}

/// Whether `ty` names a type or const parameter. A `dyn`'s own `Self` is one
/// to [`Ty::has_params`], but nothing outside decides it.
#[must_use]
pub fn is_open(tcx: &TyCtxt, ty: Ty) -> bool {
    let any = |tys: &[Ty]| tys.iter().any(|&ty| is_open(tcx, ty));
    if !ty.has_params(tcx) {
        return false;
    }
    match tcx.kind(ty) {
        TyKind::Adt(_, args)
        | TyKind::FnDef(_, args)
        | TyKind::Closure(_, args)
        | TyKind::Opaque(_, _, args)
        | TyKind::Projection { substs: args, .. } => args.tys().any(|ty| is_open(tcx, ty)),
        TyKind::Tuple(items) => any(&items),
        TyKind::Array(inner, len) => is_open(tcx, inner) || is_open(tcx, len),
        TyKind::Slice(inner) | TyKind::Ptr(_, inner) | TyKind::Ref(_, _, inner) => {
            is_open(tcx, inner)
        }
        TyKind::FnPtr(inputs, output) => any(&inputs) || is_open(tcx, output),
        TyKind::Dyn(refs, bindings, _) => {
            (refs.iter()).any(|one| one.substs.tys().any(|ty| is_open(tcx, ty)))
                || bindings.iter().any(|&(_, ty)| is_open(tcx, ty))
        }
        _ => true,
    }
}

/// Whether `def` is a trait's associated const.
pub(crate) fn in_trait(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let data = ctxt.pkg().def(def);
    data.kind == DefKind::AssocConst
        && (data.parent).is_some_and(|parent| ctxt.pkg().def(parent).kind == DefKind::Trait)
}

/// Whether mono can give a constant of type `ty` its value: a number, `bool`,
/// `char` or `&str`.
#[must_use]
pub fn is_scalar(tcx: &TyCtxt, ty: Ty) -> bool {
    match tcx.kind(ty) {
        TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char => true,
        TyKind::Ref(_, _, inner) => matches!(tcx.kind_ref(inner), TyKind::Str),
        _ => false,
    }
}

/// The error of a constant that a type parameter decides.
pub(crate) fn waits(span: Span) -> ConstError {
    ConstError {
        waits: true,
        ..error(
            codes::E0729,
            span,
            "the value of this constant depends on a type parameter, which is not known here",
        )
    }
}

fn eval(ctxt: &GlobalCtxt<'_>, def: DefId, substs: Substs) -> Result<ConstValue, ConstError> {
    ctxt.read(def);
    let key = (def, substs);
    // At arguments, what it reads depends on them: whoever asks reads that.
    let given = !key.1 .0.is_empty();
    let _reading = (!given).then(|| shiba_hir::reading(shiba_hir::Reader::Body(def)));
    let cached = ctxt
        .consts
        .values
        .lock()
        .ok()
        .and_then(|values| values.get(&key).cloned());
    if let Some(found) = cached {
        if given {
            ctxt.replay("a constant", &key);
        }
        return found;
    }
    let keeping = given.then(|| ctxt.keep("a constant", &key)).flatten();
    let span = ctxt.pkg().def(def).span;
    let mut deep = false;
    let cycle = EVALUATING.with(|stack| {
        let mut stack = stack.borrow_mut();
        let cycle = stack.contains(&key);
        deep = stack.len() > 64;
        if !cycle && !deep {
            stack.push(key.clone());
        }
        cycle
    });
    if deep && !cycle {
        let message = "this constant reads others more than 64 deep";
        return Err(error(codes::E0729, span, message));
    }
    if cycle {
        return Err(error(
            codes::E0729,
            span,
            "this constant is defined in terms of itself",
        ));
    }
    let value = if key.1 .0.is_empty() {
        Eval::new(ctxt).item(def, span)
    } else {
        let ty = ctxt.type_of(def).ok_or_else(|| unsupported(span));
        ty.and_then(|ty| crate::interp::eval_initializer(ctxt, def, ty, key.1.clone()))
    };
    let result = match value {
        // Constants that repeat one another multiply.
        Ok(value) if value.held() > ELEMENT_LIMIT => Err(error(codes::E0729, span, TOO_LONG)),
        other => other,
    };
    EVALUATING.with(|stack| stack.borrow_mut().pop());
    drop(keeping);
    if let Ok(mut values) = ctxt.consts.values.lock() {
        values.insert(key, result.clone());
    }
    result
}

/// Whether `expr` names a constant that another impl of the type has too
/// (`B::<i32>::N`, `B::<u8>::N`): only typeck knows which one is meant.
fn names_rival(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> bool {
    struct Rivals<'a, 'pkg>(&'a GlobalCtxt<'pkg>, bool);
    impl<'hir> shiba_hir::visit::Visitor<'hir> for Rivals<'_, '_> {
        fn walk_expr(&mut self, expr: &'hir HirExpr) {
            if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
                self.1 |= has_rival(self.0, *def);
            }
            shiba_hir::visit::walk::expr(self, expr);
        }
    }
    let mut rivals = Rivals(ctxt, false);
    shiba_hir::visit::Visitor::walk_expr(&mut rivals, expr);
    rivals.1
}

fn has_rival(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let pkg = ctxt.pkg();
    let data = pkg.def(def);
    let Some(own) = data.parent.filter(|&parent| {
        data.kind == DefKind::AssocConst && pkg.def(parent).kind == DefKind::Impl
    }) else {
        return false;
    };
    let Some(TyKind::Adt(adt, _)) = ctxt.type_of(own).map(|ty| ctxt.tcx().kind(ty)) else {
        return false;
    };
    let named = |&imp: &DefId| {
        imp != own && (pkg.children(imp).iter()).any(|&child| pkg.def(child).name == data.name)
    };
    ctxt.inherent_impls_of(adt).iter().any(named)
        || ctxt.impl_trait_ref(own).is_some_and(|reference| {
            ctxt.impls_of_trait_for(reference.trait_, adt)
                .iter()
                .any(named)
        })
}

/// The value of `expr` read as a constant of type `ty`, for a temporary
/// promoted to `'static` (`&[1, 2, 3]`, `&(1, "a")`). An expression with a
/// call in it, or one that is no constant, has none. `body` is where it stands.
///
/// # Errors
/// When it has no value.
pub fn eval_expr(
    ctxt: &GlobalCtxt<'_>,
    body: (DefId, &TypeckResults),
    expr: &HirExpr,
    ty: Ty,
) -> Result<ConstValue, ConstError> {
    let mut eval = Eval::new(ctxt);
    eval.body = Some((body.0, Some(body.1)));
    eval.value(expr, ty)
}

/// Rust's `arithmetic_overflow` and `unconditional_panic`: `E0759` for an
/// integer `+ - * / %` or `-` in `def`'s body whose operands are
/// literals and `const`s and that overflows or divides by zero, for
/// `x / 0`, `x % 0` with a literal or `const` zero, and for a shift
/// by a literal or `const` count past the width.
pub(crate) fn check_arith(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    results: &TypeckResults,
    sink: &mut shiba_diag::ErrorSink,
) {
    if matches!(
        ctxt.pkg().item(def),
        Some(ItemKind::Const(_) | ItemKind::Static(_))
    ) {
        return;
    }
    let Some(body) = ctxt.foreign_body(def) else {
        return;
    };
    let mut walker = Arith {
        ctxt,
        def,
        results,
        found: Vec::new(),
    };
    shiba_hir::visit::Visitor::walk_expr(&mut walker, &body.value);
    for (code, span, message) in walker.found {
        sink.emit(shiba_diag::Diagnostic::error(code, span, message));
    }
}

struct Arith<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    def: DefId,
    results: &'a TypeckResults,
    found: Vec<(Code, Span, String)>,
}

impl Arith<'_, '_> {
    /// Whether `expr` is built only from integer literals and `const` items.
    fn constant(&self, expr: &HirExpr) -> bool {
        match &expr.kind {
            ExprKind::Lit(Lit::Int { .. }) => true,
            ExprKind::Res(Res::Def(def), _) => {
                matches!(self.ctxt.pkg().item(*def), Some(ItemKind::Const(_)))
            }
            ExprKind::Unary(UnOp::Neg, inner) => self.constant(inner),
            ExprKind::Binary(op, lhs, rhs) => {
                foldable(*op) && self.constant(lhs) && self.constant(rhs)
            }
            _ => false,
        }
    }

    /// An associated const without a value for a type too big for the
    /// target, reported where it is used.
    fn check_assoc(&mut self, span: Span, def: DefId) {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        // What a trait's const is at a type parameter, mono knows.
        if data.kind != DefKind::AssocConst || in_trait(self.ctxt, def) {
            return;
        }
        if let Err(error) = eval_const(self.ctxt, def) {
            if error.code == codes::E1021 {
                self.found.push((codes::E1021, span, error.message));
            }
        }
    }

    /// A const that fails at the types it is read at here, unless one is open:
    /// mono knows those. One that waits for no type is reported where declared.
    fn check_read(&mut self, expr: &HirExpr) {
        let tcx = self.ctxt.tcx();
        let key = HirId::new(self.def, expr.id);
        let Some((def, substs)) = self.results.trait_consts.get(&key) else {
            return;
        };
        if substs.tys().any(|ty| is_open(tcx, ty))
            || eval_const(self.ctxt, *def).map_or_else(|error| !error.waits, |_| true)
        {
            return;
        }
        if let Err(error) = eval_const_at(self.ctxt, *def, substs) {
            if !error.waits && !error.message.is_empty() {
                self.found.push((error.code, expr.span, error.message));
            }
        }
    }

    /// A shift (or `<<=`, `>>=`) whose count is a literal or `const`
    /// outside `0..bits`, as Rust's `arithmetic_overflow`.
    fn check_shift(&mut self, expr: &HirExpr) {
        let (target, count) = match &expr.kind {
            ExprKind::Binary(BinOp::Shl | BinOp::Shr, _, rhs) => (expr, &**rhs),
            ExprKind::Assign(AssignOp::ShlAssign | AssignOp::ShrAssign, lhs, rhs) => {
                (&**lhs, &**rhs)
            }
            _ => return,
        };
        if !self.constant(count) {
            return;
        }
        let tcx = self.ctxt.tcx();
        let at = |e: &HirExpr| self.results.expr(HirId::new(self.def, e.id));
        let (Some(ty), Some(count_ty)) = (at(target), at(count)) else {
            return;
        };
        // `isize`/`usize` as 64 bits: never flags a count a 64-bit target takes.
        let bits: i128 = match tcx.kind(ty) {
            TyKind::Int(IntTy::I8) | TyKind::Uint(UintTy::U8) => 8,
            TyKind::Int(IntTy::I16) | TyKind::Uint(UintTy::U16) => 16,
            TyKind::Int(IntTy::I32) | TyKind::Uint(UintTy::U32) => 32,
            TyKind::Int(IntTy::I128) | TyKind::Uint(UintTy::U128) => 128,
            TyKind::Int(_) | TyKind::Uint(_) => 64,
            _ => return,
        };
        let mut eval = Eval::new(self.ctxt);
        eval.body = Some((self.def, Some(self.results)));
        let value = match eval.int(count, count_ty) {
            Ok(Int::Signed(value)) => value,
            Ok(Int::Wide(value)) => i128::try_from(value).unwrap_or(i128::MAX),
            Err(_) => return,
        };
        if !(0..bits).contains(&value) {
            self.found.push((
                codes::E0759,
                expr.span,
                format!(
                    "this shift by {value} overflows `{}`, which has {bits} bits: the count is masked",
                    ty.display(tcx)
                ),
            ));
        }
    }

    fn check(&mut self, expr: &HirExpr) -> bool {
        let tcx = self.ctxt.tcx();
        self.check_shift(expr);
        let (divisor, whole) = match &expr.kind {
            ExprKind::Binary(op, _, rhs) if foldable(*op) => (
                matches!(op, BinOp::Div | BinOp::Rem).then_some(&**rhs),
                self.constant(expr),
            ),
            ExprKind::Unary(UnOp::Neg, inner) => (None, self.constant(inner)),
            _ => return false,
        };
        let divisor = divisor.filter(|rhs| self.constant(rhs));
        if !whole && divisor.is_none() {
            return false;
        }
        let Some(ty) = self.results.expr(HirId::new(self.def, expr.id)) else {
            return false;
        };
        if !matches!(tcx.kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_)) {
            return false;
        }
        let mut eval = Eval::new(self.ctxt);
        eval.body = Some((self.def, Some(self.results)));
        let by_zero = "this operation divides by zero: it panics every time it runs";
        match eval.int(expr, ty) {
            Ok(_) => return true,
            Err(error)
                if whole
                    && error.code == codes::E0729
                    && error.span.lo >= expr.span.lo
                    && error.span.hi <= expr.span.hi =>
            {
                let message = if error.message == DIVIDE_BY_ZERO {
                    by_zero.to_string()
                } else if error.message == overflow_message(ty, tcx) {
                    format!(
                        "this operation overflows `{}`: it panics every time it runs",
                        ty.display(tcx)
                    )
                } else {
                    return false;
                };
                self.found.push((codes::E0759, error.span, message));
                return true;
            }
            Err(_) => {}
        }
        let zero = divisor.and_then(|rhs| eval.int(rhs, ty).ok());
        if matches!(zero, Some(Int::Signed(0) | Int::Wide(0))) {
            self.found
                .push((codes::E0759, expr.span, by_zero.to_string()));
            return true;
        }
        false
    }
}

/// The operators `Eval` folds. Shifts are not here: a count past the width is
/// masked, not a panic.
fn foldable(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
    )
}

impl<'h, 'pkg: 'h> shiba_hir::visit::Visitor<'h> for Arith<'_, 'pkg> {
    fn package(&self) -> Option<&'h shiba_hir::Package> {
        Some(self.ctxt.pkg())
    }

    fn walk_pat(&mut self, pat: &'h shiba_hir::HirPat) {
        if let shiba_hir::PatKind::Res(Res::Def(def)) = &pat.kind {
            self.check_assoc(pat.span, *def);
        }
        shiba_hir::visit::walk::pat(self, pat);
    }

    fn walk_expr(&mut self, expr: &'h HirExpr) {
        if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
            self.check_assoc(expr.span, *def);
            self.check_read(expr);
        }
        if !self.check(expr) {
            shiba_hir::visit::walk::expr(self, expr);
        }
    }
}

/// The result of constant float arithmetic: x86 gives `0.0 / 0.0` a sign that
/// other hosts do not, and a constant is the same on all.
pub(crate) fn one_nan(value: f64) -> f64 {
    if value.is_nan() {
        f64::NAN
    } else {
        value
    }
}

/// The value of the integer or `char` constant `def` at `ty`, as patterns
/// compare it; a `u128` above `i128::MAX` saturates.
pub(crate) fn const_int(ctxt: &GlobalCtxt<'_>, def: DefId, ty: Ty) -> Option<i128> {
    match (eval_declared(ctxt, def).ok()?, ctxt.tcx().kind(ty)) {
        (ConstValue::Int(bits), TyKind::Int(_)) => {
            let shift = 128 - mask(ctxt, ctxt.tcx().kind(ty)).count_ones();
            Some(((bits << shift) as i128) >> shift)
        }
        (ConstValue::Int(bits), TyKind::Uint(UintTy::U128)) => Some(crate::exhaust::shifted(bits)),
        (ConstValue::Int(bits), TyKind::Uint(_)) => Some(i128::try_from(bits).unwrap_or(i128::MAX)),
        (ConstValue::Char(value), TyKind::Char) => Some(i128::from(u32::from(value))),
        _ => None,
    }
}

/// Whether a pattern can compare against `value`: scalars, `&str` and
/// tuples, structs and enums of them.
pub(crate) fn pattern_value(value: &ConstValue) -> bool {
    match value {
        ConstValue::Adt(_, fields) => fields.iter().all(pattern_value),
        ConstValue::Int(_)
        | ConstValue::Float(_)
        | ConstValue::Bool(_)
        | ConstValue::Char(_)
        | ConstValue::Str(_) => true,
        ConstValue::Bytes(_)
        | ConstValue::Array(_)
        | ConstValue::Repeat(..)
        | ConstValue::Slice(_)
        | ConstValue::Fn(_)
        | ConstValue::Dyn(..) => false,
    }
}

/// An integer in flight: every type's values fit an `i128` but `u128`'s.
#[derive(Clone, Copy)]
enum Int {
    Signed(i128),
    Wide(u128),
}

/// Whether the address of `def` alone is its `fn` pointer: an intrinsic has none, and a
/// `#[track_caller]` function takes a hidden argument.
pub(crate) fn has_plain_pointer(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    !(ctxt.pkg().def(def).attrs.iter()).any(|attr| attr.name.name.as_str() == "track_caller")
        && (ctxt.fn_sig(def).and_then(|sig| sig.abi))
            .is_none_or(|abi| abi.as_str() != "shiba-intrinsic")
}

pub(crate) fn not_plain(span: Span) -> ConstError {
    error(
        codes::E0729,
        span,
        "a constant `fn` pointer names a function that is not generic, an intrinsic or `#[track_caller]`",
    )
}

struct Eval<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    depth: u32,
    /// The body that the expression stands in, and its types where the caller has them.
    body: Option<(DefId, Option<&'a TypeckResults>)>,
}

impl<'a, 'pkg> Eval<'a, 'pkg> {
    fn new(ctxt: &'a GlobalCtxt<'pkg>) -> Eval<'a, 'pkg> {
        Eval {
            ctxt,
            depth: 0,
            body: None,
        }
    }

    fn item(&mut self, def: DefId, span: Span) -> Result<ConstValue, ConstError> {
        let value = match self.ctxt.pkg().item(def) {
            Some(ItemKind::Const(data)) => data.value.as_ref(),
            Some(ItemKind::Static(data)) => data.value.as_ref(),
            _ => None,
        };
        let (Some(value), Some(ty)) = (value, self.ctxt.type_of(def)) else {
            return Err(unsupported(span));
        };
        // A closure coerced to `fn` needs the body's types.
        let closures = (self.ctxt.pkg().children(def).iter())
            .any(|&child| self.ctxt.pkg().def(child).kind == DefKind::Closure);
        if closures
            || crate::interp::has_call(self.ctxt, value)
            || crate::interp::has_block_statements(value)
            || names_rival(self.ctxt, value)
        {
            return crate::interp::eval_initializer(self.ctxt, def, ty, Substs::empty());
        }
        self.depth += 1;
        if self.depth > 64 {
            return Err(error(
                codes::E0729,
                span,
                "this constant is defined in terms of itself",
            ));
        }
        let body = self.body.replace((def, None));
        let result = self.value(value, ty);
        self.body = body;
        self.depth -= 1;
        result
    }

    fn value(&mut self, expr: &HirExpr, ty: Ty) -> Result<ConstValue, ConstError> {
        let tcx = self.ctxt.tcx();
        if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
            let kind = self.ctxt.pkg().def(*def).kind;
            if !matches!(
                kind,
                DefKind::Variant | DefKind::Struct | DefKind::Fn | DefKind::AssocFn
            ) {
                return self.named(*def, ty, expr);
            }
        }
        if let ExprKind::Call(callee, _) = &expr.kind {
            let ctor = match &callee.kind {
                ExprKind::Res(Res::Def(def), _) => {
                    let kind = self.ctxt.pkg().def(*def).kind;
                    matches!(kind, DefKind::Variant | DefKind::Struct)
                }
                _ => false,
            };
            if !ctor {
                return Err(call(expr.span));
            }
        }
        if matches!(
            expr.kind,
            ExprKind::Index(..) | ExprKind::Field(..) | ExprKind::TupleField(..)
        ) {
            return self.operand(expr, ty);
        }
        match tcx.kind(ty) {
            TyKind::Int(_) | TyKind::Uint(_) => {
                let value = self.int(expr, ty)?;
                // The bits of the type's width, as SIR's constants hold them.
                Ok(ConstValue::Int(match value {
                    Int::Signed(value) => value as u128 & mask(self.ctxt, tcx.kind(ty)),
                    Int::Wide(value) => value,
                }))
            }
            TyKind::Float(float) => {
                let value = self.float(expr, ty)?;
                Ok(ConstValue::Float(match float {
                    FloatTy::F32 => f64::from(value as f32),
                    FloatTy::F64 => value,
                }))
            }
            TyKind::Bool => self.bool(expr, ty).map(ConstValue::Bool),
            TyKind::Char => match &expr.kind {
                ExprKind::Lit(Lit::Char(value)) => Ok(ConstValue::Char(*value)),
                _ => Err(self.mismatch_or_unsupported(expr, ty)),
            },
            TyKind::Ref(_, _, inner) if matches!(tcx.kind_ref(inner), TyKind::Str) => {
                match &expr.kind {
                    ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) if text.len() > LONG_STR => {
                        Ok(ConstValue::Bytes(std::sync::Arc::from(text.as_bytes())))
                    }
                    ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) => {
                        Ok(ConstValue::Str(Symbol::intern(text)))
                    }
                    _ => Err(self.mismatch_or_unsupported(expr, ty)),
                }
            }
            TyKind::Ref(_, _, inner) if bytes(tcx, inner) => match &expr.kind {
                ExprKind::Lit(Lit::ByteStr(value)) => Ok(ConstValue::Bytes(value.clone())),
                ExprKind::Ref(Mutability::Not, _) => {
                    let mut out = Vec::new();
                    for item in self.elements(expr, inner)? {
                        let ConstValue::Int(bits) = item else {
                            return Err(unsupported(expr.span));
                        };
                        out.push(bits as u8);
                    }
                    Ok(ConstValue::Bytes(std::sync::Arc::from(out)))
                }
                _ => Err(self.mismatch_or_unsupported(expr, ty)),
            },
            TyKind::Ref(_, Mutability::Not, inner)
                if matches!(tcx.kind_ref(inner), TyKind::Slice(_)) =>
            {
                self.elements(expr, inner).map(ConstValue::Slice)
            }
            TyKind::Ref(_, Mutability::Not, inner)
                if matches!(tcx.kind_ref(inner), TyKind::Dyn(..)) =>
            {
                self.dyn_ref(expr, inner)
            }
            TyKind::Unit => match &expr.kind {
                ExprKind::Tuple(items) if items.is_empty() => Ok(ConstValue::Adt(0, Vec::new())),
                _ => Err(unsupported(expr.span)),
            },
            TyKind::Tuple(tys) => match &expr.kind {
                ExprKind::Tuple(items) if items.len() == tys.len() => items
                    .iter()
                    .zip(tys)
                    .map(|(item, ty)| self.value(item, ty))
                    .collect::<Result<_, _>>()
                    .map(|fields| ConstValue::Adt(0, fields)),
                _ => Err(unsupported(expr.span)),
            },
            TyKind::Adt(adt, substs) => self.adt(expr, ty, adt, &substs),
            TyKind::FnPtr(..) => self.function(expr),
            TyKind::Array(element, len) => match &expr.kind {
                ExprKind::Array(items) => items
                    .iter()
                    .map(|item| self.value(item, element))
                    .collect::<Result<_, _>>()
                    .map(ConstValue::Array),
                ExprKind::ArrayRepeat(item, _) => {
                    let item = self.value(item, element)?;
                    let len = (tcx.const_value(len))
                        .and_then(|len| usize::try_from(len).ok())
                        .ok_or_else(|| unsupported(expr.span))?;
                    repeat(item, len, zero_sized(self.ctxt, element), expr.span)
                }
                _ => Err(unsupported(expr.span)),
            },
            _ => Err(unsupported(expr.span)),
        }
    }

    /// `&V` as a `&dyn Trait`, `V` a literal, a non-generic struct or enum
    /// value or a named `const`.
    fn dyn_ref(&mut self, expr: &HirExpr, object: Ty) -> Result<ConstValue, ConstError> {
        let ExprKind::Ref(Mutability::Not, inner) = &expr.kind else {
            return Err(unsupported(expr.span));
        };
        let ty = self
            .concrete(inner)
            // The constant's own type does not say which type this is.
            .filter(|&ty| !is_open(self.ctxt.tcx(), ty))
            .ok_or_else(|| unsupported(inner.span))?;
        let value = self.value(inner, ty)?;
        Ok(ConstValue::Dyn(Box::new(value), ty, object))
    }

    /// The type of a literal, a struct or enum value or a named `const`,
    /// without inference: an unsuffixed literal is `i64`/`f64`, as typeck
    /// defaults it (was `i32`: no vtable, SIGBUS).
    fn concrete(&self, expr: &HirExpr) -> Option<Ty> {
        let tcx = self.ctxt.tcx();
        let suffixed = |suffix: &Option<Symbol>, default: Ty| match suffix {
            Some(suffix) => match shiba_hir::PrimTy::from_name(suffix.as_str())? {
                shiba_hir::PrimTy::Int(int) => Some(tcx.int(crate::lower::int_ty(int))),
                shiba_hir::PrimTy::Uint(uint) => Some(tcx.uint(crate::lower::uint_ty(uint))),
                shiba_hir::PrimTy::Float(float) => Some(tcx.float(crate::lower::float_ty(float))),
                _ => None,
            },
            None => Some(default),
        };
        let def = match &expr.kind {
            ExprKind::Lit(Lit::Int { suffix, .. }) => {
                return suffixed(suffix, tcx.int(IntTy::I64));
            }
            ExprKind::Lit(Lit::Float { suffix, .. }) => {
                return suffixed(suffix, tcx.float(FloatTy::F64));
            }
            ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => {
                return Some(tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, tcx.str())));
            }
            ExprKind::Lit(Lit::Char(_)) => return Some(tcx.intern(TyKind::Char)),
            ExprKind::Lit(Lit::Bool(_)) => return Some(tcx.bool()),
            ExprKind::Res(Res::Def(def), _) | ExprKind::StructLit(Res::Def(def), ..) => *def,
            ExprKind::Call(callee, _) => match &callee.kind {
                ExprKind::Res(Res::Def(def), _) => *def,
                _ => return None,
            },
            _ => return None,
        };
        let data = self.ctxt.pkg().def(def);
        let adt = match data.kind {
            DefKind::Struct => def,
            DefKind::Variant => data.parent?,
            DefKind::Const => return self.ctxt.type_of(def),
            _ => return None,
        };
        let generics = self.ctxt.generics_of(adt);
        if generics.offset != 0 || !generics.params.is_empty() {
            return None;
        }
        Some(tcx.intern(TyKind::Adt(adt, Substs::empty())))
    }

    /// The elements of `&[a, b]`, `&[x; N]` or `&ARRAY` as a `&[T]`.
    fn elements(&mut self, expr: &HirExpr, slice: Ty) -> Result<Vec<ConstValue>, ConstError> {
        let tcx = self.ctxt.tcx();
        let (ExprKind::Ref(Mutability::Not, inner), TyKind::Slice(element)) =
            (&expr.kind, tcx.kind(slice))
        else {
            return Err(unsupported(expr.span));
        };
        match &inner.kind {
            ExprKind::Array(items) => items.iter().map(|item| self.value(item, element)).collect(),
            ExprKind::ArrayRepeat(item, len) => {
                let item = self.value(item, element)?;
                let len = match self.int(len, tcx.uint(UintTy::Usize))? {
                    Int::Signed(len) => usize::try_from(len).ok(),
                    Int::Wide(len) => usize::try_from(len).ok(),
                };
                let len = len.ok_or_else(|| unsupported(inner.span))?;
                elements_of(item, len, inner.span)
            }
            ExprKind::Res(Res::Def(def), _) => {
                let array = self.ctxt.type_of(*def);
                let Some(TyKind::Array(found, _)) = array.map(|ty| tcx.kind(ty)) else {
                    return Err(unsupported(inner.span));
                };
                if found != element {
                    return Err(self.mismatch(element, found, inner.span));
                }
                match self.named(*def, array.unwrap_or(slice), inner)? {
                    ConstValue::Array(items) => Ok(items),
                    ConstValue::Repeat(item, len) => elements_of(*item, len, inner.span),
                    _ => Err(unsupported(inner.span)),
                }
            }
            _ => Err(unsupported(inner.span)),
        }
    }

    /// A struct or enum variant: `S { a: x }`, `S { a: x, ..BASE }`, `S(x)`,
    /// `E::V`, `E::V(x)` or `E::V { a: x }`.
    fn adt(
        &mut self,
        expr: &HirExpr,
        ty: Ty,
        adt: DefId,
        substs: &Substs,
    ) -> Result<ConstValue, ConstError> {
        let pkg = self.ctxt.pkg();
        let Some(def) = self.ctxt.adt_def(adt) else {
            return Err(unsupported(expr.span));
        };
        if let ExprKind::Range(start, end, inclusive) = &expr.kind {
            let name = match (start, end, inclusive) {
                (Some(_), Some(_), false) => "Range",
                (Some(_), Some(_), true) => "RangeInclusive",
                (Some(_), None, _) => "RangeFrom",
                (None, Some(_), false) => "RangeTo",
                (None, Some(_), true) => "RangeToInclusive",
                (None, None, _) => "RangeFull",
            };
            if !pkg.is_std_item(adt, "ops", name) {
                return Err(unsupported(expr.span));
            }
            let mut fields = Vec::new();
            for field in &def.variants[0].fields {
                let value = match field.name.as_str() {
                    "start" => start,
                    "end" => end,
                    // `RangeInclusive::exhausted`.
                    _ => {
                        fields.push(ConstValue::Bool(false));
                        continue;
                    }
                };
                let Some(value) = value else {
                    return Err(unsupported(expr.span));
                };
                fields.push(self.value(value, self.ctxt.field_ty(field, substs))?);
            }
            return Ok(ConstValue::Adt(0, fields));
        }
        let res = match &expr.kind {
            ExprKind::Res(res, _) | ExprKind::StructLit(res, ..) => res,
            ExprKind::Call(callee, _) => match &callee.kind {
                ExprKind::Res(res, _) => res,
                _ => return Err(unsupported(expr.span)),
            },
            _ => return Err(unsupported(expr.span)),
        };
        let Res::Def(ctor) = *res else {
            return Err(unsupported(expr.span));
        };
        let data = pkg.def(ctor);
        let index = if ctor == adt && def.variants.len() == 1 {
            0
        } else if data.kind == DefKind::Variant && data.parent == Some(adt) {
            match def.variants.iter().position(|v| v.name == data.name) {
                Some(index) => index,
                None => return Err(unsupported(expr.span)),
            }
        } else {
            return Err(unsupported(expr.span));
        };
        let variant = &def.variants[index];
        let mut fields = Vec::with_capacity(variant.fields.len());
        match &expr.kind {
            ExprKind::Res(..) if variant.fields.is_empty() => {}
            ExprKind::Call(_, args) if args.len() == variant.fields.len() => {
                for (arg, field) in args.iter().zip(&variant.fields) {
                    fields.push(self.value(arg, self.ctxt.field_ty(field, substs))?);
                }
            }
            ExprKind::StructLit(_, _, given, None) if given.len() == variant.fields.len() => {
                for field in &variant.fields {
                    let Some((_, value)) = given.iter().find(|(name, _)| name.name == field.name)
                    else {
                        return Err(unsupported(expr.span));
                    };
                    fields.push(self.value(value, self.ctxt.field_ty(field, substs))?);
                }
            }
            ExprKind::StructLit(_, _, given, Some(base)) => {
                let ConstValue::Adt(at, mut rest) = self.value(base, ty)? else {
                    return Err(unsupported(base.span));
                };
                if at as usize != index || rest.len() != variant.fields.len() {
                    return Err(unsupported(base.span));
                }
                for (field, slot) in variant.fields.iter().zip(&mut rest) {
                    if let Some((_, value)) = given.iter().find(|(name, _)| name.name == field.name)
                    {
                        *slot = self.value(value, self.ctxt.field_ty(field, substs))?;
                    }
                }
                fields = rest;
            }
            _ => return Err(unsupported(expr.span)),
        }
        Ok(ConstValue::Adt(index as u32, fields))
    }

    /// A function named as a `fn` pointer (or cast to one): not generic, not an intrinsic and
    /// not `#[track_caller]`.
    fn function(&mut self, expr: &HirExpr) -> Result<ConstValue, ConstError> {
        if let ExprKind::Cast(inner, _) = &expr.kind {
            return self.function(inner);
        }
        let ExprKind::Res(Res::Def(def), _) = &expr.kind else {
            return Err(unsupported(expr.span));
        };
        // Of a type's fns of one name, the resolver took the first.
        let def = match self.body {
            Some((owner, results)) if self.ctxt.pkg().def(*def).kind == DefKind::AssocFn => {
                let named = |results: &TypeckResults| {
                    let key = shiba_hir::HirId::new(owner, expr.id);
                    crate::interp::named_fn(self.ctxt, results, key, *def, &Substs::empty())
                };
                if let Some(results) = results {
                    named(results)
                } else {
                    let results = crate::interp::results_of(self.ctxt, owner)?;
                    named(&results)
                }
            }
            _ => *def,
        };
        let data = self.ctxt.pkg().def(def);
        let generics = self.ctxt.generics_of(def);
        let plain = matches!(data.kind, DefKind::Fn | DefKind::AssocFn)
            && generics.offset == 0
            && generics.params.is_empty()
            && has_plain_pointer(self.ctxt, def);
        if !plain {
            return Err(not_plain(expr.span));
        }
        Ok(ConstValue::Fn(def))
    }

    /// A named constant, a field or tuple element of one, or a constant
    /// array indexed by a constant, which must have the type expected here.
    fn operand(&mut self, expr: &HirExpr, ty: Ty) -> Result<ConstValue, ConstError> {
        if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
            return self.named(*def, ty, expr);
        }
        let (value, found) = self.place(expr)?;
        if !self.same(found, ty) {
            return Err(self.mismatch(ty, found, expr.span));
        }
        Ok(value)
    }

    /// The value and type of a constant read in place: `C`, `C.f`, `C.0`,
    /// `C[i]` and chains of them.
    fn place(&mut self, expr: &HirExpr) -> Result<(ConstValue, Ty), ConstError> {
        let tcx = self.ctxt.tcx();
        match &expr.kind {
            ExprKind::Res(Res::Def(def), _) => {
                let ty = self
                    .ctxt
                    .type_of(*def)
                    .ok_or_else(|| unsupported(expr.span))?;
                Ok((self.named(*def, ty, expr)?, ty))
            }
            ExprKind::Field(base, name) => {
                let (value, ty) = self.place(base)?;
                let (TyKind::Adt(adt, substs), ConstValue::Adt(0, fields)) = (tcx.kind(ty), value)
                else {
                    return Err(unsupported(expr.span));
                };
                let def = self
                    .ctxt
                    .adt_def(adt)
                    .ok_or_else(|| unsupported(expr.span))?;
                let variant = def.as_struct().ok_or_else(|| unsupported(expr.span))?;
                let at = variant
                    .fields
                    .iter()
                    .position(|field| field.name == name.name);
                match at.and_then(|at| fields.into_iter().nth(at).map(|value| (at, value))) {
                    Some((at, value)) => {
                        Ok((value, self.ctxt.field_ty(&variant.fields[at], &substs)))
                    }
                    None => Err(unsupported(expr.span)),
                }
            }
            ExprKind::TupleField(base, at) => {
                let (value, ty) = self.place(base)?;
                let ConstValue::Adt(0, fields) = value else {
                    return Err(unsupported(expr.span));
                };
                let at = *at as usize;
                let field = match tcx.kind(ty) {
                    TyKind::Tuple(tys) => tys.get(at).copied(),
                    TyKind::Adt(adt, substs) => self
                        .ctxt
                        .adt_def(adt)
                        .and_then(|def| def.as_struct().and_then(|v| v.fields.get(at)))
                        .map(|field| self.ctxt.field_ty(field, &substs)),
                    _ => None,
                };
                match (field, fields.into_iter().nth(at)) {
                    (Some(field), Some(value)) => Ok((value, field)),
                    _ => Err(unsupported(expr.span)),
                }
            }
            ExprKind::Index(base, index) => {
                let (value, array) = self.place(base)?;
                let TyKind::Array(element, _) = tcx.kind(array) else {
                    return Err(unsupported(base.span));
                };
                let at = match self.int(index, tcx.uint(UintTy::Usize))? {
                    Int::Signed(at) => usize::try_from(at).ok(),
                    Int::Wide(at) => usize::try_from(at).ok(),
                };
                let item = match value {
                    ConstValue::Array(items) => at.and_then(|at| items.into_iter().nth(at)),
                    ConstValue::Repeat(item, len) => at.filter(|&at| at < len).map(|_| *item),
                    _ => return Err(unsupported(base.span)),
                };
                match item {
                    Some(item) => Ok((item, element)),
                    None => Err(error(
                        codes::E0729,
                        expr.span,
                        format!(
                            "this constant indexes past the end of a `{}`",
                            array.display(tcx)
                        ),
                    )),
                }
            }
            ExprKind::Call(..) | ExprKind::MethodCall(..) => Err(call(expr.span)),
            _ => Err(unsupported(expr.span)),
        }
    }

    /// Another constant, which must have the type expected here.
    fn named(&mut self, def: DefId, ty: Ty, expr: &HirExpr) -> Result<ConstValue, ConstError> {
        let span = expr.span;
        let read = (self.body)
            .and_then(|(owner, results)| results?.trait_consts.get(&HirId::new(owner, expr.id)));
        let def = read.map_or(def, |(def, _)| *def);
        let Some(found) = self.ctxt.type_of(def) else {
            return Err(unsupported(span));
        };
        if !matches!(
            self.ctxt.pkg().item(def),
            Some(ItemKind::Const(_) | ItemKind::Static(_))
        ) {
            return Err(unsupported(span));
        }
        if !self.same(found, ty) {
            return Err(self.mismatch(ty, found, span));
        }
        match read {
            Some((_, substs)) => {
                expand(eval_const_at(self.ctxt, def, substs)?, span).map_err(|mut error| {
                    error.span = span;
                    error
                })
            }
            None if in_trait(self.ctxt, def) => Err(waits(span)),
            None => self.item(def, span),
        }
    }

    /// Whether `a` and `b` are one type, lifetimes aside.
    fn same(&self, a: Ty, b: Ty) -> bool {
        let tcx = self.ctxt.tcx();
        a == b || crate::impls::Erase.fold_ty(tcx, a) == crate::impls::Erase.fold_ty(tcx, b)
    }

    fn int(&mut self, expr: &HirExpr, ty: Ty) -> Result<Int, ConstError> {
        let tcx = self.ctxt.tcx();
        let wide = matches!(tcx.kind_ref(ty), TyKind::Uint(UintTy::U128));
        let signed = matches!(tcx.kind_ref(ty), TyKind::Int(_));
        let value = match &expr.kind {
            ExprKind::Lit(Lit::Int { value, suffix }) => {
                if let Some(suffix) = suffix {
                    if suffix.as_str() != ty.display(tcx).to_string() {
                        return Err(self.mismatch_named(ty, suffix.as_str(), expr.span));
                    }
                }
                if wide {
                    Int::Wide(*value)
                } else {
                    match i128::try_from(*value) {
                        Ok(value) => Int::Signed(value),
                        Err(_) => return Err(overflow(ty, expr.span, self.ctxt)),
                    }
                }
            }
            ExprKind::Res(Res::Def(_), _)
            | ExprKind::Index(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..) => {
                return match self.operand(expr, ty)? {
                    ConstValue::Int(bits) if wide => Ok(Int::Wide(bits)),
                    ConstValue::Int(bits) if signed => {
                        let shift = 128 - mask(self.ctxt, tcx.kind(ty)).count_ones();
                        Ok(Int::Signed(((bits << shift) as i128) >> shift))
                    }
                    ConstValue::Int(bits) => Ok(Int::Signed(bits as i128)),
                    _ => Err(unsupported(expr.span)),
                };
            }
            ExprKind::Unary(UnOp::Neg, inner) if signed => match self.negated(inner, ty)? {
                Some(value) => value,
                None => match self.int(inner, ty)? {
                    Int::Signed(value) => value
                        .checked_neg()
                        .map(Int::Signed)
                        .ok_or_else(|| overflow(ty, expr.span, self.ctxt))?,
                    Int::Wide(_) => return Err(unsupported(expr.span)),
                },
            },
            ExprKind::Unary(UnOp::Not, inner) => match self.int(inner, ty)? {
                Int::Signed(value) if signed => Int::Signed(!value),
                Int::Signed(value) => {
                    Int::Signed((!(value as u128) & mask(self.ctxt, tcx.kind(ty))) as i128)
                }
                Int::Wide(value) => Int::Wide(!value),
            },
            ExprKind::Binary(op @ (BinOp::Shl | BinOp::Shr), lhs, rhs) => {
                let a = match self.int(lhs, ty)? {
                    Int::Signed(value) => value as u128,
                    Int::Wide(value) => value,
                };
                // The count has a type of its own.
                let count_ty = self.count_ty(rhs);
                let count = match self.int(rhs, count_ty)? {
                    Int::Signed(count) => u32::try_from(count).ok(),
                    Int::Wide(count) => u32::try_from(count).ok(),
                };
                let kind = tcx.kind(ty);
                let width = int_width(kind, self.ctxt.pointer_size())
                    .ok_or_else(|| unsupported(expr.span))?;
                let bits = shift(*op, a, count, signed, width)
                    .ok_or_else(|| overflow(ty, expr.span, self.ctxt))?;
                if wide {
                    Int::Wide(bits)
                } else if signed {
                    Int::Signed(sext(bits, width))
                } else {
                    Int::Signed(bits as i128)
                }
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let (a, b) = (self.int(lhs, ty)?, self.int(rhs, ty)?);
                let divides = matches!(op, BinOp::Div | BinOp::Rem);
                if divides && matches!(b, Int::Signed(0) | Int::Wide(0)) {
                    return Err(error(codes::E0729, expr.span, DIVIDE_BY_ZERO));
                }
                let result = match (a, b) {
                    (Int::Signed(a), Int::Signed(b)) => match op {
                        BinOp::Add => a.checked_add(b),
                        BinOp::Sub => a.checked_sub(b),
                        BinOp::Mul => a.checked_mul(b),
                        BinOp::Div => a.checked_div(b),
                        BinOp::Rem => a.checked_rem(b),
                        BinOp::BitAnd => Some(a & b),
                        BinOp::BitOr => Some(a | b),
                        BinOp::BitXor => Some(a ^ b),
                        _ => return Err(unsupported(expr.span)),
                    }
                    .map(Int::Signed),
                    (Int::Wide(a), Int::Wide(b)) => match op {
                        BinOp::Add => a.checked_add(b),
                        BinOp::Sub => a.checked_sub(b),
                        BinOp::Mul => a.checked_mul(b),
                        BinOp::Div => a.checked_div(b),
                        BinOp::Rem => a.checked_rem(b),
                        BinOp::BitAnd => Some(a & b),
                        BinOp::BitOr => Some(a | b),
                        BinOp::BitXor => Some(a ^ b),
                        _ => return Err(unsupported(expr.span)),
                    }
                    .map(Int::Wide),
                    _ => return Err(unsupported(expr.span)),
                };
                result.ok_or_else(|| overflow(ty, expr.span, self.ctxt))?
            }
            _ => return Err(self.mismatch_or_unsupported(expr, ty)),
        };
        if let Int::Signed(value) = value {
            let (min, max) =
                crate::check::int_bounds(tcx.kind(ty), self.ctxt.pointer_size()).unwrap_or((0, 0));
            if value < min || value > max as i128 {
                return Err(overflow(ty, expr.span, self.ctxt));
            }
        }
        Ok(value)
    }

    /// The type of a shift's count: an `i64` when nothing in it says.
    fn count_ty(&mut self, expr: &HirExpr) -> Ty {
        let known = self.known_int(expr);
        known.unwrap_or_else(|| self.ctxt.tcx().int(IntTy::I64))
    }

    /// The integer type a suffix or a named constant in `expr` gives it.
    fn known_int(&mut self, expr: &HirExpr) -> Option<Ty> {
        let tcx = self.ctxt.tcx();
        match &expr.kind {
            ExprKind::Lit(Lit::Int { suffix, .. }) => {
                match PrimTy::from_name(suffix.as_ref()?.as_str()) {
                    Some(PrimTy::Int(int)) => Some(tcx.int(crate::lower::int_ty(int))),
                    Some(PrimTy::Uint(uint)) => Some(tcx.uint(crate::lower::uint_ty(uint))),
                    _ => None,
                }
            }
            ExprKind::Res(Res::Def(def), _) => self.ctxt.type_of(*def),
            ExprKind::Index(..) | ExprKind::Field(..) | ExprKind::TupleField(..) => {
                self.place(expr).ok().map(|(_, ty)| ty)
            }
            ExprKind::Unary(_, inner) | ExprKind::Binary(BinOp::Shl | BinOp::Shr, inner, _) => {
                self.known_int(inner)
            }
            ExprKind::Binary(_, lhs, rhs) => self.known_int(lhs).or_else(|| self.known_int(rhs)),
            _ => None,
        }
    }

    /// `-literal`, read as one value so that a type's minimum fits.
    fn negated(&mut self, inner: &HirExpr, ty: Ty) -> Result<Option<Int>, ConstError> {
        let ExprKind::Lit(Lit::Int { value, suffix }) = &inner.kind else {
            return Ok(None);
        };
        let tcx = self.ctxt.tcx();
        if let Some(suffix) = suffix {
            if suffix.as_str() != ty.display(tcx).to_string() {
                return Err(self.mismatch_named(ty, suffix.as_str(), inner.span));
            }
        }
        if *value > 1u128 << 127 {
            return Err(overflow(ty, inner.span, self.ctxt));
        }
        // The caller checks the type's bounds.
        Ok(Some(Int::Signed((*value as i128).wrapping_neg())))
    }

    fn float(&mut self, expr: &HirExpr, ty: Ty) -> Result<f64, ConstError> {
        match &expr.kind {
            ExprKind::Lit(Lit::Float { value, .. }) => Ok(*value),
            ExprKind::Res(Res::Def(_), _)
            | ExprKind::Index(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..) => match self.operand(expr, ty)? {
                ConstValue::Float(value) => Ok(value),
                _ => Err(unsupported(expr.span)),
            },
            ExprKind::Unary(UnOp::Neg, inner) => Ok(-self.float(inner, ty)?),
            ExprKind::Binary(op, lhs, rhs) => {
                let (a, b) = (self.float(lhs, ty)?, self.float(rhs, ty)?);
                match op {
                    BinOp::Add => Ok(one_nan(a + b)),
                    BinOp::Sub => Ok(one_nan(a - b)),
                    BinOp::Mul => Ok(one_nan(a * b)),
                    BinOp::Div => Ok(one_nan(a / b)),
                    _ => Err(unsupported(expr.span)),
                }
            }
            _ => Err(self.mismatch_or_unsupported(expr, ty)),
        }
    }

    fn bool(&mut self, expr: &HirExpr, ty: Ty) -> Result<bool, ConstError> {
        match &expr.kind {
            ExprKind::Lit(Lit::Bool(value)) => Ok(*value),
            ExprKind::Res(Res::Def(_), _)
            | ExprKind::Index(..)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..) => match self.operand(expr, ty)? {
                ConstValue::Bool(value) => Ok(value),
                _ => Err(unsupported(expr.span)),
            },
            ExprKind::Unary(UnOp::Not, inner) => Ok(!self.bool(inner, ty)?),
            ExprKind::Binary(BinOp::And, lhs, rhs) => {
                Ok(self.bool(lhs, ty)? && self.bool(rhs, ty)?)
            }
            ExprKind::Binary(BinOp::Or, lhs, rhs) => Ok(self.bool(lhs, ty)? || self.bool(rhs, ty)?),
            _ => Err(self.mismatch_or_unsupported(expr, ty)),
        }
    }

    /// A literal of another kind is a type mismatch; anything else is not a
    /// constant expression.
    fn mismatch_or_unsupported(&self, expr: &HirExpr, ty: Ty) -> ConstError {
        let found = match &expr.kind {
            ExprKind::Lit(Lit::Int { .. }) => "{integer}",
            ExprKind::Lit(Lit::Float { .. }) => "{float}",
            ExprKind::Lit(Lit::Bool(_)) => "bool",
            ExprKind::Lit(Lit::Char(_)) => "char",
            ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => "&'static str",
            ExprKind::Lit(Lit::ByteStr(_)) => "&'static [u8]",
            ExprKind::Call(..) | ExprKind::MethodCall(..) => return call(expr.span),
            _ => return unsupported(expr.span),
        };
        self.mismatch_named(ty, found, expr.span)
    }

    fn mismatch(&self, want: Ty, found: Ty, span: Span) -> ConstError {
        let found = found.display(self.ctxt.tcx()).to_string();
        self.mismatch_named(want, &found, span)
    }

    fn mismatch_named(&self, want: Ty, found: &str, span: Span) -> ConstError {
        let message = format!(
            "expected `{}`, found `{found}`",
            want.display(self.ctxt.tcx())
        );
        error(codes::E0710, span, message)
    }
}

/// The bits an integer type holds.
fn int_width(kind: TyKind, pointer_size: u64) -> Option<u32> {
    let (min, max) = crate::check::int_bounds(kind, pointer_size)?;
    Some(if min < 0 {
        max.count_ones() + 1
    } else {
        max.count_ones()
    })
}

/// `a << count` or `a >> count` on the bits of a `width`-bit integer: what is
/// shifted out is lost. `None` when the count is not in `0..width`.
pub(crate) fn shift(
    op: BinOp,
    a: u128,
    count: Option<u32>,
    signed: bool,
    width: u32,
) -> Option<u128> {
    let count = count.filter(|&count| count < width)?;
    let mask = u128::MAX >> (128 - width);
    Some(if op == BinOp::Shl {
        (a << count) & mask
    } else if signed {
        (sext(a, width) >> count) as u128 & mask
    } else {
        (a & mask) >> count
    })
}

/// `bits` of a `width`-bit signed integer, sign-extended.
pub(crate) fn sext(bits: u128, width: u32) -> i128 {
    let shift = 128 - width;
    ((bits << shift) as i128) >> shift
}

/// The bits an integer type holds.
fn mask(ctxt: &GlobalCtxt<'_>, kind: TyKind) -> u128 {
    match crate::check::int_bounds(kind, ctxt.pointer_size()) {
        Some((min, max)) if min < 0 => (max << 1) | 1,
        Some((_, max)) => max,
        None => u128::MAX,
    }
}

pub(crate) fn error(code: Code, span: Span, message: impl Into<String>) -> ConstError {
    ConstError {
        code,
        span,
        message: message.into(),
        note: None,
        waits: false,
    }
}

fn unsupported(span: Span) -> ConstError {
    lazy(error(
        codes::E0729,
        span,
        "a constant is built only from literals, other constants, `-`, `!`, `+ - * / %`, `& | ^ << >>`, `&&`, `||`, array literals (`[a, b]`, `[x; N]`), tuples, struct literals (and `..BASE`), enum variants, `&[..]` of these, `&` of a literal or a struct or enum value as a `&dyn Trait`, functions, fields of other constants and indexing a constant array by a constant, and calls of `const fn`s; not from heap types",
    ))
}

fn call(span: Span) -> ConstError {
    lazy(error(
        codes::E0729,
        span,
        "a constant calls only `const fn`s; mark the function `const fn` or compute the value at run time",
    ))
}

pub(crate) fn lazy(error: ConstError) -> ConstError {
    ConstError {
        note: Some(LAZY_NOTE),
        ..error
    }
}

fn overflow(ty: Ty, span: Span, ctxt: &GlobalCtxt<'_>) -> ConstError {
    error(codes::E0729, span, overflow_message(ty, ctxt.tcx()))
}

/// `E1021` for a type whose size reaches the target's bound.
pub(crate) fn too_big(ctxt: &GlobalCtxt<'_>, ty: Ty, span: Span) -> ConstError {
    error(codes::E1021, span, too_big_message(ty, ctxt.tcx()))
}

/// `E1021`'s message, rustc's.
#[must_use]
pub fn too_big_message(ty: Ty, tcx: &shiba_types::TyCtxt) -> String {
    format!(
        "values of the type `{}` are too big for the target architecture",
        ty.display(tcx)
    )
}

/// `E0729`'s message for an integer constant that overflows `ty`. One
/// definition: `interp.rs` reports the same error for a `const fn` body.
pub(crate) fn overflow_message(ty: Ty, tcx: &shiba_types::TyCtxt) -> String {
    format!("this constant overflows `{}`", ty.display(tcx))
}

/// `E0729`'s message for a constant division or remainder by zero.
pub(crate) const DIVIDE_BY_ZERO: &str = "this constant divides by zero";

/// `E0703`'s message for an array length that is not an integer constant.
pub(crate) const ARRAY_LENGTH: &str =
    "an array length must be an integer literal, a const parameter or a constant expression, of type `usize`";

/// Whether `ty` is `[u8]`.
pub(crate) fn bytes(tcx: &shiba_types::TyCtxt, ty: Ty) -> bool {
    match tcx.kind(ty) {
        TyKind::Slice(element) => matches!(tcx.kind_ref(element), TyKind::Uint(UintTy::U8)),
        _ => false,
    }
}
