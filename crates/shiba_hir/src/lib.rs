//! HIR: the AST with every path replaced by a [`Res`].
//!
//! Nodes keep the AST's `id` and `span`, so a [`HirId`] is a node's id plus the
//! definition whose body owns it; that pair keys the per-body maps typeck
//! produces.

mod applies;
mod def_path;
mod extend;
mod item;
mod node;
mod reads;
mod rehome;
pub mod visit;

pub use applies::{put_self, Applies, Around, Fit, Headers};
pub use def_path::{def_path_hashes, DefPathHash};
pub use extend::{extending, let_else_operand, parts};
pub use item::*;
pub use node::*;
pub use reads::{reading, Keeping, Read, Reader, Reading, Reads};

use std::ops::Range;

use rustc_hash::FxHashMap;
use shiba_ast::{Attr, NodeId, Symbol, Vis};
use shiba_span::Span;

/// The hidden associated type a trait method's `-> impl Trait` desugars to.
#[must_use]
pub fn opaque_assoc_name(method: Symbol) -> Symbol {
    Symbol::intern(&format!("{method}::{{impl}}"))
}

/// The method whose `-> impl Trait` the associated type `name` stands for.
#[must_use]
pub fn opaque_assoc_method(name: Symbol) -> Option<Symbol> {
    name.as_str().strip_suffix("::{impl}").map(Symbol::intern)
}

/// A package being compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PkgId(pub u32);

/// A definition, addressable across packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefId {
    pub pkg: PkgId,
    pub index: u32,
}

impl DefId {
    #[must_use]
    pub fn new(pkg: PkgId, index: u32) -> DefId {
        DefId { pkg, index }
    }
}

/// A local binding inside one [`Body`]; indexes `Body::locals`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalId(pub u32);

impl LocalId {
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A HIR node, qualified by the definition that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HirId {
    pub owner: DefId,
    pub local: u32,
}

impl HirId {
    /// The id of a HIR node: its owner plus the node's AST id.
    #[must_use]
    pub fn new(owner: DefId, node: NodeId) -> HirId {
        HirId {
            owner,
            local: node.0,
        }
    }

    /// The id of a binding.
    #[must_use]
    pub fn local(owner: DefId, local: LocalId) -> HirId {
        HirId {
            owner,
            local: local.0,
        }
    }
}

/// What a [`DefData`] defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefKind {
    Mod,
    Fn,
    Struct,
    Enum,
    Variant,
    Trait,
    Impl,
    /// A closure, which owns a [`Body`] of its own.
    Closure,
    AssocFn,
    AssocType,
    AssocConst,
    Const,
    Static,
    TypeAlias,
    TypeParam,
    /// `const N: usize` among an item's generics.
    ConstParam,
    Field,
    ExternFn,
    ExternStatic,
}

impl DefKind {
    /// Whether it is a generic parameter.
    #[must_use]
    pub fn is_param(self) -> bool {
        matches!(self, DefKind::TypeParam | DefKind::ConstParam)
    }

    /// Whether the definition is visible by name in the type namespace.
    #[must_use]
    pub fn in_type_ns(self) -> bool {
        matches!(
            self,
            DefKind::Mod
                | DefKind::Struct
                | DefKind::Enum
                | DefKind::Trait
                | DefKind::TypeAlias
                | DefKind::AssocType
                | DefKind::TypeParam
                | DefKind::ConstParam
                | DefKind::Variant
        )
    }

    /// Whether the definition is visible by name in the value namespace. A unit
    /// or tuple struct also has a constructor there, but [`DefKind`] alone
    /// cannot tell; callers check [`StructKind`].
    #[must_use]
    pub fn in_value_ns(self) -> bool {
        matches!(
            self,
            DefKind::Fn
                | DefKind::AssocFn
                | DefKind::Const
                | DefKind::AssocConst
                | DefKind::Static
                | DefKind::ExternFn
                | DefKind::ExternStatic
                | DefKind::Variant
        )
    }

    /// The noun a diagnostic uses for the definition.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            DefKind::Mod => "module",
            DefKind::Fn => "function",
            DefKind::Struct => "struct",
            DefKind::Enum => "enum",
            DefKind::Variant => "variant",
            DefKind::Trait => "trait",
            DefKind::Impl => "impl block",
            DefKind::Closure => "closure",
            DefKind::AssocFn => "method",
            DefKind::AssocType => "associated type",
            DefKind::AssocConst => "associated constant",
            DefKind::Const => "constant",
            DefKind::Static => "static",
            DefKind::TypeAlias => "type alias",
            DefKind::TypeParam => "type parameter",
            DefKind::ConstParam => "const parameter",
            DefKind::Field => "field",
            DefKind::ExternFn => "foreign function",
            DefKind::ExternStatic => "foreign static",
        }
    }
}

