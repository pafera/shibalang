//! What an editor asks about a span: its type and where its name is defined.

use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{Symbol, Vis};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, DefId, DefKind, ExprKind, HirExpr, HirId, HirPat, HirType, Package, PatKind, Res,
    TypeKind, VariantKind,
};
use shiba_span::{SourceMap, Span};
use shiba_typeck::{AdtKind, FieldDef, GlobalCtxt, TypeckResults};
use shiba_types::{Substs, Ty, TyKind};

/// What a type is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    /// Types of the language and of `std`, no `i64` among them.
    Std,
    /// The same, with an `i64`.
    Integer,
    /// A type of a package, a `dyn` or a type parameter too.
    Other,
}

/// What a type is or has in it, however deep. What cannot be told counts as all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Holds(pub u32);

impl Holds {
    /// A value of `std::json`.
    pub const JSON: Holds = Holds(1);
    /// A `dyn`, a closure, a function or what an `impl` of a package's gives: what it holds does
    /// not show.
    pub const HIDDEN: Holds = Holds(2);
    pub const INT: Holds = Holds(4);
    pub const FLOAT: Holds = Holds(8);
    /// It is an integer, or one of `std`'s types around one, but for lists and `Wrapping`.
    pub const IS_INT: Holds = Holds(16);
    /// A `HashMap` or a `HashSet`, which are `Map` and `Set` in `std`.
    pub const MAP: Holds = Holds(32);
    /// An enum of a package with a variant that has named fields, or a type whose reading from
    /// JSON is written by hand, which may read one.
    pub const NAMED: Holds = Holds(64);
    /// It is a value of `std::json` or may give one as if it were it: a pointer, a guard, an
    /// `Option`, or what has one in a field. A list is no such type.
    pub const IS_JSON: Holds = Holds(128);
    /// An error of `std::json`.
    pub const FAULT: Holds = Holds(256);
    /// A type of a package.
    pub const OWN: Holds = Holds(512);
    /// A type parameter, or a type that is not known.
    pub const UNSURE: Holds = Holds(1024);
    /// A value of `std::json` that the project can see: not in a private field of a known package's.
    pub const NEAR: Holds = Holds(2048);
    /// The same of a `HashMap` or a `HashSet`.
    pub const IS_MAP: Holds = Holds(4096);
    /// What may be written as an object whose keys are not in order, or put keys into one: all
    /// but numbers, texts, lists and maps by a text.
    pub const OBJECT: Holds = Holds(8192);
    /// What takes no room, or may be such.
    pub const VOID: Holds = Holds(16384);
    pub const DYN: Holds = Holds(32768);
    /// It goes through a `HashMap` or a `HashSet`.
    pub const WALKS: Holds = Holds(65536);
    /// A type of a package that is not bundled.
    pub const FAR: Holds = Holds(131_072);
    /// A `?` that may turn an error into another one by code of such a package.
    pub const CAST: Holds = Holds(262_144);
    const ALL: Holds = Holds(131_071);

    #[must_use]
    pub fn has(self, any: Holds) -> bool {
        self.0 & any.0 != 0
    }

    #[must_use]
    pub const fn with(self, more: Holds) -> Holds {
        Holds(self.0 | more.0)
    }

    fn add(&mut self, more: Holds) {
        self.0 |= more.0;
    }
}

/// Whose a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    Project,
    /// Of a package that behaves as it says.
    Known,
    Other,
}

/// What the import wants to know of all files.
#[derive(Clone, Copy)]
pub(crate) struct Telling<'a> {
    pub owners: &'a [Owner],
    /// Whether one is of a package that is not bundled.
    pub others: bool,
    pub sources: &'a SourceMap,
}

/// One named or typed span of the package.
#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub span: Span,
    /// The type, or `name: type` for a binding or field.
    pub ty: Option<String>,
    /// The signature of the definition named here.
    pub sig: Option<String>,
    /// Where the name is defined.
    pub def: Option<Span>,
    /// A field name that is also the value or binding: `P { x }`.
    pub shorthand: bool,
    pub shape: Option<Shape>,
    pub holds: Holds,
}

/// An entry before definitions are turned into spans.
pub(crate) struct Raw {
    span: Span,
    ty: Option<String>,
    def: Option<DefId>,
    at: Option<Span>,
    shorthand: bool,
    shape: Option<Shape>,
    holds: Holds,
}

/// A call, or a function that is named as a value.
#[derive(Debug, Clone)]
pub struct Made {
    pub span: Span,
    /// The function, and the types that it is a method of.
    pub of: Vec<Span>,
    /// Whether what it gives may hold work that still runs, or has yet to.
    pub works: bool,
    /// The method that is called on that at once, also after `?` or `unwrap`.
    pub then: Option<Symbol>,
    /// The function that it is a direct argument of.
    pub taken: Option<(Symbol, Span)>,
    pub name: Symbol,
    /// Whether a function it is given gives what has yet to be called or waited for.
    pub idle: bool,
}

/// The method that waits for work.
const WAIT: &str = "wait_task";

/// The calls in the body of `def`, and the functions named there.
pub(crate) fn made(ctxt: &GlobalCtxt<'_>, def: DefId, results: &TypeckResults) -> Vec<Made> {
    let mut maker = Maker {
        ctxt,
        def,
        results,
        then: FxHashMap::default(),
        called: FxHashSet::default(),
        taken: FxHashMap::default(),
        known: FxHashMap::default(),
        out: Vec::new(),
    };
    if let Some(body) = ctxt.pkg().bodies.get(&def) {
        maker.walk_body(body);
    }
    maker.out
}

