//! Which test roots reach a function that was named (`shibac test --reaches`), from the graph
//! that [`crate::partial::reach_keys`] reads too.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{AssignOp, BinOp, Symbol, UnOp};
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
    /// Per root, whether it calls foreign code, other than `std`'s own. Empty when none does.
    pub foreign: Vec<bool>,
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
    let mut all: Vec<(DefId, Option<usize>, Name)> = Vec::new();
    for (def, data) in package.iter_defs() {
        if !matches!(data.kind, DefKind::Fn | DefKind::AssocFn) || names.generated(def) {
            continue;
        }
        let far = shiba_diag::near_name(&written, data.name.as_str());
        if far.is_some() || data.name.as_str() == written {
            all.push((def, far, names.of(def)));
        }
    }
    // Impls of one type or trait at several arguments: their full spelling tells them apart.
    let mut shown: FxHashMap<&str, usize> = FxHashMap::default();
    for (_, _, name) in &all {
        *shown.entry(&name.shown).or_default() += 1;
    }
    let path = |name: &Name| {
        if shown[name.shown.as_str()] > 1 || wanted.name == name.full {
            name.full.clone()
        } else {
            name.shown.clone()
        }
    };
    let mut fits: Vec<(u8, DefId, String)> = Vec::new();
    let mut near: BTreeSet<(usize, bool, String)> = BTreeSet::new();
    let mut implemented = BTreeSet::new();
    for (def, far, name) in &all {
        let own = names.own(*def);
        let rank = name.fits(&wanted.name, own);
        let declared = package.def(*def).parent.filter(|&at| {
            package.def(at).kind == DefKind::Trait && !package.bodies.contains_key(def)
        });
        if let Some(trait_) = declared {
            if rank.is_some() {
                let methods = (all.iter())
                    .filter(|(_, _, name)| name.method)
                    .filter(|(def, ..)| names.implements(*def, trait_));
                implemented.extend(methods.map(|(_, _, name)| path(name)));
            }
            continue;
        }
        if let Some(far) = far {
            near.insert((*far, !own, path(name)));
        }
        if let Some(rank) = rank {
            fits.push((rank, *def, path(name)));
        }
    }
    let rank = fits.iter().map(|fit| fit.0).min().unwrap_or_default();
    let mut functions: BTreeMap<String, FxHashSet<DefId>> = BTreeMap::new();
    for (_, def, path) in fits.into_iter().filter(|fit| fit.0 == rank) {
        functions.entry(path).or_default().insert(def);
    }
    let mut found = Reaching {
        rank,
        near: (near.into_iter().take(NEAR))
            .map(|(far, _, path)| (far, path))
            .collect(),
        implemented: implemented.into_iter().collect(),
        ..Reaching::default()
    };
    if let (1, Some(targets)) = (functions.len(), functions.values().next()) {
        match graph {
            Some(graph) => reach(ctxt, graph, roots, targets, &mut found),
            None => found.roots = vec![Reach::Unknown; roots.len()],
        }
    }
    found.functions = functions.into_keys().collect();
    found
}

/// Per root, whether it reaches one of `targets`, and whether it calls foreign code.
fn reach(
    ctxt: &GlobalCtxt<'_>,
    graph: &Graph,
    roots: &[String],
    targets: &FxHashSet<DefId>,
    found: &mut Reaching,
) {
    let package = ctxt.pkg();
    let codes: Vec<Option<DefId>> = (graph.nodes.iter())
        .map(|node| node_code(package, graph, node))
        .collect();
    let fns: Vec<Option<DefId>> = (codes.iter())
        .map(|code| code.map(|def| enclosing(package, def)))
        .collect();
    let users = |defs: &FxHashSet<DefId>| {
        let is = |at: usize| fns[at].is_some_and(|def| defs.contains(&def));
        partial::users(graph, (0..fns.len()).filter(|&at| is(at)))
    };
    let is_const =
        |def: DefId| matches!(package.item(def), Some(ItemKind::Fn(sig)) if sig.is_const);
    let in_std = |def: DefId| package.def(package.package_of(def)).name.as_str() == "std";
    let exported = |def: DefId| {
        ["export", "unsafe_no_mangle"]
            .iter()
            .any(|name| shiba_mono::has_attr(ctxt, def, name))
    };
    let mentions = Mentions::new(ctxt);
    // The value of a `const fn` may be in the program where no call of it is.
    let mut hits = if targets.iter().any(|&def| is_const(def)) {
        mentions.evaluating(targets)
    } else {
        targets.clone()
    };
    // The compiler expands calls of some of `std`'s functions in place, and the graph has none.
    let mut expanded = None;
    if targets.iter().any(|&def| in_std(def)) {
        let named = targets.iter().filter_map(|def| mentions.users.get(def));
        hits.extend(named.flatten().map(|user| user.0));
        let names: FxHashSet<Symbol> = targets.iter().map(|&def| package.def(def).name).collect();
        // What a constant or a static holds is a use without a word for it in the body.
        let namesakes = (package.iter_defs())
            .filter(|(_, data)| matches!(data.kind, DefKind::Fn | DefKind::AssocFn))
            .filter(|(_, data)| names.contains(&data.name))
            .map(|(def, _)| def)
            .collect();
        let (_, holding) = mentions.holding(&namesakes);
        let lacks = |at: usize| {
            let Some(words) = codes[at].and_then(|code| mentions.calls.get(&code)) else {
                return false;
            };
            names.iter().any(|name| {
                let written = words.get(name).copied().unwrap_or_default();
                if written > 0 && fns[at].is_some_and(|def| holding.contains(&def)) {
                    return true;
                }
                let used: FxHashSet<DefId> = (graph.nodes[at].uses.iter())
                    .filter_map(|&to| *codes.get(to as usize)?)
                    .filter(|&def| package.def(def).name == *name)
                    .collect();
                written > used.len()
            })
        };
        expanded = Some(partial::users(
            graph,
            (0..codes.len()).filter(|&at| lacks(at)),
        ));
    }
    let reached = users(&hits);
    let foreign = mentions.foreign();
    let foreign = (!foreign.is_empty()).then(|| users(&foreign));
    // Foreign code may call back what the program exports.
    let called_back = (0..fns.len()).any(|at| reached[at] && fns[at].is_some_and(exported));
    let named = partial::plain_nodes(graph);
    let is = |flags: &Option<Vec<bool>>, at: usize| flags.as_ref().is_some_and(|flags| flags[at]);
    for root in roots {
        let at = named.get(root.as_str()).copied();
        found.roots.push(match at {
            Some(at) if reached[at] => Reach::Yes,
            Some(at) if (called_back && is(&foreign, at)) || is(&expanded, at) => Reach::Unknown,
            Some(_) => Reach::No,
            None => Reach::Unknown,
        });
        found.foreign.push(at.is_some_and(|at| is(&foreign, at)));
    }
}

