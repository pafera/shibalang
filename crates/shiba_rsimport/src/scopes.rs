//! What a call's name stands for: a function of the project, or one from outside. Every
//! module, `use`, type and method of the project is in the table, so that nothing is told
//! by a name alone; what stays open is `Unknown`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;

use syn::Type;

use crate::consts::{plain, Place};
use crate::names::{self, Leaf};

/// A type or trait: its module and its name there.
pub type Key = (Place, String);

#[derive(Clone)]
pub struct Function {
    /// Whether it is `async`; `None` when `cfg` picks between two that differ.
    pub waits: Option<bool>,
    pub output: Option<Type>,
    pub at: Place,
    /// The type or trait it is a method of.
    pub owner: Option<Key>,
}

/// What a call calls.
#[derive(Clone)]
pub enum Called {
    Own(Rc<Function>),
    /// A path from the name of a crate on.
    Outside(Vec<String>),
    Unknown,
}

/// The type of a value, without references, `Arc`, `Rc` and `Box`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Own(Key),
    Outside(Vec<String>),
    Unknown,
}

/// What a path leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Full {
    Module(Place),
    Item(Key),
    /// `T::name`
    Member(Key, String),
    Outside(Vec<String>),
    /// More than one thing, or a thing the table does not have.
    Unknown,
    /// Nothing has the name.
    Missing,
}

/// Rust has a function and a type of one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Value,
    Type,
}

#[derive(Default)]
struct Kept {
    fields: BTreeMap<String, Type>,
    alias: Option<Type>,
}

/// The names of a module or a block.
#[derive(Default)]
pub struct Module {
    functions: BTreeMap<String, Rc<Function>>,
    types: BTreeMap<String, Kept>,
    /// Constants, and the modules of a block.
    others: BTreeSet<String>,
    uses: Vec<Leaf>,
}

struct Impl {
    at: Place,
    ty: Type,
    of: Option<Vec<String>>,
    methods: Vec<(String, Function)>,
}

#[derive(Default)]
struct Members {
    own: BTreeMap<String, Rc<Function>>,
    /// From the `impl`s of traits.
    given: BTreeMap<String, Rc<Function>>,
    traits: Vec<Key>,
}

#[derive(Default)]
pub struct Calls {
    modules: HashMap<Place, Module>,
    impls: Vec<Impl>,
    /// By crate root, the root each other crate of the project has.
    externs: HashMap<usize, BTreeMap<String, usize>>,
    /// The names of the crates from outside.
    heads: BTreeSet<String>,
    members: RefCell<Option<Rc<HashMap<Key, Members>>>>,
    /// The lookups under way, so that globs in a circle end.
    busy: RefCell<Vec<(Place, String, Want)>>,
    steps: Cell<usize>,
}

fn function(signature: &syn::Signature, at: &Place) -> Function {
    Function {
        waits: Some(signature.asyncness.is_some()),
        output: match &signature.output {
            syn::ReturnType::Type(_, ty) => Some((**ty).clone()),
            syn::ReturnType::Default => None,
        },
        at: at.clone(),
        owner: None,
    }
}

/// Add `new`; two that differ give one that is neither.
fn put(all: &mut BTreeMap<String, Rc<Function>>, name: String, mut new: Function) {
    if let Some(old) = all.get(&name) {
        if old.waits != new.waits {
            new.waits = None;
        }
    }
    all.insert(name, Rc::new(new));
}

fn parts(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|part| plain(&part.ident))
        .collect()
}