struct Maker<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    def: DefId,
    results: &'a TypeckResults,
    /// By node, the method called on its value.
    then: FxHashMap<u32, Symbol>,
    /// The callees of calls.
    called: FxHashSet<u32>,
    /// By argument, the function called with it.
    taken: FxHashMap<u32, DefId>,
    known: FxHashMap<Ty, bool>,
    out: Vec<Made>,
}

impl Maker<'_, '_> {
    /// Whether a value of `ty` may hold what can be waited for or called.
    fn works(&mut self, ty: Ty) -> bool {
        if let Some(known) = self.known.get(&ty) {
            return *known;
        }
        let found = self.holds(ty, &mut FxHashSet::default(), 0);
        self.known.insert(ty, found);
        found
    }

    /// Nothing of one that is `seen`, which holds itself.
    fn holds(&self, ty: Ty, seen: &mut FxHashSet<Ty>, depth: usize) -> bool {
        // A type that grows inside itself has no end.
        if depth > 30 {
            return true;
        }
        if !seen.insert(ty) {
            return false;
        }
        let mut any = |tys: Vec<Ty>| tys.iter().any(|ty| self.holds(*ty, seen, depth + 1));
        match self.ctxt.tcx().kind(ty) {
            TyKind::Adt(adt, args) => {
                if self.waits(adt) || any(args.tys().collect()) {
                    return true;
                }
                // What is in one of std is among its arguments.
                if self.of_std(adt) {
                    return false;
                }
                let Some(def) = self.ctxt.adt_def(adt) else {
                    return true;
                };
                let fields = def.variants.iter().flat_map(|variant| &variant.fields);
                any(fields
                    .map(|field| self.ctxt.field_ty(field, &args))
                    .collect())
            }
            TyKind::Tuple(tys) => any(tys),
            TyKind::Array(ty, _)
            | TyKind::Slice(ty)
            | TyKind::Ref(_, _, ty)
            | TyKind::Ptr(_, ty) => any(vec![ty]),
            TyKind::FnPtr(..)
            | TyKind::FnDef(..)
            | TyKind::Closure(..)
            | TyKind::Opaque(..)
            | TyKind::Dyn(..)
            | TyKind::Projection { .. }
            | TyKind::Param(..)
            | TyKind::Infer(_)
            | TyKind::Error => true,
            _ => false,
        }
    }

    /// Whether `adt` has a method that waits.
    fn waits(&self, adt: DefId) -> bool {
        let is_its = |of: &DefId| {
            let head = self.ctxt.impl_trait_ref(*of).map(|of| of.self_ty);
            self.ctxt.inherent_impls_of(adt).contains(of)
                || head.is_some_and(
                    |ty| matches!(self.ctxt.tcx().kind(ty), TyKind::Adt(of, _) if of == adt),
                )
        };
        self.ctxt.pkg().def(adt).name.as_str() == "JoinHandle"
            // A `Box` only waits for the `dyn` in it.
            || !self.of_std(adt) && (self.ctxt.impls_with_method(Symbol::intern(WAIT)).iter()).any(is_its)
    }

    fn of_std(&self, mut def: DefId) -> bool {
        let package = self.ctxt.pkg();
        let mut top = def;
        while let Some(parent) = package.def(def).parent {
            (top, def) = (def, parent);
        }
        package.def(top).name.as_str() == "std"
    }

    /// Whether a type that `def` is called at, of those it declares, is work: not that of an
    /// argument.
    fn idle(&self, def: DefId, args: &Substs, given: &[HirExpr]) -> bool {
        let (ctxt, results) = (self.ctxt, self.results);
        // A trait's `Self` is not one of them.
        let first = ctxt.pkg().def(def).parent.map_or(0, |owner| {
            let params = ctxt.generics_of(owner).params.len();
            match ctxt.pkg().def(owner).kind {
                DefKind::Trait => params + 1,
                DefKind::Impl => 0,
                _ => params,
            }
        });
        let mut own = args.tys().skip(first);
        own.any(|ty| {
            let is = |given: &HirExpr| results.expr(HirId::new(self.def, given.id)) == Some(ty);
            !given.iter().any(is) && self.calls(ty)
        })
    }

