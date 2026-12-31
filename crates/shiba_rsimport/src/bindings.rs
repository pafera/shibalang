//! R53: a crate that only declares what a system library has, `windows-sys`: what the project
//! uses of it becomes a shiba package. Its source is read where Cargo keeps it, as data that
//! nobody has checked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::{Expr, GenericArgument, Lit, Meta, PathArguments, ReturnType, Type};

use crate::edits::Edits;
use crate::held::{Cell, RefCell};
use crate::names::{self, Crate, Leaf};
use crate::rules::{count, range, Rewritten};
use crate::{consts, foreign, tree};

const RULE: &str = "R53 Windows declarations";
/// The crates that are read.
pub const CRATE: &str = "windows-sys";
/// The most that is read of one file, and of one crate.
const FILE: u64 = 8 << 20;
const WHOLE: u64 = 64 << 20;
/// How deep brackets may be in its source, how many tokens may be without a `,` or `;`
/// between them, and how many types may be in each other.
const NESTED: usize = 24;
const RUN: usize = 200;
const DEEP: usize = 100;
/// What `shiba_link` gives every Windows program.
const LINKED: [&str; 7] = [
    "advapi32", "bcrypt", "kernel32", "ntdll", "shell32", "userenv", "ws2_32",
];

/// One item, for the targets that its condition holds on.
#[derive(Clone)]
struct Item {
    cfg: Cfg,
    what: What,
}

#[derive(Clone)]
enum What {
    Function {
        library: String,
        symbol: String,
        signature: Box<syn::Signature>,
    },
    Constant(Box<syn::ItemConst>),
    Alias(Box<syn::ItemType>),
    Struct(Box<syn::ItemStruct>),
    /// With why shiba has no form for it.
    Refused(&'static str),
}

/// What is left of a condition once the targets that shiba has are known.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cfg {
    Is(bool),
    When(String),
    Unknown,
}

type Items = BTreeMap<String, Vec<Item>>;
/// A module, and a name in it.
type Place = (Vec<String>, String);

/// The new names of a module's items, by the old ones.
type Names = Arc<BTreeMap<String, String>>;

/// What a library's modules declare, `None` for one that is not there.
type Read = BTreeMap<(u64, Vec<String>), Option<Rc<Items>>>;

static LIBRARIES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The modules read, by library. Syntax trees cannot leave their thread.
    static MODULES: std::cell::RefCell<Read> = const { std::cell::RefCell::new(BTreeMap::new()) };
}

/// The source of one version, and what is used of it.
pub struct Library {
    pub version: String,
    dir: PathBuf,
    /// The package that is written.
    package: OnceLock<String>,
    left: Cell<u64>,
    /// Its number in [`MODULES`].
    id: u64,
    refused: RefCell<BTreeMap<Place, Option<String>>>,
    used: RefCell<BTreeSet<Place>>,
    /// Whether something was used since this was last asked.
    touched: Cell<bool>,
    names: RefCell<BTreeMap<Vec<String>, Names>>,
    /// The names in the project, which no new one may have.
    avoided: RefCell<BTreeSet<String>>,
    /// Those that a path of the project may start with, which no module may have.
    heads: RefCell<BTreeSet<String>>,
    /// The modules that a `use` brings in.
    named: RefCell<BTreeSet<Vec<String>>>,
    /// Whether only what an item holds counts, not what it points to.
    checks: Cell<bool>,
    /// The names in each directory.
    listed: RefCell<BTreeMap<PathBuf, BTreeSet<String>>>,
    /// How many types the one at hand is needed by.
    deep: Cell<usize>,
}

impl std::fmt::Debug for Library {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{CRATE} {}", self.version)
    }
}

impl Library {
    fn new(version: &str, dir: PathBuf) -> Library {
        Library {
            version: version.to_string(),
            dir,
            package: OnceLock::new(),
            left: Cell::new(WHOLE),
            id: LIBRARIES.fetch_add(1, Ordering::Relaxed),
            refused: RefCell::default(),
            used: RefCell::default(),
            touched: Cell::new(false),
            names: RefCell::new(BTreeMap::new()),
            avoided: RefCell::default(),
            heads: RefCell::default(),
            named: RefCell::default(),
            checks: Cell::new(false),
            listed: RefCell::default(),
            deep: Cell::new(0),
        }
    }

    /// The text of a file of the crate: no link, no more than is allowed.
    fn text(&self, below: &Path) -> Option<String> {
        let mut at = self.dir.clone();
        for part in below.components() {
            let Component::Normal(part) = part else {
                return None;
            };
            at.push(part);
            if std::fs::symlink_metadata(&at).ok()?.is_symlink() {
                return None;
            }
        }
        let about = std::fs::metadata(&at)
            .ok()
            .filter(std::fs::Metadata::is_file)?;
        let left = self.left.get().checked_sub(about.len())?;
        if about.len() > FILE {
            return None;
        }
        self.left.set(left);
        String::from_utf8(shiba_pkg::files::read(at).ok()?).ok()
    }

    /// What the module at `path` declares; `None` if there is none.
    fn module(&self, path: &[String]) -> Option<Rc<Items>> {
        let key = (self.id, path.to_vec());
        if let Some(found) = MODULES.with_borrow(|modules| modules.get(&key).cloned()) {
            return found;
        }
        let found = self.read(path).map(Rc::new);
        MODULES.with_borrow_mut(|modules| modules.insert(key, found.clone()));
        found
    }