/// The items of a module or a block, without what is inside them.
pub fn gather<'a>(items: impl Iterator<Item = &'a syn::Item>, at: &Place, block: bool) -> Module {
    let mut found = Module::default();
    for item in items {
        let mut kept = Kept::default();
        let name = match item {
            syn::Item::Fn(item) => {
                let name = plain(&item.sig.ident);
                put(&mut found.functions, name, function(&item.sig, at));
                continue;
            }
            syn::Item::Use(item) => {
                names::flatten(&item.tree, &mut Vec::new(), &mut found.uses);
                continue;
            }
            syn::Item::Const(item) => {
                found.others.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Static(item) => {
                found.others.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Mod(item) => {
                if block {
                    found.others.insert(plain(&item.ident));
                }
                continue;
            }
            syn::Item::Struct(item) => {
                for field in &item.fields {
                    if let Some(name) = &field.ident {
                        kept.fields.insert(plain(name), field.ty.clone());
                    }
                }
                &item.ident
            }
            syn::Item::Type(item) => {
                kept.alias = Some((*item.ty).clone());
                &item.ident
            }
            syn::Item::Enum(item) => &item.ident,
            syn::Item::Union(item) => &item.ident,
            syn::Item::Trait(item) => &item.ident,
            _ => continue,
        };
        found.types.insert(plain(name), kept);
    }
    found
}

/// Whether the glob may bring in a function: not the variants of an enum, nor the traits
/// a `prelude` is for.
fn has_functions(path: &[String]) -> bool {
    path.last()
        .is_some_and(|last| last != "prelude" && !last.starts_with(char::is_uppercase))
}

fn joined(mut path: Vec<String>, name: &str) -> Vec<String> {
    path.push(name.to_string());
    path
}

/// The one thing in `all`; `Missing` for none.
fn only(mut all: Vec<Full>) -> Full {
    all.retain(|found| *found != Full::Missing);
    match all.split_first() {
        None => Full::Missing,
        Some((first, rest)) if rest.iter().all(|other| other == first) => first.clone(),
        Some(_) => Full::Unknown,
    }
}

impl fmt::Debug for Calls {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Calls").finish_non_exhaustive()
    }
}

impl Calls {
    pub fn add(&mut self, items: &[syn::Item], at: &Place) {
        // The same module twice, for two systems: `cfg` picks.
        let mut module = gather(items.iter(), at, false);
        if let Some(old) = self.modules.remove(at) {
            for (name, function) in old.functions {
                put(&mut module.functions, name, (*function).clone());
            }
            module.types.extend(old.types);
            module.others.extend(old.others);
            module.uses.extend(old.uses);
        }
        self.modules.insert(at.clone(), module);
        for item in items {
            match item {
                syn::Item::Mod(syn::ItemMod {
                    ident,
                    content: Some((_, items)),
                    ..
                }) => {
                    let inner = (at.0, joined(at.1.clone(), &plain(ident)));
                    self.add(items, &inner);
                }
                syn::Item::Impl(item) => {
                    let methods = (item.items.iter())
                        .filter_map(|inner| match inner {
                            syn::ImplItem::Fn(inner) => {
                                Some((plain(&inner.sig.ident), function(&inner.sig, at)))
                            }
                            _ => None,
                        })
                        .collect();
                    self.impls.push(Impl {
                        at: at.clone(),
                        ty: (*item.self_ty).clone(),
                        of: item.trait_.as_ref().map(|(path, _)| parts(path)),
                        methods,
                    });
                }
                syn::Item::Trait(item) => {
                    let methods = (item.items.iter())
                        .filter_map(|inner| match inner {
                            syn::TraitItem::Fn(inner) => {
                                Some((plain(&inner.sig.ident), function(&inner.sig, at)))
                            }
                            _ => None,
                        })
                        .collect();
                    let name = &item.ident;
                    self.impls.push(Impl {
                        at: at.clone(),
                        ty: syn::parse_quote!(#name),
                        of: None,
                        methods,
                    });
                }
                _ => {}
            }
        }
    }

    pub fn link(&mut self, root: usize, name: &str, to: usize) {
        let names = self.externs.entry(root).or_default();
        names.entry(name.to_string()).or_insert(to);
    }

    pub fn outer(&mut self, names: impl Iterator<Item = String>) {
        self.heads.extend(names);
    }

    /// What `name` stands for in the module `at`. `first`: a path starts with it.
    fn look(&self, at: &Place, name: &str, want: Want, first: bool, depth: usize) -> Full {
        let key = (at.clone(), name.to_string(), want);
        if self.busy.borrow().contains(&key) {
            return Full::Missing;
        }
        self.steps.set(self.steps.get() + 1);
        if depth > 32 || self.steps.get() > 20_000 {
            return Full::Unknown;
        }
        self.busy.borrow_mut().push(key);
        let found = self.search(at, name, want, first, depth);
        self.busy.borrow_mut().pop();
        found
    }

    fn search(&self, at: &Place, name: &str, want: Want, first: bool, depth: usize) -> Full {
        let Some(module) = self.modules.get(at) else {
            return Full::Unknown;
        };
        let mut found = Vec::new();
        let item = || Full::Item((at.clone(), name.to_string()));
        match want {
            Want::Value => {
                if module.functions.contains_key(name) || module.others.contains(name) {
                    found.push(item());
                }
            }
            Want::Type => {
                let inner = (at.0, joined(at.1.clone(), name));
                if self.modules.contains_key(&inner) {
                    found.push(Full::Module(inner));
                }
                if module.types.contains_key(name) {
                    found.push(item());
                }
            }
        }
        for leaf in module.uses.iter().filter(|leaf| !leaf.glob) {
            if leaf.local() == name {
                found.push(match leaf.path.as_slice() {
                    // `use tokio;`
                    [only] if only == name => self.root(at, name),
                    path => self.full(at, path, want, depth + 1),
                });
            }
        }
        match only(found) {
            Full::Missing => {}
            found => return found,
        }
        if first && want == Want::Type {
            match self.root(at, name) {
                Full::Missing => {}
                found => return found,
            }
        }
        let mut found = Vec::new();
        let mut outside = Vec::new();
        for leaf in module.uses.iter().filter(|leaf| leaf.glob) {
            match self.full(at, &leaf.path, Want::Type, depth + 1) {
                Full::Module(inner) if inner != *at => {
                    found.push(self.look(&inner, name, want, false, depth + 1));
                }
                Full::Outside(path) if has_functions(&path) => {
                    outside.push(Full::Outside(joined(path, name)));
                }
                Full::Unknown => outside.push(Full::Unknown),
                _ => {}
            }
        }
        match only(found) {
            Full::Missing => only(outside),
            found => found,
        }
    }

    /// The crate `name`.
    fn root(&self, at: &Place, name: &str) -> Full {
        if let Some(root) = self.externs.get(&at.0).and_then(|names| names.get(name)) {
            return Full::Module((*root, Vec::new()));
        }
        if self.heads.contains(name) || matches!(name, "std" | "core" | "alloc") {
            return Full::Outside(vec![name.to_string()]);
        }
        Full::Missing
    }

    fn full(&self, at: &Place, path: &[String], want: Want, depth: usize) -> Full {
        let Some((head, rest)) = path.split_first() else {
            // `use ::*` has none.
            return Full::Unknown;
        };
        let up = |place: &Place| {
            let mut place = place.clone();
            match place.1.pop() {
                Some(_) => Full::Module(place),
                None => Full::Unknown,
            }
        };
        let found = match head.as_str() {
            "crate" => Full::Module((at.0, Vec::new())),
            "self" => Full::Module(at.clone()),
            "super" => up(at),
            _ if rest.is_empty() => self.look(at, head, want, true, depth),
            _ => match self.look(at, head, Want::Type, true, depth) {
                // Only a crate can be left.
                Full::Missing if !head.starts_with(char::is_uppercase) => {
                    Full::Outside(vec![head.clone()])
                }
                found => found,
            },
        };
        self.follow(found, rest, want, depth)
    }

    fn follow(&self, mut found: Full, rest: &[String], want: Want, depth: usize) -> Full {
        for (index, name) in rest.iter().enumerate() {
            let last = index + 1 == rest.len();
            found = match found {
                Full::Module(place) if name == "super" => {
                    let mut place = place;
                    match place.1.pop() {
                        Some(_) => Full::Module(place),
                        None => Full::Unknown,
                    }
                }
                Full::Module(place) => {
                    let want = if last { want } else { Want::Type };
                    match self.look(&place, name, want, false, depth + 1) {
                        Full::Missing if last => Full::Missing,
                        Full::Missing => Full::Unknown,
                        found => found,
                    }
                }
                Full::Item(key) if last => match self.alias(&key, depth) {
                    Ty::Own(key) => Full::Member(key, name.clone()),
                    Ty::Outside(path) => Full::Outside(joined(path, name)),
                    Ty::Unknown => Full::Unknown,
                },
                Full::Outside(path) => Full::Outside(joined(path, name)),
                Full::Missing if index > 0 => Full::Unknown,
                Full::Missing => Full::Missing,
                _ => Full::Unknown,
            };
        }
        found
    }

    /// The type `key` is, behind its aliases.
    fn alias(&self, key: &Key, depth: usize) -> Ty {
        let kept = (self.modules.get(&key.0)).and_then(|module| module.types.get(&key.1));
        match kept {
            Some(Kept {
                alias: Some(ty), ..
            }) if depth < 32 => self.ty(ty, None, &|path| {
                self.full(&key.0, path, Want::Type, depth + 1)
            }),
            Some(Kept { alias: None, .. }) => Ty::Own(key.clone()),
            _ => Ty::Unknown,
        }
    }

    fn ty(&self, ty: &Type, owner: Option<&Key>, find: &dyn Fn(&[String]) -> Full) -> Ty {
        let path = match ty {
            Type::Reference(ty) => return self.ty(&ty.elem, owner, find),
            Type::Paren(ty) => return self.ty(&ty.elem, owner, find),
            Type::Group(ty) => return self.ty(&ty.elem, owner, find),
            Type::Path(path) if path.qself.is_none() => &path.path,
            Type::ImplTrait(syn::TypeImplTrait { bounds, .. })
            | Type::TraitObject(syn::TypeTraitObject { bounds, .. }) => {
                match bounds.iter().find_map(|bound| match bound {
                    syn::TypeParamBound::Trait(bound) => Some(&bound.path),
                    _ => None,
                }) {
                    Some(path) => path,
                    None => return Ty::Unknown,
                }
            }
            _ => return Ty::Unknown,
        };
        let names = parts(path);
        if names == ["Self"] {
            return owner.map_or(Ty::Unknown, |key| Ty::Own(key.clone()));
        }
        let Some(last) = path.segments.last() else {
            return Ty::Unknown;
        };
        let inner = first_type(last).filter(|_| {
            ["Arc", "Rc", "Box"]
                .iter()
                .any(|pointer| last.ident == pointer)
        });
        match (find(&names), inner) {
            (Full::Outside(_) | Full::Missing, Some(inner)) => self.ty(inner, owner, find),
            (Full::Item(key), _) => self.alias(&key, 0),
            (Full::Outside(path), _) => Ty::Outside(path),
            (Full::Missing, _)
                if ["Option", "Result", "Vec", "String"].contains(&names[0].as_str()) =>
            {
                Ty::Outside(names)
            }
            _ => Ty::Unknown,
        }
    }

    fn members(&self) -> Rc<HashMap<Key, Members>> {
        if let Some(known) = &*self.members.borrow() {
            return known.clone();
        }
        let mut all: HashMap<Key, Members> = HashMap::new();
        for item in &self.impls {
            self.steps.set(0);
            let find = |path: &[String]| self.full(&item.at, path, Want::Type, 0);
            let Ty::Own(key) = self.ty(&item.ty, None, &find) else {
                continue;
            };
            let members = all.entry(key.clone()).or_default();
            if let Some(Full::Item(of)) = item.of.as_deref().map(find) {
                members.traits.push(of);
            }
            let to = if item.of.is_some() {
                &mut members.given
            } else {
                &mut members.own
            };
            for (name, function) in &item.methods {
                let owner = Some(key.clone());
                let function = Function {
                    owner,
                    ..function.clone()
                };
                put(to, name.clone(), function);
            }
        }
        let all = Rc::new(all);
        *self.members.borrow_mut() = Some(all.clone());
        all
    }

    /// The method `name` of a type or a trait of the project.
    pub fn method(&self, key: &Key, name: &str) -> Called {
        let all = self.members();
        let Some(members) = all.get(key) else {
            return Called::Unknown;
        };
        if let Some(found) = members.own.get(name).or_else(|| members.given.get(name)) {
            return Called::Own(found.clone());
        }
        let mut provided = (members.traits.iter())
            .filter_map(|key| all.get(key)?.own.get(name))
            .cloned();
        match (provided.next(), provided.next()) {
            // `Self` is the type here.
            (Some(found), None) => Called::Own(Rc::new(Function {
                owner: Some(key.clone()),
                ..(*found).clone()
            })),
            _ => Called::Unknown,
        }
    }

    fn field(&self, key: &Key, name: &str) -> Option<&Type> {
        self.modules
            .get(&key.0)?
            .types
            .get(&key.1)?
            .fields
            .get(name)
    }
}

/// `T` of `Name<T, ..>`.
fn first_type(part: &syn::PathSegment) -> Option<&Type> {
    let syn::PathArguments::AngleBracketed(given) = &part.arguments else {
        return None;
    };
    given.args.iter().find_map(|given| match given {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

/// The place in the code from which names are looked up.
pub struct Here<'a> {
    pub calls: &'a Calls,
    pub at: Place,
    /// The blocks around, outermost first.
    pub blocks: Vec<Module>,
    /// What `Self` is, if the project defines it.
    pub owner: Option<Key>,
    /// In an integration test, its module's name and the library's crate root: its text says
    /// `crate::name` for itself and `crate` for the library.
    pub test: Option<(String, usize)>,
}

impl<'a> Here<'a> {
    pub fn new(calls: &'a Calls, at: Place) -> Self {
        Self {
            calls,
            at,
            blocks: Vec::new(),
            owner: None,
            test: None,
        }
    }

    /// Go into the module `name`; `leave` undoes it.
    pub fn enter(&mut self, name: &syn::Ident) -> (Vec<Module>, Option<Key>) {
        self.at.1.push(plain(name));
        (std::mem::take(&mut self.blocks), self.owner.take())
    }

    pub fn leave(&mut self, (blocks, owner): (Vec<Module>, Option<Key>)) {
        self.at.1.pop();
        (self.blocks, self.owner) = (blocks, owner);
    }

    pub fn block(&mut self, block: &syn::Block) {
        let items = block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        self.blocks.push(gather(items, &self.at, true));
    }

    /// The type an `impl` is for.
    pub fn own_type(&self, ty: &Type) -> Option<Key> {
        match self.ty(ty, None) {
            Ty::Own(key) => Some(key),
            _ => None,
        }
    }

    pub fn own_trait(&self, name: &syn::Ident) -> Option<Key> {
        let inside = self
            .blocks
            .iter()
            .any(|block| block.types.contains_key(&plain(name)));
        (!inside).then(|| (self.at.clone(), plain(name)))
    }

    /// What `path` leads to from the module.
    fn from(&self, path: &[String], want: Want) -> Full {
        let (root, rest) = match (&self.test, path) {
            (Some((test, _)), [head, name, rest @ ..]) if head == "crate" && name == test => {
                (self.at.0, rest)
            }
            (Some((_, library)), [head, rest @ ..]) if head == "crate" => (*library, rest),
            _ => return self.calls.full(&self.at, path, want, 0),
        };
        let root = Full::Module((root, Vec::new()));
        self.calls.follow(root, rest, want, 0)
    }

    fn full(&self, path: &[String], want: Want) -> Full {
        self.calls.steps.set(0);
        let Some((head, rest)) = path.split_first() else {
            return Full::Unknown;
        };
        let first = if rest.is_empty() { want } else { Want::Type };
        let mut maybe = Vec::new();
        for block in self.blocks.iter().rev() {
            let own = match first {
                Want::Value => block.functions.contains_key(head) || block.others.contains(head),
                Want::Type => block.types.contains_key(head) || block.others.contains(head),
            };
            if own {
                return Full::Unknown;
            }
            let explicit = block.uses.iter().filter(|leaf| !leaf.glob);
            let found = explicit
                .filter(|leaf| leaf.local() == head)
                .map(|leaf| self.from(&[&leaf.path, rest].concat(), want))
                .collect();
            match only(found) {
                Full::Missing => {}
                found => return found,
            }
            for leaf in block.uses.iter().filter(|leaf| leaf.glob) {
                let at = match self.from(&leaf.path, Want::Type) {
                    Full::Module(place) => self.calls.look(&place, head, first, false, 0),
                    Full::Outside(path) if rest.is_empty() && has_functions(&path) => {
                        maybe.push(Full::Outside(joined(path, head)));
                        continue;
                    }
                    _ => continue,
                };
                if at != Full::Missing {
                    return self.calls.follow(at, rest, want, 0);
                }
            }
        }
        match self.from(path, want) {
            Full::Missing => only(maybe),
            // The block's glob may have the name too.
            _ if !maybe.is_empty() && want == Want::Value => Full::Unknown,
            found => found,
        }
    }

    /// The type `ty` names here.
    pub fn ty(&self, ty: &Type, owner: Option<&Key>) -> Ty {
        self.calls.ty(ty, owner.or(self.owner.as_ref()), &|path| {
            self.full(path, Want::Type)
        })
    }

    /// The type a function of the project gives.
    pub fn output(&self, function: &Function, ty: &Type) -> Ty {
        self.calls.steps.set(0);
        self.calls.ty(ty, function.owner.as_ref(), &|path| {
            self.calls.full(&function.at, path, Want::Type, 0)
        })
    }

    pub fn field(&self, key: &Key, name: &str) -> Ty {
        self.calls.steps.set(0);
        self.calls.field(key, name).map_or(Ty::Unknown, |ty| {
            self.calls.ty(ty, Some(key), &|path| {
                self.calls.full(&key.0, path, Want::Type, 0)
            })
        })
    }

    pub fn method(&self, of: &Ty, name: &str) -> Called {
        match of {
            Ty::Own(key) => self.calls.method(key, name),
            Ty::Outside(path) => Called::Outside(joined(path.clone(), name)),
            Ty::Unknown => Called::Unknown,
        }
    }

    /// The function `path` names. No local has the name.
    pub fn called(&self, qself: Option<&syn::QSelf>, path: &syn::Path) -> Called {
        let names = parts(path);
        if let (Some(of), Some(name)) = (qself, names.last()) {
            return self.method(&self.ty(&of.ty, None), name);
        }
        if let [head, name] = names.as_slice() {
            if head == "Self" {
                let of = self.owner.clone().map_or(Ty::Unknown, Ty::Own);
                return self.method(&of, name);
            }
        }
        if let [name] = names.as_slice() {
            // A block's own function is nearest, unless a nearer block has the name too.
            for block in self.blocks.iter().rev() {
                if let Some(found) = block.functions.get(name) {
                    return Called::Own(found.clone());
                }
                if (block.uses.iter()).any(|leaf| leaf.glob || leaf.local() == name) {
                    break;
                }
            }
        }
        match self.full(&names, Want::Value) {
            Full::Item((place, name)) => (self.calls.modules.get(&place))
                .and_then(|module| module.functions.get(&name))
                .map_or(Called::Unknown, |found| Called::Own(found.clone())),
            Full::Member(key, name) => self.calls.method(&key, &name),
            Full::Outside(path) => Called::Outside(path),
            _ => Called::Unknown,
        }
    }

    /// The type or trait `path` names, for a value that is written as one: `Unit`.
    pub fn unit(&self, path: &syn::Path) -> Ty {
        let names = parts(path);
        if names == ["Self"] {
            return self.owner.clone().map_or(Ty::Unknown, Ty::Own);
        }
        match self.full(&names, Want::Type) {
            Full::Item(key) => self.calls.alias(&key, 0),
            _ => Ty::Unknown,
        }
    }
}
