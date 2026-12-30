//! Which test roots reach a function that was named (`shibac test --reaches`), from the graph
//! that [`crate::partial::reach_keys`] reads too.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Symbol;
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, DefId, DefKind, ExprKind, GenericParam, HirExpr, HirPat, HirTraitRef, HirType, ItemKind,
    Package, PatKind, PkgId, Res, TypeKind, TEST_MAIN,
};
use shiba_typeck::GlobalCtxt;
use shiba_types::TyKind;

use crate::graph::{Graph, Source};
use crate::partial;

/// The function to look for, and what the program's own functions are called.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub name: String,
    /// The first segment of what is in the root module.
    pub root: String,
    /// The first segment of what is in the other modules of the package.
    pub package: String,
    /// The package is `std`, which its tests see as a dependency.
    pub std: bool,
}

/// Whether a root reaches the function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    #[default]
    Yes,
    No,
    /// The graph does not say.
    Unknown,
}

/// What the program has of a [`Wanted`] function.
#[derive(Debug, Clone, Default)]
pub struct Reaching {
    /// How well `functions` fit the name: 0 is the whole path, 1 the end of one of the package's
    /// own, 2 of a dependency's.
    pub rank: u8,
    /// The full paths of those that fit best.
    pub functions: Vec<String>,
    /// Per root, when just one function fits.
    pub roots: Vec<Reach>,
    /// Functions with a similar name and how far each is, nearest first.
    pub near: Vec<(usize, String)>,
    /// For a trait method without code that fits: the methods that implement it.
    pub implemented: Vec<String>,
}

/// How many similar names are kept.
const NEAR: usize = 5;

/// Looks `wanted` up in the program, and in `graph` for what each of `roots` reaches.
pub(crate) fn find(
    ctxt: &GlobalCtxt<'_>,
    graph: Option<&Graph>,
    roots: &[String],
    wanted: &Wanted,
) -> Reaching {
    let package = ctxt.pkg();
    let names = Names {
        ctxt,
        wanted,
        root: package.root_module(),
    };
    let last = |path: &str| path.rsplit("::").next().unwrap_or_default().to_string();
    let written = last(&wanted.name);
    let mut fits: Vec<(u8, DefId, Name)> = Vec::new();
    let mut near: BTreeSet<(usize, bool, String)> = BTreeSet::new();
    let mut implemented = BTreeSet::new();
    for (def, data) in package.iter_defs() {
        if !matches!(data.kind, DefKind::Fn | DefKind::AssocFn) || names.generated(def) {
            continue;
        }
        let far = shiba_diag::near_name(&written, data.name.as_str());
        let same = data.name.as_str() == written;
        if far.is_none() && !same {
            continue;
        }
        let own = names.own(def);
        let name = names.of(def);
        let rank = name.fits(&wanted.name, own);
        let declared = data.parent.filter(|&at| {
            package.def(at).kind == DefKind::Trait && !package.bodies.contains_key(&def)
        });
        if let Some(trait_) = declared {
            if rank.is_some() {
                implemented.extend(names.implementing(trait_, data.name));
            }
            continue;
        }
        if let Some(far) = far {
            near.insert((far, !own, name.shown.clone()));
        }
        if let Some(rank) = rank {
            fits.push((rank, def, name));
        }
    }
    let rank = fits.iter().map(|fit| fit.0).min().unwrap_or_default();
    fits.retain(|fit| fit.0 == rank);
    // Impls of one type at several arguments: their full spelling tells them apart.
    let mut shown: BTreeMap<String, FxHashSet<DefId>> = BTreeMap::new();
    for (_, def, name) in &fits {
        let shared = (fits.iter()).any(|(_, other, at)| other != def && at.shown == name.shown);
        let path = if shared || wanted.name == name.full {
            &name.full
        } else {
            &name.shown
        };
        shown.entry(path.clone()).or_default().insert(*def);
    }
    let mut found = Reaching {
        rank,
        near: (near.into_iter().take(NEAR))
            .map(|(far, _, path)| (far, path))
            .collect(),
        implemented: implemented.into_iter().collect(),
        ..Reaching::default()
    };
    if let (1, Some(targets)) = (shown.len(), shown.values().next()) {
        found.roots = match graph {
            Some(graph) => reach(ctxt, graph, roots, targets),
            None => vec![Reach::Unknown; roots.len()],
        };
    }
    found.functions = shown.into_keys().collect();
    found
}

