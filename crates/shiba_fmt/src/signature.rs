//! The one-line signatures `shibac api` prints (SPEC §11.4).

use shiba_ast::{
    Bound, File, FnDecl, Generics, Ident, Item, ItemKind, StructKind, Variant, VariantKind, Vis,
};
use shiba_span::SourceMap;

use crate::doc::{concat, join, render, text, Doc};
use crate::Fmt;

/// One line of `shibac api` output.
pub struct Signature {
    /// The first line of the item's doc comment, when it has one.
    pub doc: Option<String>,
    /// The whole doc comment.
    pub full_doc: Option<String>,
    /// The item below its module: `Name`, or `Name::member` for a method,
    /// field, variant or trait member.
    pub path: String,
    /// The canonical one-line form.
    pub text: String,
}

/// A width no signature reaches, so each one stays on a single line.
const WIDE: usize = 1 << 20;

/// The public signatures of `file`, in source order.
#[must_use]
pub fn signatures(file: &File, sm: &SourceMap) -> Vec<Signature> {
    collect(file, sm, None)
}

/// [`signatures`] for `shibac api`: also a struct's public fields, an enum's
/// variants and a trait's members; a method carries its impl's bounds, and an
/// impl of a type in `hidden` prints nothing: the types
/// this file's impls name that are not `pub` (resolved by the caller).
#[must_use]
pub fn api_signatures(file: &File, sm: &SourceMap, hidden: &[String]) -> Vec<Signature> {
    collect(file, sm, Some(hidden))
}

/// The types, traits and aliases `file` declares, each with whether it is `pub`.
#[must_use]
pub fn type_decls(file: &File) -> Vec<(String, bool)> {
    file.items
        .iter()
        .filter_map(|item| {
            let name = match &item.kind {
                ItemKind::Struct(decl) => decl.name.name.as_str(),
                ItemKind::Enum(decl) => decl.name.name.as_str(),
                ItemKind::Trait(decl) => decl.name.name.as_str(),
                ItemKind::TypeAlias(decl) => decl.name.name.as_str(),
                _ => return None,
            };
            Some((name.to_string(), item.vis == Vis::Public))
        })
        .collect()
}

fn collect(file: &File, sm: &SourceMap, api: Option<&[String]>) -> Vec<Signature> {
    let mut fmt = Fmt::new(file, sm);
    fmt.quiet = true;
    let mut out = Vec::new();
    for item in &file.items {
        fmt.item_signatures(item, &mut out, api, "");
    }
    out
}

