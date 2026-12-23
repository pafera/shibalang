//! What an editor asks about a span: its type and where its name is defined.

use std::fmt::Write as _;

use rustc_hash::FxHashMap;
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    Body, DefId, DefKind, ExprKind, HirExpr, HirPat, HirType, Package, PatKind, Res, TypeKind,
};
use shiba_span::{SourceMap, Span};
use shiba_typeck::{FieldDef, GlobalCtxt, TypeckResults};
use shiba_types::{Ty, TyKind};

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
}

/// An entry before definitions are turned into spans.
pub(crate) struct Raw {
    span: Span,
    ty: Option<String>,
    def: Option<DefId>,
    at: Option<Span>,
    shorthand: bool,
}

/// The entries of one checked body.
pub(crate) fn index_body(ctxt: &GlobalCtxt<'_>, def: DefId, results: &TypeckResults) -> Vec<Raw> {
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
        });
    }

    /// A struct literal's or pattern's field name, whose value is at `value`.
    fn push_field(&mut self, res: &Res, name: Span, symbol: shiba_ast::Symbol, value: Span) {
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
    fn peel(&self, ty: Ty, name: shiba_ast::Symbol) -> Option<DefId> {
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
    fn field_of(&self, def: DefId, name: shiba_ast::Symbol) -> Option<DefId> {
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
        let ty = self.types.get(&expr.id.0).and_then(|ty| self.show(*ty));
        match &expr.kind {
            ExprKind::Res(Res::Local(local), _) => {
                let (ty, at) = self.local(*local);
                self.push(expr.span, ty, None, at);
            }
            ExprKind::Res(Res::Def(def), _) => self.push(expr.span, None, Some(*def), None),
            ExprKind::MethodCall(_, name, _, _) => {
                self.push(expr.span, ty, None, None);
                let method = self.methods.get(&expr.id.0).copied();
                self.push(name.span, None, method, None);
            }
            ExprKind::Field(base, name) => {
                self.push(expr.span, ty.clone(), None, None);
                let field = self
                    .types
                    .get(&base.id.0)
                    .and_then(|&base| self.peel(base, name.name));
                let ty = ty.map(|ty| format!("{}: {ty}", name.name.as_str()));
                self.push(name.span, ty, field, None);
            }
            ExprKind::StructLit(res, _, fields, _) => {
                self.push(expr.span, ty, None, None);
                for (name, value) in fields {
                    self.push_field(res, name.span, name.name, value.span);
                }
            }
            _ => self.push(expr.span, ty, None, None),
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
