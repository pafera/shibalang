//! `use` declarations, globs and visibility.

use super::{
    ast, codes, crate_fix, display_path, has_test_attr, hir, import_names, is_relative, near_name,
    relative_spelling, DefId, DefKind, Diagnostic, Fix, FxHashMap, FxHashSet, GlobState, Reason,
    Resolver, Slot, Span, Symbol, Vis,
};

impl Resolver<'_> {
    // ---- imports ----------------------------------------------------------

    /// Resolve every `use` declaration, retrying until no import makes
    /// progress, so one that names another import's name still lands.
    pub(super) fn resolve_imports(&mut self) {
        self.absolute_imports();
        let mut pending: Vec<(DefId, hir::Import)> = Vec::new();
        let mut globs: Vec<(DefId, hir::Import)> = Vec::new();
        for (&module, imports) in &self.package.base().imports {
            for import in imports {
                if import.glob {
                    globs.push((module, import.clone()));
                    continue;
                }
                pending.push((module, import.clone()));
            }
        }
        if pending.is_empty() && globs.is_empty() {
            return;
        }
        let mut pending_names: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        for (module, import) in &pending {
            let names = import_names(import);
            pending_names.entry(*module).or_default().extend(names);
        }

        let mut state = GlobState::default();
        let failures: Vec<(DefId, hir::Import, Reason)> = loop {
            let mut progress = false;
            let mut next: Vec<(DefId, hir::Import, Reason)> = Vec::new();
            for (module, import) in pending.drain(..) {
                match self.try_import(module, &import, &pending_names) {
                    Ok(found) => {
                        progress = true;
                        self.bind_found(module, &import, found, &mut state.named);
                    }
                    Err(reason) => next.push((module, import, reason)),
                }
            }
            if !progress {
                break next;
            }
            pending = next.into_iter().map(|(m, i, _)| (m, i)).collect();
        };

        // A glob re-exports what it binds, so an explicit import that
        // names one of those names (`use pkg::mid::helper`, where `mid` is
        // `pub use pkg::impl_mod::*`) only resolves once the globs have run.
        // Resolving them first, then retrying the imports that missed, is what
        // rustc's two passes do.
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        let mut waiting = globs.clone();
        // A resolved glob runs again while its target may still gain a re-export
        // (`pub use dep::E`, where `dep` has `E` from a glob).
        let mut done: Vec<(DefId, hir::Import)> = Vec::new();
        let mut told = FxHashSet::default();
        // A `Waiting` import waits on a name another import binds —
        // here, one the globs just supplied (`use pkg::mid::sub`, then
        // `use sub::inner`) — so it is retried until no retry binds
        // anything, like the loop above. A genuine cycle still fails.
        let mut rest = failures;
        loop {
            // A glob's path may start at a name another glob gives.
            waiting.retain(|(module, import)| {
                let Ok(target) = self.walk(*module, &import.path, &none) else {
                    return true;
                };
                let exported = matches!(import.vis, Vis::Public | Vis::Package);
                state.links.push((*module, target, exported));
                done.push((*module, import.clone()));
                false
            });
            self.resolve_globs(&done, &globs, &pending_names, &mut told);
            let mut progress = self.inherit_globs(&mut state, &rest);
            let mut next: Vec<(DefId, hir::Import, Reason)> = Vec::new();
            for (module, import, reason) in rest {
                let bound = if matches!(reason, Reason::Missing | Reason::Waiting) {
                    match self.try_import(module, &import, &pending_names) {
                        Ok(found) => {
                            progress = true;
                            self.bind_found(module, &import, found, &mut state.named);
                            true
                        }
                        Err(_) => false,
                    }
                } else {
                    false
                };
                if !bound {
                    next.push((module, import, reason));
                }
            }
            rest = next;
            if !progress {
                break;
            }
        }
        self.resolve_globs(&waiting, &globs, &pending_names, &mut told);
        for (module, import, reason) in rest {
            // An import of a `cfg(test)` item is unused outside tests;
            // a non-test use of the name still fails where it is used.
            if matches!(reason, Reason::Missing) && self.names_test_item(&import) {
                continue;
            }
            if matches!(reason, Reason::Missing) {
                self.bind_rest(module, &import, &mut state.named);
            }
            let diag = match reason {
                Reason::Missing => {
                    let (mut message, span, missing) = self.missing_import(&import);
                    let elsewhere = self.std_elsewhere(&import);
                    if let Some((path, _)) = &elsewhere {
                        message = format!("{message}; did you mean `{path}`?");
                    }
                    let mut diag = Diagnostic::error(codes::E0405, span, message);
                    if let Some((path, whole)) = elsewhere {
                        // A renamed item keeps the name the file uses.
                        let written = import.path.last().map(|name| name.as_str());
                        let text = match (written, import.alias) {
                            (Some(written), None) if !path.ends_with(&format!("::{written}")) => {
                                format!("{path} as {written}")
                            }
                            _ => path,
                        };
                        diag = diag.with_fix(Fix::replace(whole, text));
                    }
                    if let Some(note) =
                        missing.and_then(|name| crate::rust_names::guidance(name.as_str()))
                    {
                        diag = diag.with_extra("note", note);
                    }
                    if let Some(note) = self.off_import(module, &import) {
                        diag = diag.with_extra("note", note);
                    }
                    match self.import_fix(&import) {
                        Some(fix) if diag.fixes.is_empty() => diag.with_fix(fix),
                        _ => diag,
                    }
                }
                Reason::Waiting => Diagnostic::error(
                    codes::E0406,
                    import.span,
                    "this import can only be resolved through itself",
                ),
                Reason::Relative => {
                    let mut diag = Diagnostic::error(
                        codes::E0408,
                        import.span,
                        "relative paths do not exist; every path starts with `pkg::` or a dependency",
                    );
                    if let Some(fix) = crate_fix(&import) {
                        diag = diag.with_fix(fix);
                    }
                    diag
                }
            };
            self.sink.emit(diag);
        }
    }

    /// Bind the names of a `use a::{..}` that do exist, so that a missing one
    /// is the only error.
    fn bind_rest(&mut self, module: DefId, import: &hir::Import, named: &mut FxHashSet<Slot>) {
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        let Some(names) = &import.list else {
            return;
        };
        let Ok(base) = self.walk(module, &import.path, &none) else {
            return;
        };
        let found = (names.iter())
            .filter_map(|&name| Some((name, self.seen_child(module, base, name)?)))
            .filter(|&(_, id)| self.visible(module, id))
            .collect();
        self.bind_found(module, import, found, named);
    }

    /// The item `name` of `parent`, or what `parent` itself imports as `name`
    /// when `module` is inside it: a private `use` is visible there.
    pub(super) fn seen_child(&self, module: DefId, parent: DefId, name: Symbol) -> Option<DefId> {
        self.child(parent, name)
            .or_else(|| self.inner_import(module, parent, name, true))
            .or_else(|| self.inner_import(module, parent, name, false))
    }

    pub(super) fn inner_import(
        &self,
        module: DefId,
        parent: DefId,
        name: Symbol,
        type_ns: bool,
    ) -> Option<DefId> {
        if self.package.def(parent).kind != DefKind::Mod
            || self.ambiguous.contains(&(parent, name, type_ns))
            || !self.is_inside(module, parent)
        {
            return None;
        }
        self.imported(parent, name, type_ns)
    }

    /// Whom a `use` with `vis` gives `def` to, if to any other module: its package at
    /// most, when `def` is no more than `pub(package)`.
    fn exported(&self, vis: Vis, def: DefId) -> Option<Vis> {
        match (vis, self.package.def(def).vis) {
            (Vis::Private, _) | (_, Vis::Private) => None,
            (Vis::Public, Vis::Public) => Some(Vis::Public),
            _ => Some(Vis::Package),
        }
    }

    /// Bind the names `import` brought into `module`, and record the ones it
    /// re-exports. `use x::Trait as _` binds nothing but the trait's
    /// scope, under a name no path spells.
    pub(super) fn bind_found(
        &mut self,
        module: DefId,
        import: &hir::Import,
        found: Vec<(Symbol, DefId)>,
        named: &mut FxHashSet<Slot>,
    ) {
        for (name, def) in found {
            let exported = self.exported(import.vis, def);
            if name.as_str() == "_" {
                let unnamed = Symbol::intern(&format!("_ {def:?}"));
                self.insert_imported(module, unnamed, def);
                if exported.is_some() {
                    (self.reexports.to_mut().entry(module).or_default()).insert(unnamed, def);
                }
                continue;
            }
            // An item of this module already holds the name, as rustc's
            // E0255 says.
            if let Some(first) = self.clashing_item(module, name, def) {
                self.emit_import_clash(module, name, first, import);
            }
            self.insert_imported(module, name, def);
            for type_ns in [true, false] {
                if self.imported(module, name, type_ns) == Some(def) {
                    named.insert((module, name, type_ns));
                }
            }
            if let Some(vis) = exported {
                (self.reexports.to_mut().entry(module).or_default()).insert(name, def);
                // A glob in another package must not pick it up.
                if vis == Vis::Package {
                    self.packaged.insert((module, name));
                }
            }
        }
    }

    /// The item of `module` that already holds `name` in one of the
    /// namespaces `imported` takes, which the import would hide (rustc's
    /// E0255). A `use` of a function beside a module of the same name is fine:
    /// they are in different namespaces.
    pub(super) fn clashing_item(
        &self,
        module: DefId,
        name: Symbol,
        imported: DefId,
    ) -> Option<DefId> {
        if imported == module {
            return None;
        }
        let kind = self.package.def(imported).kind;
        let mut found = Vec::new();
        if kind.in_type_ns() {
            found.extend(self.child_named(module, name, true));
        }
        if kind.in_value_ns() {
            found.extend(self.child_named(module, name, false));
        }
        found
            .into_iter()
            .find(|&child| child != imported && !self.is_dep(child))
    }

    /// Report a `use` that lands on a name the module's own items hold.
    pub(super) fn emit_import_clash(
        &mut self,
        module: DefId,
        name: Symbol,
        first: DefId,
        import: &hir::Import,
    ) {
        let owner = self.package.def(module).name;
        let diag = Diagnostic::error(
            codes::E0404,
            import.span,
            format!("`{name}` is defined twice in `{owner}`"),
        )
        .with_span(self.package.def(first).span, "first defined here")
        .with_extra(
            "note",
            "an import may not take a name an item of the module already has; rename it with `as`",
        );
        self.sink.emit(diag);
    }

    /// Rust's `crate::`, `self::` and `super::` at the head of a `use`: each
    /// is rewritten to the absolute path it means and warned `W0006`. One
    /// that climbs out of the package stays, for `E0408`.
    pub(super) fn absolute_imports(&mut self) {
        let mut rewrites = Vec::new();
        for (&module, imports) in &self.package.base().imports {
            for (index, import) in imports.iter().enumerate() {
                if !import.path.first().is_some_and(|first| is_relative(*first)) {
                    continue;
                }
                let Some((used, target)) = self.relative_head(module, &import.path) else {
                    continue;
                };
                rewrites.push((module, index, used, target));
            }
        }
        for (module, index, used, target) in rewrites {
            let names = self.absolute_path(target);
            let Some(import) = (self.package.own().imports.get_mut(&module))
                .and_then(|imports| imports.get_mut(index))
            else {
                continue;
            };
            let head = match (import.name_spans.first(), import.name_spans.get(used - 1)) {
                (Some(first), Some(last)) => first.merge(*last),
                _ => import.span,
            };
            let mut path = names.clone();
            path.extend(import.path[used..].iter().copied());
            import.path = path;
            let rest = import
                .name_spans
                .split_off(used.min(import.name_spans.len()));
            import.name_spans = vec![head; names.len()];
            import.name_spans.extend(rest);
            self.sink.emit(relative_spelling(head, &names));
        }
    }

    /// The module the relative segments at the head of `segments` name from
    /// `module`, and how many they are.
    pub(super) fn relative_head(
        &self,
        module: DefId,
        segments: &[Symbol],
    ) -> Option<(usize, DefId)> {
        let root = self.pkg_root(module);
        let mut current = self.module_of(module);
        let mut used = 0;
        for (index, segment) in segments.iter().enumerate() {
            match segment.as_str() {
                "crate" if index == 0 => current = root,
                "self" if index == 0 => {}
                "super" => {
                    if current == root {
                        return None;
                    }
                    current = self.module_of(self.package.def(current).parent?);
                }
                _ => break,
            }
            used += 1;
        }
        (used > 0).then_some((used, current))
    }

    /// `pkg::a::b` for `module`, as segments.
    pub(super) fn absolute_path(&self, module: DefId) -> Vec<Symbol> {
        let root = self.pkg_root(module);
        let mut names = Vec::new();
        let mut current = module;
        while current != root {
            let data = self.package.def(current);
            names.push(data.name);
            match data.parent {
                Some(parent) => current = parent,
                None => break,
            }
        }
        names.push(Symbol::intern("pkg"));
        names.reverse();
        names
    }

    /// Whether every name `import` misses is a `cfg(test)` item.
    pub(super) fn names_test_item(&self, import: &hir::Import) -> bool {
        if self.test_items.is_empty() {
            return false;
        }
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        let (base, names): (&[Symbol], Vec<Symbol>) = match &import.list {
            Some(list) => (&import.path, list.clone()),
            None => match import.path.split_last() {
                Some((last, base)) => (base, vec![*last]),
                None => return false,
            },
        };
        let Ok(module) = self.walk(import.module, base, &none) else {
            return false;
        };
        names
            .iter()
            .any(|name| self.test_items.contains(&(module, *name)))
            && names.iter().all(|name| {
                self.seen_child(import.module, module, *name).is_some()
                    || self.test_items.contains(&(module, *name))
            })
    }

    /// The message and span for an unresolved import, and the name that
    /// failed. A `{…}` group names the member that is missing, not the module
    /// that holds it: `std::sync::atomic::Ordering`, not `std::sync::atomic`.
    pub(super) fn missing_import(&self, import: &hir::Import) -> (String, Span, Option<Symbol>) {
        let path = display_path(&import.path);
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        if let (Some(names), Ok(base)) =
            (&import.list, self.walk(import.module, &import.path, &none))
        {
            for (index, name) in names.iter().enumerate() {
                if self.seen_child(import.module, base, *name).is_none() {
                    let span = import
                        .name_spans
                        .get(import.path.len() + index)
                        .copied()
                        .unwrap_or(import.span);
                    return (
                        format!("unresolved import `{path}::{name}`"),
                        span,
                        Some(*name),
                    );
                }
            }
        }
        (
            format!("unresolved import `{path}`"),
            import.span,
            import.path.last().copied(),
        )
    }

    /// `use a::*`: bind every item `a` defines that is visible here.
    ///
    /// A name an explicit `use` already brought in wins, because the explicit
    /// line is the one that says what it meant. Two globs bringing the same
    /// name from two different items is `E0404`, where the name is used or
    /// exported: no rule picks one. A glob
    /// does not re-export the target's own imports.
    pub(super) fn resolve_globs(
        &mut self,
        globs: &[(DefId, hir::Import)],
        all: &[(DefId, hir::Import)],
        explicit: &FxHashMap<DefId, Vec<Symbol>>,
        told: &mut FxHashSet<(shiba_span::Span, Symbol)>,
    ) {
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        // A glob sees what its target re-exports, transitively — `mid`'s
        // `pub use pkg::re::*` re-exports `re`'s `pub use ...::helper`, so
        // `use pkg::mid::*` binds `helper` too. The targets of every public
        // glob are collected first, because a chain must not depend on the
        // order the globs happen to be processed in.
        let mut public_globs: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
        // A `pub(package)` glob is a link in a chain only inside the
        // package that wrote it. `dep`'s `pub(package) use pkg::impl_mod::*`
        // re-exports to `dep`, not to a dependent that globs `dep::mid`, so the
        // link is recorded with its package and followed only when the glob's
        // own module is in that package (rustc's E0603 otherwise).
        let mut packaged: FxHashSet<(DefId, DefId)> = FxHashSet::default();
        for (module, import) in all {
            match import.vis {
                Vis::Public => {}
                Vis::Package => {}
                Vis::Private => continue,
            }
            let Ok(target) = self.walk(*module, &import.path, &none) else {
                continue;
            };
            if import.vis == Vis::Package {
                packaged.insert((*module, target));
            }
            public_globs.entry(*module).or_default().push(target);
        }
        for (module, import) in globs {
            let target = match self.walk(*module, &import.path, &none) {
                Ok(target) => target,
                Err(reason) => {
                    let mut diag = match reason {
                        Reason::Relative => {
                            let mut diag = Diagnostic::error(
                                codes::E0408,
                                import.span,
                                "relative paths do not exist; every path starts with `pkg::` or a dependency",
                            );
                            if let Some(fix) = crate_fix(import) {
                                diag = diag.with_fix(fix);
                            }
                            diag
                        }
                        Reason::Missing | Reason::Waiting => Diagnostic::error(
                            codes::E0405,
                            import.span,
                            format!("unresolved import `{}`", display_path(&import.path)),
                        ),
                    };
                    if let Some(note) = self.off_import(*module, import) {
                        diag = diag.with_extra("note", note);
                    }
                    if let Some(fix) = self.import_fix(import) {
                        diag = diag.with_fix(fix);
                    }
                    self.sink.emit(diag);
                    continue;
                }
            };
            let mut found: Vec<(Symbol, DefId)> = Vec::new();
            // The walk below adds the target's own children too; seeding
            // `found` with them first would hide a second glob's same-named
            // item from the ambiguity check.
            {
                let mut seen: FxHashSet<DefId> = FxHashSet::default();
                let mut queue: Vec<DefId> = vec![target];
                // The glob each module comes through, and the module of each name.
                let mut through: FxHashMap<DefId, DefId> = FxHashMap::default();
                let mut homes: Vec<DefId> = Vec::new();
                let mut clashes: Vec<Symbol> = Vec::new();
                while let Some(at) = queue.pop() {
                    if !seen.insert(at) {
                        continue;
                    }
                    let mut add = |name: Symbol, def: DefId, found: &mut Vec<(Symbol, DefId)>| {
                        // One name in two namespaces is two bindings,
                        // not a duplicate.
                        let clash = |other: DefId| {
                            let (a, b) = (self.package.def(def).kind, self.package.def(other).kind);
                            (a.in_type_ns() && b.in_type_ns())
                                || (a.in_value_ns() && b.in_value_ns())
                        };
                        if name.as_str().is_empty() || !self.visible_to(*module, def, false) {
                            return;
                        }
                        let is_trait = self.package.def(def).kind == DefKind::Trait;
                        if is_trait
                            && at != target
                            && !self.exposes(target, at, (name, def), &public_globs, explicit)
                        {
                            return;
                        }
                        let first = (found.iter())
                            .position(|(have, have_def)| *have == name && clash(*have_def));
                        let Some(first) = first else {
                            found.push((name, def));
                            homes.push(at);
                            return;
                        };
                        // Two files of one name, neither of a module that globs the other's.
                        let mut above = Some(at);
                        while above.is_some_and(|above| above != homes[first]) {
                            above = above.and_then(|above| through.get(&above).copied());
                        }
                        if found[first].1 != def
                            && above.is_none()
                            && self.package.def(def).kind == DefKind::Mod
                        {
                            clashes.push(name);
                        }
                    };
                    for &child in self.package.children(at) {
                        add(self.package.def(child).name, child, &mut found);
                    }
                    if let Some(reexported) = self.reexports.get(&at) {
                        for (&name, &def) in reexported {
                            // A `pub(package)` re-export is in scope for
                            // the package that wrote it, not a dependent's.
                            if self.packaged.contains(&(at, name))
                                && self.package_of(*module) != self.package_of(at)
                            {
                                continue;
                            }
                            add(name, def, &mut found);
                        }
                    }
                    if let Some(more) = public_globs.get(&at) {
                        for &next in more {
                            // A `pub(package)` link is followed only inside the
                            // package that wrote it.
                            if packaged.contains(&(at, next))
                                && self.package_of(*module) != self.package_of(at)
                            {
                                continue;
                            }
                            if next != target {
                                through.entry(next).or_insert(at);
                            }
                            queue.push(next);
                        }
                    }
                }
                for name in clashes {
                    (self.ambiguous.to_mut()).insert((*module, name, true));
                }
            }
            let mut conflicts: Vec<Symbol> = Vec::new();
            let mut taken: Vec<(Symbol, DefId)> = Vec::new();
            for (name, def) in found {
                // An item of the module hides a trait, whose methods would count.
                if self.package.def(def).kind == DefKind::Trait
                    && self.declares(*module, name, true)
                {
                    continue;
                }
                // Ambiguity is per namespace — a module `helper` and
                // a function `helper` from two globs do not collide, but two
                // functions of one name still do.
                let kind = self.package.def(def).kind;
                let mut inserted = false;
                let mut conflicted = false;
                for type_ns in [true, false] {
                    let in_ns = if type_ns {
                        kind.in_type_ns()
                    } else {
                        kind.in_value_ns()
                    };
                    if !in_ns {
                        continue;
                    }
                    match self.imported(*module, name, type_ns) {
                        Some(existing) if existing != def => {
                            // A name an explicit `use` names *in this
                            // namespace* is the one that was meant; only two
                            // globs in the same namespace are ambiguous.
                            let named =
                                self.imported(*module, name, type_ns).is_some_and(|bound| {
                                    explicit
                                        .get(module)
                                        .is_some_and(|names| names.contains(&name))
                                        && {
                                            let k = self.package.def(bound).kind;
                                            (type_ns && k.in_type_ns())
                                                || (!type_ns && k.in_value_ns())
                                        }
                                });
                            // What a private glob brings in twice is an error where it
                            // is used, and so is a module's file, which nothing
                            // marks as private; one that is exported is one here.
                            if !named && (import.vis == Vis::Private || kind == DefKind::Mod) {
                                (self.ambiguous.to_mut()).insert((*module, name, type_ns));
                                // No path from elsewhere may pick one of the two.
                                let given = self.reexports.get(module);
                                if given.is_some_and(|names| names.contains_key(&name)) {
                                    if let Some(names) = self.reexports.to_mut().get_mut(module) {
                                        names.remove(&name);
                                    }
                                }
                            } else if !named {
                                conflicted = true;
                            }
                        }
                        Some(_) => {}
                        None => {
                            self.insert_imported(*module, name, def);
                            inserted = true;
                        }
                    }
                }
                if conflicted && !conflicts.contains(&name) {
                    conflicts.push(name);
                }
                if inserted {
                    taken.push((name, def));
                }
            }
            // `pub(package) use` re-exports within the package, so a
            // glob in the same package sees it too.
            for (name, def) in taken {
                if let Some(vis) = self.exported(import.vis, def) {
                    (self.reexports.to_mut().entry(*module).or_default()).insert(name, def);
                    if vis == Vis::Package {
                        self.packaged.insert((*module, name));
                    }
                }
            }
            for name in conflicts {
                if !told.insert((import.span, name)) {
                    continue;
                }
                let diag = Diagnostic::error(
                    codes::E0404,
                    import.span,
                    format!("`{name}` is brought in by two glob imports; name it explicitly"),
                );
                self.sink.emit(diag);
            }
        }
    }

    /// Whether a glob of `target` reaches the trait `of` in `home` by globs of
    /// modules that have nothing else of its name.
    fn exposes(
        &self,
        target: DefId,
        home: DefId,
        (name, of): (Symbol, DefId),
        globs: &FxHashMap<DefId, Vec<DefId>>,
        explicit: &FxHashMap<DefId, Vec<Symbol>>,
    ) -> bool {
        let hides = |at: DefId| {
            self.declares(at, name, true)
                || explicit.get(&at).is_some_and(|names| names.contains(&name))
                    && self.imported(at, name, true).is_some_and(|id| id != of)
        };
        let mut seen = FxHashSet::default();
        let mut queue = vec![target];
        while let Some(at) = queue.pop() {
            if at == home {
                return true;
            }
            if seen.insert(at) && !hides(at) {
                queue.extend(globs.get(&at).into_iter().flatten());
            }
        }
        false
    }

    /// Rust's `use super::*`: a module inside the target also sees what the
    /// target imports, through any number of globs. An item or explicit
    /// `use` of the module wins; two globs' different items are ambiguous. A
    /// name an unresolved `use` may still bind waits. Whether a name was added.
    pub(super) fn inherit_globs(
        &mut self,
        state: &mut GlobState,
        unresolved: &[(DefId, hir::Import, Reason)],
    ) -> bool {
        let mut held: FxHashSet<(DefId, Symbol)> = FxHashSet::default();
        for (module, import, _) in unresolved {
            held.extend(import_names(import).into_iter().map(|name| (*module, name)));
        }
        let mut any = false;
        loop {
            let mut progress = false;
            for &(module, target, exported) in &state.links {
                if module == target {
                    continue;
                }
                let inside = self.is_inside(module, target);
                let homes = state.homes.get(&target);
                if !inside && homes.is_none() {
                    continue;
                }
                let home = |name: Symbol, type_ns: bool| {
                    homes
                        .and_then(|homes| homes.get(&(name, type_ns)))
                        .copied()
                        .unwrap_or(target)
                };
                let mut given: Vec<(Symbol, bool, DefId, DefId)> = Vec::new();
                if let Some(names) = self.imports.get(&target) {
                    for (type_ns, table) in [(true, &names.type_ns), (false, &names.value_ns)] {
                        given.extend(table.iter().filter_map(|(&name, &def)| {
                            let home = home(name, type_ns);
                            (inside || home != target && self.is_inside(module, home))
                                .then_some((name, type_ns, def, home))
                        }));
                    }
                }
                for (name, type_ns, def, home) in given {
                    if held.contains(&(target, name))
                        || held.contains(&(module, name))
                        || self.declares(target, name, type_ns)
                        || self.declares(module, name, type_ns)
                        || state.named.contains(&(module, name, type_ns))
                    {
                        continue;
                    }
                    let existing = self.imported(module, name, type_ns);
                    if existing.is_none() {
                        let names = self.imports.to_mut().entry(module).or_default();
                        let table = if type_ns {
                            &mut names.type_ns
                        } else {
                            &mut names.value_ns
                        };
                        table.insert(name, def);
                        progress = true;
                    }
                    if (existing.is_some_and(|have| have != def)
                        || self.ambiguous.contains(&(target, name, type_ns)))
                        && !self.ambiguous.contains(&(module, name, type_ns))
                    {
                        self.ambiguous.to_mut().insert((module, name, type_ns));
                        progress = true;
                    }
                    if exported {
                        let homes = state.homes.entry(module).or_default();
                        let old = homes.get(&(name, type_ns)).copied();
                        if old.is_none_or(|old| old != home && self.is_inside(old, home)) {
                            homes.insert((name, type_ns), home);
                            progress = true;
                        }
                    }
                }
            }
            if !progress {
                return any;
            }
            any = true;
        }
    }

    /// What a block's `use target::*` in `module` names, `target`'s items last
    /// so that they win.
    pub(super) fn glob_names(&self, module: DefId, target: DefId) -> Vec<(Symbol, DefId)> {
        let mut out: Vec<(Symbol, DefId)> = Vec::new();
        if self.is_inside(module, target) {
            if let Some(names) = self.imports.get(&target) {
                let tables = names.type_ns.iter().chain(&names.value_ns);
                out.extend(tables.map(|(&name, &id)| (name, id)));
            }
        } else if let Some(names) = self.reexports.get(&target) {
            let same = self.package_of(module) == self.package_of(target);
            out.extend(
                (names.iter().map(|(&name, &id)| (name, id)))
                    .filter(|&(name, _)| same || !self.packaged.contains(&(target, name))),
            );
        }
        let kids = self.package.children(target).iter();
        out.extend(kids.map(|&id| (self.package.def(id).name, id)));
        out
    }

    /// Whether `module` is `outer` or a module in it.
    pub(super) fn is_inside(&self, module: DefId, outer: DefId) -> bool {
        let mut at = Some(module);
        while at.is_some_and(|id| id != outer) {
            at = at.and_then(|id| self.package.def(id).parent);
        }
        at.is_some()
    }

    /// Whether an item of `module` itself hides an import of `name`.
    pub(super) fn declares(&self, module: DefId, name: Symbol, type_ns: bool) -> bool {
        self.own_child(module, name, type_ns)
            .is_some_and(|id| !self.is_dep(id))
    }

    /// Report `ident`, resolved to `id`, when two globs give the name.
    pub(super) fn check_ambiguous(
        &mut self,
        module: DefId,
        ident: &ast::Ident,
        type_ns: bool,
        id: DefId,
    ) {
        if self.ambiguous.is_empty() {
            return;
        }
        let name = ident.name;
        let mut at = module;
        while self.own_item(at, name, type_ns).is_none() {
            let root = self.root();
            // As the lookups: the blocks around, the prelude, then the top modules.
            at = match self.around_block(at) {
                Some(outer) => outer,
                None if at == root || self.item_in_scope(at, name, type_ns).is_some() => return,
                None if at == self.pkg_root(module) => root,
                None => self.pkg_root(module),
            };
        }
        // As `own_item`: a value may be a struct's constructor.
        let ns = type_ns || self.imported(at, name, false).is_none();
        if self.declares(at, name, type_ns)
            || self.imported(at, name, ns) != Some(id)
            || !self.ambiguous.contains(&(at, name, ns))
            || !(self.reported_private).insert((ident.span.file.0, ident.span.lo, id))
        {
            return;
        }
        self.sink.emit(Diagnostic::error(
            codes::E0404,
            ident.span,
            format!("`{name}` is brought in by two glob imports; name it explicitly"),
        ));
    }

    pub(super) fn try_import(
        &mut self,
        module: DefId,
        import: &hir::Import,
        pending: &FxHashMap<DefId, Vec<Symbol>>,
    ) -> Result<Vec<(Symbol, DefId)>, Reason> {
        let mut found = Vec::new();
        if let Some(names) = &import.list {
            let base = self.walk(module, &import.path, pending)?;
            self.require_path(module, &import.path, &import.name_spans);
            // Each listed name has its own span in `name_spans` (the
            // path's, then the list's), which is the only identity that tells
            // `{hidden, hidden}`'s two entries apart — `also_use` gives every
            // flattened import the *item's* span, so `import.span` is shared.
            let listed = import.path.len();
            for (index, name) in names.iter().enumerate() {
                let id = (self.seen_child(module, base, *name)).ok_or(Reason::Missing)?;
                let span = (import.name_spans.get(listed + index))
                    .copied()
                    .unwrap_or(import.span);
                self.require_named(module, base, *name, id, span);
                found.push((*name, id));
            }
        } else {
            let (last, init) = import.path.split_last().ok_or(Reason::Missing)?;
            let base = if init.is_empty() {
                module
            } else {
                self.walk(module, init, pending)?
            };
            let id = if init.is_empty() {
                self.child(base, *last)
            } else {
                self.seen_child(module, base, *last)
            };
            let id = id
                // `pub use other as name` of a dependency itself: only the root
                // package's top module has its dependencies as children.
                .or_else(|| init.is_empty().then(|| self.dep_named(module, *last))?)
                .ok_or(Reason::Missing)?;
            let bound = import.alias.unwrap_or(*last);
            // The written name's own span: the last path segment's.
            let span = (import.name_spans.last()).copied().unwrap_or(import.span);
            self.require_path(module, init, &import.name_spans);
            self.require_named(module, base, *last, id, span);
            found.push((bound, id));
        }
        Ok(found)
    }

    /// The nearest existing name for the first name of `import` that does
    /// not resolve, as a likely fix.
    pub(super) fn import_fix(&self, import: &hir::Import) -> Option<Fix> {
        let names: Vec<Symbol> = (import.path.iter())
            .chain(import.list.iter().flatten())
            .copied()
            .collect();
        let (first, rest) = names.split_first()?;
        let mut current = if first.as_str() == "pkg" {
            self.pkg_root(import.module)
        } else {
            self.path_head(import.module, *first)?
        };
        let listed = import.list.as_ref().map_or(0, Vec::len);
        for (index, name) in rest.iter().enumerate() {
            if let Some(id) = self.child(current, *name) {
                // A listed name is a leaf: the next one is its sibling.
                if index < rest.len().saturating_sub(listed) {
                    current = id;
                }
                continue;
            }
            let span = *import.name_spans.get(index + 1)?;
            // A name that lives in a module below `current` is reached by
            // naming that module: `regex::Regex` is `regex::regex::Regex`.
            if listed == 0 {
                if let Some(path) = self.reexport_path(import.module, current, *name, 0) {
                    let mut text = String::new();
                    for segment in path {
                        text.push_str(segment.as_str());
                        text.push_str("::");
                    }
                    text.push_str(name.as_str());
                    return Some(Fix::replace(span, text).likely());
                }
            }
            // A re-exported name (`HashMap`) is a candidate too.
            let exported = self
                .reexports
                .get(&current)
                .into_iter()
                .flat_map(|names| names.keys());
            let nearest = (self.package.children(current).iter())
                .map(|&id| self.package.def(id).name)
                .chain(exported.copied())
                .filter_map(|other| Some((near_name(name.as_str(), other.as_str())?, other)))
                .min_by_key(|(distance, candidate)| (*distance, candidate.as_str().to_string()))?;
            return Some(Fix::replace(span, nearest.1.as_str()).likely());
        }
        None
    }

    /// The names of the modules between `from` and the first module below it
    /// that declares or exports `name`, which is the path a `use` has to name.
    pub(super) fn reexport_path(
        &self,
        module: DefId,
        from: DefId,
        name: Symbol,
        depth: u32,
    ) -> Option<Vec<Symbol>> {
        if depth > 4 {
            return None;
        }
        for &child in self.package.children(from) {
            let data = self.package.def(child);
            if data.kind != DefKind::Mod {
                continue;
            }
            let found = self
                .child_named(child, name, true)
                .or_else(|| self.child_named(child, name, false));
            if found.is_some_and(|id| self.visible(module, id)) {
                return Some(vec![data.name]);
            }
            if let Some(mut rest) = self.reexport_path(module, child, name, depth + 1) {
                let mut path = vec![data.name];
                path.append(&mut rest);
                return Some(path);
            }
        }
        None
    }

    /// Walk an absolute path to the definition it names.
    pub(super) fn walk(
        &self,
        module: DefId,
        segments: &[Symbol],
        pending: &FxHashMap<DefId, Vec<Symbol>>,
    ) -> Result<DefId, Reason> {
        let Some((first, rest)) = segments.split_first() else {
            return Err(Reason::Missing);
        };
        let mut current = if first.as_str() == "pkg" {
            self.pkg_root(module)
        } else if is_relative(*first) {
            return Err(Reason::Relative);
        } else {
            self.path_head(module, *first)
                .ok_or_else(|| self.missing(module, *first, pending))?
        };
        // The `::mod::` alias applies once per path;
        // `…::mod::mod::` names nothing (rustc rejects the keyword).
        let mut mod_aliased = false;
        for name in rest {
            if name.as_str() == "mod" && mod_aliased {
                return Err(Reason::Missing);
            }
            let before = current;
            current = (self.seen_child(module, current, *name)).ok_or(Reason::Missing)?;
            if name.as_str() == "mod" && current == before {
                mod_aliased = true;
            }
        }
        Ok(current)
    }

    pub(super) fn missing(
        &self,
        module: DefId,
        name: Symbol,
        pending: &FxHashMap<DefId, Vec<Symbol>>,
    ) -> Reason {
        match pending.get(&module) {
            Some(names) if names.contains(&name) => Reason::Waiting,
            _ => Reason::Missing,
        }
    }

    /// [`Self::require_visible`] for each module on the way of a `use`; one report.
    fn require_path(&mut self, module: DefId, segments: &[Symbol], spans: &[Span]) {
        let none: FxHashMap<DefId, Vec<Symbol>> = FxHashMap::default();
        for end in 2..=segments.len() {
            let (Ok(parent), Ok(id), Some(&span)) = (
                self.walk(module, &segments[..end - 1], &none),
                self.walk(module, &segments[..end], &none),
                spans.get(end - 1),
            ) else {
                return;
            };
            if !self.require_named(module, parent, segments[end - 1], id, span) {
                return;
            }
        }
    }

    /// Whether `module` may name `id` as `parent::name`; `E0407` where it may not.
    pub(super) fn require_named(
        &mut self,
        module: DefId,
        parent: DefId,
        name: Symbol,
        id: DefId,
        span: Span,
    ) -> bool {
        if !self.visible(module, id) {
            self.require_visible(module, id, span);
            return false;
        }
        // `pub(package) use` of a public item: another package has no such name.
        let hidden = self.packaged.contains(&(parent, name))
            && self.child_named(parent, name, true) != Some(id)
            && self.child_named(parent, name, false) != Some(id)
            && self.package_of(parent) != self.package_of(module);
        if hidden && self.reported_private.insert((span.file.0, span.lo, id)) {
            let message = format!("`{name}` is exported only inside its package");
            self.sink
                .emit(Diagnostic::error(codes::E0407, span, message));
        }
        !hidden
    }

    pub(super) fn require_visible(&mut self, module: DefId, id: DefId, span: Span) {
        if self.visible(module, id) {
            return;
        }
        // One report per (site, item). The site is the name's own span,
        // which tells `{hidden, hidden}`'s two entries apart; a retried import
        // reaches here again with the same span, and a second identical error
        // is noise. Skipping the retry's check instead would hide a real one.
        if !self.reported_private.insert((span.file.0, span.lo, id)) {
            return;
        }
        let data = self.package.def(id);
        let diag = Diagnostic::error(
            codes::E0407,
            span,
            format!("`{}` is private to its module", data.name),
        )
        .with_span(data.span, "defined here");
        self.sink.emit(diag);
    }

    /// Whether `id` may be named from `module`: a private item inside its own
    /// module and its descendants, `pub(package)` inside its package (`std` is
    /// one of its own), and a trait's or trait impl's item wherever the trait is.
    pub(super) fn visible(&self, module: DefId, id: DefId) -> bool {
        self.visible_to(module, id, true)
    }

    /// [`Self::visible`], with the test harness's relaxation only when `harness`:
    /// the generated runner calls each `#[test]`/`#[bench]` by its path, which
    /// a `use pkg::m::*` glob does not, so a glob never imports a private
    /// test module or test function.
    pub(super) fn visible_to(&self, module: DefId, id: DefId, harness: bool) -> bool {
        let data = self.package.def(id);
        let Some(parent) = data.parent else {
            return true;
        };
        match data.kind {
            DefKind::Mod
            | DefKind::Fn
            | DefKind::Struct
            | DefKind::Enum
            | DefKind::Trait
            | DefKind::Const
            | DefKind::Static
            | DefKind::TypeAlias
            | DefKind::ExternFn
            | DefKind::ExternStatic => {}
            DefKind::AssocFn | DefKind::AssocConst | DefKind::AssocType => {
                if !self.inherent(parent) {
                    return true;
                }
            }
            _ => return true,
        }
        // The generated runner calls every `#[test]`/`#[bench]` function by its
        // path, and rustc's runner names no source path, so a private
        // `#[cfg(test)] mod tests` is ordinary there. A dependency's
        // items never reach here: `cfg::retain` drops both attributes outside
        // the package under test, which is the only package `cfg(test)` is on
        // for.
        if harness
            && (has_test_attr(data)
                || (data.kind == DefKind::Mod && self.test_modules.contains(&id)))
        {
            return true;
        }
        match data.vis {
            Vis::Public => true,
            Vis::Package => self.package_of(id) == self.package_of(module),
            Vis::Private => {
                let home = self.module_of(parent);
                let mut current = Some(module);
                while let Some(id) = current {
                    if id == home {
                        return true;
                    }
                    current = self.package.def(id).parent;
                }
                false
            }
        }
    }

    /// The module `id` is, or is declared in; not a block's.
    pub(super) fn module_of(&self, mut id: DefId) -> DefId {
        loop {
            let data = self.package.def(id);
            match data.parent {
                Some(parent) if data.kind != DefKind::Mod || data.is_block() => id = parent,
                _ => return id,
            }
        }
    }

    /// The top module of the package `id` belongs to: `std`, a dependency's
    /// or the root.
    pub(super) fn package_of(&self, id: DefId) -> DefId {
        let root = self.root();
        let mut current = self.module_of(id);
        while let Some(parent) = self.package.def(current).parent {
            if parent == root {
                if self.package.def(current).name.as_str() == "std" || self.is_dep(current) {
                    return current;
                }
                break;
            }
            current = parent;
        }
        root
    }

    /// Note what each package may name of the others, and the traits each module imports.
    pub(super) fn note_sight(&mut self) {
        let mut exports: FxHashMap<DefId, (Vec<DefId>, Vec<DefId>)> = FxHashMap::default();
        for (&module, names) in self.reexports.iter() {
            for (&name, &def) in names {
                let kind = self.package.def(def).kind;
                if !matches!(kind, DefKind::Trait | DefKind::Mod)
                    || self.packaged.contains(&(module, name))
                {
                    continue;
                }
                let (home, of) = (self.package_of(module), self.package_of(def));
                let is_std = self.package.def(of).name.as_str() == "std";
                if home == of || is_std {
                    continue;
                }
                let (packages, traits) = exports.entry(home).or_default();
                if kind == DefKind::Mod {
                    packages.push(of);
                } else {
                    traits.push(def);
                }
            }
        }
        let mut sees: FxHashMap<DefId, hir::Sees> = FxHashMap::default();
        for (owner, names) in &self.roots.uses {
            let named = |&(name, _): &(Symbol, Symbol)| Some((name, self.dep_named(*owner, name)?));
            let deps: Vec<(Symbol, DefId)> = names.iter().filter_map(named).collect();
            let mut seen: Vec<DefId> = deps.iter().map(|&(_, dep)| dep).collect();
            let (mut at, mut traits) = (0, Vec::new());
            while let Some(&dep) = seen.get(at) {
                at += 1;
                if let Some((packages, more)) = exports.get(&dep) {
                    traits.extend(more);
                    for &package in packages {
                        if !seen.contains(&package) {
                            seen.push(package);
                        }
                    }
                }
            }
            let mut through = seen.split_off(deps.len());
            for list in [&mut through, &mut traits] {
                list.sort_unstable();
                list.dedup();
            }
            let all = hir::Sees {
                deps,
                through,
                traits,
            };
            sees.insert(*owner, all);
        }
        let mut found: FxHashMap<DefId, Vec<(Symbol, DefId)>> = FxHashMap::default();
        for (&module, names) in self.imports.iter() {
            let mut traits: Vec<(Symbol, DefId)> = (names.type_ns.iter())
                .map(|(&name, &id)| (name, id))
                .filter(|&(_, id)| self.package.def(id).kind == DefKind::Trait)
                .filter(|&(name, _)| !name.as_str().starts_with('_'))
                .filter(|&(name, _)| !self.ambiguous.contains(&(module, name, true)))
                .collect();
            if !traits.is_empty() {
                traits.sort_unstable_by_key(|&(name, id)| (id, name.as_str()));
                found.insert(module, traits);
            }
        }
        let package = self.package.own();
        package.deps = self.roots.deps.iter().map(|&(_, dep)| dep).collect();
        (package.sees, package.trait_names) = (sees, found);
    }

    /// What `pkg::` means in `module`: its dependency's top module, or the root.
    pub(super) fn pkg_root(&self, module: DefId) -> DefId {
        let mut current = module;
        while let Some(parent) = self.package.def(current).parent {
            if self.is_dep(current) {
                return current;
            }
            current = parent;
        }
        self.root()
    }

    pub(super) fn is_dep(&self, module: DefId) -> bool {
        self.roots.deps.iter().any(|&(_, dep)| dep == module)
    }

    /// Where a path starting with `first` starts in `module`: a name in
    /// scope, then a dependency its package lists, then an item of its package's root.
    /// The innermost block `use` of `name`.
    pub(super) fn block_use(&self, name: Symbol) -> Option<DefId> {
        (self.block_uses.iter().rev())
            .find(|(bound, ..)| *bound == name)
            .map(|&(_, id, _)| id)
    }

    pub(super) fn path_head(&self, module: DefId, first: Symbol) -> Option<DefId> {
        if let Some(outer) = self.around_block(module) {
            return (self.own_item(module, first, true)).or_else(|| self.path_head(outer, first));
        }
        let local = if module == self.root() {
            self.root_scope(module, first)
        } else {
            self.item_in_scope(module, first, true)
        };
        local
            .or_else(|| self.dep_named(module, first))
            .or_else(|| self.root_scope(self.pkg_root(module), first))
    }

    /// How to turn on the optional dependency `name` of `module`'s package, when it is off.
    pub(super) fn off_note(&self, module: DefId, name: Symbol) -> Option<&str> {
        if self.roots.off.is_empty() {
            return None;
        }
        let owner = self.pkg_root(module);
        (self.roots.off.iter())
            .filter(|(package, _)| *package == owner)
            .flat_map(|(_, names)| names)
            .find(|(off, _)| *off == name)
            .map(|(_, note)| note.as_str())
    }

    /// [`Self::off_note`] for the first name of an import that failed.
    fn off_import(&self, module: DefId, import: &hir::Import) -> Option<&str> {
        let first = *import.path.first()?;
        let found = self.path_head(module, first).is_some();
        self.off_note(module, first).filter(|_| !found)
    }

    /// `first` in the scope of `root`, a package's top module, where each
    /// dependency's top module sits as a child but is not in scope.
    pub(super) fn root_scope(&self, root: DefId, first: Symbol) -> Option<DefId> {
        match self.item_in_scope(root, first, true) {
            // A `use` binding at the root shadows both a dependency and a
            // top module of the same name.
            Some(id) if self.is_dep(id) => self
                .imported(root, first, true)
                .or_else(|| self.dep_named(root, first)),
            // E1012: a top module of the root package named like a listed
            // dependency is no clash — the bare name is the dependency and
            // the module is reached as `pkg::<name>` — unless an import at
            // the root already binds the name.
            Some(id)
                if self.package.def(id).kind == DefKind::Mod
                    && self.package.def(id).parent == Some(root)
                    && self.dep_named(root, first).is_some_and(|dep| dep != id) =>
            {
                self.imported(root, first, true)
                    .or_else(|| self.dep_named(root, first))
            }
            found => found,
        }
    }

    /// The dependency `name` is in `module`'s package: one its manifest lists,
    /// through its mount, or the package itself.
    pub(super) fn dep_named(&self, module: DefId, name: Symbol) -> Option<DefId> {
        let owner = self.pkg_root(module);
        let listed = (self.roots.uses.iter())
            .filter(|(package, _)| *package == owner)
            .flat_map(|(_, names)| names)
            .find(|(visible, _)| *visible == name)
            .map(|&(_, mount)| mount);
        let mount = listed.unwrap_or(name);
        let &(_, dep) = self.roots.deps.iter().find(|(dep, _)| *dep == mount)?;
        (dep == owner || listed.is_some()).then_some(dep)
    }
}
