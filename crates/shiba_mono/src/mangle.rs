//! Symbol mangling.

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;
use shiba_ast::Lit;
use shiba_hir::DefId;
use shiba_typeck::GlobalCtxt;
use shiba_types::{Substs, Ty};

/// The symbol `def` instantiated at `substs` is emitted under: `_S`, the
/// package name, the `::` path and a hash of the type arguments.
pub fn symbol(ctxt: &GlobalCtxt<'_>, package: &str, def: DefId, substs: &Substs) -> String {
    if let Some(name) = raw_name(ctxt, def) {
        return name;
    }
    symbol_hashed(ctxt, package, def, &hash(ctxt, substs))
}

/// [`symbol`], given the [`hash`] of the type arguments.
pub fn symbol_hashed(ctxt: &GlobalCtxt<'_>, package: &str, def: DefId, hash: &str) -> String {
    if let Some(name) = raw_name(ctxt, def) {
        return name;
    }
    let path = path(ctxt, def);
    match impl_key(ctxt, def) {
        Some(key) => format!("_S{package}::{path}::{}", hash_text(&(key + hash))),
        None => format!("_S{package}::{path}::{hash}"),
    }
}

/// Whether `name` is one this module makes, `_S<package>::…`. A name a program gives may start
/// with `_S` too, and the entry point has no `::`.
#[must_use]
pub fn is_mangled(name: &str) -> bool {
    name.starts_with("_S") && name.contains("::")
}