    /// Whether `ty`, or what an `Option` and the like holds, is what can be called or a task.
    fn calls(&self, ty: Ty) -> bool {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Adt(adt, args) => {
                self.waits(adt) || self.of_std(adt) && args.tys().any(|ty| self.calls(ty))
            }
            TyKind::Tuple(tys) => tys.into_iter().any(|ty| self.calls(ty)),
            TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Closure(..) => true,
            TyKind::Dyn(traits, ..) => traits.iter().any(|of| self.is_call(of.trait_)),
            TyKind::Opaque(def, index, args) => {
                let bounds = self.ctxt.opaque_bounds(def, index, &args);
                bounds.traits.iter().any(|of| self.is_call(of.trait_))
            }
            TyKind::Param(..) => {
                let mut owner = Some(self.def);
                while let Some(def) = owner {
                    let mut bounds = self.ctxt.predicates_of(def).iter();
                    if bounds.any(|of| of.self_ty == ty && self.is_call(of.trait_)) {
                        return true;
                    }
                    owner = self.ctxt.pkg().def(def).parent;
                }
                false
            }
            _ => false,
        }
    }

    fn is_call(&self, trait_: DefId) -> bool {
        matches!(self.ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
    }

    fn push(&mut self, expr: &HirExpr, def: DefId, args: &Substs, gives: Ty, given: &[HirExpr]) {
        let (tcx, package) = (self.ctxt.tcx(), self.ctxt.pkg());
        let mut of = vec![package.def(def).span];
        // A trait's `Self` comes after its parameters; what is in a pointer has its methods too.
        let owner = package.def(def).parent;
        let mut next = owner
            .filter(|owner| package.def(*owner).kind == DefKind::Trait)
            .and_then(|owner| args.ty(self.ctxt.generics_of(owner).params.len()));
        for _ in 0..8 {
            next = match next.map(|ty| tcx.kind(ty)) {
                Some(TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner)) => Some(inner),
                Some(TyKind::Adt(adt, args)) => {
                    of.push(package.def(adt).span);
                    args.ty(0)
                }
                _ => break,
            };
        }
        let taken = self.taken.get(&expr.id.0);
        let taken = taken.map(|def| (package.def(*def).name, package.def(*def).span));
        let works = self.works(gives);
        self.out.push(Made {
            span: expr.span,
            of,
            works,
            then: self.then.get(&expr.id.0).copied(),
            taken,
            name: package.def(def).name,
            idle: self.idle(def, args, given),
        });
    }
}

impl<'hir, 'pkg: 'hir> Visitor<'hir> for Maker<'_, 'pkg> {
    fn package(&self) -> Option<&'hir Package> {
        Some(self.ctxt.pkg())
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        let results = self.results;
        let ty = |expr: &HirExpr| results.expr(HirId::new(self.def, expr.id));
        let function = |expr: &HirExpr| match self.ctxt.tcx().kind(ty(expr)?) {
            TyKind::FnDef(def, args) => Some((def, args)),
            _ => None,
        };
        let then = self.then.get(&expr.id.0).copied();
        match &expr.kind {
            ExprKind::Call(callee, given) => {
                self.called.insert(callee.id.0);
                if let (Some((def, args)), Some(gives)) = (function(callee), ty(expr)) {
                    self.taken
                        .extend(given.iter().map(|given| (given.id.0, def)));
                    self.push(expr, def, &args, gives, given);
                }
            }
            ExprKind::MethodCall(on, name, _, given) => {
                let passes = ["unwrap", "expect"].contains(&name.name.as_str());
                self.then
                    .insert(on.id.0, then.filter(|_| passes).unwrap_or(name.name));
                let method = results
                    .method_resolutions
                    .get(&HirId::new(self.def, expr.id));
                if let (Some(method), Some(gives)) = (method, ty(expr)) {
                    self.push(expr, method.def, &method.substs, gives, given);
                }
            }
            ExprKind::Try(on) => {
                self.then.extend(then.map(|then| (on.id.0, then)));
            }
            // Also one that became a pointer.
            ExprKind::Res(res, _) if !self.called.contains(&expr.id.0) => {
                let natural = results.reified_from.get(&HirId::new(self.def, expr.id));
                let found = match natural.map(|ty| self.ctxt.tcx().kind(*ty)) {
                    Some(TyKind::FnDef(def, args)) => Some((def, args)),
                    _ => function(expr).or_else(|| Some((res.def()?, Substs::empty()))),
                };
                if let Some((def, args)) = found {
                    if let Some(sig) = self.ctxt.fn_sig(def) {
                        let gives = args.subst(self.ctxt.tcx(), sig.output);
                        self.push(expr, def, &args, gives, &[]);
                    }
                }
            }
            _ => {}
        }
        walk::expr(self, expr);
    }
}

/// The entries of one checked body. `telling`: with what the types hold.
pub(crate) fn index_body(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    results: &TypeckResults,
    telling: Option<Telling<'_>>,
) -> Vec<Raw> {
    let Some(body) = ctxt.pkg().bodies.get(&def) else {
        return Vec::new();
    };
    let mut indexer = Indexer {
        ctxt,
        body: Some(body),
        types: results
            .expr_ty
            .iter()
            .map(|(id, ty)| (id.local, *ty))
            .collect(),
        methods: results
            .method_resolutions
            .iter()
            .map(|(id, res)| (id.local, res.def))
            .collect(),
        locals: &results.local_ty,
        derefs: &results.overloaded_derefs,
        out: Vec::new(),
        shapes: FxHashMap::default(),
        telling,
        gives: ctxt.fn_sig(def).map(|sig| sig.output),
        closures: Some(&results.closure_sigs),
        held: telling.map(|_| FxHashMap::default()),
        aliases: FxHashMap::default(),
    };
    indexer.walk_body(body);
    indexer.out
}

