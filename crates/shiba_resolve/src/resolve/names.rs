//! Looking up names and reporting unknown ones.

use super::{
    ast, codes, edit_distance, fold_name, hir, is_relative, near_name, relative_spelling,
    same_case_class, std_modules, Ctx, DefId, DefKind, Diagnostic, Fix, FxHashMap, FxHashSet,
    ImplHead, ModulePath, Res, Resolver, Span, Symbol,
};

impl Resolver<'_> {
    // ---- names ------------------------------------------------------------

    /// The name `module` imported as `name` in one namespace.
    pub(super) fn imported(&self, module: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        let imported = self.imports.get(&module)?;
        (if type_ns {
            imported.type_ns.get(&name)
        } else {
            imported.value_ns.get(&name)
        })
        .copied()
    }

    /// Bind `name` to `def` in every namespace `def` lives in.
    pub(super) fn insert_imported(&mut self, module: DefId, name: Symbol, def: DefId) {
        let kind = self.package.def(def).kind;
        let both = !kind.in_type_ns() && !kind.in_value_ns();
        let names = self.imports.to_mut().entry(module).or_default();
        if kind.in_type_ns() || both {
            names.type_ns.insert(name, def);
        }
        if kind.in_value_ns() || both {
            names.value_ns.insert(name, def);
        }
    }

    /// A child of `parent` in either namespace.
    pub(super) fn child(&self, parent: DefId, name: Symbol) -> Option<DefId> {
        self.child_named(parent, name, true)
            .or_else(|| self.child_named(parent, name, false))
            // A `pub use` in the module exports the name through it.
            .or_else(|| {
                self.reexports
                    .get(&parent)
                    .and_then(|names| names.get(&name).copied())
            })
            // `…::<dir>::mod::<name>`: `mod.shiba` is the module itself, so
            // `mod` aliases the parent module.
            .or_else(|| {
                if name.as_str() == "mod" {
                    let is_mod = self.package.def(parent).kind == DefKind::Mod;
                    is_mod.then_some(parent)
                } else {
                    None
                }
            })
    }

    /// `use std::a::Name` where std has `Name` under another path: the module
    /// `std_modules` names (types and traits only: a function of the same
    /// name elsewhere is usually another one), else the path without its
    /// next-to-last module (`std::collections::hash_map::HashMap`). The
    /// path and the span of the written one.
    pub(super) fn std_elsewhere(&self, import: &hir::Import) -> Option<(String, Span)> {
        let path = &import.path;
        if import.list.is_some() || path.len() < 3 || path[0].as_str() != "std" {
            return None;
        }
        let mut name = *path.last()?;
        // Rust's `btree_map::Entry` is shiba's `BTreeEntry`.
        if name.as_str() == "Entry" && path[path.len() - 2].as_str() == "btree_map" {
            name = Symbol::intern("BTreeEntry");
        }
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        let mut shorter: Vec<Symbol> = path[..path.len() - 2].to_vec();
        shorter.push(name);
        let found = if path.len() > 3 && self.walk(import.module, &shorter, &none).is_ok() {
            shorter
                .iter()
                .map(|segment| segment.as_str())
                .collect::<Vec<_>>()
                .join("::")
        } else {
            if !name.as_str().starts_with(|c: char| c.is_ascii_uppercase()) {
                return None;
            }
            // Every std module that exports it, the same item: Rust's own
            // module (`iter`) before shiba's (`iter_ext`).
            let std = self.path_head(import.module, Symbol::intern("std"))?;
            let mut found: Vec<(Symbol, DefId)> = Vec::new();
            for &module in self.package.children(std) {
                let data = self.package.def(module);
                if data.kind == DefKind::Mod {
                    if let Some(id) = self.child(module, name) {
                        found.push((data.name, id));
                    }
                }
            }
            if found.iter().any(|&(_, id)| id != found[0].1) {
                return None;
            }
            found.sort_by_key(|(module, _)| (module.as_str().contains('_'), module.as_str()));
            format!("std::{}::{name}", found.first()?.0)
        };
        let first = import.name_spans.first()?;
        let last = import.name_spans.get(path.len() - 1)?;
        Some((found, first.merge(*last)))
    }

    /// The value-namespace item `name` of `parent`, its own or re-exported.
    pub(super) fn value_child(&self, parent: DefId, name: Symbol) -> Option<DefId> {
        self.child_named(parent, name, false).or_else(|| {
            let id = *self.reexports.get(&parent)?.get(&name)?;
            self.package.def(id).kind.in_value_ns().then_some(id)
        })
    }

    /// The associated item `name` of `id`, reached through an impl block, a type
    /// parameter's bound or a trait's supertraits.
    pub(super) fn assoc(&self, id: DefId, name: Symbol) -> Option<DefId> {
        match self.package.def(id).kind {
            DefKind::TypeParam => self.bound_item(id, name),
            DefKind::Trait => self.supertrait_item(id, name, 0),
            // `Self::N` in an impl that keeps the trait's default.
            DefKind::Impl => self.default_item(&[id], name).or_else(|| {
                let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
                    return None;
                };
                let supers = self.super_assoc_types(id, name);
                if !supers.is_empty() {
                    return match supers[..] {
                        [trait_] => self.super_assoc_type(id, trait_, name),
                        _ => None,
                    };
                }
                match decl.self_ty.kind {
                    hir::TypeKind::Res(Res::Def(ty), _) => self.impl_item(self.unaliased(ty), name),
                    _ => None,
                }
            }),
            _ => self.impl_item(id, name),
        }
    }

    /// A trait's defaulted const or fn `name` that one of `impls` does
    /// not override; `None` when two traits have a fn of that name.
    pub(super) fn default_item(&self, impls: &[DefId], name: Symbol) -> Option<DefId> {
        let mut fns = Vec::new();
        for &id in impls {
            let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
                continue;
            };
            let Some(reference) = &decl.trait_ref else {
                continue;
            };
            let Some(found) = self.child(reference.trait_, name) else {
                continue;
            };
            if !self.can_name(reference.trait_) {
                continue;
            }
            match self.package.def(found).kind {
                DefKind::AssocConst => return Some(found),
                DefKind::AssocFn if !fns.contains(&found) => fns.push(found),
                _ => {}
            }
        }
        match fns[..] {
            [only] => Some(only),
            _ => None,
        }
    }

    /// Whether the package being lowered can name the trait `of`.
    fn can_name(&self, of: DefId) -> bool {
        self.package.base().can_name(self.home, of)
    }

    /// An item of an impl block whose self type is `id`.
    pub(super) fn impl_item(&self, id: DefId, name: Symbol) -> Option<DefId> {
        self.impls_of(ImplHead::Def(id), name)
    }

    /// An item of an impl block whose self type is the primitive `prim`.
    pub(super) fn prim_item(&self, prim: hir::PrimTy, name: Symbol) -> Option<DefId> {
        self.impls_of(ImplHead::Prim(prim), name)
    }

    /// The associated fn, const or variant `name` of the type an
    /// alias stands for; a variant alone in the type namespace.
    pub(super) fn alias_item(
        &self,
        module: DefId,
        alias: DefId,
        name: Symbol,
        type_ns: bool,
    ) -> Option<DefId> {
        if self.package.def(alias).kind != DefKind::TypeAlias {
            return None;
        }
        let head = self.alias_head(alias);
        if let Some(ImplHead::Def(id)) = head {
            let variant = (self.package.def(id).kind == DefKind::Enum)
                .then(|| self.child(id, name))
                .flatten();
            if variant.is_some() {
                return variant;
            }
        }
        match head {
            _ if type_ns => None,
            Some(ImplHead::Prim(prim)) => self.prim_item(prim, name),
            Some(ImplHead::Def(id)) => self.impl_item(id, name),
            None => {
                let wanted = match self.package.item(alias) {
                    Some(hir::ItemKind::TypeAlias(item)) => item.ty.clone(),
                    _ => None,
                };
                match wanted {
                    Some(wanted) => self.scoped_trait_item(module, name, &wanted),
                    None => self.scoped_trait_item_any(module, name),
                }
            }
        }
    }

    /// `name` in the first impl block filed under `head` that has it.
    /// The traits in scope at `module` that give a type of `head` a
    /// `kind` item `name` (its own impls, then blanket ones). An
    /// inherent item does not suppress them; typeck prefers an
    /// applicable inherent impl, as rustc does.
    pub(super) fn assoc_traits(
        &self,
        module: DefId,
        around: Option<DefId>,
        head: ImplHead,
        name: Symbol,
        kind: DefKind,
    ) -> Vec<DefId> {
        let blanket = (self.impls.iter())
            .filter(|(head, _)| {
                matches!(head, ImplHead::Def(id) if self.package.def(*id).kind == DefKind::TypeParam)
            })
            .flat_map(|(_, impls)| impls.iter());
        let mut seen = FxHashSet::default();
        let mut traits = Vec::new();
        for &imp in self.impls.get(&head).into_iter().flatten().chain(blanket) {
            let Some(hir::ItemKind::Impl(decl)) = self.package.item(imp) else {
                continue;
            };
            let Some(reference) = &decl.trait_ref else {
                // An inherent const does not hide the traits here:
                // typeck picks the inherent impl that applies at the path's
                // type, and only an applicable inherent const wins.
                continue;
            };
            let trait_ = reference.trait_;
            // A type has many impls of one trait (`From<..>`).
            if !seen.insert(trait_) {
                continue;
            }
            let declared = self.child(trait_, name);
            if !declared.is_some_and(|item| self.package.def(item).kind == kind)
                || !(around == Some(trait_) || self.trait_in_scope(module, trait_))
            {
                continue;
            }
            traits.push(trait_);
        }
        // In a header, an impl further on in the file is not here yet, so any trait may
        // have one: typeck, which knows them all, drops those that do not apply.
        if (!self.bodies || self.in_len) && kind == DefKind::AssocConst {
            for id in self.unlowered_const(name) {
                if !traits.contains(&id) && self.trait_in_scope(module, id) {
                    traits.push(id);
                }
            }
        }
        traits
    }

    /// Whether `trait_` is in scope at `module` under any name (`as Z`,
    /// `as _`, a block's `use`), as rustc's trait candidates.
    pub(super) fn trait_in_scope(&self, module: DefId, trait_: DefId) -> bool {
        self.trait_named(module, trait_) || self.in_rust_prelude(trait_)
    }

    /// [`Self::trait_in_scope`] with no trait of Rust's prelude that std's lacks.
    fn trait_named(&self, module: DefId, trait_: DefId) -> bool {
        let data = self.package.def(trait_);
        if self.item_in_scope(module, data.name, true) == Some(trait_)
            || self.block_uses.iter().any(|&(_, id, _)| id == trait_)
        {
            return true;
        }
        let mut at = Some(module);
        while let Some(module) = at {
            // The module's own trait, whose name an item of a block may hide.
            if data.parent == Some(module) {
                return true;
            }
            if (self.imports.get(&module)).is_some_and(|names| {
                names
                    .type_ns
                    .values()
                    .chain(names.value_ns.values())
                    .any(|&id| id == trait_)
            }) {
                return true;
            }
            at = self.around_block(module);
        }
        false
    }

    /// Whether `trait_` is one that Rust's prelude has and std's does not.
    fn in_rust_prelude(&self, trait_: DefId) -> bool {
        let data = self.package.def(trait_);
        matches!(
            data.name.as_str(),
            "AsMut"
                | "AsRef"
                | "DoubleEndedIterator"
                | "ExactSizeIterator"
                | "Extend"
                | "FromIterator"
                | "ToOwned"
        ) && (data.parent)
            .is_some_and(|at| self.package.def(self.package_of(at)).name.as_str() == "std")
    }

    /// The traits with a method `name` that `module` or a block around declares
    /// or imports, and the one `impl_` is an impl of: they win over the ones in
    /// scope everywhere.
    pub(super) fn traits_near(
        &self,
        module: DefId,
        impl_: Option<DefId>,
        name: Symbol,
    ) -> Vec<DefId> {
        let has = |id: DefId| {
            self.package.def(id).kind == DefKind::Trait && self.child(id, name).is_some()
        };
        let mut out: Vec<DefId> = (self.block_uses.iter().map(|&(_, id, _)| id))
            .filter(|&id| has(id))
            .collect();
        if let Some(hir::ItemKind::Impl(decl)) = impl_.and_then(|id| self.package.item(id)) {
            out.extend(
                decl.trait_ref
                    .iter()
                    .map(|tr| tr.trait_)
                    .filter(|&id| has(id)),
            );
        }
        let mut at = Some(module);
        while let Some(module) = at {
            let mut known = self.module_traits.borrow_mut();
            let of = known
                .entry(module)
                .or_insert_with(|| self.traits_of(module));
            out.extend(of.get(&name).into_iter().flatten());
            at = self.around_block(module);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The traits `module` declares or imports, by the names of their items.
    fn traits_of(&self, module: DefId) -> FxHashMap<Symbol, Vec<DefId>> {
        let imported = self.imports.get(&module).into_iter();
        let imported = imported.flat_map(|names| names.type_ns.values());
        let mut found: FxHashMap<Symbol, Vec<DefId>> = FxHashMap::default();
        for &id in self.package.children(module).iter().chain(imported) {
            if self.package.def(id).kind != DefKind::Trait {
                continue;
            }
            for &item in self.package.children(id) {
                found
                    .entry(self.package.def(item).name)
                    .or_default()
                    .push(id);
            }
        }
        found
    }

    /// The `#[not_prelude]` traits with a method `name` that are in
    /// scope at `module` (under any name, a block's `use` included).
    pub(super) fn not_prelude_in_scope(&self, module: DefId, name: Symbol) -> Vec<DefId> {
        let marked = self.not_prelude.get_or_init(|| {
            (self.package.iter_defs())
                .filter(|(_, data)| {
                    data.kind == DefKind::Trait
                        && data
                            .attrs
                            .iter()
                            .any(|a| a.name.name.as_str() == "not_prelude")
                })
                .map(|(id, _)| id)
                .collect()
        });
        (marked.iter().copied())
            .filter(|&id| self.child(id, name).is_some() && self.trait_named(module, id))
            .collect()
    }

    pub(super) fn impls_of(&self, head: ImplHead, name: Symbol) -> Option<DefId> {
        let Some(impls) = self.impls.get(&head) else {
            if self.bodies {
                self.weak.borrow_mut().push((head, name));
            }
            return None;
        };
        // Not a parameter of the impl, `N` of `impl<const N: usize>`.
        let item = |id: DefId| {
            self.child(id, name)
                .filter(|&item| !self.package.def(item).kind.is_param())
        };
        // An inherent item first: `i64::from` is `impl i64`'s, not the
        // `From<i8>` impl that happens to be declared before it.
        let found = (impls.iter())
            .filter(|&&id| self.inherent(id))
            .find_map(|&id| item(id));
        if found.is_some() {
            return found;
        }
        let found = (impls.iter())
            .filter_map(|&id| Some((id, item(id)?)))
            .find(|&(id, _)| self.impl_trait(id).is_none_or(|of| self.can_name(of)))
            .map(|(_, item)| item);
        if self.bodies {
            self.weak.borrow_mut().push((head, name));
        }
        found.or_else(|| self.default_item(impls, name))
    }

    /// The bounds of the parameter `param` itself in the `where` clauses lowered so far.
    fn where_bounds(&self, param: DefId) -> impl Iterator<Item = &hir::WhereBound> {
        // Only the item with the parameter and the items right inside it can name it.
        let owner = self.package.def(param).parent;
        let inside = owner.map_or(&[][..], |owner| self.package.children(owner));
        (owner.into_iter().chain(inside.iter().copied()))
            .filter_map(|id| match self.package.item(id) {
                Some(hir::ItemKind::Impl(decl)) => Some(&decl.where_),
                Some(hir::ItemKind::Fn(sig) | hir::ItemKind::ExternFn(sig)) => Some(&sig.where_),
                _ => None,
            })
            .flatten()
            .filter(move |bound| bound.param == param && bound.proj.is_none())
    }

    /// The traits `param`'s bounds name that have a `kind` item `name`
    /// (rustc E0034 for `T::S` with `T: A + B`).
    pub(super) fn bound_traits(&self, param: DefId, name: Symbol, kind: DefKind) -> Vec<DefId> {
        let pending = (self.pending_bounds.iter()).filter(|b| b.param == param && b.proj.is_none());
        let mut bounds: Vec<&hir::WhereBound> = pending.collect();
        bounds.extend(self.where_bounds(param));
        let mut traits = Vec::new();
        let mut pending: Vec<DefId> = (bounds.into_iter().flat_map(|bound| &bound.traits))
            .map(|reference| reference.trait_)
            .collect();
        self.traits_through_supers(&mut pending, name, kind, &mut traits);
        traits
    }

    /// The item `name` of `Self::Out` in the impl `imp`, where `Out` is the
    /// `assoc` of an impl: `type Out = S` gives those of `S`. `None` where two
    /// traits have one, or where `Out` may be another impl's; a variant alone in the
    /// type namespace.
    pub(super) fn assoc_type_item(
        &self,
        module: DefId,
        imp: DefId,
        assoc: DefId,
        name: Symbol,
        type_ns: bool,
    ) -> Option<DefId> {
        if !self.is_own_assoc(imp, assoc) {
            return None;
        }
        let Some(hir::ItemKind::TypeAlias(decl)) = self.package.item(assoc) else {
            return None;
        };
        let set = decl.ty.as_ref()?;
        let head = if matches!(set.kind, hir::TypeKind::Res(Res::SelfTy, _)) {
            self.impl_heads.get(&imp).copied()
        } else {
            self.alias_head(assoc)
        };
        if let Some(ImplHead::Def(id)) = head {
            let variant = (self.child(id, name))
                .filter(|&item| self.package.def(item).kind == DefKind::Variant);
            if variant.is_some() {
                return variant;
            }
        }
        if type_ns {
            return None;
        }
        // `&str` or a tuple.
        let Some(head) = head else {
            return self.scoped_trait_item(module, name, set);
        };
        let impls = self.impls.get(&head)?;
        let of = |trait_: Option<DefId>| {
            let mut found = Vec::new();
            for &id in impls {
                if self.impl_trait(id) == trait_ {
                    found.extend(self.child(id, name));
                }
            }
            found
        };
        let mut found = of(None);
        let mut trait_ = None;
        if found.is_empty() {
            let mut traits = self.assoc_traits(module, None, head, name, DefKind::AssocFn);
            traits.extend(self.assoc_traits(module, None, head, name, DefKind::AssocConst));
            let [only] = traits[..] else {
                return None;
            };
            trait_ = Some(only);
            found = of(trait_);
            let implements = impls.iter().any(|&id| self.impl_trait(id) == trait_);
            if implements {
                found.extend(self.child(only, name));
            }
        }
        let first = *found.first()?;
        if self.package.def(first).kind != DefKind::AssocConst {
            // Typeck checks a fn's `Self`.
            return Some(first);
        }
        let own = match set.kind {
            hir::TypeKind::Res(Res::SelfTy, _) => &self.impl_decl(imp)?.self_ty,
            _ => set,
        };
        let of_trait = || (impls.iter().copied()).filter(|&id| self.impl_trait(id) == trait_);
        if trait_.is_some_and(|trait_| self.several_impls(head, trait_)) {
            return None;
        }
        let sure: Vec<DefId> = of_trait().filter(|&id| self.surely_for(id, own)).collect();
        // A trait's impl without the const has the trait's.
        (sure.iter().find_map(|&id| self.child(id, name)))
            .or_else(|| self.child(trait_.filter(|_| !sure.is_empty())?, name))
    }

    /// Whether a type with this head may have more than one impl of `trait_`: one with
    /// arguments (rustc E0283), counting those for a type parameter.
    fn several_impls(&self, head: ImplHead, trait_: DefId) -> bool {
        let blanket = |of: &ImplHead| matches!(of, ImplHead::Def(id) if self.package.def(*id).kind == DefKind::TypeParam);
        let mut refs = (self.impls.iter())
            .filter(|(of, _)| **of == head || blanket(of))
            .flat_map(|(_, impls)| impls.iter())
            .filter_map(|&id| self.impl_decl(id)?.trait_ref.as_ref())
            .filter(|of| of.trait_ == trait_);
        let (Some(first), Some(second)) = (refs.next(), refs.next()) else {
            return false;
        };
        ([first, second].into_iter().chain(refs)).any(|of| !of.args.is_empty())
    }

    /// The traits with an associated type `name` among the impl `imp`'s trait and its
    /// supertraits: two make `Self::name` ambiguous (rustc E0221).
    fn super_assoc_types(&self, imp: DefId, name: Symbol) -> Vec<DefId> {
        let mut found = Vec::new();
        let mut pending: Vec<DefId> = self.impl_trait(imp).into_iter().collect();
        self.traits_through_supers(&mut pending, name, DefKind::AssocType, &mut found);
        found
    }

    /// `Self::name` in the impl `imp` for the associated type of its supertrait
    /// `trait_`: that of an impl which is surely the type's, or the trait's, for typeck
    /// to find the impl.
    fn super_assoc_type(&self, imp: DefId, trait_: DefId, name: Symbol) -> Option<DefId> {
        let impls = (self.impl_heads.get(&imp)).and_then(|head| self.impls.get(head));
        (impls.into_iter().flatten())
            .filter(|&&id| self.impl_trait(id) == Some(trait_))
            .filter_map(|&id| self.child(id, name))
            .find(|&item| self.is_own_assoc(imp, item))
            .or_else(|| self.child(trait_, name))
    }

    fn impl_decl(&self, imp: DefId) -> Option<&hir::ImplDef> {
        match self.package.item(imp) {
            Some(hir::ItemKind::Impl(decl)) => Some(decl),
            _ => None,
        }
    }

    /// Whether the impl `imp` of `ty`'s head is surely for `ty`: it is for every type of
    /// that head, or for one with the same arguments.
    fn surely_for(&self, imp: DefId, ty: &hir::HirType) -> bool {
        let Some(decl) = self.impl_decl(imp) else {
            return false;
        };
        let mut seen = Vec::new();
        let all = decl.where_.is_empty()
            && match &decl.self_ty.kind {
                hir::TypeKind::Res(Res::Def(id), args) => {
                    // An argument left out is the parameter's default.
                    let params = match self.package.item(*id) {
                        Some(hir::ItemKind::Struct(item)) => item.generics.params.len(),
                        Some(hir::ItemKind::Enum(item)) => item.generics.params.len(),
                        _ => return false,
                    };
                    args.len() == params
                        && args.iter().all(|arg| match arg.kind {
                            hir::TypeKind::Res(Res::Def(id), _) => {
                                let new = !seen.contains(&id);
                                seen.push(id);
                                new && self.package.def(id).kind == DefKind::TypeParam
                            }
                            _ => false,
                        })
                }
                hir::TypeKind::Res(Res::Prim(_), _) => true,
                _ => false,
            };
        all || self.same_plain(&decl.self_ty, ty)
    }

    /// Whether two types are the same one, both written with nothing but structs, enums,
    /// primitives and tuples.
    fn same_plain(&self, left: &hir::HirType, right: &hir::HirType) -> bool {
        self.is_plain(left) && self.is_plain(right) && self.same_shape(left, right)
    }

    fn is_plain(&self, ty: &hir::HirType) -> bool {
        match &ty.kind {
            hir::TypeKind::Res(Res::Prim(_), _) => true,
            hir::TypeKind::Res(Res::Def(id), args) => {
                matches!(self.package.def(*id).kind, DefKind::Struct | DefKind::Enum)
                    && args.iter().all(|arg| self.is_plain(arg))
            }
            hir::TypeKind::Tuple(parts) => parts.iter().all(|part| self.is_plain(part)),
            _ => false,
        }
    }

    pub(super) fn impl_trait(&self, imp: DefId) -> Option<DefId> {
        Some(self.impl_decl(imp)?.trait_ref.as_ref()?.trait_)
    }

    /// Whether `Self::Out` in the impl `imp` is surely `assoc`: its own, or a
    /// supertrait's from an impl for the very same type. Another impl may be for another
    /// type, or name its own parameters in `assoc`.
    fn is_own_assoc(&self, imp: DefId, assoc: DefId) -> bool {
        let data = self.package.def(assoc);
        if data.kind != DefKind::AssocType {
            return false;
        }
        let (Some(own), Some(parent)) = (self.impl_decl(imp), data.parent) else {
            return false;
        };
        let Some(other) = self.impl_decl(parent) else {
            return false;
        };
        let Some(of) = &other.trait_ref else {
            return false;
        };
        let supers = self.super_assoc_types(imp, data.name);
        // A trait with arguments has several impls for one type.
        supers == [of.trait_]
            && (parent == imp
                || (of.args.is_empty() && self.same_plain(&own.self_ty, &other.self_ty)))
    }

    /// The traits with a fn or const `name` that bound `assoc`, an
    /// associated type read through `head` (a parameter, or `Self`'s trait or impl):
    /// those of its declaration and those of each `where T::Out: Tr` in scope.
    pub(super) fn assoc_type_traits(
        &self,
        ctx: &Ctx,
        head: DefId,
        assoc: DefId,
        name: Symbol,
    ) -> Vec<DefId> {
        let data = self.package.def(assoc);
        if data.kind != DefKind::AssocType {
            return Vec::new();
        }
        let is_param = self.package.def(head).kind == DefKind::TypeParam;
        // The item being lowered and those around it: another's `where` says
        // nothing here.
        let around = std::iter::successors(Some(ctx.owner), |&id| self.package.def(id).parent);
        let declared = around.filter_map(|id| match self.package.item(id)? {
            hir::ItemKind::Impl(decl) => Some(&decl.where_),
            hir::ItemKind::Trait(decl) => Some(&decl.where_),
            hir::ItemKind::Fn(sig) => Some(&sig.where_),
            _ => None,
        });
        let bounds: Vec<&hir::WhereBound> =
            declared.flatten().chain(&self.pending_bounds).collect();
        // `T: A + B` where both have an `Out`: `T::Out` is neither.
        let mut roots = vec![head];
        if is_param {
            let of_head = (bounds.iter()).filter(|b| b.param == head && b.proj.is_none());
            let traits = of_head.flat_map(|bound| &bound.traits);
            roots = traits.map(|reference| reference.trait_).collect();
        }
        let mut owners = Vec::new();
        self.traits_through_supers(&mut roots, data.name, DefKind::AssocType, &mut owners);
        if owners.len() > 1 {
            return Vec::new();
        }
        let is_head = |ty: &hir::HirType| match &ty.kind {
            hir::TypeKind::Res(Res::Def(id), _) => *id == head,
            hir::TypeKind::Res(Res::SelfTy, _) => !is_param,
            _ => false,
        };
        let bounds_it = |bound: &hir::WhereBound| match bound.proj.as_ref().map(|ty| &ty.kind) {
            Some(hir::TypeKind::Res(Res::Def(id), args)) => {
                *id == assoc
                    && match args.first().map(|arg| &arg.kind) {
                        Some(hir::TypeKind::Qualifier(through)) => is_head(through),
                        // `Self::Out` is kept without its `Self`.
                        _ => !is_param,
                    }
            }
            Some(hir::TypeKind::QPath(through, _, id)) => *id == assoc && is_head(through),
            _ => false,
        };
        let mut pending = Vec::new();
        if let Some(hir::ItemKind::TypeAlias(decl)) = self.package.item(assoc) {
            // An impl's `type Out = T` has what bounds `T`.
            if let Some(hir::TypeKind::Res(Res::Def(id), _)) = decl.ty.as_ref().map(|ty| &ty.kind) {
                if self.package.def(*id).kind == DefKind::TypeParam && data.parent == Some(head) {
                    let mut traits = self.bound_traits(*id, name, DefKind::AssocFn);
                    traits.extend(self.bound_traits(*id, name, DefKind::AssocConst));
                    return traits;
                }
            }
            pending.extend(decl.bounds.iter().map(|reference| reference.trait_));
        }
        for bound in bounds {
            if bounds_it(bound) {
                pending.extend(bound.traits.iter().map(|reference| reference.trait_));
            }
        }
        let mut traits = Vec::new();
        for kind in [DefKind::AssocFn, DefKind::AssocConst] {
            self.traits_through_supers(&mut pending.clone(), name, kind, &mut traits);
        }
        traits
    }

    /// The supertraits of `trait_`, also while a later file still has to lower it.
    pub(super) fn supers_of(&self, trait_: DefId) -> Vec<DefId> {
        match self.package.item(trait_) {
            Some(hir::ItemKind::Trait(decl)) => {
                (decl.supertraits.iter().map(|reference| reference.trait_)).collect()
            }
            _ => (self.supertraits.get(&trait_).cloned()).unwrap_or_default(),
        }
    }

    /// The traits among `pending` and their supertraits with a `kind` item
    /// `name`, added to `traits`.
    pub(super) fn traits_through_supers(
        &self,
        pending: &mut Vec<DefId>,
        name: Symbol,
        kind: DefKind,
        traits: &mut Vec<DefId>,
    ) {
        let mut seen = Vec::new();
        while let Some(trait_) = pending.pop() {
            if seen.contains(&trait_) || seen.len() > 64 {
                continue;
            }
            seen.push(trait_);
            pending.extend(self.supers_of(trait_));
            let item = self.child(trait_, name);
            if !traits.contains(&trait_)
                && item.is_some_and(|item| self.package.def(item).kind == kind)
            {
                traits.push(trait_);
            }
        }
    }

    /// An item of a trait `param` is bounded by.
    pub(super) fn bound_item(&self, param: DefId, name: Symbol) -> Option<DefId> {
        for bound in self
            .pending_bounds
            .iter()
            .filter(|bound| bound.param == param && bound.proj.is_none())
        {
            for reference in &bound.traits {
                if let Some(found) = self
                    .child(reference.trait_, name)
                    .or_else(|| self.supertrait_item(reference.trait_, name, 0))
                {
                    return Some(found);
                }
            }
        }
        for bound in self.where_bounds(param) {
            for reference in &bound.traits {
                if let Some(found) = self
                    .child(reference.trait_, name)
                    .or_else(|| self.supertrait_item(reference.trait_, name, 0))
                {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The associated types `name` of trait `id` or of its supertraits.
    pub(super) fn assoc_types_through_supers(&self, id: DefId, name: Symbol) -> Vec<DefId> {
        let (mut seen, mut found, mut pending) = (Vec::new(), Vec::new(), vec![id]);
        while let Some(current) = pending.pop() {
            if seen.contains(&current) {
                continue;
            }
            seen.push(current);
            let own = self
                .package
                .children(current)
                .iter()
                .copied()
                .find(|&child| {
                    let data = self.package.def(child);
                    data.kind == DefKind::AssocType && data.name == name
                });
            if let Some(own) = own {
                if !found.contains(&own) {
                    found.push(own);
                }
            } else {
                pending.extend(self.supers_of(current));
            }
        }
        found
    }

    /// An item a supertrait of `id` declares.
    pub(super) fn supertrait_item(&self, id: DefId, name: Symbol, depth: u32) -> Option<DefId> {
        if depth > 8 {
            return None;
        }
        self.supers_of(id).into_iter().find_map(|trait_| {
            self.child(trait_, name)
                .or_else(|| self.supertrait_item(trait_, name, depth + 1))
        })
    }

    /// A name visible in `module` without a path: an item, an import or a
    /// prelude name.
    /// [`Package::child_named`] through `by_name` for a parent with many children.
    pub(super) fn child_named(&self, parent: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        // E1012: a dependency's top module sits among `parent`'s children
        // beside a top module of the same name; through `pkg::` the
        // parent's own module is meant, so a non-dependency child wins.
        let in_ns = |child: DefId| {
            let kind = self.package.def(child).kind;
            if type_ns {
                kind.in_type_ns()
            } else {
                kind.in_value_ns()
            }
        };
        let children = self.package.children(parent);
        if children.len() < 32 {
            let mut dep = None;
            for &child in children {
                if self.package.def(child).name == name && in_ns(child) {
                    if !self.is_dep(child) {
                        return Some(child);
                    }
                    dep = dep.or(Some(child));
                }
            }
            return dep;
        }
        let mut by_name = self.by_name.borrow_mut();
        let (indexed, names) = by_name.entry(parent).or_default();
        for &child in &children[*indexed..] {
            names
                .entry(self.package.def(child).name)
                .or_default()
                .push(child);
        }
        *indexed = children.len();
        let candidates = names.get(&name)?;
        candidates
            .iter()
            .copied()
            .find(|&child| in_ns(child) && !self.is_dep(child))
            .or_else(|| candidates.iter().copied().find(|&child| in_ns(child)))
    }

    /// The module around the block whose hidden module `module` is.
    pub(super) fn around_block(&self, module: DefId) -> Option<DefId> {
        let data = self.package.def(module);
        data.parent.filter(|_| data.is_block())
    }

    pub(super) fn item_in_scope(
        &self,
        module: DefId,
        name: Symbol,
        type_ns: bool,
    ) -> Option<DefId> {
        self.own_item(module, name, type_ns).or_else(|| {
            if let Some(outer) = self.around_block(module) {
                return self.item_in_scope(outer, name, type_ns);
            }
            self.roots
                .prelude
                .iter()
                .copied()
                .find(|&id| self.package.def(id).name == name)
        })
    }

    /// What `module` declares as `name`.
    pub(super) fn own_child(&self, module: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        if type_ns {
            return self.child_named(module, name, true);
        }
        self.child_named(module, name, false).or_else(|| {
            // A unit or tuple struct has a constructor in the value
            // namespace that `DefKind` alone cannot report.
            self.child_named(module, name, true)
                .filter(|&id| self.package.def(id).kind == DefKind::Struct)
        })
    }

    /// What `module` declares or imports as `name`.
    pub(super) fn own_item(&self, module: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        self.own_child(module, name, type_ns).or_else(|| {
            // The namespaces are imported separately, so a module
            // `helper` does not hide a function `helper` beside it.
            let id = if type_ns {
                self.imported(module, name, true)
            } else {
                self.imported(module, name, false)
                    .or_else(|| self.imported(module, name, true))
            }?;
            // `use lib::parse` names `mod parse` and the function its
            // parent re-exports alike; a value takes the function.
            let data = self.package.def(id);
            if !type_ns && data.kind == DefKind::Mod {
                let parent = data.parent?;
                // `use std::panic::{self}` leaves `panic(..)` the
                // prelude's function, as Rust's macro namespace does.
                let prelude = || {
                    (self.roots.prelude.iter().copied()).find(|&item| {
                        let item = self.package.def(item);
                        item.name == name && item.kind != DefKind::Mod
                    })
                };
                return Some(
                    self.value_child(parent, data.name)
                        .or_else(prelude)
                        .unwrap_or(id),
                );
            }
            Some(id)
        })
    }

    pub(super) fn visible_names(&self, ctx: &Ctx) -> Vec<Symbol> {
        if let Some(outer) = self.around_block(ctx.module) {
            let mut names = self.visible_names(&Ctx {
                module: outer,
                ..ctx.clone()
            });
            names.extend(
                self.package
                    .children(ctx.module)
                    .iter()
                    .map(|&id| self.package.def(id).name),
            );
            return names;
        }
        let mut names: Vec<Symbol> = self
            .package
            .children(ctx.module)
            .iter()
            // A dependency the package does not list is no candidate.
            .filter(|&&id| {
                !self.is_dep(id)
                    || self.dep_named(ctx.module, self.package.def(id).name) == Some(id)
            })
            .map(|&id| self.package.def(id).name)
            .collect();
        if let Some(imported) = self.imports.get(&ctx.module) {
            names.extend(imported.type_ns.keys().copied());
            names.extend(imported.value_ns.keys().copied());
        }
        names.extend(
            self.roots
                .prelude
                .iter()
                .map(|&id| self.package.def(id).name),
        );
        names.extend(ctx.generics.iter().map(|(name, _)| *name));
        names
    }

    /// `Self::name` in the trait impl `imp`: the type's inherent const that `module`
    /// sees, which wins over any trait's (as in rustc), the impl's own included.
    fn inherent_of_self(&mut self, module: DefId, imp: DefId, name: Symbol) -> Option<DefId> {
        if self.package.def(imp).kind != DefKind::Impl || self.inherent(imp) {
            return None;
        }
        let head = *self.impl_heads.get(&imp)?;
        let items: Vec<(DefId, DefId)> = (self.impls.get(&head).into_iter().flatten())
            .filter(|&&id| self.inherent(id))
            .filter_map(|&id| Some((id, self.child(id, name)?)))
            .filter(|&(_, item)| self.package.def(item).kind == DefKind::AssocConst)
            .filter(|&(_, item)| self.visible(module, item))
            .collect();
        if items.is_empty() && self.bodies {
            self.weak.borrow_mut().push((head, name));
        }
        let found = !items.is_empty();
        let mut maybe = Vec::new();
        for (id, item) in items {
            match self.impl_fits(id, imp, head) {
                super::Fit::Yes => return Some(item),
                super::Fit::Maybe => maybe.push(item),
                super::Fit::No => {}
            }
        }
        let own = (self.child(imp, name)).or_else(|| self.default_item(&[imp], name));
        if let Some(id) = own {
            let is_const = self.package.def(id).kind == DefKind::AssocConst;
            self.unsure_inherent = is_const && !maybe.is_empty();
            return None;
        }
        if !self.in_len && !self.in_pat {
            return None;
        }
        // An impl further on in the file has no header yet, and may be the one meant.
        if self.in_len && maybe.is_empty() && !self.unlowered_const(name).is_empty() {
            // Typeck, which knows them all, picks among the traits in scope.
            let traits = self.assoc_traits(module, None, head, name, DefKind::AssocConst);
            let item = traits.first().and_then(|&trait_| self.child(trait_, name));
            self.unsure_inherent =
                item.is_none() && !self.other_trait_consts(module, imp, head, name).is_empty();
            return item;
        }
        // Another trait's, if the type has none of its own. One that may fit is taken
        // when it is the only one, but a length has nobody to check that it does.
        let others = self.other_trait_consts(module, imp, head, name);
        match (&maybe[..], &others[..]) {
            ([], [(item, super::Fit::Yes)]) => return Some(*item),
            ([item], []) | ([], [(item, _)]) if self.in_pat => return Some(*item),
            ([], []) => self.unsure_inherent = found && self.in_len,
            _ => self.unsure_inherent = true,
        }
        None
    }

    /// The traits that declare a const `name`, when an impl that is not lowered yet may be
    /// of one of them.
    fn unlowered_const(&self, name: Symbol) -> Vec<DefId> {
        let mut at = self.lowered_impls.get();
        while (self.trait_impls.get(at)).is_some_and(|&id| self.package.item(id).is_some()) {
            at += 1;
        }
        self.lowered_impls.set(at);
        if at == self.trait_impls.len() {
            return Vec::new();
        }
        let mut known = self.const_traits.borrow_mut();
        let known = known.get_or_insert_with(|| {
            let mut found: FxHashMap<Symbol, Vec<DefId>> = FxHashMap::default();
            for (_, data) in self.package.iter_defs() {
                let of = data.parent.filter(|_| data.kind == DefKind::AssocConst);
                let of = of.filter(|&of| self.package.def(of).kind == DefKind::Trait);
                if let Some(trait_) = of {
                    found.entry(data.name).or_default().push(trait_);
                }
            }
            found
        });
        known.get(&name).cloned().unwrap_or_default()
    }

    /// The consts `name` that other traits give the type of the impl `imp`, by the impls
    /// that fit it or may: those of traits in scope at `module`, if there are any.
    fn other_trait_consts(
        &self,
        module: DefId,
        imp: DefId,
        head: ImplHead,
        name: Symbol,
    ) -> Vec<(DefId, super::Fit)> {
        let blanket = (self.impls.iter())
            .filter(|(head, _)| {
                matches!(head, ImplHead::Def(id) if self.package.def(*id).kind == DefKind::TypeParam)
            })
            .flat_map(|(&head, impls)| impls.iter().map(move |&id| (head, id)));
        let direct = self.impls.get(&head).into_iter().flatten();
        let mut items = Vec::new();
        for (head, id) in direct.map(|&id| (head, id)).chain(blanket) {
            let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
                continue;
            };
            let Some(of) = &decl.trait_ref else { continue };
            let item = (self.child(id, name)).or_else(|| self.default_item(&[id], name));
            let item = item.filter(|&item| self.package.def(item).kind == DefKind::AssocConst);
            let Some(item) = item else { continue };
            let fit = self.impl_fits(id, imp, head);
            if fit != super::Fit::No && self.can_name(of.trait_) {
                items.push((item, fit, self.trait_in_scope(module, of.trait_)));
            }
        }
        let scoped = items.iter().any(|(_, _, scoped)| *scoped);
        (items.into_iter())
            .filter(|(_, _, of)| *of == scoped)
            .map(|(item, fit, _)| (item, fit))
            .collect()
    }

    pub(super) fn path_res(&mut self, ctx: &Ctx, path: &ast::Path, type_ns: bool) -> Res {
        self.via_alias = None;
        self.unsure_inherent = false;
        let Some(first) = path.segments.first().cloned() else {
            return Res::Err;
        };
        if path.segments.len() == 1 {
            return self.single(ctx, first, type_ns);
        }
        let names: Vec<Symbol> = path.segments.iter().map(|segment| segment.name).collect();
        let relative = (is_relative(first.name))
            .then(|| self.relative_head(ctx.module, &names))
            .flatten();
        let mut skip = 1;
        let mut current = if first.name.as_str() == "pkg" {
            self.pkg_root(ctx.module)
        } else if let Some((used, target)) = relative {
            // Rust's `crate::`, `self::`, `super::`: the absolute path it means.
            let head = first.span.merge(path.segments[used - 1].span);
            let names = self.absolute_path(target);
            self.sink.emit(relative_spelling(head, &names));
            if used == path.segments.len() {
                return Res::Def(target);
            }
            skip = used;
            target
        } else if is_relative(first.name) {
            let mut diag = Diagnostic::error(
                codes::E0408,
                first.span,
                format!(
                    "`{}::` is not a path root; every path is absolute",
                    first.name
                ),
            );
            if first.name.as_str() == "crate" {
                diag = diag.with_fix(Fix::replace(first.span, "pkg"));
            }
            self.sink.emit(diag);
            return Res::Err;
        } else if first.name.as_str() == "Self" {
            // A nested item is not inside the `impl` that declares
            // `Self`, as in rustc's E0401.
            if ctx.outer_self {
                return self.outer_generic(first, "`Self`");
            }
            match ctx.self_ty {
                Some(id) => id,
                None => return self.unknown(ctx, first, type_ns),
            }
        } else if let Some(&(_, id)) = ctx.generics.iter().find(|(param, _)| *param == first.name) {
            id
        } else if ctx.hidden(first.name) {
            let name = first.name;
            return self.outer_generic(first, &format!("`{name}`"));
        } else if let Some(prim) =
            hir::PrimTy::from_name(first.name.as_str()).filter(|_| path.segments.len() == 2)
        {
            // `i32::MAX`: an item of an `impl i32` block.
            return match self.prim_item(prim, path.segments[1].name) {
                Some(id) => Res::Def(id),
                None => self.unknown_member(ctx, path.segments[1].clone(), type_ns),
            };
        } else if let Some(id) = self
            .block_use(first.name)
            .or_else(|| self.path_head(ctx.module, first.name))
        {
            self.check_ambiguous(ctx.module, &first, true, id);
            id
        } else if let Some(id) = self.auto_import(ctx, &first) {
            // A bare `std` name: the walk below continues from its module.
            id
        } else {
            return self.unknown(ctx, first, type_ns);
        };
        let mut reported = false;
        let last = path.segments.len() - 1;
        let mut before = current;
        for (index, segment) in path.segments.iter().enumerate().skip(skip) {
            // A value's last segment takes the value namespace: `pkg::parse(..)`
            // with `mod parse` and `pub use pkg::parse::parse`.
            let value = (!type_ns && index == last)
                .then(|| self.value_child(current, segment.name))
                .flatten();
            let value_of_self = index == 1
                && index == last
                && first.name.as_str() == "Self"
                && (!type_ns || self.in_pat);
            let inherent = value_of_self
                .then(|| self.inherent_of_self(ctx.module, current, segment.name))
                .flatten();
            let found = inherent
                .or(value)
                .or_else(|| self.child(current, segment.name))
                .or_else(|| {
                    self.inner_import(ctx.module, current, segment.name, type_ns || index != last)
                })
                .or_else(|| self.assoc(current, segment.name))
                .or_else(|| {
                    // `T::Out::make`: a method of a trait `T::Out` has.
                    if index != last {
                        return None;
                    }
                    let name = segment.name;
                    if !type_ns {
                        let traits = self.assoc_type_traits(ctx, before, current, name);
                        if let Some(&first) = traits.first() {
                            return self.child(first, name);
                        }
                    }
                    let item = self.assoc_type_item(ctx.module, before, current, name, type_ns)?;
                    self.via_alias = Some(current);
                    Some(item)
                })
                .or_else(|| {
                    let adt = self.impl_adt(current).filter(|_| index == last)?;
                    let found = self
                        .child(adt, segment.name)
                        .filter(|&id| self.package.def(id).kind == DefKind::Variant)?;
                    self.via_alias = Some(current);
                    Some(found)
                })
                .or_else(|| {
                    let found = (index == last)
                        .then(|| self.alias_item(ctx.module, current, segment.name, type_ns))
                        .flatten();
                    self.via_alias = found.map(|_| current);
                    found
                });
            let Some(id) = found else {
                // `m::point` names a failed declaration of `m` explicitly.
                if self.failed_in(current, segment.name) {
                    return Res::Err;
                }
                // `Hasher::new()` is the keyed hasher's constructor.
                if self.package.is_std_item(current, "hash", "Hasher")
                    && segment.name.as_str() == "new"
                {
                    return self.hasher_new(ctx, first.span, segment.span);
                }
                let fixes = self.std_module_fixes(ctx, path, segment);
                // A miss on `Type::name` names the type, and offers
                // only that type's own items as candidates.
                return self.unknown_qualified(ctx, current, segment.clone(), type_ns, fixes);
            };
            // One `E0407` per path, at the first hidden segment.
            if !reported && !self.has_visible_rival(ctx.module, id) {
                reported = !self.require_named(ctx.module, current, segment.name, id, segment.span);
            }
            before = std::mem::replace(&mut current, id);
        }
        self.qualified_variant(ctx, path, current);
        Res::Def(current)
    }

    /// Whether another inherent impl of the type has a fn of the name of `id`, one that
    /// `module` may name: typeck picks one by the type, and reports a private one.
    fn has_visible_rival(&self, module: DefId, id: DefId) -> bool {
        let data = self.package.def(id);
        let Some(own) = (data.parent).filter(|_| data.kind == DefKind::AssocFn) else {
            return false;
        };
        let Some(head) = self.impl_heads.get(&own) else {
            return false;
        };
        (self.impls.get(head).into_iter().flatten()).any(|&imp| {
            imp != own
                && matches!(self.package.item(imp), Some(hir::ItemKind::Impl(decl))
                    if decl.trait_ref.is_none())
                && (self.child(imp, data.name)).is_some_and(|item| self.visible(module, item))
        })
    }

    /// `W0006`: `Option::Some` where the prelude's bare `Some` names the same
    /// variant. The same for `None`, `Ok` and `Err`.
    pub(super) fn qualified_variant(&mut self, ctx: &Ctx, path: &ast::Path, found: DefId) {
        let [owner, variant] = path.segments.as_slice() else {
            return;
        };
        if !matches!(
            (owner.name.as_str(), variant.name.as_str()),
            ("Option", "Some" | "None") | ("Result", "Ok" | "Err")
        ) || self.package.def(found).kind != DefKind::Variant
        {
            return;
        }
        let bare = self
            .item_in_scope(ctx.module, variant.name, false)
            .or_else(|| self.item_in_scope(self.root(), variant.name, false));
        if bare != Some(found) {
            return;
        }
        let prefix = Span {
            file: owner.span.file,
            lo: owner.span.lo,
            hi: variant.span.lo,
        };
        self.sink.emit(
            Diagnostic::warning(
                codes::W0006,
                prefix,
                format!(
                    "`{}::{}` is written `{}`: the prelude names it",
                    owner.name, variant.name, variant.name
                ),
            )
            .with_extra("spelling", "qualified_variant")
            .with_fix(Fix::delete(prefix)),
        );
    }

    /// A one-segment path: a generic parameter, a primitive, `Self`, or an item
    /// in scope.
    pub(super) fn single(&mut self, ctx: &Ctx, ident: ast::Ident, type_ns: bool) -> Res {
        let name = ident.name;
        if name.as_str() == "Self" {
            // A nested item is not inside the `impl` that declares
            // `Self`, as in rustc's E0401.
            if ctx.outer_self {
                return self.outer_generic(ident, "`Self`");
            }
            return if ctx.self_ty.is_some() {
                Res::SelfTy
            } else {
                self.unknown(ctx, ident, type_ns)
            };
        }
        if !type_ns {
            // A const parameter is a value in its item's bodies.
            if let Some(&(_, id)) =
                (ctx.generics.iter()).find(|(param, id)| *param == name && self.is_const_param(*id))
            {
                return Res::Def(id);
            }
        }
        if type_ns {
            if let Some(&(_, id)) = ctx.generics.iter().find(|(param, _)| *param == name) {
                return Res::Def(id);
            }
            if ctx.hidden(name) {
                return self.outer_generic(ident, &format!("`{name}`"));
            }
            if let Some(prim) = hir::PrimTy::from_name(name.as_str()) {
                return Res::Prim(prim);
            }
        }
        if let Some(id) = self
            .block_use(name)
            .or_else(|| self.item_in_scope(ctx.module, name, type_ns))
            .or_else(|| self.item_in_scope(self.root(), name, type_ns))
        {
            self.check_ambiguous(ctx.module, &ident, type_ns, id);
            Res::Def(id)
        } else if let Some(id) = self.auto_import(ctx, &ident) {
            Res::Def(id)
        } else {
            let qualified = self.qualified_variants(ctx, name);
            self.lone_name = true;
            let res = self.unknown_among(ctx, ident, type_ns, qualified);
            self.lone_name = false;
            res
        }
    }

    /// `Enum::Variant` for each enum in scope with a variant called `name`.
    pub(super) fn qualified_variants(&self, ctx: &Ctx, name: Symbol) -> Vec<String> {
        let mut out = Vec::new();
        for owner in self.visible_names(ctx) {
            let Some(id) = self.item_in_scope(ctx.module, owner, true) else {
                continue;
            };
            if self.package.def(id).kind != DefKind::Enum {
                continue;
            }
            let has = self.package.children(id).iter().any(|&child| {
                let data = self.package.def(child);
                data.kind == DefKind::Variant && data.name == name
            });
            let path = format!("{owner}::{name}");
            if has && !out.contains(&path) {
                out.push(path);
            }
        }
        out.sort();
        out
    }

    /// Report `E0409`, suggesting up to three names within edit distance two.
    pub(super) fn unknown(&mut self, ctx: &Ctx, ident: ast::Ident, type_ns: bool) -> Res {
        self.unknown_among(ctx, ident, type_ns, Vec::new())
    }

    /// A nested item named a generic parameter of the item it is
    /// written in (rustc's E0401).
    pub(super) fn outer_generic(&mut self, ident: ast::Ident, what: &str) -> Res {
        let message = format!("{what} comes from an outer item, which a nested item cannot use");
        let diag = Diagnostic::error(codes::E0812, ident.span, message).with_extra(
            "note",
            "nested items are independent of their parent for everything but privacy and name \
             resolution: give this item its own parameter, or move it out of the body",
        );
        self.sink.emit(diag);
        Res::Err
    }

    /// [`Self::unknown`], offering `qualified` (a bare variant's paths) first.
    pub(super) fn unknown_among(
        &mut self,
        ctx: &Ctx,
        ident: ast::Ident,
        type_ns: bool,
        qualified: Vec<String>,
    ) -> Res {
        self.unknown_at(ctx, ident, type_ns, qualified, true, Vec::new())
    }

    /// [`Self::unknown`] for a path segment after the first: no import helps.
    pub(super) fn unknown_member(&mut self, ctx: &Ctx, ident: ast::Ident, type_ns: bool) -> Res {
        self.unknown_at(ctx, ident, type_ns, Vec::new(), false, Vec::new())
    }

    /// Every associated item name `owner` has: its inherent impls' and its
    /// trait impls'.
    pub(super) fn assoc_names(&self, owner: DefId) -> Vec<Symbol> {
        let Some(impls) = self.impls.get(&ImplHead::Def(owner)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &id in impls {
            for &child in self.package.children(id) {
                let data = self.package.def(child);
                if matches!(
                    data.kind,
                    DefKind::AssocFn | DefKind::AssocConst | DefKind::AssocType
                ) {
                    out.push(data.name);
                }
            }
        }
        out
    }

    /// `Type::name` where the type has no `name`. The message names the
    /// type instead of saying "in this scope", and the only candidates are
    /// that type's own associated items — `OsString::from` must not be
    /// answered with the free scope's `drop`.
    ///
    /// A name that case-folds to a unit variant of the enum is a likely
    /// fix naming that variant, because `Value::null()` is how Rust's
    /// constructor reads as a call: `null()` becomes `Null`.
    pub(super) fn unknown_qualified(
        &mut self,
        ctx: &Ctx,
        owner: DefId,
        ident: ast::Ident,
        type_ns: bool,
        extra: Vec<Fix>,
    ) -> Res {
        let data = self.package.def(owner);
        // A module's miss is the ordinary one: there is no receiver type.
        if !matches!(
            data.kind,
            DefKind::Struct
                | DefKind::Enum
                | DefKind::TypeAlias
                | DefKind::TypeParam
                | DefKind::AssocType
        ) {
            return self.unknown_at(ctx, ident, type_ns, Vec::new(), false, extra);
        }
        if self.failed_in(ctx.module, ident.name) {
            return Res::Err;
        }
        let type_name = data.name;
        let mut candidates: Vec<(usize, Symbol)> = (self.assoc_names(owner))
            .into_iter()
            .map(|name| (edit_distance(ident.name.as_str(), name.as_str()), name))
            .filter(|(distance, _)| *distance <= 2 && *distance < ident.name.as_str().len())
            .filter(|(_, name)| same_case_class(ident.name.as_str(), name.as_str()))
            .collect();
        candidates.sort_by_key(|(distance, name)| (*distance, name.as_str().to_string()));
        candidates.dedup_by_key(|(_, name)| *name);
        candidates.truncate(3);
        let item = if type_ns {
            "associated item"
        } else {
            "associated function"
        };
        let message = format!("no {item} `{}` on `{type_name}`", ident.name);
        let mut diag = Diagnostic::error(codes::E0409, ident.span, message);
        if let Some(note) = crate::rust_names::guidance(ident.name.as_str()) {
            diag = diag.with_extra("note", note);
        }
        // A candidate at distance two for a name of four characters or
        // fewer is a maybe, not a likely guess — `from`/`drop` differ in half
        // their characters — so it goes in the note and gets no fix.
        let mut maybe = Vec::new();
        for &(distance, name) in &candidates {
            if distance >= 2 && name.as_str().len() <= 4 {
                maybe.push(format!("`{name}`"));
                continue;
            }
            diag = diag.with_fix(Fix::replace(ident.span, name.as_str()).likely());
        }
        if !maybe.is_empty() {
            diag = diag.with_extra("note", format!("did you mean {}?", maybe.join(" or ")));
        }
        // `Value::null()` names the unit variant `Null`.
        // `Value::null()` names the unit variant `Null`.
        let paren_fix = self.variant_paren_fix(owner, &ident);
        let variant_fix = self.variant_call_fix(owner, &ident, extra.is_empty());
        for fix in extra {
            diag = diag.with_fix(fix);
        }
        if let Some(fix) = variant_fix {
            diag = diag.with_fix(fix);
            if let Some(paren) = paren_fix {
                diag = diag.with_fix(paren);
            }
        }
        if candidates.is_empty() && diag.fixes.is_empty() {
            diag = diag.with_label(format!("`{type_name}` has no item with this name"));
        }
        self.sink.emit(diag);
        Res::Err
    }

    /// The fix that writes the variant a call names: a unit variant
    /// drops the call's parentheses, a tuple variant keeps them. `None` unless
    /// `owner` is an enum with such a variant, compared case-folded with `_`
    /// removed, so `null`/`string` find `Null`/`String`.
    pub(super) fn variant_call_fix(
        &self,
        owner: DefId,
        ident: &ast::Ident,
        no_extra: bool,
    ) -> Option<Fix> {
        // A call's own fix already says what to write.
        if !no_extra {
            return None;
        }
        let variants = self.enum_variants(owner)?;
        let wanted = fold_name(ident.name.as_str());
        let (name, arity) =
            (variants.iter()).find(|(name, _)| fold_name(name.as_str()) == wanted)?;
        let written = match arity {
            Some(0) => name.as_str().to_string(),
            Some(_) => format!("{name}("),
            // A struct variant is no constructor call.
            None => return None,
        };
        Some(Fix::replace(ident.span, written).likely())
    }

    /// The call's empty parentheses, when the fix that names a unit
    /// variant has to drop them.
    pub(super) fn variant_paren_fix(&self, owner: DefId, ident: &ast::Ident) -> Option<Fix> {
        let paren = self.call_paren?;
        let variants = self.enum_variants(owner)?;
        let wanted = fold_name(ident.name.as_str());
        let (_, arity) = (variants.iter()).find(|(name, _)| fold_name(name.as_str()) == wanted)?;
        matches!(arity, Some(0)).then(|| Fix::delete(paren).likely())
    }

    /// Each variant of the enum `owner` and its field count: `Some(0)` for a
    /// unit variant, `Some(n)` for a tuple one, `None` for a struct one.
    pub(super) fn enum_variants(&self, owner: DefId) -> Option<Vec<(Symbol, Option<usize>)>> {
        let Some(hir::ItemKind::Enum(decl)) = self.package.item(owner) else {
            return None;
        };
        Some(
            (decl.variants.iter())
                .map(|variant| {
                    let arity = match variant.kind {
                        hir::VariantKind::Unit => Some(0),
                        hir::VariantKind::Tuple => Some(variant.fields.len()),
                        hir::VariantKind::Struct => None,
                    };
                    (variant.name, arity)
                })
                .collect(),
        )
    }

    /// The fixes for a member of the wrong `std` module: `env::stderr_fd` is
    /// `io::stderr_fd`. A path segment after the first usually gets no import
    /// fix, but a `std` module holds names that live in another module.
    pub(super) fn std_module_fixes(
        &mut self,
        ctx: &Ctx,
        path: &ast::Path,
        ident: &ast::Ident,
    ) -> Vec<Fix> {
        if path.segments.len() < 2 {
            return Vec::new();
        }
        let first = path.segments[0].clone();
        let Some(std) = self.path_head(ctx.module, Symbol::intern("std")) else {
            return Vec::new();
        };
        match self.child(std, first.name) {
            Some(id) if self.package.def(id).kind == DefKind::Mod => {}
            _ => return Vec::new(),
        }
        let mut fixes = Vec::new();
        for module in std_modules(ident.name.as_str()).take(3) {
            if module == first.name.as_str() {
                continue;
            }
            if self.path_head(ctx.module, Symbol::intern(module)).is_some() {
                fixes.push(Fix::replace(first.span, module).likely());
                continue;
            }
            // Fully qualify it, so the suggestion compiles on its own.
            fixes.push(Fix::replace(first.span, format!("std::{module}")).likely());
            if let Some(at) = self.use_at {
                fixes.push(Fix::insert(at, format!("use std::{module}\n")).likely());
            }
        }
        fixes
    }

    /// `Hasher` is a trait; the struct to construct is `KeyedHasher`, so
    /// `Hasher::new()` names it with a note.
    pub(super) fn hasher_new(&mut self, ctx: &Ctx, head: Span, at: Span) -> Res {
        let mut diag = Diagnostic::error(codes::E0409, at, "cannot find `new` in this scope")
            .with_extra(
                "note",
                "`Hasher` is a trait; the keyed hasher is `KeyedHasher`",
            )
            .with_fix(Fix::replace(head, "KeyedHasher"));
        if !self.imports_name(ctx.module, Symbol::intern("KeyedHasher"))
            && self
                .hinted
                .insert((ctx.module, Symbol::intern("KeyedHasher")))
        {
            if let Some(at) = self.use_at {
                diag = diag.with_fix(Fix::insert(at, "use std::hash::KeyedHasher\n"));
            }
        }
        self.sink.emit(diag);
        Res::Err
    }

    /// Whether `module` imports `name` by a `use` (even one that failed): not
    /// a missing `use`.
    pub(super) fn imports_name(&self, module: DefId, name: Symbol) -> bool {
        let Some(imports) = self.package.base().imports.get(&module) else {
            return false;
        };
        imports.iter().any(|import| match &import.list {
            _ if import.glob => false,
            Some(list) => list.contains(&name),
            None => import
                .path
                .last()
                .is_some_and(|last| import.alias.unwrap_or(*last) == name),
        })
    }

    /// The `use` fixes for `ident`, one per std module with an item of its name.
    /// The first of a name in a module is certain when one module has it.
    pub(super) fn import_fixes(&mut self, ctx: &Ctx, ident: &ast::Ident) -> Vec<Fix> {
        let Some(at) = self.use_at else {
            return Vec::new();
        };
        if self.imports_name(ctx.module, ident.name) {
            return Vec::new();
        }
        let modules: Vec<&str> = std_modules(ident.name.as_str()).take(3).collect();
        let unique = modules.len() == 1 && self.hinted.insert((ctx.module, ident.name));
        modules
            .iter()
            .map(|module| {
                let fix = Fix::insert(at, format!("use std::{module}::{}\n", ident.name));
                if unique {
                    fix
                } else {
                    fix.likely()
                }
            })
            .collect()
    }

    /// Resolve `ident` to the one `std` module that exports it, as if the file
    /// carried `use std::<module>::<name>`, and report the `W0006` spelling.
    ///
    /// The eval's last run left 48 of 62 primer-only first-try misses and 8 of
    /// 13 lean ones as a bare `stdin()` or `BufReader::new(..)` with no `use`:
    /// the model is told what std holds and never told how to reach it. Two
    /// modules with the name stay `E0409` — there is no certain answer.
    pub(super) fn auto_import(&mut self, ctx: &Ctx, ident: &ast::Ident) -> Option<DefId> {
        if self.imports_name(ctx.module, ident.name) {
            return None;
        }
        let mut modules = std_modules(ident.name.as_str());
        let module_name = modules.next()?;
        if modules.next().is_some() {
            return None;
        }
        // The same walk a written `std::<module>::<name>` takes — including the
        // `assoc` fallback, which is how a module reached through a re-export
        // is found — so a name resolves here exactly when the path would.
        let mut current = self.path_head(ctx.module, Symbol::intern("std"))?;
        for name in [Symbol::intern(module_name), ident.name] {
            current = self
                .child(current, name)
                .or_else(|| self.assoc(current, name))?;
        }
        if !self.visible(ctx.module, current) {
            return None;
        }
        let mut diag = Diagnostic::warning(
            codes::W0006,
            ident.span,
            format!(
                "`{}` is reached through `use std::{module_name}::{}`",
                ident.name, ident.name
            ),
        )
        .with_extra("spelling", "missing-use");
        // One `use` per name, however many times the name is written.
        if self.hinted.insert((ctx.module, ident.name)) {
            if let Some(at) = self.use_at {
                diag = diag.with_fix(Fix::insert(
                    at,
                    format!("use std::{module_name}::{}\n", ident.name),
                ));
            }
        }
        self.sink.emit(diag);
        Some(current)
    }

    /// Whether `name` is a module directly under `std`.
    pub(super) fn is_std_module(&mut self, ctx: &Ctx, name: Symbol) -> bool {
        let Some(std) = self.path_head(ctx.module, Symbol::intern("std")) else {
            return false;
        };
        self.child(std, name)
            .is_some_and(|id| self.package.def(id).kind == DefKind::Mod)
    }

    /// Whether a declaration of `name` that failed to parse would have
    /// been visible in `module`: declared there, or imported from where it was.
    pub(super) fn failed_in(&self, module: DefId, name: Symbol) -> bool {
        if self.failed.is_empty() {
            return false;
        }
        // Whether `name` failed in the module at path `from`.
        let declared_in = |name: Symbol, from: &[Symbol]| {
            let from = from.strip_prefix(&[Symbol::intern("pkg")]).unwrap_or(from);
            self.failed.get(&name).is_some_and(|declared| {
                (self.modules.get(&ModulePath(from.to_vec())))
                    .is_some_and(|id| declared.contains(id))
            })
        };
        if self
            .failed
            .get(&name)
            .is_some_and(|declared| declared.contains(&module))
        {
            return true;
        }
        let Some(imports) = self.package.base().imports.get(&module) else {
            return false;
        };
        imports.iter().any(|import| match &import.list {
            _ if import.glob => declared_in(name, &import.path),
            Some(list) => list.contains(&name) && declared_in(name, &import.path),
            // `use m::point as p`: `p` is the failed `point`.
            None => import.path.split_last().is_some_and(|(last, from)| {
                import.alias.unwrap_or(*last) == name && declared_in(*last, from)
            }),
        })
    }

    pub(super) fn unknown_at(
        &mut self,
        ctx: &Ctx,
        ident: ast::Ident,
        type_ns: bool,
        qualified: Vec<String>,
        import: bool,
        extra: Vec<Fix>,
    ) -> Res {
        // The parse error explains a name whose declaration failed.
        if self.failed_in(ctx.module, ident.name) {
            return Res::Err;
        }
        let mut imports = if import {
            self.import_fixes(ctx, &ident)
        } else {
            Vec::new()
        };
        // A bare std module name (`env::args()`) is certainly `use std::env`.
        if import && imports.is_empty() && extra.is_empty() && self.is_std_module(ctx, ident.name) {
            if let Some(at) = self.use_at {
                // A lone name is a value or type, which a module is not.
                let fix = Fix::insert(at, format!("use std::{}\n", ident.name));
                imports.push(if self.lone_name { fix.likely() } else { fix });
            }
        }
        // A user `cfg` takes `cfg(..)`, so no import of the predicate helps.
        let shadow = self.cfg_shadow.filter(|_| self.lone_name);
        if shadow.is_some() {
            imports.clear();
        }
        let mut names = self.visible_names(ctx);
        if !type_ns {
            names.extend(self.near_locals.iter().copied());
        }
        let mut candidates: Vec<(usize, Symbol)> = names
            .into_iter()
            .filter_map(|name| Some((near_name(ident.name.as_str(), name.as_str())?, name)))
            .filter(|(_, name)| same_case_class(ident.name.as_str(), name.as_str()))
            .collect();
        candidates.sort_by_key(|(distance, name)| (*distance, name.as_str().to_string()));
        candidates.dedup_by_key(|(_, name)| *name);
        candidates.truncate(3);
        // A name some declaration failed to give is no typo of another.
        if !imports.is_empty() || !extra.is_empty() || self.failed.contains_key(&ident.name) {
            candidates.clear();
        }

        let message = match qualified.first() {
            Some(path) => format!(
                "cannot find `{}` in this scope; a variant is named through its enum: `{path}`",
                ident.name
            ),
            None => format!("cannot find `{}` in this scope", ident.name),
        };
        let mut diag = Diagnostic::error(codes::E0409, ident.span, message);
        if let Some(note) = crate::rust_names::guidance(ident.name.as_str()) {
            diag = diag.with_extra("note", note);
        }
        if let Some(what) = shadow {
            diag = diag.with_extra(
                "note",
                format!(
                    "{what} shadows the builtin `cfg(..)`, so this is an ordinary call: rename it, or write `cfg!(..)`"
                ),
            );
        }
        if let Some(note) = self.off_note(ctx.module, ident.name).filter(|_| import) {
            diag = diag.with_extra("note", note);
        }
        // `cfg(..)` is a function, not a macro spelling of one, so no
        // name is a typo of it — the nearest is `dbg`.
        if ident.name.as_str() == "cfg" {
            candidates.clear();
        }
        // Rust's `HashMap` is `Map`; the miss names it.
        if let Some(shiba) = crate::rust_names::renamed(ident.name.as_str()) {
            diag = diag.with_extra(
                "note",
                format!("`{}` is spelled `{shiba}` in shibalang", ident.name),
            );
            candidates.clear();
            candidates.push((0, Symbol::intern(shiba)));
        }
        for path in &qualified {
            diag = diag.with_fix(Fix::replace(ident.span, path.as_str()).likely());
        }
        for fix in imports {
            diag = diag.with_fix(fix);
        }
        for fix in extra {
            diag = diag.with_fix(fix);
        }
        if candidates.is_empty() && qualified.is_empty() && diag.fixes.is_empty() {
            diag = diag.with_label(if type_ns {
                "no type with this name"
            } else {
                "no item with this name"
            });
        }
        for (_, name) in &candidates {
            diag = diag.with_fix(Fix::replace(ident.span, name.as_str()).likely());
        }
        self.sink.emit(diag);
        Res::Err
    }
}