/// What tells apart two impls that [`path`] spells alike (`Say for W<a::X>` and
/// `Say for W<b::X>`), if `def` is in one whose self type names a definition.
fn impl_key(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<String> {
    let mut key = None;
    let mut current = Some(def);
    while let Some(id) = current {
        let data = ctxt.pkg().def(id);
        if data.is_anonymous() && data.kind != shiba_hir::DefKind::Closure {
            if let Some(ty) = ctxt.type_of(id).filter(|&ty| has_def(ctxt, ty)) {
                key.get_or_insert_with(String::new)
                    .push_str(&type_key(ctxt, ty));
            }
        }
        current = data.parent;
    }
    key
}

/// The symbol of one generated item, such as drop glue or a vtable.
#[must_use]
pub fn generated(package: &str, kind: &str, key: &str) -> String {
    format!("_S{package}::{{{kind}}}::{hash}", hash = hash_text(key))
}

/// A vtable's symbol. A closure's names the closure
/// (`…::f::{closure#0}::{vtable}::<hash>`, its call shim `…::call`), so a
/// profile or a crash reads where it came from.
#[must_use]
pub fn vtable(package: &str, key: &str) -> String {
    let closure = key
        .strip_prefix("{closure}#")
        .and_then(|rest| rest.split_once('<'))
        .map(|(path, _)| path);
    match closure {
        Some(path) => format!("_S{package}::{path}::{{vtable}}::{}", hash_text(key)),
        None => generated(package, "vtable", key),
    }
}

/// The name an exported or `extern "c"` function is emitted under, if it has
/// one of its own; a foreign static has too.
///
/// A test build's own `main` has none that clashes with the C runtime's.
pub fn raw_name(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<String> {
    own_name(ctxt, def).filter(|name| name != "main" || !ctxt.pkg().is_tested_main(def))
}

fn own_name(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<String> {
    let data = ctxt.pkg().def(def);
    for attr in &data.attrs {
        if attr.name.name.as_str() != "export" {
            continue;
        }
        for arg in &attr.args {
            if let Some(Lit::Str(text) | Lit::RawStr(text)) = &arg.value {
                return Some(text.clone());
            }
        }
    }
    if data
        .attrs
        .iter()
        .any(|attr| attr.name.name.as_str() == "unsafe_no_mangle")
        || data.kind == shiba_hir::DefKind::ExternStatic
        || ctxt.fn_sig(def).is_some_and(|sig| sig.abi.is_some())
    {
        return Some(data.name.as_str().to_string());
    }
    None
}

/// What the runtime reads to know how a panic unwinds (`thread.c`); its own are weak zeros.
pub const PANIC_FLAGS: [&str; 2] = ["shiba_rt_panic_unwinds", "shiba_rt_dwarf_frames"];

/// Whether a panic must not unwind out of `def`: a user `extern "c"`
/// function, which foreign code may call (`std`'s are called by the runtime's
/// catch points, which a panic may reach).
pub fn cannot_unwind(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    ctxt.fn_sig(def)
        .and_then(|sig| sig.abi)
        .is_some_and(|abi| abi.as_str().eq_ignore_ascii_case("c"))
        && !shiba_typeck::in_std(ctxt, def)
}

/// The `::` path of `def`, from its root module down.
pub fn path(ctxt: &GlobalCtxt<'_>, def: DefId) -> String {
    let pkg = ctxt.pkg();
    let mut parts: Vec<String> = Vec::new();
    let mut current = Some(def);
    while let Some(id) = current {
        let data = pkg.def(id);
        if data.is_anonymous() {
            if let Some(name) = anonymous(ctxt, id) {
                parts.push(name);
            }
        } else {
            let name = data.name.as_str();
            parts.push(match earlier_of_name(ctxt, id) {
                0 => name.to_string(),
                nth => format!("{name}#{nth}"),
            });
        }
        current = data.parent;
    }
    parts.reverse();
    parts.join("::")
}

/// How many items of `def`'s name come before it in the body it is in: two blocks
/// of one function may each have a `fn g`.
fn earlier_of_name(ctxt: &GlobalCtxt<'_>, def: DefId) -> usize {
    use shiba_hir::DefKind;
    let pkg = ctxt.pkg();
    let data = pkg.def(def);
    let item = |kind| matches!(kind, DefKind::Fn | DefKind::Const | DefKind::Static);
    let Some(parent) = data.parent.filter(|_| item(data.kind)) else {
        return 0;
    };
    // The names of a module's own items differ.
    if pkg.def(parent).kind == DefKind::Mod {
        return 0;
    }
    (pkg.children(parent).iter())
        .take_while(|&&kid| kid != def)
        .filter(|&&kid| item(pkg.def(kid).kind) && pkg.def(kid).name == data.name)
        .count()
}

/// How a definition with no name of its own is spelled in a path: an impl
/// block by its self type, and the trait it implements when it has one. Two
/// impls in one module hold methods of the same name (`Display for i32` and
/// `Debug for i32` both have `fmt`), so dropping the impl would collide.
fn anonymous(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<String> {
    if ctxt.pkg().def(def).kind == shiba_hir::DefKind::Closure {
        // Its place among its parent's closures, which only the parent's
        // body moves, so per-unit objects keep their names.
        let pkg = ctxt.pkg();
        let nth = pkg.def(def).parent.map_or(0, |parent| {
            pkg.children(parent)
                .iter()
                .filter(|&&kid| pkg.def(kid).kind == shiba_hir::DefKind::Closure)
                .take_while(|&&kid| kid != def)
                .count()
        });
        return Some(format!("{{closure#{nth}}}"));
    }
    let self_ty = ctxt.type_of(def)?;
    let ty = self_ty.display(ctxt.tcx());
    Some(match ctxt.impl_trait_ref(def) {
        Some(trait_ref) => {
            // `PartialEq<&i32> for i32` and `PartialEq<i32> for i32` differ only here.
            let args: Vec<String> = trait_ref
                .substs
                .tys()
                .map(|arg| type_key(ctxt, arg))
                .collect();
            let args = if args.is_empty() {
                String::new()
            } else {
                format!("<{}>", args.join(", "))
            };
            format!("{{{}{args} for {ty}}}", path(ctxt, trait_ref.trait_))
        }
        None => format!("{{impl {ty}}}"),
    })
}

/// The 16 hex digits that stand for one set of type arguments. Regions are left
/// out: codegen treats every lifetime alike, and `impl Drop for P<'_>` has none
/// where `P` has one.
pub fn hash(ctxt: &GlobalCtxt<'_>, substs: &Substs) -> String {
    let mut text = String::new();
    for ty in substs.tys() {
        text.push(',');
        text.push_str(&type_key(ctxt, ty));
    }
    hash_text(&text)
}

/// The text a type is told apart by in a symbol. A closure prints as
/// `{closure}`, and a fn item and an `Adt` print their bare names, so a type
/// that holds any adds each one's path, and so does a `dyn`: stable across builds,
/// unlike the interned index. Two packages may name a type or a trait `Error`.
pub fn type_key(ctxt: &GlobalCtxt<'_>, ty: Ty) -> String {
    let mut shown = ty.display(ctxt.tcx()).to_string();
    if has_def(ctxt, ty) {
        def_keys(ctxt, ty, &mut shown);
    }
    shown
}

fn def_keys(ctxt: &GlobalCtxt<'_>, ty: Ty, out: &mut String) {
    match ctxt.tcx().kind(ty) {
        shiba_types::TyKind::Closure(def, substs) | shiba_types::TyKind::FnDef(def, substs) => {
            out.push_str(&format!("#{}<{}>", path(ctxt, def), hash(ctxt, &substs)));
            if let Some(key) = impl_key(ctxt, def) {
                out.push_str(&format!("#{}", hash_text(&key)));
            }
            return;
        }
        shiba_types::TyKind::Adt(def, _) => {
            out.push_str(&format!("#{}", path(ctxt, def)));
        }
        shiba_types::TyKind::Dyn(traits, ..) => {
            for one in traits {
                out.push_str(&format!("#{}", path(ctxt, one.trait_)));
            }
        }
        _ => {}
    }
    for inner in ty.walk(ctxt.tcx()) {
        def_keys(ctxt, inner, out);
    }
}

fn has_def(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    matches!(
        ctxt.tcx().kind(ty),
        shiba_types::TyKind::Closure(..)
            | shiba_types::TyKind::FnDef(..)
            | shiba_types::TyKind::Adt(..)
            | shiba_types::TyKind::Dyn(..)
    ) || ty.walk(ctxt.tcx()).any(|inner| has_def(ctxt, inner))
}

fn hash_text(text: &str) -> String {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}