/// Per root, whether it reaches one of `targets`.
fn reach(
    ctxt: &GlobalCtxt<'_>,
    graph: &Graph,
    roots: &[String],
    targets: &FxHashSet<DefId>,
) -> Vec<Reach> {
    let package = ctxt.pkg();
    let fns: Vec<Option<DefId>> = (graph.nodes.iter())
        .map(|node| node_fn(package, graph, node))
        .collect();
    let users = |defs: &FxHashSet<DefId>| {
        let is = |at: usize| fns[at].is_some_and(|def| defs.contains(&def));
        partial::users(graph, (0..fns.len()).filter(|&at| is(at)))
    };
    let is_const =
        |def: DefId| matches!(package.item(def), Some(ItemKind::Fn(sig)) if sig.is_const);
    let exported = |def: DefId| {
        ["export", "unsafe_no_mangle"]
            .iter()
            .any(|name| shiba_mono::has_attr(ctxt, def, name))
    };
    let mut mentions = None;
    let hits = if targets.iter().any(|&def| is_const(def)) {
        // Its value may be in the program where no call of it is.
        mentions
            .get_or_insert_with(|| Mentions::new(ctxt))
            .evaluating(targets)
    } else {
        targets.clone()
    };
    let reached = users(&hits);
    // Foreign code may call back what the program exports.
    let called_back = (0..fns.len()).any(|at| reached[at] && fns[at].is_some_and(exported));
    let foreign = called_back.then(|| {
        users(
            &mentions
                .get_or_insert_with(|| Mentions::new(ctxt))
                .foreign(),
        )
    });
    let named = partial::plain_nodes(graph);
    (roots.iter())
        .map(|root| match named.get(root.as_str()) {
            Some(&at) if reached[at] => Reach::Yes,
            Some(&at) if foreign.as_ref().is_some_and(|foreign| foreign[at]) => Reach::Unknown,
            Some(_) => Reach::No,
            None => Reach::Unknown,
        })
        .collect()
}

/// The function whose code `node` has: a closure's is the one it is written in.
fn node_fn(package: &Package, graph: &Graph, node: &crate::graph::Node) -> Option<DefId> {
    let def = node.def.or_else(|| {
        (node.sources.iter()).find_map(|source| match source {
            Source::ClosureBody(def, ..) => Some(*def),
            _ => None,
        })
    })?;
    let (pkg, index, _) = graph.defs.get(def as usize)?;
    let def = DefId::new(PkgId(*pkg), *index);
    package.contains(def).then(|| enclosing(package, def))
}

fn enclosing(package: &Package, mut def: DefId) -> DefId {
    while let (DefKind::Closure, Some(parent)) = (package.def(def).kind, package.def(def).parent) {
        def = parent;
    }
    def
}

/// The ways to write one function's path.
struct Name {
    shown: String,
    /// With the arguments of its impl.
    full: String,
    others: Vec<String>,
}

impl Name {
    fn fits(&self, written: &str, own: bool) -> Option<u8> {
        if written == self.shown || written == self.full {
            return Some(0);
        }
        let ends = |path: &String| {
            path.strip_suffix(written)
                .is_some_and(|before| before.is_empty() || before.ends_with("::"))
        };
        let fits = !written.is_empty()
            && (ends(&self.shown) || ends(&self.full) || self.others.iter().any(ends));
        fits.then_some(if own { 1 } else { 2 })
    }
}

struct Names<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    wanted: &'a Wanted,
    root: Option<DefId>,
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        return name.to_string();
    }
    format!("{path}::{name}")
}

impl Names<'_, '_> {
    /// Whether the test entry point brought `def`.
    fn generated(&self, def: DefId) -> bool {
        let data = self.ctxt.pkg().def(def);
        let name = data.name.as_str();
        let group = || {
            name.strip_prefix("__run")
                .is_some_and(|n| n.parse::<usize>().is_ok())
        };
        data.parent == self.root && (name == TEST_MAIN || name == "__pick" || group())
    }

    fn own(&self, def: DefId) -> bool {
        let top = self.ctxt.pkg().package_of(def);
        if self.wanted.std {
            return self.ctxt.pkg().def(top).name.as_str() == "std";
        }
        Some(top) == self.root
    }

    /// The path of the module, trait or function `def`.
    fn place(&self, def: DefId) -> String {
        let data = self.ctxt.pkg().def(def);
        let Some(parent) = data.parent else {
            return self.wanted.root.clone();
        };
        let name = data.name.as_str();
        match data.kind {
            DefKind::Fn | DefKind::AssocFn => self.of(def).shown,
            DefKind::Closure => self.place(parent),
            _ if data.is_block() => self.place(parent),
            DefKind::Mod if Some(parent) == self.root => {
                // A dependency is beside the package's modules.
                let name = name.strip_prefix("\u{1}dep ").unwrap_or(name);
                if self.own(def) && !self.wanted.std {
                    join(&self.wanted.package, name)
                } else {
                    name.to_string()
                }
            }
            _ => join(&self.place(parent), name),
        }
    }