    fn read(&self, path: &[String]) -> Option<Items> {
        let word = |part: &String| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        };
        if path.is_empty() || !path.iter().all(word) {
            return None;
        }
        let mut below = PathBuf::from("src");
        if path[0] != "core" {
            below.push("Windows");
        }
        below.extend(path);
        if !self.has(path) {
            return None;
        }
        let text = self.text(&below.join("mod.rs"))?;
        if !is_flat(text.parse().ok()?, 0) {
            return None;
        }
        let file = tree::parse(&text, syn::parse_file).ok()?;
        let mut items = Items::new();
        for item in file.items {
            let Some((name, attributes, what)) = declared(item) else {
                continue;
            };
            let cfg = condition(&attributes);
            if cfg != Cfg::Is(false) {
                items.entry(name).or_default().push(Item { cfg, what });
            }
        }
        Some(items)
    }

    /// Whether there is a module at `path`. The case counts, also where the disk has none.
    fn has(&self, path: &[String]) -> bool {
        if path.is_empty() {
            return false;
        }
        let mut dir = self.dir.join("src");
        if path[0] != "core" {
            dir.push("Windows");
        }
        let mut listed = self.listed.borrow_mut();
        for part in path {
            let names = listed.entry(dir.clone()).or_insert_with(|| {
                let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
                let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
                names.collect()
            });
            if !names.contains(part) {
                return false;
            }
            dir.push(part);
        }
        dir.join("mod.rs").is_file()
    }

    /// How many names of `path` are modules.
    fn depth(&self, path: &[String]) -> usize {
        (1..=path.len())
            .take_while(|count| self.has(&path[..*count]))
            .last()
            .unwrap_or(0)
    }

    fn items(&self, place: &Place) -> Vec<Item> {
        let module = self.module(&place.0);
        module
            .and_then(|items| items.get(&place.1).cloned())
            .unwrap_or_default()
    }

    /// Keeps the new names apart from those of `crates`: in `fn get_last_error`, a
    /// `get_last_error()` would call that one. All of this comes before the first new name.
    pub fn avoid(&self, crates: &Crate) {
        let mut avoided = self.avoided.borrow_mut();
        avoided.extend(crates.words.iter().cloned());
        // These get such names too.
        let others = crates.foreign.iter().chain(&crates.bodies);
        avoided.extend(others.map(|name| foreign::snake(name)));
        // `use windows_sys::Win32::System::IO as io;` is that module.
        let same = |name: &str, path: &Vec<String>| {
            crates.bindings.contains_key(&path[0])
                && path.last().is_some_and(|last| field_name(last) == name)
        };
        let imported = (crates.imported.iter())
            .filter(|(name, paths)| !paths.iter().all(|path| same(name, path)))
            .map(|(name, _)| name);
        let heads = (crates.defined.iter())
            .chain(imported)
            .chain(crates.crates.keys())
            .chain(crates.others.keys());
        self.heads.borrow_mut().extend(heads.cloned());
    }

    fn module_name(&self, name: &str) -> String {
        let new = field_name(name);
        let heads = self.heads.borrow();
        let mut free = new.clone();
        let mut nth = 2;
        while free != name && (heads.contains(&free) || STD.contains(&free.as_str())) {
            free = format!("{new}_{nth}");
            nth += 1;
        }
        free
    }

    /// The path of an item from the package's root.
    fn written(&self, module: &[String], name: &str) -> String {
        let mut path = "crate::".to_string();
        for part in module {
            path.push_str(&self.module_name(part));
            path.push_str("::");
        }
        path + name
    }

    /// The name of the item in shiba. Two of a module may differ in case only, such as
    /// `ThreadUms` and `THREAD_UMS`: one that is right already keeps its name.
    fn new_name(&self, place: &Place) -> String {
        let known = self.names.borrow().get(&place.0).cloned();
        let names = known.unwrap_or_else(|| {
            let mut found = BTreeMap::new();
            let mut taken = BTreeSet::new();
            let module = self.module(&place.0).unwrap_or_default();
            let mut all: Vec<(bool, &String, String, bool)> = (module.iter())
                .filter_map(|(old, items)| {
                    let what = &items.first()?.what;
                    let new = casing(what, old);
                    let value = matches!(what, What::Function { .. } | What::Constant(_));
                    Some((new != *old, old, new, value))
                })
                .collect();
            all.sort();
            let avoided = self.avoided.borrow();
            for (other, old, new, value) in all {
                let mut free = new.clone();
                let mut nth = 2;
                while other && avoided.contains(&free) || !taken.insert((value, free.clone())) {
                    free = format!("{new}_{nth}");
                    nth += 1;
                }
                found.insert(old.clone(), free);
            }
            let found = Arc::new(found);
            let mut names = self.names.borrow_mut();
            names.insert(place.0.clone(), found.clone());
            found
        });
        names.get(&place.1).unwrap_or(&place.1).clone()
    }

    /// Why shiba has no form for the item, if it has none.
    fn refusal(&self, place: &Place) -> Option<String> {
        if let Some(known) = self.refused.borrow().get(place) {
            return known.clone();
        }
        // One that holds itself would be endless.
        let own = Some("it holds itself".to_string());
        self.refused.borrow_mut().insert(place.clone(), own);
        let items = self.items(place);
        let why = if items.is_empty() {
            let read = self.module(&place.0).is_some();
            Some(if read {
                format!("`{CRATE}` {} has no such item", self.version)
            } else {
                "the source of its module could not be read".to_string()
            })
        } else if self.deep.get() > DEEP {
            Some("too many types are in each other".to_string())
        } else {
            self.deep.set(self.deep.get() + 1);
            let before = self.checks.replace(true);
            let mut written = items.iter().map(|item| self.write(place, item).err());
            let why = written.find_map(|why| why);
            self.checks.set(before);
            self.deep.set(self.deep.get() - 1);
            why
        };
        self.refused.borrow_mut().insert(place.clone(), why.clone());
        why
    }

    /// Where the type at `path`, written in `module`, is; `Err` for one that Rust has.
    fn resolve(module: &[String], path: &syn::Path) -> Result<Place, String> {
        let mut parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let last = parts.pop().unwrap_or_default();
        match parts.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => return Ok((module.to_vec(), last)),
            ["core", "ffi"] => return Err(last),
            _ => {}
        }
        let mut at = module.to_vec();
        for (nth, part) in parts.into_iter().enumerate() {
            match part.as_str() {
                "super" => {
                    at.pop();
                }
                "self" => {}
                "windows_sys" | "crate" if nth == 0 => at.clear(),
                _ => at.push(part),
            }
        }
        Ok((at, last))
    }

    /// `ty` in shiba. `needs` gets the types that are written for it.
    fn ty(&self, module: &[String], ty: &Type, needs: &mut Vec<Place>) -> Result<String, String> {
        match ty {
            Type::Paren(inner) => self.ty(module, &inner.elem, needs),
            Type::Ptr(pointer) => {
                let kind = if matches!(pointer.mutability, syn::PointerMutability::Mut(_)) {
                    "mut"
                } else {
                    "const"
                };
                // Nothing is known of what is there: such a pointer can only be passed on.
                let to = if !self.checks.get() && self.behind(module, &pointer.elem) {
                    self.ty(module, &pointer.elem, needs)?
                } else {
                    "u8".to_string()
                };
                Ok(format!("*{kind} {to}"))
            }
            Type::Array(array) => {
                let Expr::Lit(syn::ExprLit {
                    lit: Lit::Int(count),
                    ..
                }) = &array.len
                else {
                    return Err("an array of a length that is no number".to_string());
                };
                let of = self.ty(module, &array.elem, needs)?;
                Ok(format!("[{of}; {}]", count.base10_digits()))
            }
            Type::FnPtr(function) => {
                if function.variadic.is_some() {
                    return Err("a function with `...`".to_string());
                }
                let mut inputs = Vec::new();
                for input in &function.inputs {
                    inputs.push(self.ty(module, &input.ty, needs)?);
                }
                let output = self.output(module, &function.output, needs)?;
                Ok(format!("fn({}){output}", inputs.join(", ")))
            }
            Type::Path(path) if path.qself.is_none() => {
                let last = path.path.segments.last();
                let given = last.map(|last| &last.arguments);
                if let Some(PathArguments::AngleBracketed(given)) = given {
                    let (Some(last), [GenericArgument::Type(of)]) =
                        (last, &given.args.iter().collect::<Vec<_>>()[..])
                    else {
                        return Err("a type with parameters".to_string());
                    };
                    if last.ident != "Option" {
                        return Err("a type with parameters".to_string());
                    }
                    return Ok(format!("Option<{}>", self.ty(module, of, needs)?));
                }
                if let Some(name) = path.path.get_ident().map(ToString::to_string) {
                    if primitive(&name) {
                        return Ok(name);
                    }
                }
                match Library::resolve(module, &path.path) {
                    Err(name) if name == "c_void" => Ok("u8".to_string()),
                    Err(name) => Err(format!("`{name}` of `core`")),
                    Ok(place) => {
                        if let Some(why) = self.refusal(&place) {
                            return Err(format!("it needs `{}`: {why}", place.1));
                        }
                        let path = self.written(&place.0, &self.new_name(&place));
                        needs.push(place);
                        Ok(path)
                    }
                }
            }
            _ => Err("a type that shiba does not have".to_string()),
        }
    }

    /// Whether the type a pointer leads to can be written.
    fn behind(&self, module: &[String], ty: &Type) -> bool {
        let before = self.checks.replace(true);
        let is = match ty {
            Type::Ptr(pointer) => self.behind(module, &pointer.elem),
            Type::Paren(inner) => self.behind(module, &inner.elem),
            _ => self.ty(module, ty, &mut Vec::new()).is_ok(),
        };
        self.checks.set(before);
        is
    }

    fn output(
        &self,
        module: &[String],
        output: &ReturnType,
        needs: &mut Vec<Place>,
    ) -> Result<String, String> {
        match output {
            ReturnType::Default => Ok(String::new()),
            ReturnType::Type(_, ty) if matches!(&**ty, Type::Never(_)) => Ok(" -> !".to_string()),
            // Older versions write `-> ()`.
            ReturnType::Type(_, ty) if matches!(&**ty, Type::Tuple(all) if all.elems.is_empty()) => {
                Ok(String::new())
            }
            ReturnType::Type(_, ty) => Ok(format!(" -> {}", self.ty(module, ty, needs)?)),
        }
    }

    /// Whether `ty` is a pointer, by way of other names too.
    fn is_pointer(&self, module: &[String], ty: &Type) -> bool {
        match ty {
            Type::Ptr(_) => true,
            Type::Path(path) => {
                let Ok(place) = Library::resolve(module, &path.path) else {
                    return false;
                };
                !primitive(&place.1)
                    && (self.items(&place).first()).is_some_and(|item| match &item.what {
                        What::Alias(alias) if place.1 != alias.ty.to_token_stream().to_string() => {
                            self.is_pointer(&place.0, &alias.ty)
                        }
                        _ => false,
                    })
            }
            _ => false,
        }
    }

    /// The value of a constant of the type `ty`.
    fn value(
        &self,
        module: &[String],
        ty: &Type,
        value: &Expr,
        needs: &mut Vec<Place>,
    ) -> Result<String, String> {
        let odd = || "a value that shiba has no constant for".to_string();
        let number = |value: &Expr| match value {
            Expr::Lit(lit) if matches!(lit.lit, Lit::Int(_) | Lit::Float(_) | Lit::Bool(_)) => {
                Some(lit.lit.to_token_stream().to_string())
            }
            Expr::Unary(negative) if matches!(negative.op, syn::UnOp::Neg(_)) => {
                match &*negative.expr {
                    Expr::Lit(lit) if matches!(lit.lit, Lit::Int(_) | Lit::Float(_)) => {
                        Some(format!("-{}", lit.lit.to_token_stream()))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        match value {
            Expr::Paren(inner) => self.value(module, ty, &inner.expr, needs),
            Expr::Cast(cast) => {
                let from = number(&cast.expr).ok_or_else(odd)?;
                let to = self.ty(module, ty, needs)?;
                if self.is_pointer(module, ty) {
                    // Its sign fills a wider number.
                    let whole = if from.starts_with('-') {
                        "isize as "
                    } else {
                        ""
                    };
                    let bare = bare(&from).ok_or_else(odd)?;
                    return Ok(format!("{bare}{whole}usize as {to}"));
                }
                Ok(format!("{from} as {to}"))
            }
            Expr::Call(call) => {
                let Expr::Path(path) = &*call.func else {
                    return Err(odd());
                };
                let last = path.path.segments.last().map(|last| last.ident.to_string());
                let [Expr::Lit(syn::ExprLit {
                    lit: Lit::Int(id), ..
                })] = &call.args.iter().collect::<Vec<_>>()[..]
                else {
                    return Err(odd());
                };
                let id: u128 = id.base10_parse().map_err(|_| odd())?;
                if last.as_deref() != Some("from_u128") {
                    return Err(odd());
                }
                let place = (vec!["core".to_string()], "GUID".to_string());
                if let Some(why) = self.refusal(&place) {
                    return Err(why);
                }
                needs.push(place.clone());
                let bytes = id.to_be_bytes();
                let rest: Vec<String> = bytes[8..].iter().map(ToString::to_string).collect();
                Ok(format!(
                    "{} {{ data1: 0x{:08x}, data2: 0x{:04x}, data3: 0x{:04x}, data4: [{}] }}",
                    self.written(&place.0, &place.1),
                    id >> 96,
                    id >> 80 & 0xffff,
                    id >> 64 & 0xffff,
                    rest.join(", ")
                ))
            }
            Expr::Struct(made) if made.rest.is_none() => {
                let place = Library::resolve(module, &made.path).map_err(|_| odd())?;
                let items = self.items(&place);
                let [Item {
                    what: What::Struct(of),
                    ..
                }] = &items[..]
                else {
                    return Err(odd());
                };
                if let Some(why) = self.refusal(&place) {
                    return Err(why);
                }
                let mut fields = Vec::new();
                for field in &made.fields {
                    let syn::Member::Named(name) = &field.member else {
                        return Err(odd());
                    };
                    let mut all = of.fields.iter();
                    let ty = all
                        .find(|one| one.ident.as_ref() == Some(name))
                        .ok_or_else(odd)?;
                    let value = self.value(&place.0, &ty.ty, &field.expr, needs)?;
                    fields.push(format!("{}: {value}", field_name(&name.to_string())));
                }
                let path = self.written(&place.0, &self.new_name(&place));
                needs.push(place);
                Ok(format!("{path} {{ {} }}", fields.join(", ")))
            }
            Expr::Path(path) => {
                let place = Library::resolve(module, &path.path).map_err(|_| odd())?;
                if let Some(why) = self.refusal(&place) {
                    return Err(why);
                }
                let path = self.written(&place.0, &self.new_name(&place));
                needs.push(place);
                Ok(path)
            }
            Expr::Macro(_) => Err("a constant pointer to a string".to_string()),
            value => number(value).ok_or_else(odd),
        }
    }

    /// The item in shiba, and what else that needs.
    fn write(&self, place: &Place, item: &Item) -> Result<(String, Vec<Place>), String> {
        let module = &place.0;
        let mut needs = Vec::new();
        let cfg = match &item.cfg {
            Cfg::Is(_) => String::new(),
            Cfg::When(when) => format!("#[cfg({when})]\n"),
            Cfg::Unknown => return Err("a condition that is not known".to_string()),
        };
        let text = match &item.what {
            What::Refused(why) => return Err((*why).to_string()),
            What::Function {
                symbol, signature, ..
            } => {
                if signature.variadic.is_some() {
                    return Err("a function with `...`".to_string());
                }
                let mut inputs = Vec::new();
                for (nth, input) in signature.inputs.iter().enumerate() {
                    let syn::FnArg::Typed(input) = input else {
                        return Err("a function with `self`".to_string());
                    };
                    let name = match &*input.pat {
                        syn::Pat::Ident(name) => field_name(&name.ident.to_string()),
                        _ => format!("a{nth}"),
                    };
                    inputs.push(format!(
                        "{name}: {}",
                        self.ty(module, &input.ty, &mut needs)?
                    ));
                }
                let output = self.output(module, &signature.output, &mut needs)?;
                format!(
                    "{cfg}#[export(name = \"{symbol}\")]\nfn {}({}){output}\n",
                    self.new_name(place),
                    inputs.join(", ")
                )
            }
            What::Constant(item) => {
                let ty = self.ty(module, &item.ty, &mut needs)?;
                let value = self.value(module, &item.ty, &item.expr, &mut needs)?;
                format!("{cfg}pub const {}: {ty} = {value}\n", self.new_name(place))
            }
            What::Alias(item) => {
                let ty = self.ty(module, &item.ty, &mut needs)?;
                format!("{cfg}pub type {} = {ty}\n", self.new_name(place))
            }
            What::Struct(item) => {
                let repr = layout(item)?;
                let own = self.new_name(place);
                let mut fields = String::new();
                let mut names = BTreeSet::new();
                for (nth, field) in item.fields.iter().enumerate() {
                    if conditional(&field.attrs) {
                        return Err("a field with a condition".to_string());
                    }
                    let ty = self.ty(module, &field.ty, &mut needs)?;
                    let name = (field.ident.as_ref())
                        .map_or_else(|| format!("f{nth}"), |name| field_name(&name.to_string()));
                    if !names.insert(name.clone()) || field.ident.is_none() {
                        return Err("two of its fields have one name in shiba".to_string());
                    }
                    let _ = writeln!(fields, "    pub {name}: {ty}");
                }
                format!(
                    "{cfg}#[repr({repr})]\n#[derive(Clone, Copy)]\npub struct {own} {{\n{fields}}}\n\n\
                     {cfg}impl Default for {own} {{\n    fn default() -> {own} {{\n        \
                     unsafe {{ std::mem::zeroed() }}\n    }}\n}}\n"
                )
            }
        };
        Ok((text, needs))
    }

    /// The package's files: all that is used, and what that needs.
    pub fn files(&self, shibac: &str) -> Vec<(PathBuf, String)> {
        let mut queue: Vec<Place> = self.used.borrow().iter().cloned().collect();
        let mut seen: BTreeSet<Place> = BTreeSet::new();
        let mut root = Node::default();
        let mut libraries = BTreeSet::new();
        for path in self.named.borrow().iter() {
            let mut node = &mut root;
            for part in path {
                node = node.below.entry(self.module_name(part)).or_default();
            }
        }
        while let Some(place) = queue.pop() {
            if !seen.insert(place.clone()) {
                continue;
            }
            for item in self.items(&place) {
                let Ok((text, needs)) = self.write(&place, &item) else {
                    continue;
                };
                queue.extend(needs);
                let mut node = &mut root;
                for part in &place.0 {
                    node = node.below.entry(self.module_name(part)).or_default();
                }
                if let What::Function { library, .. } = &item.what {
                    libraries.insert(library.clone());
                    node.functions.insert((place.1.clone(), text));
                } else {
                    if place.1 == "GUID" && place.0 == ["core"] {
                        node.items
                            .insert((place.1.clone(), format!("{text}\n{FROM_U128}")));
                        continue;
                    }
                    node.items.insert((place.1.clone(), text));
                }
            }
        }
        let mut lib = format!(
            "//! What this project uses of the Rust crate `{CRATE}` {}, written by\n\
             //! `shibac import`.\n//!\n\
             //! The declarations are a copy of that crate's, which is under the Apache License 2.0\n\
             //! or this one:\n//!\n",
            self.version
        );
        let licence = self.text(Path::new("license-mit"));
        for line in licence.as_deref().unwrap_or(LICENCE).lines() {
            let line = line.trim();
            lib.push_str("//!");
            if !line.is_empty() {
                let _ = write!(lib, " {line}");
            }
            lib.push('\n');
        }
        lib.push('\n');
        root.write(&mut lib, 0);
        let mut manifest = format!(
            "[package]\nname = \"{}\"\nversion = \"{}\"\nedition = \"2026\"\n\
             license = \"MIT OR Apache-2.0\"\nshibac = \">={shibac}\"\n",
            self.name(),
            self.version.split('+').next().unwrap_or_default()
        );
        let mut files = Vec::new();
        libraries.retain(|name| !LINKED.contains(&name.as_str()));
        if !libraries.is_empty() {
            let _ = write!(
                manifest,
                "\n[dependencies.c.{0}_link]\nheader = \"csrc/link.h\"\nsources = [\"csrc/link.c\"]\n",
                self.name()
            );
            let mut source = "#include \"link.h\"\n\n#ifdef _WIN32\n".to_string();
            for name in &libraries {
                let _ = writeln!(source, "#pragma comment(lib, \"{name}.lib\")");
            }
            source.push_str("#endif\n");
            files.push((PathBuf::from("csrc/link.c"), source));
            let header = "/* The Windows libraries of the functions in `src/lib.shiba`. */\n";
            files.push((PathBuf::from("csrc/link.h"), header.to_string()));
        }
        files.push((PathBuf::from("src/lib.shiba"), lib));
        files.push((PathBuf::from(shiba_pkg::MANIFEST), manifest));
        files
    }

    pub fn is_used(&self) -> bool {
        !self.used.borrow().is_empty() || !self.named.borrow().is_empty()
    }

    /// Whether something was used since the last call.
    fn touch(&self, via: &[String]) {
        // Another package's dependency is its own.
        if via.is_empty() {
            self.touched.set(true);
        }
    }

    pub fn touched(&self) -> bool {
        self.touched.replace(false)
    }

    pub fn name(&self) -> &str {
        self.package.get().map_or("windows_sys", String::as_str)
    }
}

const FROM_U128: &str = "\
impl GUID {
    pub const fn from_u128(uuid: u128) -> GUID {
        GUID {
            data1: (uuid >> 96) as u32,
            data2: ((uuid >> 80) & 0xffff) as u16,
            data3: ((uuid >> 64) & 0xffff) as u16,
            data4: [
                (uuid >> 56) as u8, (uuid >> 48) as u8, (uuid >> 40) as u8, (uuid >> 32) as u8,
                (uuid >> 24) as u8, (uuid >> 16) as u8, (uuid >> 8) as u8, uuid as u8,
            ],
        }
    }
}
";

/// What the crates of Rust itself are called.
const STD: [&str; 3] = ["alloc", "core", "std"];

const LICENCE: &str = "MIT License. Copyright (c) Microsoft Corporation.";

/// A module of the package.
#[derive(Default)]
struct Node {
    below: BTreeMap<String, Node>,
    items: BTreeSet<(String, String)>,
    functions: BTreeSet<(String, String)>,
}

impl Node {
    fn write(&self, out: &mut String, depth: usize) {
        let mut first = true;
        let put = |out: &mut String, text: &str, more: usize| {
            for line in text.lines() {
                if !line.is_empty() {
                    out.push_str(&"    ".repeat(depth + more));
                    out.push_str(line);
                }
                out.push('\n');
            }
        };
        let mut gap = |out: &mut String| {
            if !std::mem::take(&mut first) {
                out.push('\n');
            }
        };
        for (_, text) in &self.items {
            gap(out);
            put(out, text, 0);
        }
        if !self.functions.is_empty() {
            gap(out);
            put(out, "pub extern \"system\" {", 0);
            for (nth, (_, text)) in self.functions.iter().enumerate() {
                if nth > 0 {
                    out.push('\n');
                }
                put(out, text, 1);
            }
            put(out, "}", 0);
        }
        for (name, node) in &self.below {
            gap(out);
            put(out, &format!("pub mod {name} {{"), 0);
            node.write(out, depth + 1);
            put(out, "}", 0);
        }
    }
}

fn primitive(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "u128"
            | "i128"
    )
}

/// `0xff_u32` without its type.
fn bare(number: &str) -> Option<String> {
    let (sign, digits) = number
        .strip_prefix('-')
        .map_or(("", number), |rest| ("-", rest));
    let lit: syn::LitInt = syn::parse_str(digits).ok()?;
    Some(format!("{sign}{}", lit.base10_digits()))
}

fn casing(what: &What, name: &str) -> String {
    match what {
        What::Function { .. } => foreign::snake(name),
        What::Constant(_) => constant_name(name),
        _ => type_name(name),
    }
}

/// The name of a field, a parameter or a module: lower case, and no word of the language.
pub fn field_name(name: &str) -> String {
    let name = foreign::snake(name.trim_start_matches("r#"));
    if syn::parse_str::<syn::Ident>(&name).is_ok() {
        name
    } else {
        format!("{name}_")
    }
}

/// shiba takes `ALL_UPPER` and `UpperCase` for a type.
fn type_name(name: &str) -> String {
    let upper = |ch: char| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_';
    if name.chars().all(upper) && name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
        return name.to_string();
    }
    let parts = name.split('_').filter(|part| !part.is_empty());
    parts
        .map(|part| {
            let (first, rest) = part.split_at(part.chars().next().map_or(0, char::len_utf8));
            first.to_uppercase() + rest
        })
        .collect()
}