impl Fmt<'_> {
    /// `api` is `Some(types that are not pub)` for [`api_signatures`].
    /// `prefix` is the inline modules above `item` (`inline::`), so its items
    /// name and path with the module they are actually in.
    fn item_signatures(
        &mut self,
        item: &Item,
        out: &mut Vec<Signature>,
        api: Option<&[String]>,
        prefix: &str,
    ) {
        if let ItemKind::Impl(decl) = &item.kind {
            let self_ty = one(self.ty(&decl.self_ty));
            let head = head_name(&self_ty).to_string();
            if api.is_some_and(|hidden| hidden.contains(&head)) {
                return;
            }
            let shown_ty = format!("{prefix}{self_ty}");
            let extra: &[Bound] = if api.is_some() { &decl.where_ } else { &[] };
            for member in &decl.members {
                if member.vis != Vis::Public {
                    continue;
                }
                if let ItemKind::Fn(decl) = &member.kind {
                    let text = format!("pub {}", self.fn_head(decl, Some(&shown_ty), extra));
                    out.push(Signature {
                        doc: doc_of(member),
                        full_doc: full_doc(member.doc.as_deref()),
                        path: format!("{prefix}{head}::{}", decl.name.name.as_str()),
                        text,
                    });
                }
            }
            return;
        }
        if item.vis != Vis::Public {
            return;
        }
        // `api` lists a public inline `mod`'s items too, under its name.
        if let (ItemKind::Mod(decl), Some(_)) = (&item.kind, api) {
            let inner = format!("{prefix}{}::", decl.name.name.as_str());
            for item in &decl.items {
                self.item_signatures(item, out, api, &inner);
            }
            return;
        }
        let qualifier = (!prefix.is_empty()).then(|| prefix.strip_suffix("::").unwrap_or(prefix));
        let text = match &item.kind {
            ItemKind::Fn(decl) => self.fn_head(decl, qualifier, &[]),
            ItemKind::Struct(decl) => self.named("struct", &decl.name, &decl.generics, prefix),
            ItemKind::Enum(decl) => self.named("enum", &decl.name, &decl.generics, prefix),
            ItemKind::Trait(decl) => {
                let mut parts = vec![
                    text("trait "),
                    text(prefix.to_string()),
                    text(decl.name.name.as_str()),
                    self.generics(&decl.generics),
                ];
                if !decl.supertraits.is_empty() {
                    let items: Vec<Doc> = decl
                        .supertraits
                        .iter()
                        .map(|tr| self.trait_ref(tr))
                        .collect();
                    parts.push(text(": "));
                    parts.push(join(text(" + "), items));
                }
                one(concat(parts))
            }
            ItemKind::Const(decl) => one(concat([
                text("const "),
                text(prefix.to_string()),
                text(decl.name.name.as_str()),
                text(": "),
                self.ty(&decl.ty),
            ])),
            ItemKind::Static(decl) => {
                let mut parts = vec![text("static ")];
                if decl.is_mut {
                    parts.push(text("mut "));
                }
                parts.push(text(prefix.to_string()));
                parts.push(text(decl.name.name.as_str()));
                parts.push(text(": "));
                parts.push(self.ty(&decl.ty));
                one(concat(parts))
            }
            ItemKind::TypeAlias(decl) => {
                let mut parts = vec![
                    text("type "),
                    text(prefix.to_string()),
                    text(decl.name.name.as_str()),
                    self.generics(&decl.generics),
                ];
                if let Some(ty) = &decl.ty {
                    parts.push(text(" = "));
                    parts.push(self.ty(ty));
                }
                one(concat(parts))
            }
            ItemKind::Impl(_)
            | ItemKind::Use(_)
            | ItemKind::Import(_)
            | ItemKind::Extern(_)
            | ItemKind::Mod(_) => return,
        };
        out.push(Signature {
            doc: doc_of(item),
            full_doc: full_doc(item.doc.as_deref()),
            path: format!("{prefix}{}", item_name(item)),
            text: format!("pub {text}"),
        });
        if api.is_some() {
            self.member_signatures(item, out, prefix);
        }
    }

    /// The fields, variants or members an item declares, one line each.
    fn member_signatures(&mut self, item: &Item, out: &mut Vec<Signature>, prefix: &str) {
        let mut push = |doc: Option<&str>, path: String, text: String| {
            out.push(Signature {
                doc: first_line(doc),
                full_doc: full_doc(doc),
                path,
                text: format!("pub {text}"),
            });
        };
        match &item.kind {
            ItemKind::Struct(decl) => {
                let owner = format!("{prefix}{}", decl.name.name.as_str());
                let qual = format!(
                    "{prefix}{}",
                    self.qualifier(decl.name.name.as_str(), &decl.generics)
                );
                let (StructKind::Named(fields) | StructKind::Tuple(fields)) = &decl.kind else {
                    return;
                };
                let named = matches!(decl.kind, StructKind::Named(_));
                for (at, field) in fields.iter().enumerate() {
                    if field.vis != Vis::Public {
                        continue;
                    }
                    let name = if named {
                        field.name.name.as_str().to_string()
                    } else {
                        at.to_string()
                    };
                    let ty = one(self.ty(&field.ty));
                    push(
                        field.doc.as_deref(),
                        format!("{owner}::{name}"),
                        format!("field {qual}::{name}: {ty}"),
                    );
                }
            }
            ItemKind::Enum(decl) => {
                let owner = format!("{prefix}{}", decl.name.name.as_str());
                let qual = format!(
                    "{prefix}{}",
                    self.qualifier(decl.name.name.as_str(), &decl.generics)
                );
                for variant in &decl.variants {
                    let name = variant.name.name.as_str();
                    let mut payload = self.payload(variant);
                    if let Some(discr) = &variant.discr {
                        payload = format!("{payload} = {}", one(self.expr(discr, 0)));
                    }
                    push(
                        variant.doc.as_deref(),
                        format!("{owner}::{name}"),
                        format!("variant {qual}::{name}{payload}"),
                    );
                }
            }
            ItemKind::Trait(decl) => {
                let owner = format!("{prefix}{}", decl.name.name.as_str());
                let qual = format!(
                    "{prefix}{}",
                    self.qualifier(decl.name.name.as_str(), &decl.generics)
                );
                for member in &decl.members {
                    let (name, text) = match &member.kind {
                        ItemKind::Fn(f) => {
                            let default = if f.body.is_some() { " { .. }" } else { "" };
                            let head = self.fn_head(f, Some(&qual), &[]);
                            (f.name.name.as_str(), format!("{head}{default}"))
                        }
                        ItemKind::TypeAlias(t) => {
                            let default = match &t.ty {
                                Some(ty) => format!(" = {}", one(self.ty(ty))),
                                None => String::new(),
                            };
                            (
                                t.name.name.as_str(),
                                format!("type {qual}::{}{default}", t.name.name.as_str()),
                            )
                        }
                        ItemKind::Const(c) => {
                            let default = if c.value.is_some() { " = .." } else { "" };
                            let ty = one(self.ty(&c.ty));
                            (
                                c.name.name.as_str(),
                                format!("const {qual}::{}: {ty}{default}", c.name.name.as_str()),
                            )
                        }
                        _ => continue,
                    };
                    push(member.doc.as_deref(), format!("{owner}::{name}"), text);
                }
            }
            _ => {}
        }
    }

    /// `Name` and its generics, as a method's qualifier prints them.
    fn qualifier(&mut self, name: &str, generics: &Generics) -> String {
        let generics = self.generics(generics);
        one(concat([text(name), generics]))
    }

    /// A variant's payload: `(A, B)`, ` { a: A }` or nothing.
    fn payload(&mut self, variant: &Variant) -> String {
        match &variant.kind {
            VariantKind::Unit => String::new(),
            VariantKind::Tuple(types) => {
                let types: Vec<String> = types.iter().map(|ty| one(self.ty(ty))).collect();
                format!("({})", types.join(", "))
            }
            VariantKind::Struct(fields) => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|f| format!("{}: {}", f.name.name.as_str(), one(self.ty(&f.ty))))
                    .collect();
                format!(" {{ {} }}", fields.join(", "))
            }
        }
    }

    /// `fn name<G>(params) -> ret`, with `qualifier::` before the name.
    /// `extra` are the bounds of the impl that holds it.
    fn fn_head(&mut self, decl: &FnDecl, qualifier: Option<&str>, extra: &[Bound]) -> String {
        let mut parts = Vec::new();
        if decl.is_const {
            parts.push(text("const "));
        }
        if decl.is_unsafe {
            parts.push(text("unsafe "));
        }
        parts.push(text("fn "));
        if let Some(qualifier) = qualifier {
            parts.push(text(qualifier));
            parts.push(text("::"));
        }
        parts.push(text(decl.name.name.as_str()));
        parts.push(self.generics(&decl.generics));
        parts.push(self.params(&decl.params, 0));
        if let Some(ret) = &decl.ret {
            parts.push(text(" -> "));
            parts.push(self.ty(ret));
        }
        if extra.is_empty() {
            parts.push(self.where_clause(&decl.where_, &decl.generics));
        } else {
            let bounds: Vec<Bound> = extra.iter().chain(&decl.where_).cloned().collect();
            parts.push(self.where_clause(&bounds, &decl.generics));
        }
        one(concat(parts))
    }

    /// `keyword prefixName<G>`, with no body.
    fn named(&mut self, keyword: &str, name: &Ident, generics: &Generics, prefix: &str) -> String {
        let generics = self.generics(generics);
        one(concat([
            text(format!("{keyword} ")),
            text(prefix.to_string()),
            text(name.name.as_str()),
            generics,
        ]))
    }
}

