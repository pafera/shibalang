//! Phase 1 of name resolution: the module tree and the definition table.

use std::fmt;
use std::ops::Range;

use rustc_hash::FxHashMap;
use shiba_ast::{Attr, File, GenericParam, Item, ItemKind, StructKind, Symbol, VariantKind, Vis};
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{DefData, DefId, DefKind, Import, Package, PkgId};
use shiba_span::Span;

use crate::StdLayout;

/// The module a file defines: its path segments below the package root. The
/// root module is the empty path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ModulePath(pub Vec<Symbol>);

impl ModulePath {
    #[must_use]
    pub fn root() -> ModulePath {
        ModulePath(Vec::new())
    }

    /// A path from plain names.
    #[must_use]
    pub fn new(segments: &[&str]) -> ModulePath {
        ModulePath(segments.iter().map(|name| Symbol::intern(name)).collect())
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the path names something under `std`, whose definitions
    /// `collect` and `resolve` allocate before any other file's.
    #[must_use]
    pub fn is_std(&self) -> bool {
        self.0.first().is_some_and(|first| first.as_str() == "std")
    }

    /// The enclosing module, or `None` for the root.
    #[must_use]
    pub fn parent(&self) -> Option<ModulePath> {
        if self.is_root() {
            return None;
        }
        Some(ModulePath(self.0[..self.0.len() - 1].to_vec()))
    }

    /// The last segment, which names the module. The root is called `pkg`.
    #[must_use]
    pub fn name(&self) -> Symbol {
        self.0
            .last()
            .copied()
            .unwrap_or_else(|| Symbol::intern("pkg"))
    }
}

impl fmt::Display for ModulePath {
    /// `pkg::a::b`, or `pkg` for the root.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("pkg")?;
        for segment in &self.0 {
            write!(f, "::{segment}")?;
        }
        Ok(())
    }
}

/// Build the module tree and give every item, variant, field, associated item
/// and type parameter a [`DefId`]. Names are recorded but nothing is resolved;
/// that is phase 2.
#[must_use]
pub fn collect(pkg: PkgId, files: Vec<(ModulePath, File)>) -> (Package, ErrorSink) {
    collect_borrowed(pkg, &files)
}

/// [`collect`] without taking the files, which it only reads.
#[must_use]
pub fn collect_borrowed(pkg: PkgId, files: &[(ModulePath, File)]) -> (Package, ErrorSink) {
    collect_recorded(pkg, files, None)
}

/// [`collect_borrowed`], noting each file's item range in `record`.
pub(crate) fn collect_recorded(
    pkg: PkgId,
    files: &[(ModulePath, File)],
    record: Option<&mut Vec<(ModulePath, Range<u32>)>>,
) -> (Package, ErrorSink) {
    let (package, sink, _) = collect_with(pkg, files, record, None);
    (package, sink)
}

/// [`collect_borrowed`] with std's ids at `layout`'s slots, holes for
/// unselected files and std bodies. `None` when a std file is not laid out,
/// does not fill its range exactly, or overflows; `layout: None` is dense.
#[must_use]
pub fn collect_laid_out(
    pkg: PkgId,
    files: &[(ModulePath, File)],
    layout: Option<&StdLayout>,
) -> Option<(Package, ErrorSink)> {
    let (package, sink, fits) = collect_with(pkg, files, None, layout);
    (fits && !package.overflowed()).then_some((package, sink))
}

fn collect_with(
    pkg: PkgId,
    files: &[(ModulePath, File)],
    record: Option<&mut Vec<(ModulePath, Range<u32>)>>,
    layout: Option<&StdLayout>,
) -> (Package, ErrorSink, bool) {
    let mut package = Package::new(pkg);
    let mut sink = ErrorSink::new();
    let fits = {
        let mut collector = Collector {
            package: &mut package,
            sink: &mut sink,
            modules: FxHashMap::default(),
            scopes: FxHashMap::default(),
            record,
            layout,
            fits: true,
        };
        collector.run(files);
        collector.fits
    };
    sink.sort();
    (package, sink, fits)
}

