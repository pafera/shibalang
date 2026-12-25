//! Whether an impl is one for a written type, read from HIR alone: names are
//! resolved, and array lengths evaluated, before any type is lowered.

use std::borrow::Cow;
use std::cell::Cell;

use shiba_ast::{Lit, Mutability};

use crate::{
    DefData, DefId, DefKind, ExprKind, HirExpr, HirTraitRef, HirType, ImplDef, ItemKind, Package,
    PrimTy, Res, TypeKind, WhereBound,
};

/// How many types `ty` is made of, up to a little over `max`.
fn type_size(ty: &HirType, max: usize) -> usize {
    let all = |list: &[HirType]| {
        (list.iter()).fold(1, |sum, ty| {
            if sum > max {
                sum
            } else {
                sum + type_size(ty, max)
            }
        })
    };
    match &ty.kind {
        TypeKind::Res(_, list) | TypeKind::Tuple(list) => all(list),
        TypeKind::Ref(_, _, ty)
        | TypeKind::Ptr(_, ty)
        | TypeKind::Array(ty, _)
        | TypeKind::Slice(ty) => 1 + type_size(ty, max),
        _ => 1,
    }
}

/// The const parameter that a length or const argument is.
fn const_param(expr: &HirExpr) -> Option<DefId> {
    match &expr.kind {
        ExprKind::Res(Res::Def(id), _) => Some(*id),
        _ => None,
    }
}

/// `ty` with `args` for the parameters of an alias or struct.
fn put_in(ty: &HirType, args: &[(DefId, &HirType)]) -> HirType {
    if args.is_empty() {
        return ty.clone();
    }
    replace(ty, &|ty| {
        let id = match &ty.kind {
            TypeKind::Res(Res::Def(id), _) => Some(*id),
            TypeKind::Const(expr) => const_param(expr),
            _ => None,
        }?;
        let arg = args.iter().find(|(param, _)| *param == id);
        arg.map(|(_, arg)| (*arg).clone())
    })
}

/// `ty` with `own`, the type of its impl, for each `Self`.
#[must_use]
pub fn put_self(ty: &HirType, own: &HirType) -> HirType {
    replace(ty, &|ty| {
        matches!(ty.kind, TypeKind::Res(Res::SelfTy, _)).then(|| own.clone())
    })
}

/// `ty` with what `with` gives for its parts; what is not looked into becomes
/// [`TypeKind::Infer`], which may be anything.
fn replace(ty: &HirType, with: &dyn Fn(&HirType) -> Option<HirType>) -> HirType {
    if let Some(ty) = with(ty) {
        return ty;
    }
    let all = |list: &[HirType]| list.iter().map(|ty| replace(ty, with)).collect::<Vec<_>>();
    let one = |ty: &HirType| Box::new(replace(ty, with));
    let kind = match &ty.kind {
        TypeKind::Res(res, inner) => TypeKind::Res(*res, all(inner)),
        TypeKind::Ref(life, mutability, inner) => TypeKind::Ref(*life, *mutability, one(inner)),
        TypeKind::Ptr(mutability, inner) => TypeKind::Ptr(*mutability, one(inner)),
        TypeKind::Slice(inner) => TypeKind::Slice(one(inner)),
        TypeKind::Array(inner, len) => {
            let len = HirType {
                kind: TypeKind::Const(len.clone()),
                ..ty.clone()
            };
            match replace(&len, with).kind {
                TypeKind::Const(len) => TypeKind::Array(one(inner), len),
                _ => TypeKind::Infer,
            }
        }
        TypeKind::Tuple(items) => TypeKind::Tuple(all(items)),
        TypeKind::FnPtr(inputs, output) => {
            TypeKind::FnPtr(all(inputs), output.as_ref().map(|output| one(output)))
        }
        TypeKind::Dyn(traits, life) => {
            let mut traits = traits.clone();
            for of in &mut traits {
                of.args = all(&of.args);
                for binding in &mut of.bindings {
                    binding.ty = replace(&binding.ty, with);
                }
            }
            TypeKind::Dyn(traits, *life)
        }
        TypeKind::Lifetime(name) => TypeKind::Lifetime(*name),
        TypeKind::Never => TypeKind::Never,
        TypeKind::Const(expr) => match expr.kind {
            ExprKind::Lit(_) | ExprKind::Res(Res::Def(_), None) => ty.kind.clone(),
            _ => TypeKind::Infer,
        },
        _ => TypeKind::Infer,
    };
    HirType { kind, ..ty.clone() }
}