/// Item names and the type paths of signatures, then every entry resolved.
pub(crate) fn finish(ctxt: &GlobalCtxt<'_>, sources: &SourceMap, raw: Vec<Raw>) -> Vec<IndexEntry> {
    let package = ctxt.pkg();
    let mut indexer = Indexer {
        ctxt,
        body: None,
        types: FxHashMap::default(),
        methods: FxHashMap::default(),
        locals: &[],
        derefs: &[],
        out: raw,
        shapes: FxHashMap::default(),
        telling: None,
        gives: None,
        closures: None,
        held: None,
        aliases: FxHashMap::default(),
    };
    for (id, data) in package.iter_defs() {
        if let Some(item) = package.item(id) {
            indexer.walk_item(item);
        }
        if !matches!(data.kind, DefKind::Mod | DefKind::Impl | DefKind::Closure) {
            indexer.out.push(Raw {
                span: name_span(package, sources, id),
                ty: None,
                def: Some(id),
                at: None,
                shorthand: false,
                shape: None,
                holds: Holds::default(),
            });
        }
    }
    indexer
        .out
        .into_iter()
        .filter(|raw| valid(sources, raw.span))
        .map(|raw| IndexEntry {
            span: raw.span,
            ty: raw.ty,
            sig: raw.def.map(|def| signature(ctxt, def)),
            def: raw
                .def
                .map(|def| name_span(package, sources, def))
                .or(raw.at)
                .filter(|span| valid(sources, *span)),
            shorthand: raw.shorthand,
            shape: raw.shape,
            holds: raw.holds,
        })
        .collect()
}

fn valid(sources: &SourceMap, span: Span) -> bool {
    !span.is_dummy() && (span.file.0 as usize) < sources.files().len()
}

struct Indexer<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: Option<&'a Body>,
    types: FxHashMap<u32, Ty>,
    methods: FxHashMap<u32, DefId>,
    locals: &'a [Ty],
    /// The user `Deref` steps the body recorded: source, target, `DerefMut`.
    derefs: &'a [(Ty, Ty, bool)],
    out: Vec<Raw>,
    shapes: FxHashMap<Ty, Shape>,
    telling: Option<Telling<'a>>,
    /// What the function or closure around gives.
    gives: Option<Ty>,
    closures: Option<&'a FxHashMap<DefId, (Vec<Ty>, Ty)>>,
    /// When asked for.
    held: Option<FxHashMap<Ty, Holds>>,
    /// A later `|` alternative's binding, to the first one of its name.
    aliases: FxHashMap<usize, shiba_hir::LocalId>,
}

/// The locals a pattern binds, in source order.
#[derive(Default)]
struct Binds(Vec<shiba_hir::LocalId>);

impl<'hir> Visitor<'hir> for Binds {
    fn walk_pat(&mut self, pat: &'hir HirPat) {
        if let PatKind::Bind(_, _, local, _) = &pat.kind {
            self.0.push(*local);
        }
        walk::pat(self, pat);
    }
}

/// A type in another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Part {
    ty: Ty,
    /// Whether a value of the whole may give this one as if it were it.
    is_it: bool,
    /// The same for the sums of `std`.
    is_int: bool,
    /// In a private field of a package's type.
    is_far: bool,
}

impl Indexer<'_, '_> {
    fn show(&self, ty: Ty) -> Option<String> {
        let tcx = self.ctxt.tcx();
        (!ty.has_error(tcx) && !ty.has_infer(tcx)).then(|| ty.display(tcx).to_string())
    }

    fn push(&mut self, span: Span, ty: Option<String>, def: Option<DefId>, at: Option<Span>) {
        self.out.push(Raw {
            span,
            ty,
            def,
            at,
            shorthand: false,
            shape: None,
            holds: Holds::default(),
        });
    }

    /// The last entry is of the type `ty`.
    fn shaped(&mut self, ty: Option<Ty>) {
        let shape = ty.map(|ty| self.shape(ty));
        let holds = ty.map(|ty| self.holds(ty)).unwrap_or_default();
        if let Some(raw) = self.out.last_mut() {
            (raw.shape, raw.holds) = (shape, holds);
        }
    }