fn constant_name(name: &str) -> String {
    let known = |ch: char| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_';
    if name.starts_with(|ch: char| ch.is_ascii_uppercase()) && name.chars().all(known) {
        name.to_string()
    } else {
        consts::upper(name)
    }
}

/// The `repr` of a struct in shiba.
fn layout(item: &syn::ItemStruct) -> Result<&'static str, String> {
    let mut found = None;
    for attribute in item.attrs.iter().filter(|one| one.path().is_ident("repr")) {
        let Meta::List(list) = &attribute.meta else {
            continue;
        };
        let text: String = (list.tokens.to_string().chars())
            .filter(|ch| !ch.is_whitespace())
            .collect();
        found = Some(match text.as_str() {
            "C" => "c",
            "transparent" => "transparent",
            "C,packed(1)" | "C,packed" => "packed",
            _ => return Err(format!("shiba has no `repr({text})`")),
        });
    }
    if !matches!(item.fields, syn::Fields::Named(_)) || !item.generics.params.is_empty() {
        return Err("a struct without named fields".to_string());
    }
    found.ok_or_else(|| "a struct without a `repr`".to_string())
}

/// Whether nothing in `tokens` is nested deeper than the crate ever does: the parser and
/// what reads its result call themselves for each level.
fn is_flat(tokens: TokenStream, depth: usize) -> bool {
    let mut run = 0;
    depth <= NESTED
        && tokens.into_iter().all(|token| {
            run += 1;
            match token {
                TokenTree::Punct(mark) if matches!(mark.as_char(), ',' | ';') => run = 0,
                TokenTree::Group(group) => {
                    if group.delimiter() == proc_macro2::Delimiter::Brace {
                        run = 0;
                    }
                    return run <= RUN && is_flat(group.stream(), depth + 1);
                }
                _ => {}
            }
            run <= RUN
        })
}

/// The name, attributes and meaning of an item, if it declares one.
fn declared(item: syn::Item) -> Option<(String, Vec<syn::Attribute>, What)> {
    Some(match item {
        syn::Item::Const(item) => (
            item.ident.to_string(),
            item.attrs.clone(),
            What::Constant(Box::new(item)),
        ),
        syn::Item::Type(item) => (
            item.ident.to_string(),
            item.attrs.clone(),
            What::Alias(Box::new(item)),
        ),
        syn::Item::Struct(item) => (
            item.ident.to_string(),
            item.attrs.clone(),
            What::Struct(Box::new(item)),
        ),
        syn::Item::Union(item) => (item.ident.to_string(), item.attrs, What::Refused("a union")),
        syn::Item::Macro(item) if item.ident.is_none() => {
            let last = item.mac.path.segments.last()?;
            if last.ident != "link" {
                return None;
            }
            let (name, what) = function(item.mac.tokens)?;
            (name, item.attrs, what)
        }
        _ => return None,
    })
}

/// `"kernel32.dll" "system" "Symbol" #[doc = ".."] fn Name(..) -> T`.
fn function(tokens: TokenStream) -> Option<(String, What)> {
    let mut words = Vec::new();
    let mut rest = tokens.into_iter().peekable();
    while let Some(TokenTree::Literal(word)) = rest.peek() {
        words.push(
            syn::parse2::<syn::LitStr>(word.to_token_stream())
                .ok()?
                .value(),
        );
        rest.next();
    }
    let rest: Vec<TokenTree> = rest.collect();
    let start = rest
        .iter()
        .position(|token| matches!(token, TokenTree::Ident(word) if word == "fn"))?;
    let signature: syn::Signature = syn::parse2(rest[start..].iter().cloned().collect()).ok()?;
    let name = signature.ident.to_string();
    let library = words.first()?.clone();
    let safe = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "_-.@?$".contains(ch))
    };
    let symbol = words.get(2).cloned().unwrap_or_else(|| name.clone());
    if !safe(&library) || !safe(&symbol) {
        return None;
    }
    let what = match library.rsplit_once('.') {
        Some((stem, "dll" | "drv")) if !stem.starts_with("api-ms-") => What::Function {
            library: stem.to_string(),
            symbol,
            signature: Box::new(signature),
        },
        Some((stem, "dll")) => match apiset(stem) {
            Some(library) => What::Function {
                library: library.to_string(),
                symbol,
                signature: Box::new(signature),
            },
            None => What::Refused("it is in an API set that no import library is known for"),
        },
        Some((_, "sys" | "exe")) => What::Refused("only a driver has it"),
        _ => What::Refused("no import library is known for its library"),
    };
    Some((name, what))
}