/// How the name of a block's hidden module starts.
pub const BLOCK_MODULE: &str = "{block#";

/// The entry point that `shibac test` adds to the root module.
pub const TEST_MAIN: &str = "__shiba_test_main";

/// One definition: what it is, what it is called, and where it sits.
#[derive(Debug, Clone)]
pub struct DefData {
    pub kind: DefKind,
    /// Empty for a definition that has no name of its own, such as an impl.
    pub name: Symbol,
    pub parent: Option<DefId>,
    pub vis: Vis,
    pub span: Span,
    pub attrs: Vec<Attr>,
}

impl DefData {
    /// Whether the definition has no name, like an impl block.
    #[must_use]
    pub fn is_anonymous(&self) -> bool {
        self.name.as_str().is_empty()
    }

    /// Whether this is the hidden module of a block's items.
    #[must_use]
    pub fn is_block(&self) -> bool {
        self.kind == DefKind::Mod && self.name.as_str().starts_with(BLOCK_MODULE)
    }
}

/// What a resolved name refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Res {
    Def(DefId),
    Local(LocalId),
    SelfTy,
    SelfValue,
    Prim(PrimTy),
    /// Resolution failed; the error has already been reported.
    Err,
}

impl Res {
    #[must_use]
    pub fn def(self) -> Option<DefId> {
        match self {
            Res::Def(id) => Some(id),
            _ => None,
        }
    }
}

/// A built-in type (SPEC §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimTy {
    Int(IntTy),
    Uint(UintTy),
    Float(FloatTy),
    Bool,
    Char,
    Str,
    Unit,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntTy {
    Isize,
    I8,
    I16,
    I32,
    I64,
    I128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UintTy {
    Usize,
    U8,
    U16,
    U32,
    U64,
    U128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

impl PrimTy {
    /// The primitive a single path segment names, if any. Unit and never have
    /// no name and are not reachable here.
    #[must_use]
    pub fn from_name(name: &str) -> Option<PrimTy> {
        Some(match name {
            "isize" => PrimTy::Int(IntTy::Isize),
            "i8" => PrimTy::Int(IntTy::I8),
            "i16" => PrimTy::Int(IntTy::I16),
            "i32" => PrimTy::Int(IntTy::I32),
            "i64" => PrimTy::Int(IntTy::I64),
            "i128" => PrimTy::Int(IntTy::I128),
            "usize" => PrimTy::Uint(UintTy::Usize),
            "u8" => PrimTy::Uint(UintTy::U8),
            "u16" => PrimTy::Uint(UintTy::U16),
            "u32" => PrimTy::Uint(UintTy::U32),
            "u64" => PrimTy::Uint(UintTy::U64),
            "u128" => PrimTy::Uint(UintTy::U128),
            "f32" => PrimTy::Float(FloatTy::F32),
            "f64" => PrimTy::Float(FloatTy::F64),
            "bool" => PrimTy::Bool,
            "char" => PrimTy::Char,
            "str" => PrimTy::Str,
            _ => return None,
        })
    }

    /// The source spelling of the type, or `"()"`/`"!"`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            PrimTy::Int(int) => match int {
                IntTy::Isize => "isize",
                IntTy::I8 => "i8",
                IntTy::I16 => "i16",
                IntTy::I32 => "i32",
                IntTy::I64 => "i64",
                IntTy::I128 => "i128",
            },
            PrimTy::Uint(uint) => match uint {
                UintTy::Usize => "usize",
                UintTy::U8 => "u8",
                UintTy::U16 => "u16",
                UintTy::U32 => "u32",
                UintTy::U64 => "u64",
                UintTy::U128 => "u128",
            },
            PrimTy::Float(float) => match float {
                FloatTy::F32 => "f32",
                FloatTy::F64 => "f64",
            },
            PrimTy::Bool => "bool",
            PrimTy::Char => "char",
            PrimTy::Str => "str",
            PrimTy::Unit => "()",
            PrimTy::Never => "!",
        }
    }
}

/// A function body: its parameters, its value, and every local it binds.
/// A closure's `locals` are empty: it numbers its enclosing body's.
#[derive(Debug, Clone)]
pub struct Body {
    pub params: Vec<(LocalId, HirPat)>,
    pub value: HirExpr,
    pub locals: Vec<LocalData>,
    /// Per method call, the traits with that method that the module and the
    /// blocks around declare or import, and other `#[not_prelude]` ones in scope.
    pub scoped: Vec<(NodeId, Vec<DefId>)>,
}