    fn holds(&mut self, ty: Ty) -> Holds {
        let Some(all) = &mut self.held else {
            return Holds::default();
        };
        if let Some(known) = all.get(&ty) {
            return *known;
        }
        let mut whole = Holds::ALL;
        if self.telling.is_some_and(|telling| telling.others) {
            whole.add(Holds::FAR);
        }
        // For a map in its own key.
        all.insert(ty, whole);
        let mut held = Holds::default();
        let mut seen = FxHashSet::default();
        let mut left = vec![Part {
            ty,
            is_it: true,
            is_int: true,
            is_far: false,
        }];
        while let Some(part) = left.pop() {
            if held.has(Holds::UNSURE) {
                break;
            }
            if !seen.insert(part) {
                continue;
            }
            // What is in a list or beside others.
            let beside = Part {
                is_it: false,
                is_int: false,
                ..part
            };
            match self.ctxt.tcx().kind(part.ty) {
                TyKind::Int(_) | TyKind::Uint(_) => {
                    held.add(Holds::INT);
                    if part.is_int {
                        held.add(Holds::IS_INT);
                    }
                }
                TyKind::Float(_) => held.add(Holds::FLOAT),
                TyKind::Bool | TyKind::Char | TyKind::Str | TyKind::Const(_) => {}
                TyKind::Unit | TyKind::Never => held.add(Holds::VOID),
                TyKind::Tuple(all) => {
                    held.add(Holds::OBJECT);
                    left.extend(all.into_iter().map(|ty| Part { ty, ..part }));
                }
                TyKind::Array(ty, _) => {
                    held.add(Holds::VOID);
                    left.push(Part { ty, ..beside });
                }
                TyKind::Slice(ty) => left.push(Part { ty, ..beside }),
                TyKind::Ref(_, _, ty) | TyKind::Ptr(_, ty) => left.push(Part { ty, ..part }),
                TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Closure(..) => {
                    held.add(Holds::HIDDEN.with(Holds::OBJECT).with(Holds::VOID));
                }
                TyKind::Dyn(..) => {
                    held.add(Holds::HIDDEN.with(Holds::OBJECT).with(Holds::DYN));
                }
                TyKind::Adt(id, substs) => {
                    let all: Vec<Ty> = substs.tys().collect();
                    if self.is_std(id) {
                        left.extend(self.std_parts(id, &all, part, &mut held));
                        continue;
                    }
                    held.add(Holds::OWN.with(Holds::OBJECT));
                    left.extend(all.into_iter().map(|ty| Part {
                        ty,
                        is_int: false,
                        ..part
                    }));
                    let Some(adt) = self.ctxt.adt_def(id) else {
                        held.add(whole);
                        break;
                    };
                    let owner = self.owner(id);
                    if owner == Owner::Other {
                        held.add(Holds::HIDDEN.with(Holds::FAR));
                    }
                    if owner != Owner::Known && self.reads_itself(id) {
                        held.add(Holds::NAMED);
                    }
                    if adt.kind == AdtKind::Enum
                        && (adt.variants.iter()).any(|one| one.kind == VariantKind::Struct)
                    {
                        held.add(Holds::NAMED);
                    }
                    let mut fields = adt.variants.iter().flat_map(|one| &one.fields).peekable();
                    if fields.peek().is_none() {
                        held.add(Holds::VOID);
                    }
                    for field in fields {
                        left.push(Part {
                            ty: self.ctxt.field_ty(field, &substs),
                            is_int: false,
                            is_far: part.is_far
                                || owner == Owner::Known && field.vis != Vis::Public,
                            ..part
                        });
                    }
                }
                // What a package gives is of what it is given.
                TyKind::Opaque(id, _, substs) if self.owner(id) == Owner::Known => {
                    let hidden = Holds::HIDDEN.with(Holds::OBJECT).with(Holds::VOID);
                    held.add(hidden.with(Holds::OWN));
                    left.extend(substs.tys().map(|ty| Part { ty, ..part }));
                }
                TyKind::Opaque(..)
                | TyKind::Projection { .. }
                | TyKind::Param(..)
                | TyKind::Infer(_)
                | TyKind::Error => held.add(whole),
            }
        }
        if let Some(all) = &mut self.held {
            all.insert(ty, held);
        }
        held
    }

    fn owner(&self, id: DefId) -> Owner {
        let file = self.ctxt.pkg().def(id).span.file.0 as usize;
        if self.is_std(id) {
            return Owner::Known;
        }
        let owners = self.telling.map(|telling| telling.owners);
        let owner = owners.and_then(|owners| owners.get(file));
        owner.copied().unwrap_or(Owner::Other)
    }

    /// Whether a function that is written by hand reads `id`, or a field of it, from JSON.
    fn reads_itself(&self, id: DefId) -> bool {
        let (Some(telling), Some(trait_)) = (self.telling, self.ctxt.lang_item("Deserialize"))
        else {
            return true;
        };
        let package = self.ctxt.pkg();
        let name = package.def(id).span;
        self.ctxt.impls_of_trait_for(trait_, id).iter().any(|one| {
            // A derived one has the place of the type.
            let whole = package.def(*one).span;
            if whole.file != name.file || !(whole.lo <= name.lo && name.hi <= whole.hi) {
                return true;
            }
            let text = telling.sources.snippet(whole);
            text.split("with")
                .skip(1)
                .any(|rest| rest.trim_start().starts_with('='))
        })
    }

    /// Whether the `?` of `on` may turn its error into another one by code of a package that is
    /// not bundled.
    fn casts(&mut self, on: &HirExpr) -> bool {
        let error = |ty: Ty| match self.ctxt.tcx().kind(ty) {
            TyKind::Adt(_, substs) => substs.ty(1),
            _ => None,
        };
        let from = self.types.get(&on.id.0).copied().and_then(error);
        let to = self.gives.and_then(error);
        let (Some(from), Some(to)) = (from, to) else {
            return false;
        };
        from != to && {
            let (from, to) = (self.holds(from), self.holds(to));
            to.has(Holds::FAR) || from.has(Holds::FAR) && to.has(Holds::NEAR.with(Holds::DYN))
        }
    }