/// Whether two lengths or const arguments are the same: known for literals only.
fn same_const(left: &HirExpr, right: &HirExpr) -> Fit {
    match (&left.kind, &right.kind) {
        (
            ExprKind::Lit(Lit::Int { value: left, .. }),
            ExprKind::Lit(Lit::Int { value: right, .. }),
        ) => {
            if left == right {
                Fit::Yes
            } else {
                Fit::No
            }
        }
        _ => Fit::Maybe,
    }
}

/// Whether an impl applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    No,
    Maybe,
    Yes,
}

impl Fit {
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        self.min(other)
    }
}

/// How an impl fits a type.
#[derive(Debug, Clone, Copy)]
pub struct Applies {
    /// The type written after `impl`.
    pub header: Fit,
    /// Whether the parameters that have to be are `Sized`.
    pub sized: Fit,
    pub bounds: Fit,
}

impl Applies {
    #[must_use]
    pub fn surely(self) -> bool {
        self.header.and(self.sized).and(self.bounds) == Fit::Yes
    }
}

/// The bounds that hold where a type is written.
#[derive(Debug, Clone, Default)]
pub struct Around<'a> {
    /// The `where` clauses of each item around, whose parameters the type may name.
    pub items: Vec<(DefId, &'a [WhereBound])>,
    /// Whether there are no others.
    pub all: bool,
}

impl Around<'_> {
    fn clauses(&self) -> impl Iterator<Item = &WhereBound> + Clone {
        self.items.iter().flat_map(|(_, clauses)| *clauses)
    }

    /// Whether a type made of parameters may have a trait that no impl gives it:
    /// `where Vec<T>: Tr`.
    #[must_use]
    pub fn composed(&self) -> bool {
        !self.all
            || (self.clauses()).any(|clause| {
                (clause.self_ty || clause.proj.is_some()) && !clause.traits.is_empty()
            })
    }
}

/// Definitions to match impl headers with.
pub trait Headers {
    fn data(&self, id: DefId) -> &DefData;
    fn kind(&self, id: DefId) -> Option<&ItemKind>;

    /// The impls of `trait_`, and whether there are no others: `std`'s traits have
    /// built-in ones.
    fn impls_of(&self, _trait_: DefId) -> (&[DefId], bool) {
        (&[], false)
    }

    /// Whether `trait_` is `std`'s of that name.
    fn is_std(&self, _trait_: DefId, _name: &str) -> bool {
        false
    }

    /// How the impl `imp`, which is `of`, fits `ty`.
    fn impl_applies(&self, imp: DefId, of: &ImplDef, ty: &HirType, around: &Around<'_>) -> Applies {
        let relaxed = |of: &ImplDef, param: DefId| {
            (of.where_.iter()).any(|bound| bound.unsized_ && bound.param == param)
        };
        let mut bound = Vec::new();
        let header = self.header_fits(Some(imp), &of.self_ty, ty, &mut bound, 0);
        let sized = bound.iter().fold(Fit::Yes, |fit, (param, ty)| {
            fit.and(if relaxed(of, *param) {
                Fit::Yes
            } else {
                self.type_sized(ty, &|param| self.param_sized(param, around), 0)
            })
        });
        let same = |ty: &HirType, id: DefId| matches!(&ty.kind, TypeKind::Res(Res::Def(of), args) if *of == id && args.is_empty());
        // A bound that `around` has on the same parameter holds.
        let holds = |clause: &WhereBound| {
            let Some((_, ty)) = bound.iter().find(|(param, _)| *param == clause.param) else {
                return false;
            };
            !clause.self_ty
                && clause.proj.is_none()
                && clause.traits.iter().all(|of| {
                    of.args.is_empty()
                        && of.bindings.is_empty()
                        && around.clauses().any(|own| {
                            !own.self_ty
                                && own.proj.is_none()
                                && same(ty, own.param)
                                && (own.traits.iter())
                                    .any(|own| self.bound_gives(own, &|id| id == of.trait_))
                        })
                })
        };
        let bounds = of.where_.iter().fold(Fit::Yes, |fit, clause| {
            let ty = bound.iter().find(|(param, _)| *param == clause.param);
            let simple = !clause.self_ty && clause.proj.is_none();
            fit.and(match ty {
                _ if holds(clause) => Fit::Yes,
                Some((_, ty)) if simple => (clause.traits.iter())
                    .fold(Fit::Yes, |fit, of| fit.and(self.has_impl(of, ty, around))),
                _ => Fit::Maybe,
            })
        });
        Applies {
            header,
            sized,
            bounds,
        }
    }