/// The import library of the SDK for an API set.
fn apiset(name: &str) -> Option<&'static str> {
    Some(match name {
        "api-ms-win-core-synch-l1-2-0" => "synchronization",
        "api-ms-win-core-path-l1-1-0" => "pathcch",
        _ if name.starts_with("api-ms-win-core-winrt-") => "runtimeobject",
        _ => return None,
    })
}

fn conditional(attributes: &[syn::Attribute]) -> bool {
    let mut paths = attributes.iter().map(syn::Attribute::path);
    paths.any(|path| path.is_ident("cfg") || path.is_ident("cfg_attr"))
}

/// The condition of all the `cfg`s on an item.
fn condition(attributes: &[syn::Attribute]) -> Cfg {
    if (attributes.iter()).any(|one| one.path().is_ident("cfg_attr")) {
        return Cfg::Unknown;
    }
    let all = attributes
        .iter()
        .filter(|one| one.path().is_ident("cfg"))
        .map(|one| {
            one.parse_args::<Meta>()
                .map_or(Cfg::Unknown, |of| holds(&of))
        });
    joined("all", all.collect())
}

fn joined(kind: &str, parts: Vec<Cfg>) -> Cfg {
    let decides = Cfg::Is(kind == "any");
    if parts.contains(&decides) {
        return decides;
    }
    let mut texts = Vec::new();
    for part in parts {
        match part {
            Cfg::Unknown => return Cfg::Unknown,
            Cfg::When(text) => texts.push(text),
            Cfg::Is(_) => {}
        }
    }
    match &texts[..] {
        [] => Cfg::Is(kind == "all"),
        [one] => Cfg::When(one.clone()),
        _ => Cfg::When(format!("{kind}({})", texts.join(", "))),
    }
}

fn holds(meta: &Meta) -> Cfg {
    match meta {
        Meta::Path(path) if path.is_ident("windows") => Cfg::Is(true),
        Meta::NameValue(pair) => {
            let Expr::Lit(syn::ExprLit {
                lit: Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return Cfg::Unknown;
            };
            let name = pair.path.get_ident().map(ToString::to_string);
            match (name.as_deref(), value.value().as_str()) {
                // Cargo has the whole crate's source.
                (Some("feature"), _) | (Some("target_pointer_width"), "64") => Cfg::Is(true),
                (Some("target_arch"), arch @ ("x86_64" | "aarch64")) => {
                    Cfg::When(format!("target_arch = \"{arch}\""))
                }
                // shiba has no other Windows target.
                (Some("target_env"), env) => Cfg::Is(env == "msvc"),
                (Some("target_arch" | "target_pointer_width"), _) => Cfg::Is(false),
                _ => Cfg::Unknown,
            }
        }
        Meta::List(list) => {
            let parts = list
                .parse_args_with(
                    syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated,
                )
                .map(|parts| parts.iter().map(holds).collect::<Vec<_>>())
                .unwrap_or_else(|_| vec![Cfg::Unknown]);
            if list.path.is_ident("all") {
                joined("all", parts)
            } else if list.path.is_ident("any") {
                joined("any", parts)
            } else if list.path.is_ident("not") {
                match &parts[..] {
                    [Cfg::Is(is)] => Cfg::Is(!is),
                    [Cfg::When(text)] => Cfg::When(format!("not({text})")),
                    _ => Cfg::Unknown,
                }
            } else {
                Cfg::Unknown
            }
        }
        Meta::Path(_) => Cfg::Unknown,
    }
}

/// A module or a block, and what is declared right in it.
struct Scope {
    place: std::ops::Range<usize>,
    parent: Option<usize>,
    module: bool,
    leaves: Vec<Leaf>,
    /// What has a name, and the scope of a module that is in the file.
    items: BTreeMap<String, Option<Target>>,
    /// What each `use` of a name leads to, and each `use ..::*`.
    names: BTreeMap<String, Target>,
    globs: Vec<Target>,
}

/// The packages of the project that a name comes by way of, each as the one before calls it.
type Via = Vec<String>;

/// Where a path leads.
#[derive(Clone, PartialEq)]
enum Target {
    /// To the crate: the path from its name on.
    Crate(Via, Vec<String>),
    /// To a module of the file.
    Scope(usize),
    /// To a module of the project in another file.
    Project(Via),
}

/// The scopes of a file; each comes after the one it is in.
struct Scopes {
    all: Vec<Scope>,
    at: usize,
    /// Where the names of declarations are, which are no paths.
    declared: BTreeSet<usize>,
}

impl Scopes {
    fn new(file: &syn::File) -> Scopes {
        let mut scopes = Scopes {
            all: Vec::new(),
            at: 0,
            declared: BTreeSet::new(),
        };
        scopes.within(0..usize::MAX, true, |scopes| {
            syn::visit::visit_file(scopes, file);
        });
        scopes
    }

    fn within(
        &mut self,
        place: std::ops::Range<usize>,
        module: bool,
        visit: impl FnOnce(&mut Scopes),
    ) {
        let parent = std::mem::replace(&mut self.at, self.all.len());
        self.all.push(Scope {
            place,
            parent: (!self.all.is_empty()).then_some(parent),
            module,
            leaves: Vec::new(),
            items: BTreeMap::new(),
            names: BTreeMap::new(),
            globs: Vec::new(),
        });
        visit(self);
        self.at = parent;
    }

    /// The innermost scope around `place`.
    fn around(&self, place: usize) -> usize {
        let mut all = self.all.iter();
        all.rposition(|scope| scope.place.contains(&place))
            .unwrap_or(0)
    }

    fn module(&self, mut at: usize) -> usize {
        while let (false, Some(parent)) = (self.all[at].module, self.all[at].parent) {
            at = parent;
        }
        at
    }

    fn declare(&mut self, name: &syn::Ident) {
        self.declared.insert(range(name).start);
    }

    fn item(&mut self, name: &syn::Ident) {
        self.declare(name);
        self.all[self.at].items.insert(name.to_string(), None);
    }
}

impl<'ast> syn::visit::Visit<'ast> for Scopes {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        match item {
            syn::Item::Const(item) => self.item(&item.ident),
            syn::Item::Enum(item) => self.item(&item.ident),
            syn::Item::Fn(item) => self.item(&item.sig.ident),
            syn::Item::Static(item) => self.item(&item.ident),
            syn::Item::Struct(item) => self.item(&item.ident),
            syn::Item::Trait(item) => self.item(&item.ident),
            syn::Item::Type(item) => self.item(&item.ident),
            syn::Item::Union(item) => self.item(&item.ident),
            syn::Item::Macro(item) => item.ident.iter().for_each(|name| self.item(name)),
            syn::Item::ForeignMod(block) => {
                for item in &block.items {
                    match item {
                        syn::ForeignItem::Fn(item) => self.item(&item.sig.ident),
                        syn::ForeignItem::Static(item) => self.item(&item.ident),
                        syn::ForeignItem::Type(item) => self.item(&item.ident),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut leaves = names::leaves(&item.tree);
        // `use windows_sys;` says nothing new.
        leaves.retain(|leaf| leaf.glob || leaf.alias.is_some() || leaf.path.len() > 1);
        self.all[self.at].leaves.extend(leaves);
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.declare(&item.ident);
        let to = match item.content {
            Some(_) => Target::Scope(self.all.len()),
            None => Target::Project(Via::new()),
        };
        let name = item.ident.to_string();
        self.all[self.at].items.insert(name, Some(to));
        if item.content.is_some() {
            self.within(range(item), true, |scopes| {
                syn::visit::visit_item_mod(scopes, item);
            });
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(range(block), false, |scopes| {
            syn::visit::visit_block(scopes, block);
        });
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.declare(&variant.ident);
        syn::visit::visit_variant(self, variant);
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        self.declare(&signature.ident);
        syn::visit::visit_signature(self, signature);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.declare(&item.ident);
        syn::visit::visit_impl_item_const(self, item);
    }

    fn visit_impl_item_type(&mut self, item: &'ast syn::ImplItemType) {
        self.declare(&item.ident);
        syn::visit::visit_impl_item_type(self, item);
    }

    fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
        self.declare(&item.ident);
        syn::visit::visit_trait_item_const(self, item);
    }

    fn visit_trait_item_type(&mut self, item: &'ast syn::TraitItemType) {
        self.declare(&item.ident);
        syn::visit::visit_trait_item_type(self, item);
    }

    fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
        self.declare(&param.ident);
        syn::visit::visit_type_param(self, param);
    }
}

/// What a file calls things of the crate.
struct Known<'a> {
    crates: &'a Crate,
    scopes: Scopes,
}

impl<'a> Known<'a> {
    fn new(crates: &'a Crate, scopes: Scopes) -> Known<'a> {
        let mut known = Known { crates, scopes };
        // `use a::b; use windows_sys as a;`: each round leads one step further.
        for _ in 0..64 {
            let mut changed = false;
            for at in 0..known.scopes.all.len() {
                for nth in 0..known.scopes.all[at].leaves.len() {
                    let leaf = &known.scopes.all[at].leaves[nth];
                    let Some(to) = known.lead(&leaf.path, at) else {
                        continue;
                    };
                    let local = (!leaf.glob).then(|| leaf.local().to_string());
                    let scope = &mut known.scopes.all[at];
                    match local {
                        // The first counts: another may be for another system.
                        Some(name) if !scope.names.contains_key(&name) => {
                            scope.names.insert(name, to);
                            changed = true;
                        }
                        None if !scope.globs.contains(&to) => {
                            scope.globs.push(to);
                            changed = true;
                        }
                        _ => {}
                    }
                }
            }
            if !changed {
                break;
            }
        }
        known
    }

    /// The package of the project that `via` leads to.
    fn package(&self, via: &[String]) -> Option<&'a Crate> {
        via.iter().try_fold(self.crates, |crates, head| {
            crates.others.get(head).map(|other| &**other)
        })
    }

    /// The source of the crate, if `via` calls it `head`.
    fn library(&self, via: &[String], head: &str) -> Option<&'a Arc<Library>> {
        let crates = self.package(via)?;
        (crates.package(head)).filter(|package| *package == CRATE)?;
        crates.bindings.get(head)
    }

    /// The crate or package that `via` calls `head`.
    fn outside(&self, via: &[String], head: &str) -> Option<Target> {
        if self.library(via, head).is_some() {
            return Some(Target::Crate(via.to_vec(), vec![head.to_string()]));
        }
        let crates = self.package(via)?;
        (crates.others.contains_key(head) && !crates.defined.contains(head))
            .then(|| Target::Project([via, &[head.to_string()]].concat()))
    }

    /// `path` from the crate's name on, if it leads there from the scope `at`.
    fn whole(&self, path: &[String], at: usize) -> Option<(Via, Vec<String>)> {
        match self.lead(path, at)? {
            Target::Crate(via, whole) => Some((via, whole)),
            _ => None,
        }
    }

    fn lead(&self, path: &[String], at: usize) -> Option<Target> {
        let (first, rest) = path.split_first()?;
        let module = self.scopes.module(at);
        let from = match first.as_str() {
            "self" => Target::Scope(module),
            "super" => self.above(module),
            "crate" => Target::Project(Via::new()),
            _ => self.name(first, at)?,
        };
        self.follow(from, rest)
    }

    fn follow(&self, from: Target, path: &[String]) -> Option<Target> {
        path.iter().try_fold(from, |to, name| {
            Some(match to {
                Target::Crate(via, mut whole) => {
                    whole.push(name.clone());
                    Target::Crate(via, whole)
                }
                Target::Scope(of) if name == "super" => self.above(of),
                Target::Scope(of) => self.member(name, of, &mut BTreeSet::new())?,
                Target::Project(via) => match self.project(&via, name) {
                    Some(to) => to,
                    // What is in a type of the project is no name of the crate.
                    None if self.is_type(&via, name) => return None,
                    // Any module on the way there is of the project too.
                    None => Target::Project(via),
                },
            })
        })
    }

    /// Whether the package defines `name`, and no module of it has that name.
    fn is_type(&self, via: &[String], name: &str) -> bool {
        self.package(via).is_some_and(|crates| {
            let mut modules = crates.levels.keys();
            crates.defined.contains(name)
                && !modules.any(|(_, path)| path.last().is_some_and(|last| last == name))
        })
    }

    fn above(&self, module: usize) -> Target {
        let parent = self.scopes.all[module].parent;
        parent.map_or(Target::Project(Via::new()), |at| {
            Target::Scope(self.scopes.module(at))
        })
    }

    /// What `name` stands for in the scope `at`, and in those around it up to the module.
    fn name(&self, name: &str, mut at: usize) -> Option<Target> {
        loop {
            let scope = &self.scopes.all[at];
            if self.hides(name, at) {
                return self.member(name, at, &mut BTreeSet::new());
            }
            if let Some(to) = self.member(name, at, &mut BTreeSet::new()) {
                return Some(to);
            }
            match scope.parent {
                Some(parent) if !scope.module => at = parent,
                _ => break,
            }
        }
        self.outside(&[], name)
    }

    /// Whether the scope declares `name` or has a `use` of it, which hides what a
    /// `use ..::*` brings.
    fn hides(&self, name: &str, at: usize) -> bool {
        let scope = &self.scopes.all[at];
        let mut leaves = scope.leaves.iter();
        scope.items.contains_key(name) || leaves.any(|leaf| !leaf.glob && leaf.local() == name)
    }

    /// What `name` is right in the scope `at`. `seen` has the scopes that were asked.
    fn member(&self, name: &str, at: usize, seen: &mut BTreeSet<usize>) -> Option<Target> {
        if !seen.insert(at) {
            return None;
        }
        let scope = &self.scopes.all[at];
        if self.hides(name, at) {
            let own = scope.items.get(name).cloned().flatten();
            return scope.names.get(name).cloned().or(own);
        }
        scope.globs.iter().find_map(|glob| match glob {
            Target::Crate(via, module) => self.below(via, module, name),
            Target::Scope(of) => self.member(name, *of, seen),
            Target::Project(via) => self.project(via, name),
        })
    }

    /// `name` in a module of the crate.
    fn below(&self, via: &[String], module: &[String], name: &str) -> Option<Target> {
        let library = self.library(via, &module[0])?;
        let mut whole = module.to_vec();
        whole.push(name.to_string());
        let items = library.module(&module[1..]);
        (items.is_some_and(|items| items.contains_key(name)) || library.has(&whole[1..]))
            .then(|| Target::Crate(via.to_vec(), whole))
    }

    /// What another file of the package brings in from the crate as `name`, if nothing else
    /// of the package has the name.
    fn project(&self, via: &[String], name: &str) -> Option<Target> {
        let crates = self.package(via)?;
        if crates.defined.contains(name) || crates.bodies.contains(name) {
            return None;
        }
        if let Some(paths) = crates.imported.get(name) {
            let of = |path: &&Vec<String>| self.outside(via, &path[0]).is_some();
            let own = |path: &Vec<String>| {
                of(&path)
                    || matches!(path[0].as_str(), "crate" | "self" | "super")
                    || crates.defined.contains(&path[0])
            };
            // `Arc` is of `std` elsewhere.
            if !paths.iter().all(own) {
                return None;
            }
            if let Some(path) = paths.iter().find(of) {
                let one = paths.iter().filter(of).count() == 1;
                return one.then(|| self.beyond(via, path)).flatten();
            }
        }
        let mut globs = crates.globs.iter();
        globs.find_map(|glob| match self.beyond(via, glob)? {
            Target::Crate(via, module) => self.below(&via, &module, name),
            Target::Project(via) => self.project(&via, name),
            Target::Scope(_) => None,
        })
    }

    /// Notes the modules that a `use` brings in: they must be there, also if nothing else is
    /// used of them.
    fn modules(&self) {
        for (at, scope) in self.scopes.all.iter().enumerate() {
            for leaf in &scope.leaves {
                let Some((via, whole)) = self.whole(&leaf.path, at) else {
                    continue;
                };
                let below = &whole[1..];
                let library = self.library(&via, &whole[0]);
                if let Some(library) = library.filter(|library| library.module(below).is_some()) {
                    library.named.borrow_mut().insert(below.to_vec());
                    library.touch(&via);
                }
            }
        }
    }

    /// Where a `use` of the package `via` leads, if that is out of it.
    fn beyond(&self, via: &[String], path: &[String]) -> Option<Target> {
        let (first, rest) = path.split_first()?;
        self.follow(self.outside(via, first)?, rest)
    }

    /// The new name of the last part of `path`, which starts with the crate's name; an error
    /// if shiba has none for it.
    fn last(&self, via: &[String], path: &[String]) -> Option<Result<String, String>> {
        let library = self.library(via, path.first()?)?;
        let below = path.get(1..).filter(|below| !below.is_empty())?;
        let depth = library.depth(below);
        let name = below.last()?;
        if depth == below.len() {
            return Some(Ok(library.module_name(name)));
        }
        // An associated function, or a field.
        if depth + 1 < below.len() {
            return None;
        }
        if below == ["w"] || below == ["s"] || depth == 1 && ["w", "s"].contains(&&**name) {
            return None;
        }
        let place = (below[..depth].to_vec(), name.clone());
        if let Some(why) = library.refusal(&place) {
            return Some(Err(why));
        }
        let new = library.new_name(&place);
        library.used.borrow_mut().insert(place);
        library.touch(via);
        Some(Ok(new))
    }
}

/// Write what the file names of the crate as the package does.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if crates.bindings.is_empty() && crates.others.is_empty() {
        return;
    }
    // All places first: reading the crate ends those of what was parsed before.
    let uses = names::uses(file);
    let scopes = Scopes::new(file);
    let mut steps = Steps(Vec::new());
    syn::visit::visit_file(&mut steps, file);
    let skip: Vec<_> = uses.iter().map(|item| item.place.clone()).collect();
    let paths = names::paths(file.to_token_stream(), &skip);
    let mut pass = Pass {
        known: Known::new(crates, scopes),
        edits,
        out,
        told: BTreeSet::new(),
    };
    pass.known.modules();
    for step in steps.0 {
        let at = pass.known.scopes.around(step.place.start);
        if let Some((via, whole)) = pass.known.whole(&step.path, at) {
            // An alias keeps its name.
            if whole.last() == step.path.last() {
                pass.name(&via, &whole, step.place, step.line);
            }
        }
    }
    for path in paths {
        if !path.attribute && !path.label {
            pass.path(text, &path);
        }
    }
}