impl Body {
    #[must_use]
    pub fn local(&self, id: LocalId) -> &LocalData {
        &self.locals[id.index()]
    }

    /// The first local that binds `name`.
    #[must_use]
    pub fn local_named(&self, name: Symbol) -> Option<LocalId> {
        self.locals
            .iter()
            .position(|local| local.name == Some(name))
            .map(|index| LocalId(index as u32))
    }
}

/// What a local binding is called and whether it can be assigned.
#[derive(Debug, Clone)]
pub struct LocalData {
    pub name: Option<Symbol>,
    pub mutable: bool,
    pub span: Span,
}

/// A `use` declaration, recorded before its path is resolved.
#[derive(Debug, Clone)]
pub struct Import {
    /// The module the declaration sits in.
    pub module: DefId,
    pub vis: Vis,
    /// The path as written, without the imported names.
    pub path: Vec<Symbol>,
    /// `use a::b::{c, d}`
    pub list: Option<Vec<Symbol>>,
    /// `use a::b as c`
    pub alias: Option<Symbol>,
    /// `use a::b::*`, which is `E0401`.
    pub glob: bool,
    pub span: Span,
    /// The span of each name: the path's, then the list's.
    pub name_spans: Vec<Span>,
}

/// Every definition of one package, with its items and bodies.
#[derive(Debug, Clone)]
pub struct Package {
    pub pkg: PkgId,
    /// `None` is a hole: a reserved id nothing defines.
    defs: Vec<Option<DefData>>,
    /// Item-level HIR, for the definitions that are items.
    pub items: FxHashMap<DefId, ItemKind>,
    pub bodies: FxHashMap<DefId, Body>,
    /// The `use` declarations of each module, in source order.
    pub imports: FxHashMap<DefId, Vec<Import>>,
    children: FxHashMap<DefId, Vec<DefId>>,
    /// The holes `alloc` fills, while seeking.
    seek: Option<Range<u32>>,
    overflowed: bool,
    /// The top module of each dependency.
    pub deps: Vec<DefId>,
    /// What each package, by its top module, may name of the others.
    pub sees: FxHashMap<DefId, Sees>,
    /// The traits each module imports, by the names they have there.
    pub trait_names: FxHashMap<DefId, Vec<(Symbol, DefId)>>,
    /// What each body asks for, when the build checks its keys.
    reads: std::sync::OnceLock<std::sync::Arc<Reads>>,
}

/// What a package may name of the others, besides `std`.
#[derive(Debug, Clone, Default)]
pub struct Sees {
    /// The dependencies it lists, by the name each has in it.
    pub deps: Vec<(Symbol, DefId)>,
    /// Further packages that a dependency exports, as `pub use other`.
    pub through: Vec<DefId>,
    /// Traits of further packages that a dependency exports.
    pub traits: Vec<DefId>,
}

impl Package {
    /// Whether the package with the top module `home` can name the trait `of`: its own,
    /// `std`'s, and the public ones of what it [`Sees`].
    #[must_use]
    pub fn can_name(&self, home: DefId, of: DefId) -> bool {
        let owner = self.package_of(of);
        if owner == home {
            return true;
        }
        if self.def(owner).name.as_str() == "std" {
            return true;
        }
        let public = self.def(of).vis == shiba_ast::Vis::Public;
        public
            && self.sees.get(&home).is_some_and(|sees| {
                sees.deps.iter().any(|&(_, dep)| dep == owner)
                    || sees.through.contains(&owner)
                    || sees.traits.contains(&of)
            })
    }

    #[must_use]
    pub fn new(pkg: PkgId) -> Package {
        Package {
            pkg,
            defs: Vec::new(),
            items: FxHashMap::default(),
            bodies: FxHashMap::default(),
            imports: FxHashMap::default(),
            children: FxHashMap::default(),
            seek: None,
            overflowed: false,
            deps: Vec::new(),
            sees: FxHashMap::default(),
            trait_names: FxHashMap::default(),
            reads: std::sync::OnceLock::new(),
        }
    }

    /// The top module of the package `id` belongs to: `std`'s, a dependency's or the root.
    #[must_use]
    pub fn package_of(&self, id: DefId) -> DefId {
        let mut current = id;
        while let Some(parent) = self.def(current).parent {
            let top = self.def(parent).parent.is_none();
            let is_std = || top && self.def(current).name.as_str() == "std";
            if self.deps.contains(&current) || is_std() {
                return current;
            }
            current = parent;
        }
        current
    }