/// A doc comment's first line.
fn doc_of(item: &Item) -> Option<String> {
    first_line(item.doc.as_deref())
}

fn first_line(doc: Option<&str>) -> Option<String> {
    doc.and_then(|doc| doc.lines().next())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
}

fn full_doc(doc: Option<&str>) -> Option<String> {
    doc.map(str::trim)
        .filter(|doc| !doc.is_empty())
        .map(str::to_string)
}

/// The name an impl's self type starts with: `Server` of `Server<S>`.
fn head_name(self_ty: &str) -> &str {
    let end = self_ty.find('<').unwrap_or(self_ty.len());
    self_ty[..end].rsplit("::").next().unwrap_or("")
}

/// The name an item declares.
fn item_name(item: &Item) -> String {
    match &item.kind {
        ItemKind::Fn(decl) => decl.name.name.as_str(),
        ItemKind::Struct(decl) => decl.name.name.as_str(),
        ItemKind::Enum(decl) => decl.name.name.as_str(),
        ItemKind::Trait(decl) => decl.name.name.as_str(),
        ItemKind::Const(decl) => decl.name.name.as_str(),
        ItemKind::Static(decl) => decl.name.name.as_str(),
        ItemKind::TypeAlias(decl) => decl.name.name.as_str(),
        _ => "",
    }
    .to_string()
}

/// The doc, rendered on one line.
fn one(doc: Doc) -> String {
    render(&doc, WIDE).trim_end().to_string()
}
