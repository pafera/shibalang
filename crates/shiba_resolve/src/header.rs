//! Names the lifetimes that an impl's header leaves out: `impl T for S<'_>` is
//! `impl<'x> T for S<'x>`, so that `Self` has the same one everywhere in the impl.

use shiba_ast::{NodeId, Symbol};
use shiba_hir::{DefId, HirTraitRef, HirType, ImplDef, LifetimeParam, Res, TypeKind};
use shiba_span::Span;

/// An argument that is not written at all: `impl T for S`.
const OMITTED: NodeId = NodeId(u32::MAX);

/// `decl` with a name for each, if there is one. Those that were named before are named
/// again: a type in the header may have more lifetimes now. `lifetimes` tells how many a
/// type or trait has, `calls` which traits are `Fn` and its like.
pub(crate) fn named(
    decl: &ImplDef,
    lifetimes: &dyn Fn(DefId) -> usize,
    calls: &dyn Fn(DefId) -> bool,
) -> Option<ImplDef> {
    let mut names = Names {
        lifetimes,
        calls,
        found: Vec::new(),
    };
    let (mut self_ty, mut trait_ref) = (decl.self_ty.clone(), decl.trait_ref.clone());
    names.ty(&mut self_ty);
    if let Some(reference) = &mut trait_ref {
        // Without all of its own it is refused (E0726), as they are written.
        let lifetime = |arg: &HirType| matches!(arg.kind, TypeKind::Lifetime(_));
        if reference.args.iter().any(lifetime) || lifetimes(reference.trait_) == 0 {
            names.trait_ref(reference);
        }
    }
    let found = names.found;
    let own = &decl.generics.lifetimes;
    if found.is_empty()
        && !own
            .iter()
            .any(|lifetime| LifetimeParam::is_left_out(lifetime.name))
    {
        return None;
    }
    let mut decl = decl.clone();
    (decl.self_ty, decl.trait_ref) = (self_ty, trait_ref);
    let own = &mut decl.generics.lifetimes;
    own.retain(|lifetime| !LifetimeParam::is_left_out(lifetime.name));
    own.extend(found);
    Some(decl)
}

struct Names<'a> {
    lifetimes: &'a dyn Fn(DefId) -> usize,
    calls: &'a dyn Fn(DefId) -> bool,
    found: Vec<LifetimeParam>,
}

impl Names<'_> {
    fn fresh(&mut self, span: Span) -> Symbol {
        let name = LifetimeParam::left_out(self.found.len());
        self.found.push(LifetimeParam { name, span });
        name
    }

    fn lifetime(&mut self, name: &mut Symbol, span: Span) {
        if name.as_str() == "_" || LifetimeParam::is_left_out(*name) {
            *name = self.fresh(span);
        }
    }

    fn ty(&mut self, ty: &mut HirType) {
        let span = ty.span;
        match &mut ty.kind {
            TypeKind::Lifetime(name) => self.lifetime(name, span),
            TypeKind::Ref(name, _, inner) => {
                match name {
                    Some(name) => self.lifetime(name, span),
                    None => *name = Some(self.fresh(span)),
                }
                self.ty(inner);
            }
            TypeKind::Res(Res::Def(def), args) => self.args(*def, args, span),
            TypeKind::Res(_, args) | TypeKind::Tuple(args) => {
                for arg in args.iter_mut() {
                    self.ty(arg);
                }
            }
            TypeKind::Ptr(_, inner)
            | TypeKind::Array(inner, _)
            | TypeKind::ArrayInfer(inner)
            | TypeKind::Slice(inner)
            | TypeKind::Qualifier(inner) => self.ty(inner),
            TypeKind::Dyn(refs, bound) => {
                if let Some(bound) = bound {
                    self.lifetime(bound, span);
                }
                for reference in refs {
                    // `dyn Fn(&str)` binds its own.
                    if !(self.calls)(reference.trait_) {
                        self.trait_ref(reference);
                    }
                }
            }
            TypeKind::QPath(self_ty, reference, _) => {
                self.ty(self_ty);
                self.trait_ref(reference);
            }
            _ => {}
        }
    }

    fn trait_ref(&mut self, reference: &mut HirTraitRef) {
        self.args(reference.trait_, &mut reference.args, reference.span);
        for binding in &mut reference.bindings {
            self.ty(&mut binding.ty);
        }
    }

    fn args(&mut self, def: DefId, args: &mut Vec<HirType>, span: Span) {
        let lifetime = |arg: &HirType| matches!(arg.kind, TypeKind::Lifetime(_));
        args.retain(|arg| !(lifetime(arg) && arg.id == OMITTED));
        for arg in args.iter_mut() {
            self.ty(arg);
        }
        if !args.iter().any(lifetime) {
            for index in 0..(self.lifetimes)(def) {
                let arg = HirType {
                    id: OMITTED,
                    span,
                    kind: TypeKind::Lifetime(self.fresh(span)),
                };
                args.insert(index, arg);
            }
        }
    }
}
