//! `#[export]` signatures may only use C-compatible types (E0601), and only
//! `std` declares `shiba-intrinsic` functions (E0745). Two items may not have one plain
//! name (E0404).

use rustc_hash::FxHashMap;
use shiba_ast::Lit;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, DefKind, ExprKind, HirExpr, HirId};
use shiba_types::{Folder, Ty, TyCtxt, TyKind};

use crate::global::{GlobalCtxt, Scope};
use crate::impls::Erase;
use crate::infer::TypeckResults;

/// Report every `#[export]` function whose signature has a type C cannot see.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    for (id, _) in scope.defs(ctxt.pkg()) {
        check_def(ctxt, id, sink);
    }
}

/// [`check`] for one definition.
pub(crate) fn check_def(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let data = ctxt.pkg().def(id);
    if is_intrinsic(ctxt, id) && !in_std(ctxt, id) {
        sink.emit(Diagnostic::error(
            codes::E0745,
            data.span,
            "only `std` may declare a `shiba-intrinsic` function",
        ));
    }
    let marked = |name: &str| data.attrs.iter().any(|a| a.name.name.as_str() == name);
    if (marked("export") || marked("unsafe_no_mangle")) && instantiated(ctxt, id) {
        let what = if of_trait(ctxt, id) {
            "a trait's own method"
        } else {
            "a generic function"
        };
        sink.emit(if marked("export") {
            Diagnostic::error(
                codes::E0601,
                data.span,
                format!("{what} cannot cross an `#[export]` boundary"),
            )
        } else {
            Diagnostic::warning(
                codes::W0012,
                data.span,
                format!("`#[unsafe_no_mangle]` has no effect on {what}"),
            )
        });
        return;
    }
    if data.kind != DefKind::Fn || !marked("export") {
        return;
    }
    let Some(sig) = ctxt.fn_sig(id) else {
        return;
    };
    for &ty in sig.inputs.iter().chain([&sig.output]) {
        if !is_ffi_safe(ctxt, ty) {
            sink.emit(Diagnostic::error(
                codes::E0601,
                data.span,
                format!(
                    "`{}` cannot cross an `#[export]` boundary",
                    ty.display(ctxt.tcx())
                ),
            ));
        }
    }
}