/// Which namespaces a definition occupies (SPEC §6).
#[derive(Debug, Clone, Copy, Default)]
struct Ns {
    types: bool,
    values: bool,
}

impl Ns {
    const NONE: Ns = Ns {
        types: false,
        values: false,
    };
    const TYPE: Ns = Ns {
        types: true,
        values: false,
    };
    const VALUE: Ns = Ns {
        types: false,
        values: true,
    };
    const BOTH: Ns = Ns {
        types: true,
        values: true,
    };
}

/// Where an item sits, which decides the kind of the definitions it introduces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Module,
    Trait,
    Impl,
    Extern,
}

/// The names a definition holds, per namespace, with the span that took each.
#[derive(Debug, Default)]
struct Scope {
    types: FxHashMap<Symbol, Span>,
    values: FxHashMap<Symbol, Span>,
}

struct Collector<'a> {
    package: &'a mut Package,
    sink: &'a mut ErrorSink,
    /// Module path -> module definition.
    modules: FxHashMap<ModulePath, DefId>,
    /// Definition -> the names its body declares.
    scopes: FxHashMap<DefId, Scope>,
    /// Each file's item range, for `StdLayout`.
    record: Option<&'a mut Vec<(ModulePath, Range<u32>)>>,
    /// Where std's ids go.
    layout: Option<&'a StdLayout>,
    /// Cleared when a std file misses its layout.
    fits: bool,
}

/// The `mod.shiba` a directory is missing: one `pub use` per sibling file.
///
/// The root module has no `mod.shiba` — it is `lib.shiba` or `main.shiba` —
/// so a file whose parent is the root gets no fix.
fn mod_fix(parent: &ModulePath, files: &[(&ModulePath, &File)]) -> Option<Fix> {
    if parent.is_root() {
        return None;
    }
    let bare: Vec<&str> = parent.0.iter().map(|name| name.as_str()).collect();
    // A name a keyword spells is written `r#name`, or the fix does not
    // parse. Only the `pub use` text — the path is a file name, so it stays bare.
    let names: Vec<std::borrow::Cow<'_, str>> = parent
        .0
        .iter()
        .map(|name| shiba_lexer::source_name(name.as_str()))
        .collect();
    let mut text = String::new();
    for (path, file) in files {
        if path.parent().as_ref() != Some(parent) || bin_program(path, file).is_some() {
            continue;
        }
        if let Some(name) = path.0.last() {
            let name = shiba_lexer::source_name(name.as_str());
            text.push_str(&format!("pub use pkg::{}::{name}\n", names.join("::")));
        }
    }
    Some(Fix::create(
        format!("src/{}/mod.shiba", bare.join("/")),
        text,
    ))
}

/// The stem of `src/bin/<stem>.shiba` when it has a top-level `fn main`:
/// a program missing its `[[bin]]` entry.
fn bin_program(path: &ModulePath, file: &File) -> Option<Symbol> {
    let [bin, stem] = path.0.as_slice() else {
        return None;
    };
    let main =
        |item: &Item| matches!(&item.kind, ItemKind::Fn(decl) if decl.name.name.as_str() == "main");
    (bin.as_str() == "bin" && file.items.iter().any(main)).then_some(*stem)
}