    fn of(&self, def: DefId) -> Name {
        let package = self.ctxt.pkg();
        let data = package.def(def);
        let name = data.name.as_str();
        let Some(parent) = data.parent else {
            return Name {
                shown: name.to_string(),
                full: name.to_string(),
                others: Vec::new(),
            };
        };
        let ty = (package.def(parent).kind == DefKind::Impl)
            .then(|| self.ctxt.type_of(parent))
            .flatten();
        let Some(ty) = ty else {
            let path = join(&self.place(parent), name);
            return Name {
                shown: path.clone(),
                full: path,
                others: Vec::new(),
            };
        };
        let tcx = self.ctxt.tcx();
        let module = (package.def(parent).parent).map_or_else(String::new, |at| self.place(at));
        let whole = ty.display(tcx).to_string();
        let (base, home) = match tcx.kind(ty) {
            TyKind::Adt(adt, _) => (
                package.def(adt).name.as_str().to_string(),
                Some(self.place(adt)),
            ),
            _ => (whole.clone(), None),
        };
        let at = |ty: &str| join(&join(&module, ty), name);
        let mut others = vec![at(&base), at(&whole)];
        others.extend(home.map(|home| join(&home, name)));
        let (shown, full) = match self.ctxt.impl_trait_ref(parent) {
            Some(reference) => {
                let trait_ = package.def(reference.trait_).name.as_str();
                let args: Vec<String> = (reference.substs.tys())
                    .map(|arg| arg.display(tcx).to_string())
                    .collect();
                let args = if args.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", args.join(", "))
                };
                (
                    at(&format!("<{base} as {trait_}>")),
                    at(&format!("<{whole} as {trait_}{args}>")),
                )
            }
            None => (at(&base), at(&whole)),
        };
        Name {
            shown,
            full,
            others,
        }
    }

    /// The methods `name` in the impls of `trait_`.
    fn implementing(&self, trait_: DefId, name: Symbol) -> Vec<String> {
        let package = self.ctxt.pkg();
        (package.iter_defs())
            .filter(|(_, data)| data.kind == DefKind::AssocFn && data.name == name)
            .filter(|(_, data)| {
                data.parent.is_some_and(|at| {
                    matches!(package.item(at), Some(ItemKind::Impl(imp))
                        if imp.trait_ref.as_ref().is_some_and(|tr| tr.trait_ == trait_))
                })
            })
            .map(|(def, _)| self.of(def).shown)
            .collect()
    }
}

/// Which definitions each function and item of the program names.
struct Mentions<'pkg> {
    package: &'pkg Package,
    /// Per definition, those that name it, and whether only in the code of a function that runs.
    users: FxHashMap<DefId, Vec<(DefId, bool)>>,
    /// The same per name of a method that may be called while compiling.
    methods: FxHashMap<Symbol, Vec<(DefId, bool)>>,
}

impl<'pkg> Mentions<'pkg> {
    fn new(ctxt: &GlobalCtxt<'pkg>) -> Mentions<'pkg> {
        let package = ctxt.pkg();
        let mut all = Mentions {
            package,
            users: FxHashMap::default(),
            methods: FxHashMap::default(),
        };
        for (def, data) in package.iter_defs() {
            let item = package.item(def);
            if let Some(item) = item {
                let mut walk = Walk::new(package, true);
                walk.walk_item(item);
                if let ItemKind::Enum(decl) = item {
                    walk.defs
                        .extend(decl.variants.iter().filter_map(|one| one.discr));
                }
                // A member's code may have the types of its impl's header.
                if let Some(ItemKind::Impl(decl)) = data.parent.and_then(|at| package.item(at)) {
                    walk.walk_impl(decl);
                }
                all.add(def, walk, false);
            }
            if let Some(body) = package.bodies.get(&def) {
                let user = enclosing(package, def);
                let runs = matches!(package.item(user), Some(ItemKind::Fn(sig)) if !sig.is_const);
                let mut walk = Walk::new(package, !runs);
                walk.walk_body(body);
                all.add(user, walk, runs);
            }
        }
        all
    }

    fn add(&mut self, user: DefId, walk: Walk<'_>, runs: bool) {
        for def in walk.defs {
            self.users.entry(def).or_default().push((user, runs));
        }
        for name in walk.methods {
            self.methods.entry(name).or_default().push((user, runs));
        }
    }

    /// `targets` and the functions whose code or types may hold a value that they computed while
    /// compiling: only a `const fn` runs then.
    fn evaluating(&self, targets: &FxHashSet<DefId>) -> FxHashSet<DefId> {
        let package = self.package;
        let mut hits = targets.clone();
        let mut seen = targets.clone();
        let mut next: Vec<DefId> = targets.iter().copied().collect();
        while let Some(at) = next.pop() {
            let data = package.def(at);
            let mut users: Vec<(DefId, bool)> = self.users.get(&at).cloned().unwrap_or_default();
            if data.kind == DefKind::AssocFn {
                users.extend(self.methods.get(&data.name).into_iter().flatten());
            }
            // `T::N` names the trait's.
            if matches!(data.kind, DefKind::AssocConst | DefKind::AssocType) {
                let parent = data.parent.and_then(|parent| package.item(parent));
                if let Some(ItemKind::Impl(decl)) = parent {
                    if let Some(reference) = &decl.trait_ref {
                        let kids = package.children(reference.trait_).iter();
                        users.extend(
                            kids.filter(|&&kid| package.def(kid).name == data.name)
                                .map(|&kid| (kid, false)),
                        );
                        users.push((reference.trait_, false));
                    }
                }
            }
            for (user, runs) in users {
                if matches!(package.def(user).kind, DefKind::Fn | DefKind::AssocFn) {
                    hits.insert(user);
                }
                if !runs && seen.insert(user) {
                    next.push(user);
                }
            }
        }
        hits
    }

    /// The functions that name foreign code other than `std`'s own.
    fn foreign(&self) -> FxHashSet<DefId> {
        let package = self.package;
        (self.users.iter())
            .filter(|(def, _)| {
                package.def(**def).kind == DefKind::ExternFn
                    && package.def(package.package_of(**def)).name.as_str() != "std"
            })
            .flat_map(|(_, users)| users.iter().map(|user| user.0))
            .collect()
    }
}

/// Collects what one piece of code names.
struct Walk<'pkg> {
    package: &'pkg Package,
    /// Whether what is walked is evaluated while compiling.
    constant: bool,
    defs: FxHashSet<DefId>,
    methods: FxHashSet<Symbol>,
}