/// The name `def` is emitted under, if it has one of its own: a foreign item's, or the one
/// `#[export]` or `#[unsafe_no_mangle]` gives. As in Rust, `extern "c"` alone gives none, and
/// neither attribute names a function that is emitted once for each type.
pub fn raw_name(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<String> {
    let data = ctxt.pkg().def(def);
    let mut plain =
        matches!(data.kind, DefKind::ExternFn | DefKind::ExternStatic) || is_intrinsic(ctxt, def);
    let mut name = None;
    for attr in &data.attrs {
        match attr.name.name.as_str() {
            "unsafe_no_mangle" => plain = true,
            "export" => {
                plain = true;
                name = name.or_else(|| {
                    attr.args.iter().find_map(|arg| match &arg.value {
                        Some(Lit::Str(text) | Lit::RawStr(text)) => Some(text.clone()),
                        _ => None,
                    })
                });
            }
            _ => {}
        }
    }
    if !plain {
        return None;
    }
    if instantiated(ctxt, def) {
        return None;
    }
    // A test build's own `main` has none that clashes with the C runtime's.
    (Some(name.unwrap_or_else(|| data.name.as_str().to_string())))
        .filter(|name| name != "main" || !ctxt.pkg().is_tested_main(def))
}

/// Whether `def` is a method that a trait declares, with a body or without: each type that
/// implements the trait has its own.
fn of_trait(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let data = ctxt.pkg().def(def);
    let parent = data.parent.map(|parent| ctxt.pkg().def(parent).kind);
    data.kind == DefKind::AssocFn && parent == Some(DefKind::Trait)
}

/// Whether `def` is a function emitted once for each type or constant it is used at.
fn instantiated(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let data = ctxt.pkg().def(def);
    let generic = |id| !ctxt.generics_of(id).params.is_empty();
    match data.kind {
        DefKind::Fn => generic(def),
        DefKind::AssocFn => of_trait(ctxt, def) || generic(def) || data.parent.is_some_and(generic),
        _ => false,
    }
}

/// Every function and static of the package, its dependencies and `std` that has a plain name
/// ([`raw_name`]), in id order. A foreign declaration defines nothing, so it is not one.
pub fn plain_items(ctxt: &GlobalCtxt<'_>) -> Vec<(DefId, String)> {
    let defs = ctxt.pkg().iter_defs().filter(|(_, data)| {
        matches!(data.kind, DefKind::Fn | DefKind::AssocFn | DefKind::Static)
            && !data.attrs.is_empty()
    });
    defs.filter_map(|(id, _)| Some((id, raw_name(ctxt, id)?)))
        .collect()
}

/// Report each item with the plain name of an earlier one: a link has one place for both, and
/// would take either for the other. A program's `fn main` has the name `main` there. Any file
/// may add one, so this sees the whole package.
pub(crate) fn plain_names(ctxt: &GlobalCtxt<'_>, sink: &mut ErrorSink) {
    let mut seen: FxHashMap<String, DefId> = FxHashMap::default();
    for (id, name) in plain_items(ctxt) {
        let main = || (ctxt.pkg().iter_defs()).find(|(id, _)| ctxt.pkg().is_program_main(*id));
        let first = match seen.get(&name) {
            None if name == "main" => main().map(|(main, _)| main).filter(|&main| main != id),
            first => first.copied(),
        };
        if let Some(first) = first {
            sink.emit(
                Diagnostic::error(
                    codes::E0404,
                    ctxt.pkg().def(id).span,
                    format!("two items have the plain name `{name}`"),
                )
                .with_span(
                    ctxt.pkg().def(first).span,
                    if ctxt.pkg().is_program_main(first) && name == "main" {
                        "a program's `fn main` has it"
                    } else {
                        "first given here"
                    },
                ),
            );
        } else {
            seen.insert(name, id);
        }
    }
}

/// Whether `id` is a function with the `shiba-intrinsic` ABI.
pub(crate) fn is_intrinsic(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    ctxt.fn_sig(id)
        .and_then(|sig| sig.abi)
        .is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
}

/// Whether `id` is inside the `std` module under the package root.
pub fn in_std(ctxt: &GlobalCtxt<'_>, mut id: DefId) -> bool {
    let pkg = ctxt.pkg();
    loop {
        let data = pkg.def(id);
        let Some(parent) = data.parent else {
            return false;
        };
        if pkg.def(parent).parent.is_none() {
            return data.kind == DefKind::Mod && data.name.as_str() == "std";
        }
        id = parent;
    }
}

fn is_ffi_safe(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    match ctxt.tcx().kind(ty) {
        TyKind::Adt(def, _) => ctxt.adt_def(def).is_some_and(|adt| adt.repr.c),
        TyKind::Str
        | TyKind::Tuple(_)
        | TyKind::Array(..)
        | TyKind::Slice(_)
        | TyKind::Ref(..)
        | TyKind::FnDef(..)
        | TyKind::Closure(..)
        | TyKind::Dyn(..)
        | TyKind::Param(..) => false,
        _ => true,
    }
}

/// What `shibac fix` compares before and after a rewrite of the body of
/// `def`: each fact one line, sorted, by kind (`bind`, `drop`,
/// `call`, `method`, `op`, `assign`, `index`, `cast`, `try`, `coerce`,
/// `capture`). Names and types only: no node ids or spans, and no lifetimes,
/// which are checked but never change what runs.
#[must_use]
pub fn body_digest(ctxt: &GlobalCtxt<'_>, def: DefId, results: &TypeckResults) -> Vec<String> {
    let pkg = ctxt.pkg();
    let tcx = ctxt.tcx();
    let Some(body) = pkg.bodies.get(&def) else {
        return Vec::new();
    };
    let show = |ty: Ty| show(tcx, ty);
    let mut facts = Vec::new();
    for (index, local) in body.locals.iter().enumerate() {
        let (Some(name), Some(&ty)) = (local.name, results.local_ty.get(index)) else {
            continue;
        };
        facts.push(format!("bind {name}: {}", show(ty)));
        if !crate::solve::is_copy(ctxt, ty) {
            facts.push(format!("drop {name}: {}", show(ty)));
        }
    }
    let mut digest = Digest {
        ctxt,
        def,
        results,
        facts: &mut facts,
    };
    digest.walk_body(body);
    let coercions = [
        ("unsized", &results.unsized_from),
        ("ref", &results.ref_coerced_from),
        ("view", &results.view_from),
        ("reify", &results.reified_from),
    ];
    for (kind, map) in coercions {
        for (id, &from) in map {
            let to = results
                .expr_ty
                .get(id)
                .map_or_else(String::new, |&ty| show(ty));
            facts.push(format!("coerce {kind} {} -> {to}", show(from)));
        }
    }
    for &user in results.user_fns.values() {
        facts.push(format!("user {}", show(user)));
    }
    for (index, ty) in results.closure_binds.values().flatten() {
        facts.push(format!("binds {index} {}", show(*ty)));
    }
    for kind in results.closure_kinds.values() {
        facts.push(format!("capture closure {kind:?}"));
    }
    for captures in results.closure_captures.values() {
        for (place, mutability) in captures {
            let name = body
                .locals
                .get(place.local.index())
                .and_then(|local| local.name)
                .map_or_else(String::new, |name| name.to_string());
            facts.push(format!("capture {name}{:?} {mutability:?}", place.projs));
        }
    }
    facts.sort();
    facts
}

fn show(tcx: &TyCtxt<'_>, ty: Ty) -> String {
    Erase.fold_ty(tcx, ty).display(tcx).to_string()
}

struct Digest<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    def: DefId,
    results: &'a TypeckResults,
    facts: &'a mut Vec<String>,
}