impl Collector<'_> {
    fn run(&mut self, files: &[(ModulePath, File)]) {
        let mut kept: Vec<(&ModulePath, &File)> = Vec::new();
        let mut spans: FxHashMap<ModulePath, Span> = FxHashMap::default();

        for (path, file) in files {
            let span = file_span(file);
            if let Some(other) = spans.get(path).copied() {
                let diag = Diagnostic::error(
                    codes::E0402,
                    span,
                    format!("module `{path}` is defined twice"),
                )
                .with_span(other, "the other file defining it");
                self.sink.emit(diag);
                continue;
            }
            spans.insert(path.clone(), span);
            kept.push((path, file));
        }

        for (path, file) in &kept {
            let Some(parent) = path.parent() else {
                continue;
            };
            if spans.contains_key(&parent) {
                continue;
            }
            if let Some(stem) = bin_program(path, file) {
                let diag = Diagnostic::error(
                    codes::E0403,
                    spans[path],
                    format!(
                        "`src/bin/{stem}.shiba` has `fn main` but no `[[bin]]` entry, \
                         so it is read as module `{path}`"
                    ),
                )
                .with_extra(
                    "note",
                    format!("add `[[bin]]\nname = \"{stem}\"` to `shiba.toml`"),
                );
                self.sink.emit(diag);
                continue;
            }
            let mut diag = Diagnostic::error(
                codes::E0403,
                spans[path],
                format!(
                    "module `{path}` has no parent module; \
                     every directory holding `.shiba` files needs its own `mod.shiba`"
                ),
            );
            if let Some(fix) = mod_fix(&parent, &kept) {
                diag = diag.with_fix(fix);
            }
            self.sink.emit(diag);
        }

        // The root exists even when no file defines it, so an orphan module is
        // one diagnostic instead of a panic.
        let root_span = spans
            .get(&ModulePath::root())
            .copied()
            .unwrap_or(Span::DUMMY);
        let root = self.module(ModulePath::root(), root_span, None);
        if let Some(layout) = self.layout {
            debug_assert_eq!(root.index, 0);
            self.package.reserve(layout.end() - 1);
        }

        let mut ordered: Vec<ModulePath> = kept
            .iter()
            .map(|&(path, _)| path.clone())
            .filter(|path| !path.is_root())
            .collect();
        // std's modules first, so its definitions take the ids they
        // would whatever the user's modules are called; then by depth, so a
        // parent is registered before its children.
        ordered.sort_by(|a, b| {
            (!a.is_std())
                .cmp(&!b.is_std())
                .then_with(|| a.0.len().cmp(&b.0.len()))
                .then_with(|| a.cmp(b))
        });
        for path in &ordered {
            let parent = path
                .parent()
                .and_then(|parent| self.modules.get(&parent).copied())
                .unwrap_or(root);
            self.module(
                path.clone(),
                spans.get(path).copied().unwrap_or(root_span),
                Some(parent),
            );
        }

        let paths: Vec<&ModulePath> = kept.iter().map(|(path, _)| *path).collect();
        for index in std_first(&paths) {
            let (path, file) = &kept[index];
            let module = self.modules[path];
            let start = self.package.len();
            let range = self.laid_out(path, StdLayout::items);
            if let Some(range) = &range {
                self.package.seek(range.clone());
            }
            for item in &file.items {
                self.item(module, item, Owner::Module);
            }
            if let Some(mut range) = range {
                self.package.unseek();
                let pkg = self.package.pkg;
                if range.any(|at| self.package.is_hole(DefId::new(pkg, at))) {
                    self.fits = false;
                }
            }
            if let Some(record) = self.record.as_deref_mut() {
                record.push(((*path).clone(), start..self.package.len()));
            }
        }
    }

    /// Register a module, its parent link and its name in the parent's scope.
    fn module(&mut self, path: ModulePath, span: Span, parent: Option<DefId>) -> DefId {
        if let Some(&id) = self.modules.get(&path) {
            return id;
        }
        let name = path.name();
        let slot = self.laid_out(&path, |layout, path| {
            layout.module_slot(path).map(|slot| slot..slot + 1)
        });
        if let Some(slot) = slot {
            self.package.seek(slot);
        }
        let id = match parent {
            Some(parent) => self.alloc(
                parent,
                DefKind::Mod,
                name,
                span,
                Vec::new(),
                Vis::Public,
                Ns::TYPE,
            ),
            None => self.package.alloc(DefData {
                kind: DefKind::Mod,
                name,
                parent: None,
                vis: Vis::Public,
                span,
                attrs: Vec::new(),
            }),
        };
        self.package.unseek();
        self.modules.insert(path, id);
        self.scopes.entry(id).or_default();
        id
    }

    /// `path`'s range in the layout, for a std path; a std path the layout
    /// lacks clears `fits`.
    fn laid_out(
        &mut self,
        path: &ModulePath,
        get: impl Fn(&StdLayout, &ModulePath) -> Option<Range<u32>>,
    ) -> Option<Range<u32>> {
        let layout = self.layout.filter(|_| path.is_std())?;
        let range = get(layout, path);
        self.fits &= range.is_some();
        range
    }

    #[allow(clippy::too_many_arguments)]
    fn alloc(
        &mut self,
        parent: DefId,
        kind: DefKind,
        name: Symbol,
        span: Span,
        attrs: Vec<Attr>,
        vis: Vis,
        ns: Ns,
    ) -> DefId {
        let id = self.package.alloc(DefData {
            kind,
            name,
            parent: Some(parent),
            vis,
            span,
            attrs,
        });
        if ns.types || ns.values {
            let owner = self.label(parent);
            let scope = self.scopes.entry(parent).or_default();
            declare(scope, self.sink, &owner, name, span, ns);
        }
        id
    }

    fn field(&mut self, parent: DefId, name: Symbol, span: Span, vis: Vis) -> DefId {
        self.alloc(
            parent,
            DefKind::Field,
            name,
            span,
            Vec::new(),
            vis,
            Ns::NONE,
        )
    }

    /// `E0404` for a field declared twice (rustc's E0124).
    fn distinct_fields(&mut self, owner: DefId, fields: &[shiba_ast::Field]) {
        let mut names = FxHashMap::default();
        for field in fields {
            if let Some(first) = claim(&mut names, field.name.name, field.span) {
                let owner = self.label(owner);
                report(self.sink, &owner, field.name.name, field.span, first);
            }
        }
    }

    fn generics(&mut self, parent: DefId, generics: &shiba_ast::Generics) {
        for param in &generics.params {
            // A lifetime has no `Res` variant and is matched by name in
            // borrowck, so it gets no definition of its own.
            let (ident, kind) = match param {
                GenericParam::Type(ident) => (ident, DefKind::TypeParam),
                GenericParam::Const(ident, _) => (ident, DefKind::ConstParam),
                GenericParam::Lifetime(_) => continue,
            };
            {
                self.alloc(
                    parent,
                    kind,
                    ident.name,
                    ident.span,
                    Vec::new(),
                    Vis::Private,
                    Ns::TYPE,
                );
            }
        }
    }

    fn item(&mut self, parent: DefId, item: &Item, owner: Owner) {
        let attrs = item.attrs.clone();
        match &item.kind {
            ItemKind::Fn(decl) => {
                let kind = match owner {
                    Owner::Extern => DefKind::ExternFn,
                    Owner::Trait | Owner::Impl => DefKind::AssocFn,
                    Owner::Module => DefKind::Fn,
                };
                let id = self.alloc(
                    parent,
                    kind,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::VALUE,
                );
                self.generics(id, &decl.generics);
                // `impl Trait` in a parameter is an anonymous type parameter.
                for ty in crate::resolve::param_impls(decl) {
                    self.alloc(
                        id,
                        DefKind::TypeParam,
                        crate::resolve::impl_param_name(ty),
                        ty.span,
                        Vec::new(),
                        Vis::Private,
                        Ns::NONE,
                    );
                }
                // A trait method's `-> impl Trait`: a hidden associated type.
                if matches!(owner, Owner::Trait) && crate::resolve::returns_opaque_assoc(decl) {
                    self.alloc(
                        parent,
                        DefKind::AssocType,
                        shiba_hir::opaque_assoc_name(decl.name.name),
                        decl.ret.as_ref().map_or(item.span, |ret| ret.span),
                        Vec::new(),
                        item.vis,
                        Ns::NONE,
                    );
                }
            }
            ItemKind::Struct(decl) => {
                // A unit or tuple struct also puts a constructor in the value
                // namespace (SPEC §6).
                let ns = Ns {
                    types: true,
                    values: !matches!(decl.kind, StructKind::Named(_)),
                };
                let id = self.alloc(
                    parent,
                    DefKind::Struct,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    ns,
                );
                match &decl.kind {
                    StructKind::Named(fields) | StructKind::Tuple(fields) => {
                        self.distinct_fields(id, fields);
                        for field in fields {
                            self.field(id, field.name.name, field.span, field.vis);
                        }
                    }
                    StructKind::Unit => {}
                }
                self.generics(id, &decl.generics);
            }
            ItemKind::Enum(decl) => {
                let id = self.alloc(
                    parent,
                    DefKind::Enum,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::TYPE,
                );
                for variant in &decl.variants {
                    let variant_id = self.alloc(
                        id,
                        DefKind::Variant,
                        variant.name.name,
                        variant.span,
                        Vec::new(),
                        Vis::Public,
                        Ns::BOTH,
                    );
                    if let Some(discr) = &variant.discr {
                        self.alloc(
                            variant_id,
                            DefKind::Const,
                            Symbol::intern(crate::DISCRIMINANT),
                            discr.span,
                            Vec::new(),
                            Vis::Private,
                            Ns::NONE,
                        );
                    }
                    match &variant.kind {
                        VariantKind::Unit => {}
                        VariantKind::Tuple(types) => {
                            for (position, ty) in types.iter().enumerate() {
                                let name = Symbol::intern(&position.to_string());
                                self.field(variant_id, name, ty.span, Vis::Public);
                            }
                        }
                        VariantKind::Struct(fields) => {
                            self.distinct_fields(variant_id, fields);
                            for field in fields {
                                // As a tuple variant's, as in Rust: the enum gates them.
                                self.field(variant_id, field.name.name, field.span, Vis::Public);
                            }
                        }
                    }
                }
                self.generics(id, &decl.generics);
            }
            ItemKind::Trait(decl) => {
                let id = self.alloc(
                    parent,
                    DefKind::Trait,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::TYPE,
                );
                self.generics(id, &decl.generics);
                for member in &decl.members {
                    self.item(id, member, Owner::Trait);
                }
            }
            ItemKind::Impl(decl) => {
                let id = self.alloc(
                    parent,
                    DefKind::Impl,
                    Symbol::intern(""),
                    item.span,
                    attrs,
                    Vis::Private,
                    Ns::NONE,
                );
                self.generics(id, &decl.generics);
                for member in &decl.members {
                    self.item(id, member, Owner::Impl);
                }
            }
            ItemKind::Const(decl) => {
                let kind = match owner {
                    Owner::Trait | Owner::Impl => DefKind::AssocConst,
                    Owner::Module | Owner::Extern => DefKind::Const,
                };
                self.alloc(
                    parent,
                    kind,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::VALUE,
                );
            }
            ItemKind::Static(decl) => {
                let kind = match owner {
                    Owner::Extern => DefKind::ExternStatic,
                    Owner::Module | Owner::Trait | Owner::Impl => DefKind::Static,
                };
                self.alloc(
                    parent,
                    kind,
                    decl.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::VALUE,
                );
            }
            ItemKind::TypeAlias(alias) => {
                let kind = match owner {
                    Owner::Trait | Owner::Impl => DefKind::AssocType,
                    Owner::Module | Owner::Extern => DefKind::TypeAlias,
                };
                let id = self.alloc(
                    parent,
                    kind,
                    alias.name.name,
                    item.span,
                    attrs,
                    item.vis,
                    Ns::TYPE,
                );
                self.generics(id, &alias.generics);
            }
            ItemKind::Use(decl) => {
                let import = Import {
                    module: parent,
                    vis: item.vis,
                    path: decl
                        .path
                        .segments
                        .iter()
                        .map(|segment| segment.name)
                        .collect(),
                    list: decl
                        .list
                        .as_ref()
                        .map(|list| list.iter().map(|ident| ident.name).collect()),
                    alias: decl.alias.as_ref().map(|alias| alias.name),
                    glob: decl.glob,
                    span: item.span,
                    name_spans: (decl.path.segments.iter())
                        .chain(decl.list.iter().flatten())
                        .map(|ident| ident.span)
                        .collect(),
                };
                self.package.add_import(import);
            }
            ItemKind::Import(decl) => {
                let name = decl.module_name();
                // The bindings of a header are a file of their own, so their
                // module already exists when the declaration is collected: it
                // adopts that module rather than making a second one.
                if self.existing_module(parent, name).is_none() {
                    let id = self.alloc(
                        parent,
                        DefKind::Mod,
                        name,
                        item.span,
                        attrs,
                        Vis::Public,
                        Ns::TYPE,
                    );
                    self.scopes.entry(id).or_default();
                }
            }
            ItemKind::Mod(decl) => {
                let id = self.alloc(
                    parent,
                    DefKind::Mod,
                    decl.name.name,
                    decl.name.span,
                    attrs,
                    item.vis,
                    Ns::TYPE,
                );
                self.scopes.entry(id).or_default();
                for member in &decl.items {
                    self.item(id, member, Owner::Module);
                }
            }
            ItemKind::Extern(block) => {
                // A foreign item has no visibility of its own: it takes the block's.
                for member in &block.items {
                    let mut member = member.clone();
                    member.vis = item.vis;
                    self.item(parent, &member, Owner::Extern);
                }
            }
        }
    }

    /// The module `name` already registered under `parent`, if there is one.
    fn existing_module(&self, parent: DefId, name: Symbol) -> Option<DefId> {
        self.package.children(parent).iter().copied().find(|&id| {
            let data = self.package.def(id);
            data.kind == DefKind::Mod && data.name == name
        })
    }

    /// The path a diagnostic uses to name the definition `id` holds.
    fn label(&self, id: DefId) -> String {
        let data = self.package.def(id);
        match data.parent {
            Some(parent) if data.is_block() => self.label(parent),
            Some(parent) => format!("{}::{}", self.label(parent), data.name),
            None => data.name.to_string(),
        }
    }
}