/// One name in a `use`, and the path to it.
struct Step {
    path: Vec<String>,
    place: std::ops::Range<usize>,
    line: usize,
}

struct Steps(Vec<Step>);

impl Steps {
    fn tree(&mut self, tree: &syn::UseTree, path: &mut Vec<String>) {
        let name = match tree {
            syn::UseTree::Path(step) => &step.ident,
            syn::UseTree::Name(name) => &name.ident,
            syn::UseTree::Rename(name) => &name.ident,
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.tree(tree, path);
                }
                return;
            }
            syn::UseTree::Glob(_) => return,
        };
        if name == "self" {
            return;
        }
        path.push(name.to_string());
        self.0.push(Step {
            path: path.clone(),
            place: range(name),
            line: name.span().start().line,
        });
        if let syn::UseTree::Path(step) = tree {
            self.tree(&step.tree, path);
        }
        path.pop();
    }
}

impl<'ast> syn::visit::Visit<'ast> for Steps {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.tree(&item.tree, &mut Vec::new());
    }
}

struct Pass<'a> {
    known: Known<'a>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
    told: BTreeSet<String>,
}

impl Pass<'_> {
    fn name(
        &mut self,
        via: &[String],
        path: &[String],
        place: std::ops::Range<usize>,
        line: usize,
    ) {
        let old = path.last().cloned().unwrap_or_default();
        match self.known.last(via, path) {
            Some(Ok(new)) if new != old => {
                self.edits.replace(place, new);
                count(&mut self.out.counts, RULE, 1);
            }
            Some(Err(why)) => {
                let item = path[1..].join("::");
                if self.told.insert(item.clone()) {
                    let text = format!("`{item}` of `{CRATE}` has no form in shiba: {why}");
                    self.out.findings.push((line, text));
                }
            }
            _ => {}
        }
    }

    fn path(&mut self, text: &str, path: &names::Written) {
        let parts: Vec<String> = path.parts.iter().map(|(name, _)| name.clone()).collect();
        let Some(at) = path.parts.first().map(|(_, place)| place.start) else {
            return;
        };
        if self.known.scopes.declared.contains(&at) {
            return;
        }
        let at = self.known.scopes.around(at);
        let whole = if path.global {
            let from = self.known.outside(&[], &parts[0]);
            match from.and_then(|from| self.known.follow(from, &parts[1..])) {
                Some(Target::Crate(via, whole)) => Some((via, whole)),
                _ => None,
            }
        } else {
            self.known.whole(&parts, at)
        };
        let Some((via, whole)) = whole else {
            return;
        };
        if path.call && matches!(whole.last().map(String::as_str), Some("w" | "s")) {
            self.string(text, path, whole.last().is_some_and(|last| last == "w"));
            return;
        }
        // `self::A` is `Foundation::A`.
        let Some(before) = whole.len().checked_sub(parts.len()) else {
            return;
        };
        for (nth, (name, place)) in path.parts.iter().enumerate() {
            // An alias keeps its name.
            if whole[before + nth] == *name {
                self.name(&via, &whole[..=before + nth], place.clone(), path.line);
            }
        }
    }

    /// `w!("a")` is a pointer to UTF-16 with a zero at its end, and `s!` to UTF-8.
    fn string(&mut self, text: &str, path: &names::Written, wide: bool) {
        let Some(start) = path.parts.first() else {
            return;
        };
        let Some(body) = path.body.clone() else {
            return;
        };
        let end = body.end;
        let Ok(call) = syn::parse_str::<TokenStream>(&text[body]) else {
            return;
        };
        let mut call = call.into_iter();
        let (Some(TokenTree::Group(group)), None) = (call.next(), call.next()) else {
            return;
        };
        let Ok(value) = syn::parse2::<syn::LitStr>(group.stream()) else {
            return;
        };
        let value = value.value();
        let (ty, units): (&str, Vec<String>) = if wide {
            (
                "u16",
                value.encode_utf16().map(|unit| unit.to_string()).collect(),
            )
        } else {
            ("u8", value.bytes().map(|unit| unit.to_string()).collect())
        };
        let count_ = units.len() + 1;
        let mut units = units;
        units.push("0".to_string());
        let colons = text[..start.1.start].trim_end();
        let from = if path.global && colons.ends_with("::") {
            colons.len() - 2
        } else {
            start.1.start
        };
        self.edits.replace(
            from..end,
            format!(
                "{{ static TEXT: [{ty}; {count_}] = [{}]; TEXT.as_ptr() }}",
                units.join(", ")
            ),
        );
        count(&mut self.out.counts, RULE, 1);
    }
}