impl Digest<'_, '_> {
    fn ty(&self, expr: &HirExpr) -> String {
        self.results
            .expr_ty
            .get(&HirId::new(self.def, expr.id))
            .map_or_else(String::new, |&ty| show(self.ctxt.tcx(), ty))
    }

    /// `std::num::{i32}::bit_and`: the module path, an impl's self type, the name.
    fn path(&self, mut id: DefId) -> String {
        let pkg = self.ctxt.pkg();
        let mut parts = Vec::new();
        loop {
            let data = pkg.def(id);
            if data.kind == DefKind::Impl {
                let ty = self
                    .ctxt
                    .type_of(id)
                    .map_or_else(String::new, |ty| show(self.ctxt.tcx(), ty));
                parts.push(format!("{{{ty}}}"));
            } else {
                parts.push(data.name.to_string());
            }
            match data.parent {
                Some(parent) => id = parent,
                None => break,
            }
        }
        parts.reverse();
        parts.join("::")
    }

    fn resolution(&self, expr: &HirExpr) -> Option<String> {
        let found = self
            .results
            .method_resolutions
            .get(&HirId::new(self.def, expr.id))?;
        let tcx = self.ctxt.tcx();
        let substs = Erase.fold_substs(tcx, found.substs.clone());
        Some(format!("{}[{}]", self.path(found.def), substs.display(tcx)))
    }
}

impl<'hir> Visitor<'hir> for Digest<'_, 'hir> {
    // A closure's body is part of the function's meaning.
    fn package(&self) -> Option<&'hir shiba_hir::Package> {
        Some(self.ctxt.pkg())
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        let fact = match &expr.kind {
            ExprKind::Call(callee, _) => Some(format!("call {}", self.ty(callee))),
            ExprKind::MethodCall(receiver, name, _, _) => Some(format!(
                "method {} on {}",
                self.resolution(expr)
                    .unwrap_or_else(|| name.name.to_string()),
                self.ty(receiver)
            )),
            ExprKind::Binary(op, lhs, rhs) => Some(format!(
                "op {op:?} {} {} -> {}{}",
                self.ty(lhs),
                self.ty(rhs),
                self.ty(expr),
                self.resolution(expr)
                    .map_or_else(String::new, |res| format!(" by {res}"))
            )),
            ExprKind::Unary(op, inner) => Some(format!(
                "op {op:?} {} -> {}{}",
                self.ty(inner),
                self.ty(expr),
                self.resolution(expr)
                    .map_or_else(String::new, |res| format!(" by {res}"))
            )),
            ExprKind::Assign(op, lhs, rhs) => Some(format!(
                "assign {op:?} {} {}{}",
                self.ty(lhs),
                self.ty(rhs),
                self.resolution(expr)
                    .map_or_else(String::new, |res| format!(" by {res}"))
            )),
            ExprKind::Index(base, index) => {
                Some(format!("index {} {}", self.ty(base), self.ty(index)))
            }
            ExprKind::Cast(inner, _) => {
                Some(format!("cast {} -> {}", self.ty(inner), self.ty(expr)))
            }
            ExprKind::Try(inner) => Some(format!("try {} -> {}", self.ty(inner), self.ty(expr))),
            _ => None,
        };
        self.facts.extend(fact);
        walk::expr(self, expr);
    }
}