impl<'pkg> Walk<'pkg> {
    fn new(package: &'pkg Package, constant: bool) -> Walk<'pkg> {
        Walk {
            package,
            constant,
            defs: FxHashSet::default(),
            methods: FxHashSet::default(),
        }
    }

    fn res(&mut self, res: &Res) {
        if let Res::Def(def) = res {
            self.defs.insert(*def);
            let data = self.package.def(*def);
            if data.kind == DefKind::Variant {
                self.defs.extend(data.parent);
            }
        }
    }

    fn evaluated(&mut self, expr: &HirExpr) {
        let before = std::mem::replace(&mut self.constant, true);
        self.walk_expr(expr);
        self.constant = before;
    }
}

/// Whether `expr` reads a local variable, so its value is not known while compiling.
fn has_local(expr: &HirExpr) -> bool {
    struct Finder(bool);
    impl<'h> Visitor<'h> for Finder {
        fn walk_expr(&mut self, expr: &'h HirExpr) {
            self.0 |= matches!(&expr.kind, ExprKind::Res(Res::Local(_) | Res::SelfValue, _));
            if !self.0 {
                walk::expr(self, expr);
            }
        }
    }
    let mut finder = Finder(false);
    finder.walk_expr(expr);
    finder.0
}

impl<'hir> Visitor<'hir> for Walk<'_> {
    fn walk_body(&mut self, body: &'hir Body) {
        for (_, pat) in &body.params {
            self.walk_pat(pat);
        }
        self.walk_expr(&body.value);
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            ExprKind::Res(res, _) => self.res(res),
            ExprKind::StructLit(res, args, ..) => {
                self.res(res);
                for arg in args.iter().flatten() {
                    self.walk_type(arg);
                }
            }
            ExprKind::MethodCall(receiver, name, ..) => {
                if self.constant || !has_local(receiver) {
                    self.methods.insert(name.name);
                }
            }
            ExprKind::ArrayRepeat(item, len) => {
                self.walk_expr(item);
                return self.evaluated(len);
            }
            // `&expr` of a constant expression is a constant.
            ExprKind::Ref(_, inner) => return self.evaluated(inner),
            _ => {}
        }
        walk::expr(self, expr);
    }

    fn walk_type(&mut self, ty: &'hir HirType) {
        match &ty.kind {
            TypeKind::Res(res, _) => self.res(res),
            TypeKind::Array(item, len) => {
                self.walk_type(item);
                return self.evaluated(len);
            }
            TypeKind::Const(value) => return self.evaluated(value),
            TypeKind::QPath(_, _, def) => {
                self.defs.insert(*def);
            }
            TypeKind::Candidates(_, traits) => self.defs.extend(traits),
            _ => {}
        }
        walk::ty(self, ty);
    }

    fn walk_generic_param(&mut self, param: &'hir GenericParam) {
        if let Some(default) = &param.default {
            self.walk_type(default);
        }
    }

    fn walk_trait_ref(&mut self, reference: &'hir HirTraitRef) {
        for arg in &reference.args {
            self.walk_type(arg);
        }
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        if let PatKind::Res(res) | PatKind::TupleStruct(res, _) | PatKind::Struct(res, ..) =
            &pat.kind
        {
            self.res(res);
        }
        walk::pat(self, pat);
    }
}