    /// Whether a type parameter is `Sized`.
    fn param_sized(&self, param: DefId, around: &Around<'_>) -> Fit {
        let owner = self.data(param).parent;
        if !around.items.iter().any(|(id, _)| Some(*id) == owner) {
            return Fit::Maybe;
        }
        let mut on = (around.clauses())
            .filter(|clause| clause.param == param && !clause.self_ty && clause.proj.is_none());
        // `T: ?Sized + Clone` is `Sized` by `Clone`.
        let sized = |of: &HirTraitRef| self.bound_gives(of, &|id| self.is_std(id, "Sized"));
        if !on.clone().any(|clause| clause.unsized_)
            || on.clone().flat_map(|clause| &clause.traits).any(sized)
        {
            Fit::Yes
        } else if around.all && on.all(|clause| clause.traits.is_empty()) {
            Fit::No
        } else {
            // A trait with arguments may be `Sized` too.
            Fit::Maybe
        }
    }

    /// Whether `ty` may name a parameter, so that it stands for more than one type.
    fn names_param(&self, ty: &HirType) -> bool {
        let found = Cell::new(false);
        let param = |id| matches!(self.data(id).kind, DefKind::TypeParam | DefKind::ConstParam);
        replace(ty, &|ty| {
            let is = match &ty.kind {
                TypeKind::Res(Res::Def(id), _) => param(*id),
                TypeKind::Res(Res::SelfTy, _) | TypeKind::QPath(..) => true,
                TypeKind::Const(expr) => {
                    !matches!(expr.kind, ExprKind::Lit(_)) && const_param(expr).is_none_or(param)
                }
                _ => false,
            };
            found.set(found.get() || is);
            found.get().then(|| HirType {
                kind: TypeKind::Infer,
                ..ty.clone()
            })
        });
        found.get()
    }

    /// Whether an impl that has no bounds gives `ty` the trait `wanted`, or none can.
    fn has_impl(&self, wanted: &HirTraitRef, ty: &HirType, around: &Around<'_>) -> Fit {
        let mut ty = Cow::Borrowed(ty);
        for _ in 0..16 {
            match self.expand_alias(&ty) {
                Some(next) => ty = Cow::Owned(next),
                None => break,
            }
        }
        // A parameter's own bounds and `dyn Tr` give impls that nobody wrote.
        let plain = match &ty.kind {
            TypeKind::Res(Res::Prim(_), _) => true,
            TypeKind::Res(Res::Def(id), _) => {
                matches!(self.data(*id).kind, DefKind::Struct | DefKind::Enum)
            }
            TypeKind::Ref(..)
            | TypeKind::Ptr(..)
            | TypeKind::Array(..)
            | TypeKind::Slice(_)
            | TypeKind::Tuple(_) => true,
            _ => false,
        };
        if !plain {
            return Fit::Maybe;
        }
        let copied = match &ty.kind {
            TypeKind::Res(Res::Prim(prim), _) => *prim != PrimTy::Str,
            TypeKind::Ref(_, Mutability::Not, _) | TypeKind::Ptr(..) => true,
            TypeKind::Tuple(items) => items.is_empty(),
            _ => false,
        };
        if copied
            && ["Copy", "Clone"]
                .iter()
                .any(|name| self.is_std(wanted.trait_, name))
        {
            return Fit::Yes;
        }
        let (impls, all) = self.impls_of(wanted.trait_);
        let plain = wanted.args.is_empty() && wanted.bindings.is_empty();
        let none = if all { Fit::No } else { Fit::Maybe };
        let fit = impls.iter().fold(none, |fit, &imp| {
            let Some(ItemKind::Impl(of)) = self.kind(imp) else {
                return fit.max(Fit::Maybe);
            };
            // The trait's own arguments may be defaults.
            let plain = plain
                && (of.trait_ref.as_ref()).is_some_and(|of| of.args.is_empty())
                && of.where_.iter().all(|clause| clause.traits.is_empty());
            if plain {
                let applies = self.impl_applies(imp, of, &ty, around);
                return fit.max(applies.header.and(applies.sized));
            }
            let header = self.header_fits(Some(imp), &of.self_ty, &ty, &mut Vec::new(), 0);
            fit.max(header.min(Fit::Maybe))
        });
        if fit == Fit::No && around.composed() && self.names_param(&ty) {
            return Fit::Maybe;
        }
        fit
    }