/// Record a name, reporting `E0404` when the namespace already holds it.
fn declare(scope: &mut Scope, sink: &mut ErrorSink, owner: &str, name: Symbol, span: Span, ns: Ns) {
    if ns.types {
        if let Some(first) = claim(&mut scope.types, name, span) {
            report(sink, owner, name, span, first);
        }
    }
    if ns.values {
        if let Some(first) = claim(&mut scope.values, name, span) {
            report(sink, owner, name, span, first);
        }
    }
}

/// Reserve a name, returning the span of the definition that holds it already.
fn claim(names: &mut FxHashMap<Symbol, Span>, name: Symbol, span: Span) -> Option<Span> {
    if let Some(first) = names.get(&name) {
        return Some(*first);
    }
    names.insert(name, span);
    None
}

fn report(sink: &mut ErrorSink, owner: &str, name: Symbol, span: Span, first: Span) {
    let diag = Diagnostic::error(
        codes::E0404,
        span,
        format!("`{name}` is defined twice in `{owner}`"),
    )
    .with_span(first, "first defined here");
    sink.emit(diag);
}

/// The indices of `paths` with std's first, so std's definitions take
/// the ids they would whatever the user's modules are called.
pub(crate) fn std_first(paths: &[&ModulePath]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..paths.len()).collect();
    order.sort_by_key(|&index| !paths[index].is_std());
    order
}

/// A zero-length span at the start of a file, for a diagnostic about the whole
/// file. [`File`] carries no id of its own, so the first span found supplies it.
fn file_span(file: &File) -> Span {
    let span = file
        .items
        .first()
        .map(|item| item.span)
        .or_else(|| file.comments.first().map(|comment| comment.span));
    match span {
        Some(span) => Span::new(span.file, 0, 0),
        None => Span::DUMMY,
    }
}