    /// What the type `id` of `std` adds to `held`, and the parts of it to look at.
    fn std_parts(&mut self, id: DefId, all: &[Ty], part: Part, held: &mut Holds) -> Vec<Part> {
        let package = self.ctxt.pkg();
        let name = package.def(id).name;
        let name = name.as_str();
        let module = package.def(id).parent.map(|of| package.def(of).name);
        let is_json = module.is_some_and(|of| of.as_str() == "json");
        if is_json && name == "JsonError" {
            held.add(Holds::FAULT);
        } else if is_json && !matches!(name, "Category" | "Writer") {
            held.add(Holds::JSON);
            if !part.is_far {
                held.add(Holds::NEAR);
            }
            if part.is_it {
                held.add(Holds::IS_JSON);
            }
        }
        let is_map =
            matches!(name, "Map" | "Set") && module.is_some_and(|of| of.as_str() == "collections");
        if is_map && !part.is_far {
            held.add(Holds::MAP);
            if part.is_it {
                held.add(Holds::IS_MAP);
            }
        }
        const WALKS: [&str; 15] = [
            "Difference",
            "ExtractIf",
            "Intersection",
            "IntoKeys",
            "IntoValues",
            "Iter",
            "IterMut",
            "Keys",
            "MapIntoIter",
            "SetExtractIf",
            "SetIntoIter",
            "SymmetricDifference",
            "Union",
            "Values",
            "ValuesMut",
        ];
        if WALKS.contains(&name) && module.is_some_and(|of| of.as_str() == "collections") {
            held.add(Holds::WALKS);
        }
        // Lists, whose items are reached by their place or key only.
        const LISTS: [&str; 7] = [
            "BTreeMap",
            "BTreeSet",
            "BinaryHeap",
            "LinkedList",
            "Set",
            "Vec",
            "VecDeque",
        ];
        // Written as what is in them.
        const PLAIN: [&str; 21] = [
            "Arc",
            "Box",
            "Cell",
            "Cow",
            "Mutex",
            "MutexGuard",
            "Object",
            "Option",
            "OsStr",
            "OsString",
            "Path",
            "PathBuf",
            "Rc",
            "Ref",
            "RefCell",
            "RefMut",
            "RwLock",
            "RwLockReadGuard",
            "RwLockWriteGuard",
            "String",
            "Value",
        ];
        let is_list = is_map || LISTS.contains(&name);
        let is_sorted = || {
            let mut key = all.first().copied();
            while let Some(TyKind::Ref(_, _, inner)) = key.map(|key| self.ctxt.tcx().kind(key)) {
                key = Some(inner);
            }
            match key.map(|key| self.ctxt.tcx().kind(key)) {
                Some(TyKind::Str) => true,
                Some(TyKind::Adt(id, _)) => {
                    self.is_std(id) && package.def(id).name.as_str() == "String"
                }
                _ => false,
            }
        };
        let is_plain = match name {
            "BTreeMap" => is_sorted(),
            "Map" => is_json,
            _ => is_list || is_json || PLAIN.contains(&name),
        };
        if !is_plain {
            held.add(Holds::OBJECT);
        }
        if all.is_empty() && !is_json && !matches!(name, "String" | "PathBuf" | "OsString" | "Path")
        {
            held.add(Holds::VOID);
        }
        if name == "PhantomData" {
            held.add(Holds::VOID);
        }
        let is_int = part.is_int && !is_list && !matches!(name, "Saturating" | "Wrapping");
        let parts = all.iter().map(|ty| Part {
            ty: *ty,
            is_it: part.is_it && !is_list,
            is_int,
            is_far: part.is_far,
        });
        parts.collect()
    }

    fn shape(&mut self, ty: Ty) -> Shape {
        if let Some(known) = self.shapes.get(&ty) {
            return *known;
        }
        let tcx = self.ctxt.tcx();
        let shape = match tcx.kind(ty) {
            TyKind::Int(shiba_types::IntTy::I64) => Shape::Integer,
            TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Char
            | TyKind::Str
            | TyKind::Unit
            | TyKind::Never
            | TyKind::Const(_)
            | TyKind::FnPtr(..)
            | TyKind::FnDef(..)
            | TyKind::Closure(..) => Shape::Std,
            TyKind::Adt(id, substs) if self.is_std(id) => {
                // An error holds no integer of the code beside it.
                let is_result = self.ctxt.pkg().is_std_item(id, "result", "Result");
                let few = if is_result { 1 } else { usize::MAX };
                let all: Vec<Ty> = substs.tys().take(few).collect();
                self.most(all)
            }
            TyKind::Tuple(all) => self.most(all),
            TyKind::Array(one, _)
            | TyKind::Slice(one)
            | TyKind::Ref(_, _, one)
            | TyKind::Ptr(_, one) => self.shape(one),
            TyKind::Opaque(id, _, substs) if self.is_std(id) => {
                let all: Vec<Ty> = substs.tys().collect();
                self.most(all).max(Shape::Integer)
            }
            _ => Shape::Other,
        };
        self.shapes.insert(ty, shape);
        shape
    }

    fn most(&mut self, all: Vec<Ty>) -> Shape {
        let all = all.into_iter().map(|one| self.shape(one));
        all.max().unwrap_or(Shape::Std)
    }

    /// Whether `id` is defined in `std`.
    fn is_std(&self, id: DefId) -> bool {
        let package = self.ctxt.pkg();
        let mut below = package.def(id);
        while let Some(parent) = below.parent {
            let parent = package.def(parent);
            if parent.parent.is_none() {
                return below.kind == DefKind::Mod && below.name.as_str() == "std";
            }
            below = parent;
        }
        false
    }

    /// A struct literal's or pattern's field name, whose value is at `value`.
    fn push_field(&mut self, res: &Res, name: Span, symbol: Symbol, value: Span) {
        let field = match res {
            Res::Def(def) => self.field_of(*def, symbol),
            _ => None,
        };
        self.push(name, None, field, None);
        if let Some(raw) = self.out.last_mut() {
            raw.shorthand = name == value;
        }
    }

    /// `name: type` of a local, and where it is bound.
    fn local(&self, local: shiba_hir::LocalId) -> (Option<String>, Option<Span>) {
        let local = self.aliases.get(&local.index()).copied().unwrap_or(local);
        let Some(data) = self.body.and_then(|body| body.locals.get(local.index())) else {
            return (None, None);
        };
        let ty = self.locals.get(local.index()).and_then(|ty| self.show(*ty));
        let name = data.name.map_or("_", |name| name.as_str());
        (ty.map(|ty| format!("{name}: {ty}")), Some(data.span))
    }