/// The function or closure whose code `node` has.
fn node_code(package: &Package, graph: &Graph, node: &crate::graph::Node) -> Option<DefId> {
    let def = node.def.or_else(|| {
        (node.sources.iter()).find_map(|source| match source {
            Source::ClosureBody(def, ..) => Some(*def),
            _ => None,
        })
    })?;
    let (pkg, index, _) = graph.defs.get(def as usize)?;
    let def = DefId::new(PkgId(*pkg), *index);
    package.contains(def).then_some(def)
}

/// The function that `def`, if a closure, is written in.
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
    /// It is in an impl.
    method: bool,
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
                method: false,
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
                method: false,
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
            method: true,
        }
    }

    /// Whether `def` is in an impl of `trait_`.
    fn implements(&self, def: DefId, trait_: DefId) -> bool {
        let package = self.ctxt.pkg();
        let parent = package.def(def).parent.and_then(|at| package.item(at));
        matches!(parent, Some(ItemKind::Impl(decl))
            if decl.trait_ref.as_ref().is_some_and(|tr| tr.trait_ == trait_))
    }
}

/// Which definitions each function and item of the program names.
struct Mentions<'pkg> {
    package: &'pkg Package,
    /// Per definition, those that name it, and whether only in the code of a function that runs.
    users: FxHashMap<DefId, Vec<(DefId, bool)>>,
    /// The same per name of a method that may be called while compiling.
    methods: FxHashMap<Symbol, Vec<(DefId, bool)>>,
    /// Per function or closure, how often its code may call something of each name.
    calls: FxHashMap<DefId, FxHashMap<Symbol, usize>>,
}