    /// Register a definition and link it to its parent. Returns its id.
    /// While seeking it fills the range's next hole, else appends.
    pub fn alloc(&mut self, data: DefData) -> DefId {
        let defs = &self.defs;
        let hole = (self.seek.as_mut()).map(|range| range.find(|&at| defs[at as usize].is_none()));
        let index = match hole {
            Some(Some(at)) => at,
            hole => {
                self.overflowed |= hole.is_some();
                self.defs.len() as u32
            }
        };
        let id = DefId::new(self.pkg, index);
        if let Some(parent) = data.parent {
            self.children.entry(parent).or_default().push(id);
        }
        if index as usize == self.defs.len() {
            self.defs.push(Some(data));
        } else {
            self.defs[index as usize] = Some(data);
        }
        id
    }

    /// The bound on ids, holes included.
    #[must_use]
    pub fn len(&self) -> u32 {
        self.defs.len() as u32
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    /// Whether `id`'s index is defined: in bounds and not a hole.
    #[must_use]
    pub fn contains(&self, id: DefId) -> bool {
        self.defs
            .get(id.index as usize)
            .is_some_and(Option::is_some)
    }

    #[must_use]
    pub fn is_hole(&self, id: DefId) -> bool {
        self.defs
            .get(id.index as usize)
            .is_some_and(Option::is_none)
    }

    /// Append `n` holes; returns their ids' indices.
    pub fn reserve(&mut self, n: u32) -> Range<u32> {
        let start = self.len();
        self.defs.resize_with((start + n) as usize, || None);
        start..start + n
    }

    /// Make `alloc` fill the holes of `range`, in order.
    pub fn seek(&mut self, range: Range<u32>) {
        debug_assert!(range.end <= self.len(), "seek past the bound");
        self.seek = Some(range);
    }

    pub fn unseek(&mut self) {
        self.seek = None;
    }

    /// Whether a seek ran out of holes and `alloc` appended instead.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    #[must_use]
    pub fn def(&self, id: DefId) -> &DefData {
        self.check(id);
        self.defs[id.index as usize].as_ref().expect("a hole")
    }

    pub fn def_mut(&mut self, id: DefId) -> &mut DefData {
        self.check(id);
        self.defs[id.index as usize].as_mut().expect("a hole")
    }

    #[must_use]
    pub fn body(&self, id: DefId) -> &Body {
        &self.bodies[&id]
    }

    pub fn body_mut(&mut self, id: DefId) -> &mut Body {
        self.bodies.get_mut(&id).expect("no body for this DefId")
    }

    /// The block of the closure `id`.
    #[must_use]
    pub fn closure_block(&self, id: DefId) -> &HirBlock {
        match &self.body(id).value.kind {
            ExprKind::Block(block) => block,
            _ => unreachable!("a closure's body is a block"),
        }
    }

    pub fn set_body(&mut self, id: DefId, body: Body) {
        self.bodies.insert(id, body);
    }

    #[must_use]
    pub fn item(&self, id: DefId) -> Option<&ItemKind> {
        self.read(Read::Def(id));
        self.items.get(&id)
    }

    /// Record from now on what each body asks for.
    pub fn record_reads(&self) {
        self.reads.get_or_init(Default::default);
    }

    /// What each body asks for, if it is recorded.
    #[inline]
    pub fn reads(&self) -> Option<&Reads> {
        self.reads.get().map(|reads| &**reads)
    }

    #[inline]
    pub fn read(&self, read: Read) {
        if let Some(reads) = self.reads() {
            reads.note(read);
        }
    }

    pub fn set_item(&mut self, id: DefId, kind: ItemKind) {
        self.items.insert(id, kind);
    }

    /// Whether `id` is the item `name` of the `std` module `module`
    /// (`std::hash::Hasher`), by identity rather than by name.
    #[must_use]
    pub fn is_std_item(&self, id: DefId, module: &str, name: &str) -> bool {
        let data = self.def(id);
        if data.name.as_str() != name {
            return false;
        }
        let Some(parent) = data.parent else {
            return false;
        };
        let parent = self.def(parent);
        if parent.kind != DefKind::Mod || parent.name.as_str() != module {
            return false;
        }
        // `parent` is `std`'s module: `std` is the child of the root.
        let Some(std) = parent.parent else {
            return false;
        };
        let std = self.def(std);
        std.kind == DefKind::Mod
            && std.name.as_str() == "std"
            && std
                .parent
                .is_some_and(|root| self.def(root).parent.is_none())
    }

    /// The `use` declarations of a module, in source order.
    #[must_use]
    pub fn imports(&self, module: DefId) -> &[Import] {
        self.imports
            .get(&module)
            .map_or(&[], |imports| imports.as_slice())
    }

    pub fn add_import(&mut self, import: Import) {
        self.imports.entry(import.module).or_default().push(import);
    }

    /// The signature of a function, whether or not it is foreign.
    #[must_use]
    pub fn fn_sig(&self, id: DefId) -> Option<&FnSig> {
        match self.items.get(&id) {
            Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => Some(sig),
            _ => None,
        }
    }

    /// The definition above `id` whose lifetimes and parameters are in scope in it. An
    /// item in a body sees none of the function around it, as in Rust.
    #[must_use]
    pub fn scope_parent(&self, id: DefId) -> Option<DefId> {
        let data = self.def(id);
        let item = matches!(
            data.kind,
            DefKind::Mod
                | DefKind::Fn
                | DefKind::Struct
                | DefKind::Enum
                | DefKind::Trait
                | DefKind::Impl
                | DefKind::Const
                | DefKind::Static
                | DefKind::TypeAlias
                | DefKind::ExternFn
                | DefKind::ExternStatic
        );
        let body = |&above: &DefId| {
            matches!(
                self.def(above).kind,
                DefKind::Fn
                    | DefKind::AssocFn
                    | DefKind::Closure
                    | DefKind::Const
                    | DefKind::AssocConst
                    | DefKind::Static
            )
        };
        data.parent.filter(|above| !(item && body(above)))
    }

    /// Every definition whose parent is `id`, in declaration order.
    #[must_use]
    pub fn children(&self, id: DefId) -> &[DefId] {
        self.children.get(&id).map_or(&[], |kids| kids.as_slice())
    }

    /// Every definition of the package, in id order, skipping holes.
    pub fn iter_defs(&self) -> impl Iterator<Item = (DefId, &DefData)> {
        self.iter_defs_in(0..self.len())
    }

    /// [`Package::iter_defs`] of the ids in `range`.
    pub fn iter_defs_in(&self, range: Range<u32>) -> impl Iterator<Item = (DefId, &DefData)> {
        let end = range.end.min(self.len());
        let start = range.start.min(end);
        let slots = self.defs[start as usize..end as usize].iter();
        (slots.zip(start..))
            .filter_map(move |(data, index)| Some((DefId::new(self.pkg, index), data.as_ref()?)))
    }

    /// Every definition's data, in id order, skipping holes.
    pub fn defs(&self) -> impl Iterator<Item = &DefData> {
        self.defs.iter().flatten()
    }

    /// The package's root module: the one definition with no parent.
    #[must_use]
    pub fn root_module(&self) -> Option<DefId> {
        self.iter_defs()
            .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
            .map(|(id, _)| id)
    }

    /// Whether `id` is the `main` the runtime calls: a free function named
    /// `main` in the package's root module. A method is `AssocFn` and
    /// a nested module's `main` has that module for a parent, so neither is
    /// the program entry: each is emitted under its own mangled symbol. In a
    /// test build it is [`TEST_MAIN`], and `main` is an ordinary function.
    #[must_use]
    pub fn is_program_main(&self, id: DefId) -> bool {
        self.is_root_fn(id, TEST_MAIN) || (self.is_root_fn(id, "main") && !self.is_test_build())
    }

    /// Whether `id` is the program's own `main` in a test build.
    #[must_use]
    pub fn is_tested_main(&self, id: DefId) -> bool {
        self.is_root_fn(id, "main") && self.is_test_build()
    }

    fn is_root_fn(&self, id: DefId, name: &str) -> bool {
        let data = self.def(id);
        data.kind == DefKind::Fn
            && data.name.as_str() == name
            && data
                .parent
                .is_some_and(|parent| Some(parent) == self.root_module())
    }

    fn is_test_build(&self) -> bool {
        self.root_module().is_some_and(|root| {
            self.child_named(root, Symbol::intern(TEST_MAIN), false)
                .is_some()
        })
    }

    /// A child of `id` called `name` and visible in one namespace.
    #[must_use]
    pub fn child_named(&self, id: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        self.children(id).iter().copied().find(|&child| {
            let data = self.def(child);
            data.name == name
                && if type_ns {
                    data.kind.in_type_ns()
                } else {
                    data.kind.in_value_ns()
                }
        })
    }

    fn check(&self, id: DefId) {
        debug_assert_eq!(id.pkg, self.pkg, "DefId from another package");
        debug_assert!((id.index as usize) < self.defs.len(), "unknown DefId");
    }
}

#[cfg(test)]
mod tests;