/// Where Cargo keeps the source of the crate that a package uses.
pub struct Cache<'a> {
    source: &'a Path,
    home: Option<&'a Path>,
    lock: toml::Table,
    found: BTreeMap<String, Result<Arc<Library>, String>>,
}

impl<'a> Cache<'a> {
    pub fn new(source: &'a Path, home: Option<&'a Path>) -> Cache<'a> {
        Cache {
            source,
            home,
            lock: table(&source.join("Cargo.lock")).unwrap_or_default(),
            found: BTreeMap::new(),
        }
    }

    /// The crate as `package` uses it, by its lock file; else why it was not read.
    pub fn library(&mut self, package: &str, wanted: Option<&str>) -> Result<Arc<Library>, String> {
        let (version, origin) = self.locked(package, wanted)?;
        if let Some(found) = self.found.get(&version) {
            return found.clone();
        }
        let found = self
            .place(&version, &origin)
            .map(|dir| Arc::new(Library::new(&version, dir)))
            .ok_or_else(|| {
                format!(
                    "Cargo has no copy of `{CRATE}` {version}: run `cargo fetch` and import again"
                )
            });
        self.found.insert(version, found.clone());
        found
    }

    /// Its version for that package, and the registry.
    fn locked(&self, package: &str, wanted: Option<&str>) -> Result<(String, String), String> {
        let all = || {
            let all = self.lock.get("package").and_then(toml::Value::as_array);
            all.into_iter().flatten()
        };
        if all().next().is_none() {
            return Err(format!(
                "there is no `Cargo.lock` to say which `{CRATE}` it is: run `cargo fetch` and import again"
            ));
        }
        fn text<'b>(one: &'b toml::Value, key: &str) -> &'b str {
            one.get(key)
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
        }
        let of = all().filter(|one| text(one, "name") == package && one.get("source").is_none());
        // `windows-sys`, or `windows-sys 0.59.0` if there are more.
        let named: Vec<&str> = of
            .filter_map(|one| one.get("dependencies")?.as_array())
            .flatten()
            .filter_map(toml::Value::as_str)
            .filter_map(|dep| {
                let mut words = dep.split(' ');
                (words.next() == Some(CRATE)).then(|| words.next().unwrap_or_default())
            })
            .collect();
        let wanted = wanted.and_then(shiba_pkg::VersionReq::parse);
        let mut fits: Vec<(shiba_pkg::Version, &toml::Value)> = all()
            .filter(|one| text(one, "name") == CRATE)
            .filter(|one| {
                named
                    .iter()
                    .any(|name| name.is_empty() || *name == text(one, "version"))
            })
            // The package that is written names it.
            .filter(|one| {
                let plain = |ch: char| ch.is_ascii_alphanumeric() || ".-+".contains(ch);
                text(one, "version").chars().all(plain)
            })
            .filter_map(|one| Some((shiba_pkg::Version::parse(text(one, "version"))?, one)))
            .filter(|(version, _)| wanted.as_ref().is_none_or(|wanted| wanted.matches(version)))
            .collect();
        fits.sort_by(|a, b| a.0.cmp(&b.0));
        let Some((_, one)) = fits.pop() else {
            return Err(format!(
                "`Cargo.lock` has no `{CRATE}` for it: run `cargo fetch` and import again"
            ));
        };
        Ok((
            text(one, "version").to_string(),
            text(one, "source").to_string(),
        ))
    }

    /// The directory of that version, where Cargo looks first.
    fn place(&self, version: &str, origin: &str) -> Option<PathBuf> {
        let url = origin
            .strip_prefix("registry+")
            .or(Some(origin).filter(|origin| origin.starts_with("sparse+")))?;
        let crates_io = [
            "https://github.com/rust-lang/crates.io-index",
            "sparse+https://index.crates.io/",
        ];
        let mut hosts = if crates_io.contains(&url) {
            vec!["index.crates.io".to_string(), "github.com".to_string()]
        } else {
            vec![host(url)?]
        };
        // The project's own configuration counts more than the user's.
        let homes = [
            Some(self.source.join(".cargo")),
            self.home.map(Path::to_path_buf),
        ];
        let configs: Vec<(PathBuf, toml::Table)> = homes
            .into_iter()
            .flatten()
            .filter_map(|dir| {
                let read = |name| table(&dir.join(name));
                Some((dir.clone(), read("config").or_else(|| read("config.toml"))?))
            })
            .collect();
        let entry = |name: &str| {
            configs
                .iter()
                .find_map(|(dir, config)| Some((dir, config.get("source")?.get(name)?.as_table()?)))
        };
        let mut name = "crates-io".to_string();
        if crates_io.contains(&url) {
            for _ in 0..8 {
                let Some(next) = entry(&name)
                    .and_then(|(_, one)| one.get("replace-with")?.as_str().map(str::to_string))
                else {
                    break;
                };
                name = next;
            }
        }
        if name != "crates-io" {
            let (dir, one) = entry(&name)?;
            let text = |key: &str| one.get(key).and_then(toml::Value::as_str);
            if let Some(vendored) = text("directory") {
                let base = dir.parent()?;
                let all = shiba_pkg::physical(&base.join(vendored)).ok()?;
                // A project may name no place that is not its own.
                if dir.starts_with(self.source) && !all.starts_with(self.source) {
                    return None;
                }
                let names = [CRATE.to_string(), format!("{CRATE}-{version}")];
                return (names.iter()).find_map(|name| is(&all, name, version));
            }
            hosts = vec![host(text("registry")?)?];
        }
        let all = shiba_pkg::physical(&self.home?.join("registry").join("src")).ok()?;
        let mut dirs: Vec<String> = std::fs::read_dir(&all)
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        dirs.sort_unstable();
        hosts.iter().find_map(|host| {
            (dirs.iter())
                .filter(|dir| {
                    let hash = dir
                        .strip_prefix(host.as_str())
                        .and_then(|rest| rest.strip_prefix('-'));
                    hash.is_some_and(|hash| hash.chars().all(|ch| ch.is_ascii_hexdigit()))
                })
                .find_map(|dir| is(&all.join(dir), &format!("{CRATE}-{version}"), version))
        })
    }

    /// Name the package of each version that was read, none as one of `taken`.
    pub fn name(&self, taken: &BTreeSet<String>) -> Vec<Arc<Library>> {
        let found: Vec<Arc<Library>> = self.found.values().flatten().cloned().collect();
        for library in &found {
            let mut name = CRATE.replace('-', "_");
            if found.len() > 1 {
                let version = library
                    .version
                    .replace(|ch: char| !ch.is_ascii_digit(), "_");
                name = format!("{name}_{version}");
            }
            while taken.contains(&name) {
                name.push_str("_decl");
            }
            let _ = library.package.set(name);
        }
        found
    }
}

/// The directory `name` in `all`, if it is that version of the crate and no link.
fn is(all: &Path, name: &str, version: &str) -> Option<PathBuf> {
    let dir = all.join(name);
    if !std::fs::symlink_metadata(&dir).ok()?.is_dir() {
        return None;
    }
    let manifest = table(&dir.join("Cargo.toml"))?;
    let package = manifest.get("package")?;
    let same =
        |key: &str, value: &str| package.get(key).and_then(toml::Value::as_str) == Some(value);
    (same("name", CRATE) && same("version", version)).then_some(dir)
}

fn table(file: &Path) -> Option<toml::Table> {
    let about = std::fs::metadata(file).ok()?;
    if !about.is_file() || about.len() > FILE {
        return None;
    }
    shiba_pkg::files::read_to_string(file).ok()?.parse().ok()
}