impl<'pkg> Mentions<'pkg> {
    fn new(ctxt: &GlobalCtxt<'pkg>) -> Mentions<'pkg> {
        let package = ctxt.pkg();
        let mut all = Mentions {
            package,
            users: FxHashMap::default(),
            methods: FxHashMap::default(),
            calls: FxHashMap::default(),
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
                all.calls.insert(def, std::mem::take(&mut walk.calls));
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
        let (mut hits, through) = self.holding(targets);
        hits.extend(through);
        let is_fn = |def| matches!(self.package.def(def).kind, DefKind::Fn | DefKind::AssocFn);
        hits.retain(|&def| is_fn(def));
        hits.extend(targets);
        hits
    }

    /// The functions and items that name one of `targets`, and those that name an item, a
    /// `const fn` or a type whose value may come from one. A constant's closure is its code.
    fn holding(&self, targets: &FxHashSet<DefId>) -> (FxHashSet<DefId>, FxHashSet<DefId>) {
        let package = self.package;
        let (mut direct, mut through) = (FxHashSet::default(), FxHashSet::default());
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
                if targets.contains(&at) {
                    direct.insert(user);
                } else {
                    through.insert(user);
                }
                if !runs && seen.insert(user) {
                    next.push(user);
                }
            }
        }
        (direct, through)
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
    calls: FxHashMap<Symbol, usize>,
}

impl<'pkg> Walk<'pkg> {
    fn new(package: &'pkg Package, constant: bool) -> Walk<'pkg> {
        Walk {
            package,
            constant,
            defs: FxHashSet::default(),
            methods: FxHashSet::default(),
            calls: FxHashMap::default(),
        }
    }

    fn res(&mut self, res: &Res) {
        if let Res::Def(def) = res {
            self.defs.insert(*def);
            let data = self.package.def(*def);
            if matches!(data.kind, DefKind::Fn | DefKind::AssocFn) {
                *self.calls.entry(data.name).or_default() += 1;
            }
            if data.kind == DefKind::Variant {
                self.defs.extend(data.parent);
            }
        }
    }

    fn calls(&mut self, names: &[&str]) {
        for name in names {
            *self.calls.entry(Symbol::intern(name)).or_default() += 1;
        }
    }

    fn evaluated(&mut self, expr: &HirExpr) {
        let before = std::mem::replace(&mut self.constant, true);
        self.walk_expr(expr);
        self.constant = before;
    }
}

/// The methods that this syntax may stand for, whether or not the compiler calls them. Without a
/// `_` arm: new syntax has to say.
fn implied(kind: &ExprKind) -> &'static [&'static str] {
    match kind {
        ExprKind::Unary(UnOp::Neg, _) => &["neg"],
        ExprKind::Unary(UnOp::Not, _) => &["not"],
        ExprKind::Binary(op, ..) => match op {
            BinOp::Add => &["add"],
            BinOp::Sub => &["sub"],
            BinOp::Mul => &["mul"],
            BinOp::Div => &["div"],
            BinOp::Rem => &["rem"],
            BinOp::Eq => &["eq"],
            BinOp::Ne => &["ne", "eq"],
            BinOp::Lt => &["lt"],
            BinOp::Le => &["le"],
            BinOp::Gt => &["gt"],
            BinOp::Ge => &["ge"],
            BinOp::BitAnd => &["bitand"],
            BinOp::BitOr => &["bitor"],
            BinOp::BitXor => &["bitxor"],
            BinOp::Shl => &["shl"],
            BinOp::Shr => &["shr"],
            BinOp::And | BinOp::Or => &[],
        },
        ExprKind::Assign(op, ..) => match op {
            AssignOp::AddAssign => &["add_assign"],
            AssignOp::SubAssign => &["sub_assign"],
            AssignOp::MulAssign => &["mul_assign"],
            AssignOp::DivAssign => &["div_assign"],
            AssignOp::RemAssign => &["rem_assign"],
            AssignOp::BitAndAssign => &["bitand_assign"],
            AssignOp::BitOrAssign => &["bitor_assign"],
            AssignOp::BitXorAssign => &["bitxor_assign"],
            AssignOp::ShlAssign => &["shl_assign"],
            AssignOp::ShrAssign => &["shr_assign"],
            AssignOp::Assign => &[],
        },
        ExprKind::Index(..) => &["index", "index_mut", "deref", "deref_mut"],
        // A receiver, a borrow or an argument may go through a `Deref`.
        ExprKind::Deref(_)
        | ExprKind::Field(..)
        | ExprKind::TupleField(..)
        | ExprKind::MethodCall(..)
        | ExprKind::Ref(..) => &["deref", "deref_mut"],
        ExprKind::Call(..) => &["deref", "deref_mut", "call", "call_mut", "call_once"],
        ExprKind::Try(_) => &["from", "from_residual"],
        ExprKind::For(..) => &["into_iter", "iter", "next"],
        ExprKind::Range(..) => &["new"],
        // A string literal may become a `String`.
        ExprKind::Lit(_) => &["from"],
        ExprKind::Res(..)
        | ExprKind::Cast(..)
        | ExprKind::Tuple(_)
        | ExprKind::Array(_)
        | ExprKind::ArrayRepeat(..)
        | ExprKind::StructLit(..)
        | ExprKind::Block(_)
        | ExprKind::If(..)
        | ExprKind::Match(..)
        | ExprKind::Loop(..)
        | ExprKind::While(..)
        | ExprKind::IfChain(..)
        | ExprKind::WhileChain(..)
        | ExprKind::Closure(..)
        | ExprKind::Return(_)
        | ExprKind::Break(..)
        | ExprKind::Continue(_)
        | ExprKind::Unsafe(_) => &[],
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
        self.calls(implied(&expr.kind));
        match &expr.kind {
            ExprKind::Res(res, _) => self.res(res),
            ExprKind::StructLit(res, args, ..) => {
                self.res(res);
                for arg in args.iter().flatten() {
                    self.walk_type(arg);
                }
            }
            ExprKind::MethodCall(receiver, name, ..) => {
                *self.calls.entry(name.name).or_default() += 1;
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
        // A literal or a constant is compared.
        if matches!(pat.kind, PatKind::Lit(_) | PatKind::Res(_)) {
            self.calls(&["eq"]);
        } else if matches!(pat.kind, PatKind::Range(..)) {
            self.calls(&["le", "lt", "ge", "gt"]);
        }
        walk::pat(self, pat);
    }
}