    /// The field `name` a field access on `ty` reaches, autoderefing like
    /// typeck (SPEC §3.6): references, `Box`, and the user `Deref` steps the
    /// body recorded, up to eight, stopping at the first type that has it.
    fn peel(&self, ty: Ty, name: Symbol) -> Option<DefId> {
        let tcx = self.ctxt.tcx();
        let mut ty = ty;
        for _ in 0..8 {
            if let TyKind::Adt(adt, _) = tcx.kind(ty) {
                if let Some(field) = self.field_of(adt, name) {
                    return Some(field);
                }
            }
            ty = match tcx.kind(ty) {
                TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => inner,
                TyKind::Adt(id, substs) if tcx.def_name(id).as_str() == "Box" => substs.ty(0)?,
                _ => self.derefs.iter().find(|&&(source, ..)| source == ty)?.1,
            };
        }
        None
    }

    /// The field `name` of the struct (or variant) `def`.
    fn field_of(&self, def: DefId, name: Symbol) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let adt = self.ctxt.adt_def(def).or_else(|| {
            (pkg.def(def).kind == DefKind::Variant)
                .then(|| pkg.def(def).parent)
                .flatten()
                .and_then(|parent| self.ctxt.adt_def(parent))
        })?;
        adt.variants
            .iter()
            .find(|variant| variant.def_id == def || adt.variants.len() == 1)?
            .fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.def_id)
    }
}

impl<'hir, 'pkg: 'hir> Visitor<'hir> for Indexer<'_, 'pkg> {
    fn package(&self) -> Option<&'hir shiba_hir::Package> {
        Some(self.ctxt.pkg())
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        let own = self.types.get(&expr.id.0).copied();
        let ty = own.and_then(|ty| self.show(ty));
        match &expr.kind {
            ExprKind::Res(Res::Local(local), _) => {
                let (ty, at) = self.local(*local);
                self.push(expr.span, ty, None, at);
                self.shaped(own);
            }
            ExprKind::Res(Res::Def(def), _) => {
                self.push(expr.span, None, Some(*def), None);
                self.shaped(own);
            }
            ExprKind::MethodCall(_, name, _, _) => {
                self.push(expr.span, ty, None, None);
                self.shaped(own);
                let method = self.methods.get(&expr.id.0).copied();
                self.push(name.span, None, method, None);
            }
            ExprKind::Field(base, name) => {
                self.push(expr.span, ty.clone(), None, None);
                self.shaped(own);
                let field = self
                    .types
                    .get(&base.id.0)
                    .and_then(|&base| self.peel(base, name.name));
                let ty = ty.map(|ty| format!("{}: {ty}", name.name.as_str()));
                self.push(name.span, ty, field, None);
            }
            ExprKind::StructLit(res, _, fields, _) => {
                self.push(expr.span, ty, None, None);
                self.shaped(own);
                for (name, value) in fields {
                    self.push_field(res, name.span, name.name, value.span);
                }
            }
            _ => {
                self.push(expr.span, ty, None, None);
                self.shaped(own);
            }
        }
        match &expr.kind {
            ExprKind::Try(on) if self.telling.is_some_and(|telling| telling.others) => {
                if self.casts(on) {
                    if let Some(raw) = self.out.last_mut() {
                        raw.holds.add(Holds::CAST);
                    }
                }
            }
            ExprKind::Closure(..) => {
                let sig = match own.map(|ty| self.ctxt.tcx().kind(ty)) {
                    Some(TyKind::Closure(def, ..)) => {
                        self.closures.and_then(|closures| closures.get(&def))
                    }
                    _ => None,
                };
                let before = std::mem::replace(&mut self.gives, sig.map(|sig| sig.1));
                walk::expr(self, expr);
                self.gives = before;
                return;
            }
            _ => {}
        }
        walk::expr(self, expr);
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        if let PatKind::Or(_) = &pat.kind {
            let mut binds = Binds::default();
            walk::pat(&mut binds, pat);
            let mut first = FxHashMap::default();
            for local in binds.0 {
                let data = self.body.and_then(|body| body.locals.get(local.index()));
                let Some(name) = data.and_then(|data| data.name) else {
                    continue;
                };
                let own = self.aliases.get(&local.index()).copied().unwrap_or(local);
                let canon = *first.entry(name).or_insert(own);
                self.aliases.insert(local.index(), canon);
            }
        }
        match &pat.kind {
            PatKind::Bind(_, _, local, _) => {
                let (ty, at) = self.local(*local);
                self.push(pat.span, ty, None, at);
                self.shaped(self.locals.get(local.index()).copied());
            }
            PatKind::Res(Res::Def(def)) | PatKind::TupleStruct(Res::Def(def), _) => {
                self.push(pat.span, None, Some(*def), None);
            }
            _ => {}
        }
        walk::pat(self, pat);
        // After the bindings, so the cursor on `x` in `P { x }` is the binding.
        if let PatKind::Struct(res, fields, _) = &pat.kind {
            for (name, value) in fields {
                self.push_field(res, name.span, name.name, value.span);
            }
        }
    }

    fn walk_type(&mut self, ty: &'hir HirType) {
        if let TypeKind::Res(Res::Def(def), _) = &ty.kind {
            self.push(ty.span, None, Some(*def), None);
        }
        walk::ty(self, ty);
    }
}