/// The host of a registry's address, as Cargo names its directory.
fn host(url: &str) -> Option<String> {
    let rest = url.trim_start_matches("sparse+").split_once("://")?.1;
    let host = rest.split(['/', ':']).next()?.rsplit('@').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use crate::{import, Imported, Options};

    const LOCK: &str = "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"windows-sys\",\n]\n\
        [[package]]\nname = \"windows-sys\"\nversion = \"0.61.2\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

    const FOUNDATION: &str = r#"
windows_link::link!("kernel32.dll" "system" fn CloseHandle(hobject : HANDLE) -> windows_sys::core::BOOL);
windows_link::link!("kernel32.dll" "system" fn GetLastError() -> WIN32_ERROR);
windows_link::link!("kernel32.dll" "system" fn ExitProcess(code : u32) -> !);
pub type DONE = Option<unsafe extern "system" fn(a: u32) -> ()>;
pub type HANDLE = *mut core::ffi::c_void;
pub type WIN32_ERROR = u32;
pub const ERROR_SUCCESS: WIN32_ERROR = 0u32;
pub const INVALID_HANDLE_VALUE: HANDLE = -1i32 as _;
pub const E_FAIL: windows_sys::core::HRESULT = 0x80004005_u32 as _;
pub const NOT_USED: u32 = 7u32;
pub const NotTheSame: u32 = 8u32;
pub const NOT_THE_SAME: u32 = 9u32;
"#;

    const IO: &str = r#"
#[cfg(feature = "Win32_System_IO")]
windows_link::link!("user32.dll" "system" fn PostIt(at : *mut OVERLAPPED, how : HOW) -> u32);
windows_link::link!("user32.dll" "system" fn TakeIt(at : OVERLAPPED));
windows_link::link!("user32.dll" "C" fn PrintIt(at : u32, ...));
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub Anonymous: OVERLAPPED_0,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub union OVERLAPPED_0 {
    pub Pointer: *mut core::ffi::c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub struct HOW {
    pub cbSize: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
pub struct HOW {
    pub cbSize: u32,
    pub Next: *mut HOW,
}
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86_64")]
pub struct HOW {
    pub cbSize: u64,
    pub Type: super::super::Foundation::HANDLE,
    pub lpfn: Option<unsafe extern "system" fn(a: u32) -> i32>,
}
#[repr(C, packed(4))]
pub struct TIGHT {
    pub a: u64,
}
pub const IID_It: windows_sys::core::GUID = windows_sys::core::GUID::from_u128(0x00000001_0002_0003_0405_060708090a0b);
pub const NAME: windows_sys::core::PCWSTR = windows_sys::core::w!("a");
"#;

    const CORE: &str = "pub type BOOL = i32;\npub type HRESULT = i32;\npub type PCWSTR = *const u16;\n\
        #[repr(C)]\n#[derive(Clone, Copy)]\npub struct GUID { pub data1: u32, pub data2: u16, pub data3: u16, pub data4: [u8; 8] }\n";

    fn put(root: &Path, file: &str, text: &str) {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn put_crate(at: &Path) {
        put(
            at,
            "Cargo.toml",
            "[package]\nname = \"windows-sys\"\nversion = \"0.61.2\"\n",
        );
        put(
            at,
            "license-mit",
            "MIT License\n\nCopyright (c) Microsoft Corporation.\n",
        );
        put(at, "src/core/mod.rs", CORE);
        put(at, "src/Windows/mod.rs", "pub mod Win32;\n");
        put(
            at,
            "src/Windows/Win32/mod.rs",
            "pub mod Foundation;\npub mod System;\n",
        );
        put(at, "src/Windows/Win32/Foundation/mod.rs", FOUNDATION);
        put(at, "src/Windows/Win32/System/mod.rs", "pub mod IO;\n");
        put(at, "src/Windows/Win32/System/IO/mod.rs", IO);
    }

    const CACHED: &str = "home/registry/src/index.crates.io-1949cf8c6b5b557f/windows-sys-0.61.2";

    fn project(root: &Path, code: &str) {
        let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nwindows-sys = \"0.61\"\n";
        put(root, "rs/Cargo.toml", manifest);
        put(root, "rs/Cargo.lock", LOCK);
        put(root, "rs/src/main.rs", code);
    }

    fn run(root: &Path) -> Imported {
        let root = shiba_pkg::physical(root).unwrap();
        let options = Options {
            members: Vec::new(),
            shibac: "0.2.4".to_string(),
            bundled: Vec::new(),
            with: Vec::new(),
            copy_assets: false,
            stand_ins: std::collections::BTreeMap::new(),
            done: Vec::new(),
            dest: root.join("out"),
            cargo_home: Some(root.join("home")),
            macros: None,
            builds: None,
        };
        import(&root.join("rs"), &options).unwrap()
    }

    fn file(imported: &Imported, path: &str) -> Option<String> {
        let mut all = imported.files.iter();
        let found = all.find(|file| file.path == Path::new(path))?;
        Some(String::from_utf8(found.contents.clone()).unwrap())
    }

    fn told(imported: &Imported) -> Vec<String> {
        let all = imported.findings.iter();
        all.map(|one| format!("{}:{} {}", one.file.display(), one.line, one.text))
            .collect()
    }

    const CODE: &str = "use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};\n\
        use windows_sys::Win32::System::IO::*;\n\
        use windows_sys::Win32::{Foundation, System::IO as io};\n\
        fn main() {\n    let h: HANDLE = INVALID_HANDLE_VALUE;\n    unsafe {\n        CloseHandle(h);\n        \
        let how = HOW::default();\n        PostIt(std::ptr::null_mut(), how);\n        \
        println!(\"{} {}\", Foundation::GetLastError(), how.cbSize);\n        io::PrintIt(1);\n    }\n    \
        let _ = (IID_It, windows_sys::w!(\"a)\"), Foundation::E_FAIL, Foundation::NotTheSame, Foundation::NOT_THE_SAME);\n    let _: Foundation::DONE = None;\n    \
        unsafe { Foundation::ExitProcess(0) }\n}\n";

    #[test]
    fn what_is_used_becomes_a_package() {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path(), CODE);
        put_crate(&dir.path().join(CACHED));
        let made = run(dir.path());
        let main = file(&made, "src/main.shiba").unwrap();
        for wanted in [
            "windows_sys::win32::foundation::{close_handle, HANDLE, INVALID_HANDLE_VALUE}",
            "windows_sys::win32::system::io::*",
            "system::io as io",
            "close_handle(h)",
            "post_it(",
            "foundation::get_last_error()",
            "how.cb_size",
            "IID_IT",
            "foundation::NOT_THE_SAME_2",
            "foundation::NOT_THE_SAME,",
            "static TEXT: [u16; 3] = [97, 41, 0]",
        ] {
            assert!(main.contains(wanted), "no `{wanted}` in {main}");
        }
        let lib = file(&made, "windows_sys/src/lib.shiba").unwrap();
        for wanted in [
            "Copyright (c) Microsoft Corporation.",
            "#[export(name = \"CloseHandle\")]",
            "fn close_handle(hobject: crate::win32::foundation::HANDLE) -> crate::core::BOOL",
            "pub const INVALID_HANDLE_VALUE: crate::win32::foundation::HANDLE = -1isize as usize as ",
            "pub const E_FAIL: crate::core::HRESULT = 0x80004005_u32 as crate::core::HRESULT",
            // A pointer to what has no form can be passed on.
            "fn post_it(at: *mut u8, how: crate::win32::system::io::HOW) -> u32",
            "#[cfg(target_arch = \"aarch64\")]",
            "#[cfg(target_arch = \"x86_64\")]",
            "#[repr(packed)]",
            "pub type_: crate::win32::foundation::HANDLE",
            "pub lpfn: Option<fn(u32) -> i32>",
            "fn exit_process(code: u32) -> !",
            "pub type DONE = Option<fn(u32)>",
            "pub const NOT_THE_SAME: u32 = 9",
            "pub const NOT_THE_SAME_2: u32 = 8",
            "pub next: *mut crate::win32::system::io::HOW",
            "data1: 0x00000001, data2: 0x0002, data3: 0x0003, data4: [4, 5, 6, 7, 8, 9, 10, 11]",
        ] {
            assert!(lib.contains(wanted), "no `{wanted}` in {lib}");
        }
        assert!(
            !lib.contains("NOT_USED") && !lib.contains("u16,\n    pub cb"),
            "{lib}"
        );
        let link = file(&made, "windows_sys/csrc/link.c").unwrap();
        assert!(
            link.contains("\"user32.lib\"") && !link.contains("kernel32"),
            "{link}"
        );
        let manifest = file(&made, "shiba.toml").unwrap();
        assert!(
            manifest.contains("windows_sys = { path = \"windows_sys\""),
            "{manifest}"
        );
        let told = told(&made);
        assert!(
            told.iter()
                .any(|one| one.starts_with("src/main.rs:11 `Win32::System::IO::PrintIt`")),
            "{told:?}"
        );
    }

    #[test]
    fn features_name_only_what_has_them() {
        let dir = tempfile::tempdir().unwrap();
        let code =
            "pub fn code() -> u32 { unsafe { windows_sys::Win32::Foundation::GetLastError() } }\n";
        project(dir.path(), "fn main() { app::code(); }\n");
        put(dir.path(), "rs/src/lib.rs", code);
        let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
            [features]\nfast = []\nio = [\"windows-sys/Win32_System_IO\", \"fast\"]\n\
            [target.\"cfg(windows)\".dependencies]\nwindows-sys = \"0.61\"\n";
        put(dir.path(), "rs/Cargo.toml", manifest);
        put_crate(&dir.path().join(CACHED));
        let made = run(dir.path());
        let text = file(&made, "app/shiba.toml").unwrap();
        for wanted in ["windows_sys = {", "\"fast\" = []", "\"io\" = [\"fast\"]"] {
            assert!(text.contains(wanted), "no `{wanted}` in {text}");
        }
        let told = told(&made);
        assert!(!told.iter().any(|one| one.contains("turns on")), "{told:?}");
    }

    #[test]
    fn an_odd_version_is_none() {
        for odd in [
            "0.61.2+a\\nfn main() {}",
            "0.61.2-a\\\"b",
            "0.61.2+a\\u001b",
        ] {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path(), CODE);
            put(dir.path(), "rs/Cargo.lock", &LOCK.replace("0.61.2", odd));
            put_crate(&dir.path().join(CACHED));
            let made = run(dir.path());
            assert!(file(&made, "windows_sys/src/lib.shiba").is_none());
            let told = told(&made);
            let why = "`Cargo.lock` has no `windows-sys` for it";
            assert!(told.iter().any(|one| one.contains(why)), "{told:?}");
        }
    }

    #[test]
    fn what_has_no_form_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let code = "use windows_sys::Win32::System::IO::{NAME, OVERLAPPED, OVERLAPPED_0, TIGHT, TakeIt, Missing};\n\
            fn main() {\n    let _ = (NAME, size_of::<OVERLAPPED>(), size_of::<OVERLAPPED_0>(), size_of::<TIGHT>());\n}\n";
        project(dir.path(), code);
        put_crate(&dir.path().join(CACHED));
        let made = run(dir.path());
        let told = told(&made);
        for (name, why) in [
            ("NAME", "a constant pointer to a string"),
            ("OVERLAPPED", "it needs `OVERLAPPED_0`: a union"),
            ("OVERLAPPED_0", "a union"),
            ("TIGHT", "shiba has no `repr(C,packed(4))`"),
            (
                "TakeIt",
                "it needs `OVERLAPPED`: it needs `OVERLAPPED_0`: a union",
            ),
            ("Missing", "`windows-sys` 0.61.2 has no such item"),
        ] {
            let wanted =
                format!("`Win32::System::IO::{name}` of `windows-sys` has no form in shiba: {why}");
            assert!(
                told.iter().any(|one| one.ends_with(&wanted)),
                "no `{wanted}` in {told:?}"
            );
        }
        assert!(file(&made, "windows_sys/src/lib.shiba").is_none());
    }

    #[test]
    fn it_is_read_where_cargo_looks() {
        // Not there, or no lock file: nothing is guessed.
        let dir = tempfile::tempdir().unwrap();
        project(dir.path(), CODE);
        let missing = |made: &Imported| {
            assert!(file(made, "windows_sys/src/lib.shiba").is_none());
            let told = told(made);
            assert!(
                told.iter().any(|one| one.contains("cargo fetch")),
                "{told:?}"
            );
        };
        missing(&run(dir.path()));
        put_crate(&dir.path().join(CACHED.replace("0.61.2", "0.60.0")));
        missing(&run(dir.path()));
        // The project's own copy counts, and nothing beside it.
        let config =
            "[source.crates-io]\nreplace-with = \"mine\"\n[source.mine]\ndirectory = \"DIR\"\n";
        put(
            dir.path(),
            "rs/.cargo/config.toml",
            &config.replace("DIR", "vendor"),
        );
        put_crate(&dir.path().join("rs/vendor/windows-sys"));
        assert!(file(&run(dir.path()), "windows_sys/src/lib.shiba").is_some());
        put(
            dir.path(),
            "rs/.cargo/config.toml",
            &config.replace("DIR", "../beside"),
        );
        put_crate(&dir.path().join("beside/windows-sys"));
        missing(&run(dir.path()));
        fs::remove_file(dir.path().join("rs/.cargo/config.toml")).unwrap();
        put_crate(&dir.path().join(CACHED));
        assert!(file(&run(dir.path()), "windows_sys/src/lib.shiba").is_some());
        fs::remove_file(dir.path().join("rs/Cargo.lock")).unwrap();
        missing(&run(dir.path()));
    }

    fn main_of(code: &str) -> (String, Vec<String>, bool) {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path(), code);
        put_crate(&dir.path().join(CACHED));
        let made = run(dir.path());
        let written = file(&made, "windows_sys/src/lib.shiba").is_some();
        (file(&made, "src/main.shiba").unwrap(), told(&made), written)
    }

    #[test]
    fn a_new_name_is_of_nothing_else() {
        // Each of these would take the call of `CloseHandle`.
        for code in [
            "use windows_sys::Win32::Foundation::*;\nfn close_handle() { CloseHandle(1) }\nfn main() { close_handle() }\n",
            "use windows_sys::Win32::Foundation::CloseHandle;\nfn main() { let close_handle = 3; CloseHandle(1); g(close_handle) }\n",
            "mod sys { pub use windows_sys::Win32::Foundation::*; pub fn close_handle() {} }\nfn main() { sys::CloseHandle(1) }\n",
        ] {
            let (main, _, _) = main_of(code);
            assert!(main.contains("close_handle_2(1)"), "{main}");
        }
        let (main, _, _) = main_of(
            "use windows_sys::Win32::Foundation::*;\nmod a { use std::x::CloseHandle; }\n\
             mod b { use super::c::*; fn f() { CloseHandle::g() } }\nmod c;\nfn main() {}\n",
        );
        assert!(main.contains("CloseHandle::g()"), "{main}");
    }

    #[test]
    fn a_new_module_name_is_of_nothing_else() {
        let (main, _, _) = main_of(
            "use windows_sys::Win32::*;\nmod foundation { pub fn close_handle() {} }\n\
             fn main() { Foundation::CloseHandle(1); foundation::close_handle() }\n",
        );
        assert!(main.contains("foundation_2::close_handle_2(1)"), "{main}");
        assert!(main.contains(" foundation::close_handle()"), "{main}");
        // One that nothing is used of is there for its `use`.
        let (_, _, written) = main_of("use windows_sys::Win32::Foundation::*;\nfn main() {}\n");
        assert!(written);
    }

    #[test]
    fn other_packages_of_the_project_bring_them_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n[dependencies]\n{deps}")
        };
        put(
            root,
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"sys\"]\n",
        );
        let lock = LOCK.replace("name = \"app\"", "name = \"sys\"");
        assert_ne!(lock, LOCK);
        put(root, "rs/Cargo.lock", &lock);
        put(
            root,
            "rs/sys/Cargo.toml",
            &package("sys", "windows-sys = \"0.61\"\n"),
        );
        put(root, "rs/sys/src/lib.rs", "pub use windows_sys::Win32::Foundation::*;\npub use windows_sys::Win32::Foundation as f;\n");
        put(
            root,
            "rs/mid/Cargo.toml",
            &package("mid", "sys = { path = \"../sys\" }\n"),
        );
        put(
            root,
            "rs/mid/src/lib.rs",
            "pub use sys::CloseHandle;\npub use sys;\n",
        );
        put(
            root,
            "rs/app/Cargo.toml",
            &package(
                "app",
                "low = { path = \"../sys\", package = \"sys\" }\nmid = { path = \"../mid\" }\n",
            ),
        );
        put(
            root,
            "rs/app/src/main.rs",
            "use low::*;\nfn get_last_error() { GetLastError(); }\n\
             fn main() { low::CloseHandle(1); mid::CloseHandle(2); mid::sys::CloseHandle(3); low::f::CloseHandle(4); }\n",
        );
        put_crate(&root.join(CACHED));
        let made = run(root);
        let main = file(&made, "app/src/main.shiba").unwrap();
        assert!(
            main.contains("        get_last_error_2()") || main.contains("    get_last_error_2()"),
            "{main}"
        );
        assert!(
            !main.contains("CloseHandle") && main.matches("::close_handle(").count() == 4,
            "{main}"
        );
        let mid = file(&made, "mid/src/lib.shiba").unwrap();
        assert!(mid.contains("pub use sys::close_handle"), "{mid}");
        let lib = file(&made, "windows_sys/src/lib.shiba").unwrap();
        assert!(lib.contains("fn get_last_error_2()"), "{lib}");
        let manifest = |path: &str| file(&made, path).unwrap().contains("windows_sys");
        assert!(manifest("sys/shiba.toml") && !manifest("app/shiba.toml"));
    }

    #[test]
    fn strings_end_where_they_end() {
        let code =
            "use windows_sys::w;\nfn main() {\n    a(w!(r\"C:\\dir\\\"));\n    b('\"', 1);\n    \
            a(w!(r#\"x\"y\"#));\n    a(w!(\"\\\")\"));\n}\n";
        let (main, _, _) = main_of(code);
        assert!(
            main.contains("[67, 58, 92, 100, 105, 114, 92, 0]"),
            "{main}"
        );
        assert!(main.contains("b('\"', 1)"), "{main}");
        assert!(main.contains("[120, 34, 121, 0]"), "{main}");
        assert!(main.contains("[34, 41, 0]"), "{main}");
    }

    #[test]
    fn names_are_looked_up_as_rust_does() {
        let glob = "use windows_sys::Win32::Foundation::*;\n";
        for (code, wanted) in [
            // A `use`, or an item, hides what a glob brings.
            (format!("use a::CloseHandle;\n{glob}fn main() {{ CloseHandle(1) }}\n"), "CloseHandle(1)"),
            (format!("{glob}fn CloseHandle() {{}}\nfn main() {{ CloseHandle() }}\n"), "CloseHandle()"),
            // Of another scope.
            (
                "fn a() { use windows_sys::Win32::Foundation::CloseHandle; CloseHandle(1) }\n\
                 struct CloseHandle(i32);\nfn main() { CloseHandle(2) }\n".to_string(),
                "CloseHandle(2)",
            ),
            (
                "mod a { use windows_sys::Win32::Foundation::*; }\n\
                 mod b { pub struct CloseHandle(i32); pub fn f() { CloseHandle(3) } }\nfn main() {}\n".to_string(),
                "CloseHandle(3)",
            ),
            (
                "use a::CloseHandle;\nfn a() { use windows_sys::Win32::Foundation::CloseHandle; CloseHandle(1) }\n\
                 fn main() { CloseHandle::new(4) }\n".to_string(),
                "CloseHandle::new(4)",
            ),
            // Seen from there.
            (format!("{glob}fn main() {{ {{ CloseHandle(5) }} }}\n"), "close_handle(5)"),
            (
                format!("{glob}mod b {{ use super::*; pub fn f() {{ CloseHandle(6) }} }}\nfn main() {{}}\n"),
                "close_handle(6)",
            ),
            (
                format!("{glob}mod b {{ pub fn f() {{ super::CloseHandle(7) }} }}\nfn main() {{}}\n"),
                "super::close_handle(7)",
            ),
            (
                "fn main() { use Win32::Foundation as f; use windows_sys::Win32; f::CloseHandle(8) }\n"
                    .to_string(),
                "f::close_handle(8)",
            ),
            ("fn main() { ::windows_sys::Win32::Foundation::CloseHandle(9) }\n".to_string(),
                "windows_sys::win32::foundation::close_handle(9)"),
            // By way of the project's modules.
            (
                "mod win { pub use windows_sys::Win32::Foundation::*; }\nuse win::*;\n\
                 fn main() { CloseHandle(10) }\n".to_string(),
                "close_handle(10)",
            ),
            (
                format!("{glob}mod b {{ mod c {{ use super::super::*; fn f() {{ CloseHandle(11) }} }} }}\nfn main() {{}}\n"),
                "close_handle(11)",
            ),
            // What only has the same name.
            (
                "use windows_sys::Win32::Foundation::CloseHandle;\nenum Op { CloseHandle }\n\
                 impl Op { fn CloseHandle(&self) {} }\n\
                 fn main() { CloseHandle(12); Op::CloseHandle.CloseHandle() }\n".to_string(),
                "Op::CloseHandle.CloseHandle()",
            ),
            // No end.
            ("use a::b; use b::a;\nfn main() { a::CloseHandle(1) }\n".to_string(), "a::CloseHandle(1)"),
        ] {
            let (main, _, _) = main_of(&code);
            assert!(main.contains(wanted), "no `{wanted}` in {main}");
        }
        let globs: String = (0..40).map(|n| format!("use m{n}::*;\n")).collect();
        let (main, _, _) = main_of(&format!("{globs}{glob}fn main() {{ CloseHandle(13) }}\n"));
        assert!(main.contains("close_handle(13)"), "{main}");
        for ty in ["HANDLE", "&HANDLE", "&'static mut HANDLE"] {
            let (_, _, written) = main_of(&format!("{glob}fn main() {{ let h: {ty} = f(); }}\n"));
            assert!(written, "{ty}");
        }
        // A type of a variable, a module of another case, and `.await`.
        let code = "use windows_sys::Win32::Foundation::*;\nuse std::io;\nuse windows_sys::Win32::System::*;\n\
            fn main() { let h: HANDLE = f(); io::stdin(); }\nasync fn g() -> u32 { h().await + 1 }\n";
        let (main, told, written) = main_of(code);
        assert!(written && !main.contains("await_"), "{main}");
        assert!(told.iter().all(|one| !one.contains("stdin")), "{told:?}");
    }

    #[test]
    fn a_module_may_bring_them_in_for_the_others() {
        let user = |head: &str| {
            format!("{head}\npub fn f() {{ let r: OVERLAPPED = g(); GetLastError(); CloseHandle(NotTheSame) }}\n")
        };
        for (win, head) in [
            ("pub use windows_sys::Win32::Foundation::*;\n", "use crate::win::*;"),
            ("pub use windows_sys::Win32::Foundation::*;\n", "use super::win::{CloseHandle, GetLastError, NotTheSame};"),
            (
                "pub use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, NotTheSame};\n",
                "use crate::win::{CloseHandle, GetLastError, NotTheSame};",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path(), "mod user;\nmod win;\nuse win::GetLastError;\nfn main() { user::f(); GetLastError(); }\n");
            put(dir.path(), "rs/src/win.rs", win);
            put(dir.path(), "rs/src/user.rs", &user(head));
            put_crate(&dir.path().join(CACHED));
            let made = run(dir.path());
            let text = file(&made, "src/user.shiba").unwrap();
            assert!(text.contains("close_handle(NOT_THE_SAME_2)") && !text.contains("GetLastError"), "{text}");
            let main = file(&made, "src/main.shiba").unwrap();
            assert!(!main.contains("GetLastError"), "{main}");
            let lib = file(&made, "windows_sys/src/lib.shiba").unwrap();
            assert!(lib.contains("fn get_last_error") && lib.contains("NOT_THE_SAME_2"), "{lib}");
        }
    }

    #[test]
    fn endless_sources_are_left() {
        let of = |text: String| format!("pub type HANDLE = {text};");
        for text in [
            of("*mut ".repeat(100_000) + "u8"),
            of("(".repeat(100_000) + "u8" + &")".repeat(100_000)),
            of("fn() -> ".repeat(50_000) + "u8"),
            format!(
                "#[cfg({}windows{})] pub type HANDLE = u32;",
                "not(".repeat(20_000),
                ")".repeat(20_000)
            ),
            format!(
                "pub const INVALID_HANDLE_VALUE: u32 = {}1;",
                "!".repeat(100_000)
            ),
            (0..20_000).fold("pub type HANDLE = A0;".to_string(), |all, n| {
                all + &format!("pub type A{n} = A{};", n + 1)
            }),
        ] {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path(), CODE);
            put_crate(&dir.path().join(CACHED));
            put(
                &dir.path().join(CACHED),
                "src/Windows/Win32/Foundation/mod.rs",
                &text,
            );
            assert!(!told(&run(dir.path())).is_empty());
        }
    }

    #[test]
    fn odd_sources_do_no_harm() {
        for text in [
            "",
            "\u{0}",
            "pub type HANDLE = HANDLE;",
            "pub type HANDLE = [HANDLE; 2];",
            "pub struct HANDLE(u32);",
            "#[repr(C)] pub struct HANDLE { pub a: HANDLE }",
            "windows_link::link!();",
            "windows_link::link!(\"\\\"]\" \"system\" fn CloseHandle());",
            "#[cfg(odd)] pub type HANDLE = u32;",
        ] {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path(), CODE);
            put_crate(&dir.path().join(CACHED));
            put(
                &dir.path().join(CACHED),
                "src/Windows/Win32/Foundation/mod.rs",
                text,
            );
            let made = run(dir.path());
            assert!(!told(&made).is_empty(), "{text}");
        }
    }
}