    /// Whether `ty` is `Sized`: a struct or tuple is if its last field is, a parameter
    /// unless `open` says it is `?Sized`.
    fn type_sized(&self, ty: &HirType, open: &dyn Fn(DefId) -> Fit, depth: u32) -> Fit {
        if depth > 16 {
            return Fit::Maybe;
        }
        if let Some(ty) = self.expand_alias(ty) {
            return self.type_sized(&ty, open, depth + 1);
        }
        let (id, args) = match &ty.kind {
            TypeKind::Res(Res::Prim(PrimTy::Str), _) | TypeKind::Slice(_) | TypeKind::Dyn(..) => {
                return Fit::No
            }
            TypeKind::QPath(..) | TypeKind::Infer => return Fit::Maybe,
            TypeKind::Tuple(items) => {
                let last = items.last();
                return last.map_or(Fit::Yes, |last| self.type_sized(last, open, depth + 1));
            }
            TypeKind::Res(Res::Def(id), args) => (*id, args),
            TypeKind::Res(Res::Prim(_), _) => return Fit::Yes,
            TypeKind::Res(..) => return Fit::Maybe,
            _ => return Fit::Yes,
        };
        match self.data(id).kind {
            DefKind::Enum => return Fit::Yes,
            DefKind::TypeParam => return open(id),
            DefKind::Struct => {}
            _ => return Fit::Maybe,
        }
        let Some(ItemKind::Struct(of)) = self.kind(id) else {
            return Fit::Maybe;
        };
        let Some(field) = of.fields.last() else {
            return Fit::Yes;
        };
        let params = of.generics.params.iter().map(|param| param.def_id);
        let args = args
            .iter()
            .filter(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)));
        let args: Vec<(DefId, &HirType)> = params.zip(args).collect();
        let relaxed =
            |param: DefId| (of.where_.iter()).any(|bound| bound.unsized_ && bound.param == param);
        // Of a parameter left out, or one that is always `Sized`, only that matters.
        let given: Vec<_> = (args.iter().copied())
            .filter(|&(param, ty)| relaxed(param) && type_size(ty, 1000) <= 1000)
            .collect();
        let own = |param| of.generics.params.iter().any(|of| of.def_id == param);
        let open = |param: DefId| match (relaxed(param), own(param)) {
            (true, _) => Fit::Maybe,
            (false, true) => Fit::Yes,
            (false, false) => open(param),
        };
        self.type_sized(&put_in(&field.ty, &given), &open, depth + 1)
    }

    /// Whether the bound `own` gives the trait `wanted`, itself or by a supertrait.
    fn bound_gives(&self, own: &HirTraitRef, wanted: &dyn Fn(DefId) -> bool) -> bool {
        let mut pending = vec![own];
        let mut seen: Vec<DefId> = Vec::new();
        while let Some(of) = pending.pop() {
            if !of.args.is_empty() || seen.contains(&of.trait_) {
                continue;
            }
            if wanted(of.trait_) {
                return true;
            }
            seen.push(of.trait_);
            if let Some(ItemKind::Trait(decl)) = self.kind(of.trait_) {
                pending.extend(&decl.supertraits);
            }
        }
        false
    }

    /// Whether `ty` is what the header `of` of the impl `imp` is for; `bound` holds the
    /// parameters of `imp` met so far. Without `imp` both are types of their own.
    fn header_fits(
        &self,
        imp: Option<DefId>,
        of: &HirType,
        ty: &HirType,
        bound: &mut Vec<(DefId, HirType)>,
        depth: u32,
    ) -> Fit {
        // Bounded: an alias may name itself (E0701).
        if depth > 16 {
            return Fit::Maybe;
        }
        if let Some(of) = self.expand_alias(of) {
            return self.header_fits(imp, &of, ty, bound, depth + 1);
        }
        if let Some(ty) = self.expand_alias(ty) {
            return self.header_fits(imp, of, &ty, bound, depth + 1);
        }
        let kind_of = |id: DefId| self.data(id).kind;
        let param = |ty: &HirType| match &ty.kind {
            TypeKind::Res(Res::Def(id), _)
                if matches!(kind_of(*id), DefKind::TypeParam | DefKind::ConstParam) =>
            {
                Some(*id)
            }
            TypeKind::Const(expr) => {
                const_param(expr).filter(|&id| kind_of(id) == DefKind::ConstParam)
            }
            _ => None,
        };
        if let Some(id) = param(of).filter(|&id| imp.is_some() && self.data(id).parent == imp) {
            if let Some((_, first)) = bound.iter().find(|(param, _)| *param == id) {
                // `imp` may be the impl around, whose parameters `first` names.
                return self.header_fits(None, first, ty, &mut Vec::new(), depth + 1);
            }
            bound.push((id, ty.clone()));
            return Fit::Yes;
        }
        // The same parameter of our own impl; another const parameter may be equal.
        match (param(of), param(ty)) {
            (Some(left), Some(right)) if left == right => return Fit::Yes,
            (Some(id), _) | (_, Some(id)) if kind_of(id) == DefKind::ConstParam => {
                // Our own stands for any value, so it is no other parameter nor one value.
                let named = |id| kind_of(id) == DefKind::Const;
                let plain = |ty: &HirType| {
                    param(ty).is_some()
                        || match &ty.kind {
                            TypeKind::Res(Res::Def(id), _) => named(*id),
                            TypeKind::Const(expr) => {
                                matches!(expr.kind, ExprKind::Lit(_))
                                    || const_param(expr).is_some_and(named)
                            }
                            _ => false,
                        }
                };
                return if plain(of) && plain(ty) {
                    Fit::No
                } else {
                    Fit::Maybe
                };
            }
            _ => {}
        }
        // What may be any type once it is known.
        let known = |ty: &HirType| match &ty.kind {
            TypeKind::Res(Res::Prim(_), _) => true,
            TypeKind::Res(Res::Def(id), _) => matches!(
                self.data(*id).kind,
                DefKind::Struct | DefKind::Enum | DefKind::TypeParam
            ),
            TypeKind::Ref(..)
            | TypeKind::Ptr(..)
            | TypeKind::Array(..)
            | TypeKind::Slice(_)
            | TypeKind::Tuple(_)
            | TypeKind::FnPtr(..)
            | TypeKind::Dyn(..)
            | TypeKind::Const(_)
            | TypeKind::Never => true,
            _ => false,
        };
        if !known(of) || !known(ty) {
            return Fit::Maybe;
        }
        let mut all = |left: &[HirType], right: &[HirType]| {
            let types = |list: &[HirType]| -> Vec<HirType> {
                (list.iter())
                    .filter(|ty| !matches!(ty.kind, TypeKind::Lifetime(_)))
                    .cloned()
                    .collect()
            };
            let (left, right) = (types(left), types(right));
            // Reported elsewhere.
            let start = if left.len() == right.len() {
                Fit::Yes
            } else {
                Fit::Maybe
            };
            (left.iter().zip(&right)).fold(start, |fit, (of, ty)| {
                fit.and(self.header_fits(imp, of, ty, bound, depth + 1))
            })
        };
        match (&of.kind, &ty.kind) {
            (TypeKind::Res(of, left), TypeKind::Res(ty, right)) => {
                if of != ty {
                    return Fit::No;
                }
                let Res::Def(id) = of else {
                    return all(left, right);
                };
                match (self.whole_args(*id, left), self.whole_args(*id, right)) {
                    (Some(left), Some(right)) => all(&left, &right),
                    _ => Fit::Maybe,
                }
            }
            (TypeKind::Tuple(left), TypeKind::Tuple(right)) => {
                if left.len() == right.len() {
                    all(left, right)
                } else {
                    Fit::No
                }
            }
            (TypeKind::Slice(of), TypeKind::Slice(ty)) => {
                self.header_fits(imp, of, ty, bound, depth + 1)
            }
            (TypeKind::Ref(_, left, of), TypeKind::Ref(_, right, ty))
            | (TypeKind::Ptr(left, of), TypeKind::Ptr(right, ty)) => {
                if left == right {
                    self.header_fits(imp, of, ty, bound, depth + 1)
                } else {
                    Fit::No
                }
            }
            (TypeKind::Array(of, left), TypeKind::Array(ty, right)) => {
                let len = |len: &HirExpr| HirType {
                    kind: TypeKind::Const(Box::new(len.clone())),
                    ..(**of).clone()
                };
                (self.header_fits(imp, of, ty, bound, depth + 1)).and(self.header_fits(
                    imp,
                    &len(left),
                    &len(right),
                    bound,
                    depth + 1,
                ))
            }
            (TypeKind::Const(left), TypeKind::Const(right)) => {
                let named = |expr| const_param(expr).filter(|&id| kind_of(id) == DefKind::Const);
                if named(left).is_some() && named(left) == named(right) {
                    Fit::Yes
                } else {
                    same_const(left, right)
                }
            }
            (TypeKind::Dyn(left, _), TypeKind::Dyn(right, _)) => {
                let has = |list: &[HirTraitRef], id| list.iter().any(|of| of.trait_ == id);
                if !left.iter().all(|of| has(right, of.trait_))
                    || !right.iter().all(|of| has(left, of.trait_))
                {
                    return Fit::No;
                }
                left.iter().fold(Fit::Yes, |fit, of| {
                    let mut same = right.iter().filter(|ty| ty.trait_ == of.trait_);
                    let (Some(ty), None) = (same.next(), same.next()) else {
                        return fit.and(Fit::Maybe);
                    };
                    let mut fit = fit.and(all(&of.args, &ty.args));
                    if of.bindings.len() != ty.bindings.len() {
                        fit = fit.and(Fit::Maybe);
                    }
                    for left in &of.bindings {
                        let right = ty.bindings.iter().find(|right| right.assoc == left.assoc);
                        fit = fit.and(right.map_or(Fit::Maybe, |right| {
                            all(
                                std::slice::from_ref(&left.ty),
                                std::slice::from_ref(&right.ty),
                            )
                        }));
                    }
                    fit
                })
            }
            (TypeKind::Never, TypeKind::Never) => Fit::Yes,
            (TypeKind::FnPtr(left, of), TypeKind::FnPtr(right, ty)) => {
                if left.len() != right.len() {
                    return Fit::No;
                }
                match (of, ty) {
                    (None, None) => all(left, right),
                    (Some(of), Some(ty)) => {
                        all(left, right).and(self.header_fits(imp, of, ty, bound, depth + 1))
                    }
                    // `()` may be written or not.
                    _ => Fit::Maybe,
                }
            }
            _ => Fit::No,
        }
    }

    /// The type an alias names, its arguments put in.
    fn expand_alias(&self, ty: &HirType) -> Option<HirType> {
        let TypeKind::Res(Res::Def(id), args) = &ty.kind else {
            return None;
        };
        let Some(ItemKind::TypeAlias(alias)) = self.kind(*id) else {
            return None;
        };
        let args = self.whole_args(*id, args)?;
        // An alias that names itself (E0701) could grow without end.
        if args.iter().any(|ty| type_size(ty, 1000) > 1000) {
            return None;
        }
        let params = alias.generics.params.iter().map(|param| param.def_id);
        let args: Vec<(DefId, &HirType)> = params.zip(&args).collect();
        alias.ty.as_ref().map(|ty| put_in(ty, &args))
    }

    /// The type and const arguments `args` of `id`, those left out by their defaults.
    fn whole_args(&self, id: DefId, args: &[HirType]) -> Option<Vec<HirType>> {
        let mut whole: Vec<HirType> = (args.iter())
            .filter(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)))
            .cloned()
            .collect();
        let params = match self.kind(id) {
            Some(ItemKind::TypeAlias(of)) => &of.generics.params,
            Some(ItemKind::Struct(of)) => &of.generics.params,
            Some(ItemKind::Enum(of)) => &of.generics.params,
            _ => return Some(whole),
        };
        for param in params.iter().skip(whole.len()) {
            let default = param.default.as_ref()?;
            let before = params.iter().map(|param| param.def_id);
            let before: Vec<(DefId, &HirType)> = before.zip(&whole).collect();
            let default = put_in(default, &before);
            whole.push(default);
        }
        Some(whole)
    }
}

impl Headers for Package {
    fn data(&self, id: DefId) -> &DefData {
        self.def(id)
    }

    fn kind(&self, id: DefId) -> Option<&ItemKind> {
        self.item(id)
    }
}