/// The span of the name in a definition, else the definition's span.
fn name_span(package: &Package, sources: &SourceMap, def: DefId) -> Span {
    let data = package.def(def);
    let span = data.span;
    let name = data.name.as_str();
    if name.is_empty() || !valid(sources, span) {
        return span;
    }
    let text = sources.snippet(span);
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut fallback = None;
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let lo = from + at;
        let hi = lo + name.len();
        from = hi;
        if text[..lo].chars().next_back().is_some_and(ident)
            || text[hi..].chars().next().is_some_and(ident)
        {
            continue;
        }
        let found = Span::new(span.file, span.lo + lo as u32, span.lo + hi as u32);
        let keyword = text[..lo].split_whitespace().next_back();
        if keyword.is_some_and(|word| {
            [
                "fn", "struct", "enum", "trait", "const", "static", "type", "mod",
            ]
            .contains(&word)
        }) {
            return found;
        }
        fallback.get_or_insert(found);
    }
    fallback.unwrap_or(span)
}

/// A one-line signature of a definition.
fn signature(ctxt: &GlobalCtxt<'_>, def: DefId) -> String {
    let package = ctxt.pkg();
    let tcx = ctxt.tcx();
    let data = package.def(def);
    let name = data.name.as_str();
    let typed = |keyword: &str, ty: Option<Ty>| match ty {
        Some(ty) => format!("{keyword}{name}: {}", ty.display(tcx)),
        None => format!("{keyword}{name}"),
    };
    match data.kind {
        DefKind::Fn | DefKind::AssocFn | DefKind::ExternFn => {
            let mut out = String::new();
            if let Some(parent) = data.parent {
                if package.def(parent).kind == DefKind::Impl {
                    if let Some(owner) = ctxt.type_of(parent) {
                        let _ = writeln!(out, "impl {}", owner.display(tcx));
                    }
                }
            }
            let _ = write!(out, "fn {name}{}", generics(ctxt, def));
            if let Some(sig) = ctxt.fn_sig(def) {
                let mut names = param_names(ctxt, def);
                if names.len() != sig.inputs.len() {
                    names.clear();
                }
                let inputs: Vec<String> = sig
                    .inputs
                    .iter()
                    .enumerate()
                    .map(|(index, ty)| match names.get(index) {
                        Some(name) => format!("{name}: {}", ty.display(tcx)),
                        None => ty.display(tcx).to_string(),
                    })
                    .collect();
                let _ = write!(out, "({})", inputs.join(", "));
                if !matches!(tcx.kind(sig.output), TyKind::Unit) {
                    let _ = write!(out, " -> {}", sig.output.display(tcx));
                }
            }
            let bounds = where_clause(ctxt, def);
            if !bounds.is_empty() {
                let _ = write!(out, " where {bounds}");
            }
            out
        }
        DefKind::Field => typed("", field_def(ctxt, def).map(|field| field.ty)),
        DefKind::Const | DefKind::AssocConst => typed("const ", ctxt.type_of(def)),
        DefKind::Static | DefKind::ExternStatic => typed("static ", ctxt.type_of(def)),
        DefKind::Struct => format!("struct {name}{}", generics(ctxt, def)),
        DefKind::Enum => format!("enum {name}{}", generics(ctxt, def)),
        DefKind::Trait => format!("trait {name}{}", generics(ctxt, def)),
        DefKind::TypeAlias | DefKind::AssocType | DefKind::TypeParam => format!("type {name}"),
        DefKind::ConstParam => format!("const {name}: usize"),
        kind => format!("{} {name}", kind.describe()),
    }
}

/// The field a field definition declares.
fn field_def<'a>(ctxt: &'a GlobalCtxt<'_>, def: DefId) -> Option<&'a FieldDef> {
    let package = ctxt.pkg();
    let parent = package.def(def).parent?;
    let adt = ctxt.adt_def(parent).or_else(|| {
        package
            .def(parent)
            .parent
            .and_then(|outer| ctxt.adt_def(outer))
    })?;
    adt.variants
        .iter()
        .flat_map(|variant| &variant.fields)
        .find(|field| field.def_id == def)
}

/// `<T, U>` after a name, empty when it has no type parameters.
fn generics(ctxt: &GlobalCtxt<'_>, def: DefId) -> String {
    let params = &ctxt.generics_of(def).params;
    if params.is_empty() {
        return String::new();
    }
    let names: Vec<String> = (params.iter())
        .map(|param| {
            if param.is_const {
                format!("const {}: usize", param.name)
            } else {
                param.name.to_string()
            }
        })
        .collect();
    format!("<{}>", names.join(", "))
}

/// The `where` clauses of a definition, as `T: Trait<U>, U: Clone`.
fn where_clause(ctxt: &GlobalCtxt<'_>, def: DefId) -> String {
    let tcx = ctxt.tcx();
    let bounds: Vec<String> = ctxt
        .predicates_of(def)
        .iter()
        .map(|bound| format!("{}: {}", bound.self_ty.display(tcx), bound.display(tcx)))
        .collect();
    bounds.join(", ")
}

/// The names a function's parameters were written with, in order.
fn param_names(ctxt: &GlobalCtxt<'_>, def: DefId) -> Vec<String> {
    let Some(body) = ctxt.pkg().bodies.get(&def) else {
        return Vec::new();
    };
    body.params
        .iter()
        .map(|(local, _)| {
            body.locals
                .get(local.index())
                .and_then(|data| data.name)
                .map_or_else(|| "_".to_string(), |name| name.as_str().to_string())
        })
        .collect()
}
