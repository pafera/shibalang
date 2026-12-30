//! `#[derive(...)]`: the impls the compiler writes for a struct or enum itself.
//!
//! A derived impl is written as source and parsed, so nothing downstream knows
//! about derives: typeck, monomorphization and codegen see an ordinary impl.
//! Every span inside it is the derive argument's, so a diagnostic about the
//! generated code points at `#[derive(Name)]` in the real file.

use shiba_ast::{
    Attr, AttrArg, Bound, File, GenericParam, Ident, Item, ItemKind, Lit, Mutability, StructKind,
    Type, TypeKind, VariantKind,
};
use shiba_diag::{codes, Diagnostic, ErrorSink, Severity};
use shiba_lexer::{source_name, tokenize};
use shiba_parser::parse_file;
use shiba_span::{FileId, Span};

mod respan;

/// What a `#[json(...)]` attribute asks for.
#[derive(Default, Clone)]
struct Json {
    /// The member or variant name, overriding `rename_all`.
    rename: Option<String>,
    /// Other names a member is accepted under on input.
    aliases: Vec<String>,
    rename_all: Option<Rule>,
    /// `Some(None)` for `default`, `Some(Some(path))` for `default = "path"`.
    default: Option<Option<String>>,
    /// Whether a missing member is that field of the struct's own default: the
    /// container's `default`, which no `default` of the field replaces.
    whole: bool,
    skip: bool,
    skip_if_none: bool,
    /// The fn whose `true` for `&field` leaves the member out.
    skip_if: Option<String>,
    /// The fn whose `Err(text)` for `&field` refuses the read value.
    check: Option<String>,
    flatten: bool,
    /// The module whose `to_json`/`from_json` encode the field, and where it is written.
    with: Option<(String, Span)>,
    deny_unknown_fields: bool,
    /// Members `deny_unknown_fields` tolerates besides the fields.
    allow: Vec<String>,
    /// The member naming the variant of an internally tagged enum.
    tag: Option<String>,
    /// The member beside `tag` holding the payload of an adjacently tagged enum.
    content: Option<String>,
    untagged: bool,
    /// The unit variant an unknown name reads as.
    other: bool,
    /// `view(name(field, field = "member"))` shapes `to_json_<name>` writes.
    views: Vec<View>,
    /// A missing, `null` or mistyped member reads as the default.
    lenient: bool,
    /// Missing or mistyped member fails with exactly this text.
    error: Option<String>,
}

impl Json {
    /// Whether the member is never read: `skip`, or std's `write_only`.
    fn unread(&self) -> bool {
        self.skip || matches!(&self.with, Some((module, _)) if module == "std::json::write_only")
    }
}

/// One serialized view: its name and `(field, member rename, span)` in order.
#[derive(Clone)]
struct View {
    name: String,
    span: Span,
    fields: Vec<(String, Option<String>, Span)>,
}

/// How `rename_all` rewrites a name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Lower,
    Snake,
    Camel,
    Kebab,
    Screaming,
}

/// Where a `#[json(...)]` attribute sits, which decides its options.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Container,
    Field,
    Variant,
}

impl Json {
    /// The JSON name `name` takes, after `rename` and the container's rule.
    fn member(&self, name: &str, all: Option<Rule>) -> String {
        if let Some(renamed) = &self.rename {
            return renamed.clone();
        }
        match all {
            Some(rule) => rewrite(rule, name),
            None => name.to_string(),
        }
    }
}

fn rewrite(rule: Rule, name: &str) -> String {
    match rule {
        Rule::Lower => name.to_lowercase(),
        Rule::Snake => snake_case(name),
        Rule::Kebab => snake_case(name).replace('_', "-"),
        Rule::Screaming => snake_case(name).to_uppercase(),
        Rule::Camel => camel_case(name),
    }
}

/// `user_name` from `userName` or `user_name`.
fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_uppercase() {
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn camel_case(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in snake_case(name).chars() {
        if c == '_' {
            upper = true;
            continue;
        }
        if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The `#[json(...)]` options on `attrs`, reporting what it does not know.
fn json_of(attrs: &[Attr], place: Place, is_enum: bool, sink: &mut ErrorSink) -> Json {
    let mut json = Json::default();
    for attr in attrs {
        if attr.name.name.as_str() != "json" {
            continue;
        }
        for arg in &attr.args {
            let name = arg.name.name.as_str();
            match name {
                "rename" if place != Place::Container => {
                    if let Some(text) = option_text(arg, sink) {
                        json.rename = Some(escaped(&text));
                    }
                }
                "alias" if place == Place::Field => {
                    if let Some(text) = option_text(arg, sink) {
                        json.aliases.push(escaped(&text));
                    }
                }
                "default" if place == Place::Field || (place == Place::Container && !is_enum) => {
                    match &arg.value {
                        None => json.default = Some(None),
                        Some(_) => {
                            if let Some(text) = option_text(arg, sink) {
                                if is_callee(&text, arg.span) {
                                    json.default = Some(Some(text));
                                } else {
                                    sink.emit(Diagnostic::error(
                                        codes::E0507,
                                        arg.span,
                                        format!("`default` takes a fn path, not `{text}`"),
                                    ));
                                }
                            }
                        }
                    }
                }
                "skip" if place == Place::Field => {
                    if option_bare(arg, sink) {
                        json.skip = true;
                    }
                }
                "skip_if_none" if place == Place::Field => {
                    if option_bare(arg, sink) {
                        json.skip_if_none = true;
                    }
                }
                "skip_if" if place == Place::Field => {
                    if let Some(text) = option_text(arg, sink) {
                        if is_path(&text) {
                            json.skip_if = Some(text);
                        } else {
                            sink.emit(Diagnostic::error(
                                codes::E0507,
                                arg.span,
                                format!("`skip_if` takes a fn path, not `{text}`"),
                            ));
                        }
                    }
                }
                "check" if place == Place::Field => {
                    if let Some(text) = option_text(arg, sink) {
                        if is_path(&text) {
                            json.check = Some(text);
                        } else {
                            sink.emit(Diagnostic::error(
                                codes::E0507,
                                arg.span,
                                format!("`check` takes a fn path, not `{text}`"),
                            ));
                        }
                    }
                }
                "flatten" if place == Place::Field => {
                    if option_bare(arg, sink) {
                        json.flatten = true;
                    }
                }
                "with" if place == Place::Field => {
                    if let Some(text) = option_text(arg, sink) {
                        if is_path(&text) {
                            json.with = Some((text, arg.span));
                        } else {
                            sink.emit(Diagnostic::error(
                                codes::E0507,
                                arg.span,
                                format!("`with` takes a module path, not `{text}`"),
                            ));
                        }
                    }
                }
                "lenient" if place == Place::Field || (place == Place::Container && !is_enum) => {
                    if option_bare(arg, sink) {
                        json.lenient = true;
                    }
                }
                "error" if place == Place::Field => {
                    if let Some(text) = option_text(arg, sink) {
                        json.error = Some(text);
                    }
                }
                "other" if place == Place::Variant => {
                    if option_bare(arg, sink) {
                        json.other = true;
                    }
                }
                "deny_unknown_fields" if place == Place::Container => {
                    if option_bare(arg, sink) {
                        json.deny_unknown_fields = true;
                    }
                }
                "allow" if place == Place::Container => {
                    if let Some(text) = option_text(arg, sink) {
                        json.allow.push(text);
                    }
                }
                "rename_all" if place == Place::Container => {
                    if let Some(text) = option_text(arg, sink) {
                        match rule_of(&text) {
                            Some(rule) => json.rename_all = Some(rule),
                            None => sink.emit(Diagnostic::error(
                                codes::E0507,
                                arg.span,
                                format!(
                                    "`{text}` is not a `rename_all` rule; use `lowercase`, \
                                     `snake_case`, `camelCase`, `kebab-case` or \
                                     `SCREAMING_SNAKE_CASE`"
                                ),
                            )),
                        }
                    }
                }
                "view" if place == Place::Container && !is_enum => {
                    if let Some(view) = view_of(arg, sink) {
                        json.views.push(view);
                    }
                }
                "tag" if place == Place::Container && is_enum => {
                    if let Some(text) = option_text(arg, sink) {
                        json.tag = Some(escaped(&text));
                    }
                }
                "content" if place == Place::Container && is_enum => {
                    if let Some(text) = option_text(arg, sink) {
                        json.content = Some(escaped(&text));
                    }
                }
                "untagged" if place == Place::Container && is_enum => {
                    if option_bare(arg, sink) {
                        json.untagged = true;
                    }
                }
                _ => sink.emit(Diagnostic::error(codes::E0507, arg.span, refusal_of(name))),
            }
        }
    }
    json
}

/// Why `name` is not a `#[json(...)]` option where it was written.
fn refusal_of(name: &str) -> String {
    let where_ = match name {
        "tag" | "content" | "untagged" => Some("only valid on an enum"),
        "rename" => Some("valid on a field or a variant"),
        "default" => Some("valid on a field or a struct"),
        "lenient" => Some("valid on a field or a struct"),
        "alias" | "skip" | "skip_if_none" | "skip_if" | "check" | "flatten" | "with" | "error" => {
            Some("only valid on a field")
        }
        "deny_unknown_fields" | "allow" | "rename_all" => Some("only valid on a struct or enum"),
        "other" => Some("only valid on a variant"),
        "view" => Some("only valid on a struct"),
        _ => None,
    };
    match where_ {
        Some(hint) => format!("`{name}` is {hint}"),
        None => format!("`{name}` is not a `#[json(...)]` option"),
    }
}

/// `view(name(a, b = "member"))`, reporting a malformed one.
fn view_of(arg: &AttrArg, sink: &mut ErrorSink) -> Option<View> {
    let bad = |sink: &mut ErrorSink, span: Span, what: &str| {
        sink.emit(Diagnostic::error(
            codes::E0507,
            span,
            format!("{what}, as in `view(name(a, b = \"member\"))`"),
        ));
    };
    let [inner] = arg.nested.as_slice() else {
        bad(sink, arg.span, "`view` takes one named field list");
        return None;
    };
    if arg.value.is_some() || inner.value.is_some() || inner.nested.is_empty() {
        bad(sink, arg.span, "`view` takes one named field list");
        return None;
    }
    let mut fields = Vec::new();
    for field in &inner.nested {
        if !field.nested.is_empty() {
            bad(sink, field.span, "a view lists fields");
            return None;
        }
        let member = match &field.value {
            None => None,
            Some(_) => Some(option_text(field, sink)?),
        };
        fields.push((field.name.name.as_str().to_string(), member, field.span));
    }
    Some(View {
        name: inner.name.name.as_str().to_string(),
        span: inner.span,
        fields,
    })
}

/// Report what is wrong with `target`'s views; `false` drops them.
fn check_views(target: &Target, asked: &[&str], sink: &mut ErrorSink) -> bool {
    let views = &target.json.views;
    let mut ok = true;
    let mut error = |code, span, message: String| {
        sink.emit(Diagnostic::error(code, span, message));
        ok = false;
    };
    for (index, view) in views.iter().enumerate() {
        if !asked.contains(&"Serialize") {
            error(
                codes::E0505,
                view.span,
                format!("view `{}` needs `#[derive(Serialize)]`", view.name),
            );
        }
        if views[..index].iter().any(|seen| seen.name == view.name) {
            error(
                codes::E0507,
                view.span,
                format!("view `{}` is declared twice", view.name),
            );
        }
        for (at, (field, member, span)) in view.fields.iter().enumerate() {
            let found = target.variants[0]
                .fields
                .iter()
                .find(|f| f.label.as_deref() == Some(field.as_str()));
            let message = match found {
                None => format!("`{}` has no field `{field}`", target.name),
                Some(_) if view.fields[..at].iter().any(|(f, _, _)| f == field) => {
                    format!("view `{}` lists `{field}` twice", view.name)
                }
                Some(f) if f.json.flatten && member.is_some() => {
                    format!("`{field}` is flattened, so it has no member to rename")
                }
                Some(_) => continue,
            };
            error(codes::E0507, *span, message);
        }
    }
    ok
}

/// Whether `text` parses as what is called: a path, also with type arguments.
fn is_callee(text: &str, span: Span) -> bool {
    let source = format!("fn f() {{ ({text})() }}");
    let mut sink = ErrorSink::new();
    let tokens = tokenize(span.file, &source, &mut sink);
    parse_file(span.file, &source, &tokens, &mut sink);
    !text.trim().is_empty() && !sink.has_errors()
}

/// Whether `text` is a path like `a::b`.
fn is_path(text: &str) -> bool {
    text.split("::").all(|segment| {
        segment
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
            && segment.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

fn rule_of(text: &str) -> Option<Rule> {
    Some(match text {
        "lowercase" => Rule::Lower,
        "snake_case" => Rule::Snake,
        "camelCase" => Rule::Camel,
        "kebab-case" => Rule::Kebab,
        "SCREAMING_SNAKE_CASE" => Rule::Screaming,
        _ => return None,
    })
}

/// The text of a `name = "text"` argument.
fn option_text(arg: &AttrArg, sink: &mut ErrorSink) -> Option<String> {
    if let Some(Lit::Str(text) | Lit::RawStr(text)) = &arg.value {
        return Some(text.clone());
    }
    let name = arg.name.name.as_str();
    sink.emit(Diagnostic::error(
        codes::E0507,
        arg.span,
        format!("`{name}` takes a string, as in `{name} = \"...\"`"),
    ));
    None
}

/// `text` as it is written inside a string literal of the generated code.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '"' => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Whether a `name`-only argument carries no value.
fn option_bare(arg: &AttrArg, sink: &mut ErrorSink) -> bool {
    if arg.value.is_none() && arg.nested.is_empty() {
        return true;
    }
    let name = arg.name.name.as_str();
    sink.emit(Diagnostic::error(
        codes::E0507,
        arg.span,
        format!("`{name}` takes no value"),
    ));
    false
}

/// The traits `#[derive(...)]` accepts, in the order the SPEC lists them.
const DERIVABLE: &[&str] = &[
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Deserialize",
    "Eq",
    "Hash",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "Serialize",
];

/// The traits each derivable trait needs derived beside it (its supertraits).
const NEEDS: &[(&str, &[&str])] = &[
    ("Eq", &["PartialEq"]),
    ("PartialOrd", &["PartialEq"]),
    ("Ord", &["PartialOrd", "Eq"]),
];

/// The primitives a derived impl compares with operators and copies.
const PRIMITIVES: &[&str] = &[
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "bool",
    "char",
];

/// What a field's declared type tells a derive.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// A non-float primitive: compared with operators and copied.
    Prim,
    /// `f32` or `f64`.
    Float,
    /// Anything else, reached through its trait methods.
    Other,
}

/// One field, as the generated code names it.
struct FieldRef<'a> {
    /// A field name as source spells it (`r#type`), or a tuple index.
    suffix: String,
    /// The label `Debug` prints, absent for a tuple field.
    label: Option<String>,
    ty: &'a Type,
    class: Class,
    json: Json,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Unit,
    Tuple,
    Named,
}

/// A struct's body, or one variant of an enum.
struct VariantRef<'a> {
    name: String,
    shape: Shape,
    fields: Vec<FieldRef<'a>>,
    json: Json,
    /// Carries `#[default]`.
    default: bool,
}

/// The type a derive writes impls for.
struct Target<'a> {
    name: String,
    /// `<'a, T, const N: usize>` as an impl declares them, or empty.
    params: String,
    /// The type parameters, each bounded by the derived trait.
    type_params: Vec<String>,
    /// `Name<'a, T>`.
    self_ty: String,
    is_enum: bool,
    /// The struct's single body, or the enum's variants in order.
    variants: Vec<VariantRef<'a>>,
    json: Json,
    /// The type of an enum's discriminants, if it writes any.
    discr: Option<&'static str>,
}

impl Target<'_> {
    /// The head of a `match` over every variant. With none there is nothing to
    /// bind, and only the place itself, not a reference to it, matches no arms.
    fn match_self(&self) -> &'static str {
        if self.variants.is_empty() {
            "match *self {"
        } else {
            "match self {"
        }
    }

    /// The JSON name of `variant`.
    fn variant_name(&self, variant: &VariantRef) -> String {
        let all = if self.is_enum {
            self.json.rename_all
        } else {
            None
        };
        variant.json.member(&variant.name, all)
    }
    /// The JSON name of `field`.
    fn field_name(&self, field: &FieldRef) -> String {
        let all = if self.is_enum {
            None
        } else {
            self.json.rename_all
        };
        let name = field.label.as_deref().unwrap_or(field.suffix.as_str());
        field.json.member(name, all)
    }
}

/// Whether `ty` is written `Option<...>`.
fn is_option(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Path(path, args) => {
            path.segments.len() == 1
                && path.segments[0].name.as_str() == "Option"
                && args.len() == 1
        }
        _ => false,
    }
}

/// Append the impls every `#[derive(...)]` in `file` asks for, after its
/// blocks' types became module items.
pub fn expand(file: &mut File, id: FileId, sink: &mut ErrorSink) {
    crate::blocks::hoist(file);
    expand_items(&mut file.items, id, sink);
}

/// [`expand`] for the items of one module, inline modules included.
fn expand_items(items: &mut Vec<Item>, id: FileId, sink: &mut ErrorSink) {
    let mut added = Vec::new();
    for item in items.iter_mut() {
        if let ItemKind::Mod(decl) = &mut item.kind {
            expand_items(&mut decl.items, id, sink);
        }
    }
    for item in items.iter() {
        let asked = derived(item);
        if asked.is_empty() {
            continue;
        }
        let mut traits: Vec<(&str, Span)> = Vec::new();
        for (name, span) in &asked {
            match DERIVABLE.iter().find(|known| **known == name) {
                Some(known) => traits.push((known, *span)),
                None => sink.emit(Diagnostic::error(
                    codes::E0501,
                    *span,
                    format!(
                        "`{name}` is not a trait that can be derived (only {}); write \
                         `impl {name} for …` by hand, or drop it from the list",
                        DERIVABLE.join(", ")
                    ),
                )),
            }
        }
        let Some(mut target) = target(item, sink) else {
            continue;
        };
        let names: Vec<&str> = traits.iter().map(|(name, _)| *name).collect();
        if !check_views(&target, &names, sink) {
            target.json.views.clear();
        }
        for &(trait_, span) in &traits {
            if let Some((code, message)) = refusal(&target, trait_, &names) {
                // `E0503` keeps its place at the declaration.
                let at = if code == codes::E0503 {
                    item.span
                } else {
                    span
                };
                sink.emit(Diagnostic::error(code, at, message));
                continue;
            }
            let source = generate(&target, trait_);
            let mut generated_sink = ErrorSink::new();
            let tokens = tokenize(id, &source, &mut generated_sink);
            let mut generated = parse_file(id, &source, &tokens, &mut generated_sink);
            // The declaration has already reported a name with the wrong case.
            debug_assert!(
                (generated_sink.diagnostics().iter())
                    .all(|found| found.code == codes::E0001 || found.severity != Severity::Error),
                "derived source: {source}"
            );
            let with: Vec<(String, Span)> = target
                .variants
                .iter()
                .flat_map(|variant| &variant.fields)
                .filter_map(|field| field.json.with.clone())
                .collect();
            // The type's `where` clause holds in the impl too, as rustc's derive.
            let (where_, outlives) = match &item.kind {
                ItemKind::Struct(decl) => (&decl.where_, &decl.generics.outlives),
                ItemKind::Enum(decl) => (&decl.where_, &decl.generics.outlives),
                _ => (&Vec::new(), &Vec::new()),
            };
            for generated_item in &mut generated.items {
                respan::item(generated_item, span);
                respan::with_paths(generated_item, &with);
                if let ItemKind::Impl(decl) = &mut generated_item.kind {
                    decl.where_.extend(where_.iter().cloned());
                    decl.generics.outlives.extend(outlives.iter().cloned());
                    projection_bounds(&target, trait_, &mut decl.where_);
                }
                // The impl itself is reported at the declaration.
                generated_item.span = item.span;
            }
            added.extend(generated.items);
        }
    }
    items.extend(added);
}

/// The derive names `item` asks for, each with the span to report it at.
fn derived(item: &Item) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    for attr in &item.attrs {
        if attr.name.name.as_str() != "derive" {
            continue;
        }
        for arg in &attr.args {
            out.push((arg.name.name.as_str().to_string(), arg.span));
        }
    }
    out
}

/// The struct or enum `item` declares, as the generator sees it.
fn target<'a>(item: &'a Item, sink: &mut ErrorSink) -> Option<Target<'a>> {
    let is_enum = matches!(item.kind, ItemKind::Enum(_));
    let json = json_of(&item.attrs, Place::Container, is_enum, sink);
    let (name, generics, variants) = match &item.kind {
        ItemKind::Struct(decl) => {
            let name = decl.name.name.as_str().to_string();
            let (shape, fields) = match &decl.kind {
                StructKind::Named(fields) => (
                    Shape::Named,
                    fields
                        .iter()
                        .map(|field| {
                            (
                                Some(field.name.name),
                                &field.ty,
                                json_of(&field.attrs, Place::Field, false, sink),
                            )
                        })
                        .collect(),
                ),
                StructKind::Tuple(fields) => (
                    Shape::Tuple,
                    fields
                        .iter()
                        .map(|field| {
                            (
                                None,
                                &field.ty,
                                json_of(&field.attrs, Place::Field, false, sink),
                            )
                        })
                        .collect(),
                ),
                StructKind::Unit => (Shape::Unit, Vec::new()),
            };
            (
                name.clone(),
                &decl.generics,
                vec![(name, shape, fields, Json::default(), false)],
            )
        }
        ItemKind::Enum(decl) => {
            let variants = decl
                .variants
                .iter()
                .map(|variant| {
                    let json = json_of(&variant.attrs, Place::Variant, false, sink);
                    let (shape, fields) = match &variant.kind {
                        VariantKind::Unit => (Shape::Unit, Vec::new()),
                        VariantKind::Tuple(types) => (
                            Shape::Tuple,
                            types.iter().map(|ty| (None, ty, Json::default())).collect(),
                        ),
                        VariantKind::Struct(fields) => (
                            Shape::Named,
                            fields
                                .iter()
                                .map(|field| {
                                    (
                                        Some(field.name.name),
                                        &field.ty,
                                        json_of(&field.attrs, Place::Field, false, sink),
                                    )
                                })
                                .collect(),
                        ),
                    };
                    let default = variant
                        .attrs
                        .iter()
                        .any(|attr| attr.name.name.as_str() == "default");
                    let name = variant.name.name.as_str().to_string();
                    (name, shape, fields, json, default)
                })
                .collect();
            (
                decl.name.name.as_str().to_string(),
                &decl.generics,
                variants,
            )
        }
        _ => return None,
    };
    let mut all = Vec::new();
    let mut declared = Vec::new();
    let mut type_params = Vec::new();
    for param in &generics.params {
        match param {
            GenericParam::Lifetime(lifetime) => {
                all.push(format!("'{}", lifetime.name));
                declared.push(format!("'{}", lifetime.name));
            }
            GenericParam::Type(ident) => {
                all.push(ident.name.as_str().to_string());
                declared.push(ident.name.as_str().to_string());
                type_params.push(ident.name.as_str().to_string());
            }
            // Only `usize` is a const parameter's type.
            GenericParam::Const(ident, _) => {
                all.push(ident.name.as_str().to_string());
                declared.push(format!("const {}: usize", ident.name));
            }
        }
    }
    let wrap = |names: Vec<String>| {
        if names.is_empty() {
            String::new()
        } else {
            format!("<{}>", names.join(", "))
        }
    };
    let (params, declared) = (wrap(all), wrap(declared));
    let container_lenient = json.lenient;
    let container_default = json.default.is_some();
    let variants = variants
        .into_iter()
        .map(|(name, shape, fields, json, default)| VariantRef {
            name,
            shape,
            fields: fields
                .into_iter()
                .enumerate()
                .map(|(index, (label, ty, mut field))| {
                    (index, label, ty, {
                        // A struct's `lenient` covers fields not flattened nor given `error`.
                        field.lenient |=
                            container_lenient && !field.flatten && field.error.is_none();
                        field.whole =
                            container_default && field.default.is_none() && !field.flatten;
                        field
                    })
                })
                .map(|(index, label, ty, json)| FieldRef {
                    suffix: label.map_or_else(
                        || index.to_string(),
                        |label| source_name(label.as_str()).into_owned(),
                    ),
                    label: label.map(|label| label.to_string()),
                    ty,
                    class: class(ty),
                    json,
                })
                .collect(),
            json,
            default,
        })
        .collect();
    Some(Target {
        self_ty: format!("{name}{params}"),
        name,
        params: declared,
        type_params,
        is_enum,
        variants,
        json,
        discr: discr_of(item),
    })
}

/// The type of `item`'s discriminants, if it is an enum that writes any.
fn discr_of(item: &Item) -> Option<&'static str> {
    let ItemKind::Enum(decl) = &item.kind else {
        return None;
    };
    (decl.variants.iter().any(|variant| variant.discr.is_some()))
        .then(|| crate::resolve::discr_int(&item.attrs).name())
}

/// `value`'s discriminant, as the type `int`.
fn discr_read(value: &str, int: &str) -> String {
    format!("unsafe {{ std::intrinsics::discriminant_value({value}) }} as {int}")
}

/// The single-segment, argument-free name a type is written as, if it is one.
fn simple_name(ty: &Type) -> Option<&str> {
    match &ty.kind {
        TypeKind::Path(path, args) if path.segments.len() == 1 && args.is_empty() => {
            Some(path.segments[0].name.as_str())
        }
        _ => None,
    }
}

/// Whether `ty` is a `String` or `str`, maybe in an `Option` or a `Box` or behind a reference.
fn is_text(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Ref(_, _, inner) => is_text(inner),
        TypeKind::Path(path, args) => match (path.segments.last(), args.as_slice()) {
            (Some(last), []) => matches!(last.name.as_str(), "String" | "str"),
            (Some(last), [inner]) => {
                matches!(last.name.as_str(), "Option" | "Box") && is_text(inner)
            }
            _ => false,
        },
        _ => false,
    }
}

fn class(ty: &Type) -> Class {
    match simple_name(ty) {
        Some("f32" | "f64") => Class::Float,
        Some(name) if PRIMITIVES.contains(&name) => Class::Prim,
        _ => Class::Other,
    }
}

/// Whether `ty` holds a float by value or behind a reference.
fn has_float(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Path(_, args) => class(ty) == Class::Float || args.iter().any(has_float),
        TypeKind::Ref(_, _, inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayInfer(inner)
        | TypeKind::Slice(inner) => has_float(inner),
        TypeKind::Tuple(items) => items.iter().any(has_float),
        _ => false,
    }
}

/// Why `trait_` cannot be derived for `target`, if it cannot.
fn refusal(target: &Target, trait_: &str, asked: &[&str]) -> Option<(shiba_diag::Code, String)> {
    let name = &target.name;
    if let Some((_, needs)) = NEEDS.iter().find(|(derived, _)| *derived == trait_) {
        if let Some(missing) = needs.iter().find(|need| !asked.contains(need)) {
            return Some((
                codes::E0504,
                format!(
                    "cannot derive `{trait_}` for `{name}` without `{missing}`, its supertrait; \
                     add `{missing}` to the derive list"
                ),
            ));
        }
    }
    if matches!(trait_, "Eq" | "Ord" | "Hash") {
        let fields = target.variants.iter().flat_map(|variant| &variant.fields);
        for field in fields {
            if has_float(field.ty) {
                let what = field.label.as_deref().unwrap_or(&field.suffix);
                return Some((
                    codes::E0504,
                    format!(
                        "cannot derive `{trait_}` for `{name}`: field `{what}` has a \
                         floating-point type, which is only `PartialEq`/`PartialOrd` \
                         because NaN is not equal to itself"
                    ),
                ));
            }
        }
    }
    let rebuilds = matches!(trait_, "Deserialize");
    // An enum may have no variants; a struct always has its one.
    let tuple_struct = !target.is_enum
        && target.variants[0].shape == Shape::Tuple
        && target.variants[0].fields.len() != 1;
    if rebuilds && tuple_struct {
        return Some((
            codes::E0505,
            format!(
                "cannot derive `{trait_}` for `{name}`: a derived impl cannot rebuild a tuple \
                 struct in v0.1; use named fields or write the impl"
            ),
        ));
    }
    if trait_ == "Default" && target.is_enum {
        let marked: Vec<&VariantRef> = target.variants.iter().filter(|v| v.default).collect();
        let why = match marked.as_slice() {
            [] => Some("no variant is marked `#[default]`"),
            [one] if one.shape != Shape::Unit => {
                Some("the `#[default]` variant is not a unit variant")
            }
            [_] => None,
            _ => Some("more than one variant is marked `#[default]`"),
        };
        if let Some(why) = why {
            return Some((
                codes::E0503,
                format!(
                    "`Default` cannot be derived for the enum `{name}`: {why}; mark one unit \
                     variant `#[default]`"
                ),
            ));
        }
    }
    if target.json.untagged && target.json.tag.is_some() {
        return Some((
            codes::E0505,
            format!(
                "cannot derive `{trait_}` for `{name}`: `tag` and `untagged` are alternatives; \
                 write one of them"
            ),
        ));
    }
    if target.json.content.is_some() && target.json.content == target.json.tag {
        return Some((
            codes::E0505,
            format!(
                "cannot derive `{trait_}` for `{name}`: `tag` and `content` name the same member"
            ),
        ));
    }
    if target.json.content.is_some() && target.json.tag.is_none() {
        return Some((
            codes::E0505,
            format!("cannot derive `{trait_}` for `{name}`: `content` needs a `tag` beside it"),
        ));
    }
    if matches!(trait_, "Serialize" | "Deserialize") {
        let others: Vec<&VariantRef> = target.variants.iter().filter(|v| v.json.other).collect();
        let why = match others.as_slice() {
            [] => None,
            [one] if one.shape != Shape::Unit => Some(format!(
                "`other` variant `{}` is not a unit variant",
                one.name
            )),
            [_] if target.json.content.is_some() || target.json.untagged => {
                Some("`other` cannot go with `content` or `untagged`".into())
            }
            [_] => None,
            _ => Some("more than one variant is marked `other`".into()),
        };
        if let Some(why) = why {
            return Some((
                codes::E0505,
                format!("cannot derive `{trait_}` for `{name}`: {why}"),
            ));
        }
        if let (Some(tag), None) = (&target.json.tag, &target.json.content) {
            if let Some(variant) = target
                .variants
                .iter()
                .find(|variant| variant.shape == Shape::Tuple)
            {
                return Some((
                    codes::E0505,
                    format!(
                        "cannot derive `{trait_}` for `{name}`: the internally tagged variant \
                         `{}` has unnamed fields, which a `{tag}` member cannot carry; name its \
                         fields, or use `content` or `untagged`",
                        variant.name
                    ),
                ));
            }
        }
        for variant in &target.variants {
            for field in &variant.fields {
                if field.json.flatten && is_text(field.ty) {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `{}` is text, which has no \
                             members to `flatten`",
                            field.suffix
                        ),
                    ));
                }
                let conflict = if field.json.flatten {
                    "flatten"
                } else {
                    "skip"
                };
                if field.json.with.is_some() && (field.json.flatten || field.json.skip) {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `with` and `{conflict}` \
                             both decide how `{}` is written; keep one",
                            field.suffix
                        ),
                    ));
                }
                let error_with = [
                    (field.json.lenient, "lenient"),
                    (field.json.skip, "skip"),
                    (field.json.flatten, "flatten"),
                ];
                let clash = match error_with.iter().find(|(on, _)| *on) {
                    Some((_, other)) if field.json.error.is_some() => Some(("error", *other)),
                    _ if field.json.lenient && field.json.flatten => Some(("lenient", "flatten")),
                    _ => None,
                };
                if let Some((one, other)) = clash {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `{one}` and `{other}` \
                             both decide how `{}` is read; keep one",
                            field.suffix
                        ),
                    ));
                }
                if let Some(other) = [(field.json.skip, "skip"), (field.json.flatten, "flatten")]
                    .iter()
                    .find_map(|(on, other)| (*on && field.json.check.is_some()).then_some(other))
                {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `check` and `{other}` \
                             both decide how `{}` is read; keep one",
                            field.suffix
                        ),
                    ));
                }
                let skips = [
                    (field.json.skip_if.is_some() && field.json.skip, "skip"),
                    (
                        field.json.skip_if.is_some() && field.json.skip_if_none,
                        "skip_if_none",
                    ),
                    (
                        field.json.skip_if.is_some() && field.json.flatten,
                        "flatten",
                    ),
                ];
                if let Some((_, other)) = skips.iter().find(|(on, _)| *on) {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `skip_if` and `{other}` \
                             both decide whether `{}` is written; keep one",
                            field.suffix
                        ),
                    ));
                }
                if field.json.skip_if_none && !is_option(field.ty) {
                    return Some((
                        codes::E0505,
                        format!(
                            "cannot derive `{trait_}` for `{name}`: `skip_if_none` needs an \
                             `Option` field, and `{}` is not one",
                            field.suffix
                        ),
                    ));
                }
            }
        }
    }
    None
}

/// The expression a derived `Default` gives `field`.
fn default_value(field: &FieldRef) -> Option<String> {
    // The field's type decides which impl this is.
    let Some(name) = simple_name(field.ty) else {
        return Some("std::default::Default::default()".to_string());
    };
    Some(match field.class {
        Class::Float => "0.0".to_string(),
        Class::Prim => match name {
            "bool" => "false".to_string(),
            "char" => "'\\0'".to_string(),
            _ => "0".to_string(),
        },
        Class::Other if name == "String" => "String::new()".to_string(),
        Class::Other => {
            let _ = name;
            "std::default::Default::default()".to_string()
        }
    })
}

/// Where a field's value is read: `self.x`, or the `&T` a match arm bound.
#[derive(Clone, Copy)]
enum Side {
    /// `self.<suffix>` or `other.<suffix>` of a struct.
    Field(&'static str),
    /// The arm binding `<prefix><index>`, a reference to the field.
    Ref(&'static str),
}

impl Side {
    /// A place expression of the field's own type.
    fn place(self, field: &FieldRef, index: usize) -> String {
        match self {
            Side::Field(base) => format!("{base}.{}", field.suffix),
            Side::Ref(prefix) => format!("(*{prefix}{index})"),
        }
    }
}

/// Source text built line by line, with indentation.
struct Out {
    text: String,
    depth: usize,
}

impl Out {
    fn line(&mut self, text: &str) {
        if text.starts_with('}') {
            self.depth -= 1;
        }
        for _ in 0..self.depth {
            self.text.push_str("    ");
        }
        self.text.push_str(text);
        self.text.push('\n');
        if text.ends_with('{') {
            self.depth += 1;
        }
    }
}

/// A field naming `T::Item` bounds it by the derived trait too
/// (`T::Item: Debug`), as rustc's derive does.
fn projection_bounds(target: &Target, trait_: &str, where_: &mut Vec<Bound>) {
    let Some(first) = where_
        .iter()
        .find(|bound| {
            bound.proj.is_none()
                && target
                    .type_params
                    .iter()
                    .any(|param| param == bound.ty.name.as_str())
        })
        .cloned()
    else {
        return;
    };
    let mut found = Vec::new();
    for field in target.variants.iter().flat_map(|variant| &variant.fields) {
        projections_in(field.ty, &target.type_params, &mut found);
    }
    for (head, proj) in found {
        let mut traits = first.traits.clone();
        if matches!(trait_, "PartialEq" | "PartialOrd") {
            for reference in &mut traits {
                reference.args = vec![proj.clone()];
            }
        }
        where_.push(Bound {
            ty: head,
            proj: Some(proj),
            traits,
            lifetimes: Vec::new(),
            ..first.clone()
        });
    }
}

/// Each `T::Name` in `ty` whose `T` is one of `params`.
fn projections_in(ty: &Type, params: &[String], out: &mut Vec<(Ident, Type)>) {
    let param = |path: &shiba_ast::Path| {
        path.segments
            .first()
            .filter(|head| params.iter().any(|param| param == head.name.as_str()))
            .cloned()
    };
    match &ty.kind {
        TypeKind::Path(path, args) => {
            if path.segments.len() >= 2 {
                if let Some(head) = param(path) {
                    out.push((head, ty.clone()));
                }
            }
            for arg in args {
                projections_in(arg, params, out);
            }
        }
        // rustc bounds only the `T::Name` form, not `<T as Tr>::Name`.
        TypeKind::QPath(inner, reference, _) => {
            projections_in(inner, params, out);
            for arg in &reference.args {
                projections_in(arg, params, out);
            }
        }
        TypeKind::Ref(_, _, inner)
        | TypeKind::Ptr(_, inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayInfer(inner)
        | TypeKind::Slice(inner) => projections_in(inner, params, out),
        TypeKind::Tuple(items) | TypeKind::Qualifier(items) => {
            for item in items {
                projections_in(item, params, out);
            }
        }
        TypeKind::FnPtr(inputs, output) => {
            for input in inputs {
                projections_in(input, params, out);
            }
            if let Some(output) = output {
                projections_in(output, params, out);
            }
        }
        TypeKind::Dyn(references, _) | TypeKind::Impl(references) => {
            for reference in references {
                for arg in &reference.args {
                    projections_in(arg, params, out);
                }
                for binding in &reference.bindings {
                    projections_in(&binding.ty, params, out);
                }
            }
        }
        TypeKind::QSelf(inner, _) => projections_in(inner, params, out),
        TypeKind::Never | TypeKind::Infer | TypeKind::Const(_) => {}
    }
}

const SOME: &str = "std::option::Option::Some";
const NONE: &str = "std::option::Option::None";
const ORDERING: &str = "std::cmp::Ordering";

/// The source of one derived impl.
fn generate(target: &Target, trait_: &str) -> String {
    let self_ty = &target.self_ty;
    let (path, bound): (String, String) = match trait_ {
        "Clone" => ("std::clone::Clone".into(), "std::clone::Clone".into()),
        "Copy" => ("std::marker::Copy".into(), "std::marker::Copy".into()),
        "Debug" => ("std::fmt::Debug".into(), "std::fmt::Debug".into()),
        "Default" => (
            "std::default::Default".into(),
            "std::default::Default".into(),
        ),
        "Eq" => ("std::cmp::Eq".into(), "std::cmp::Eq".into()),
        "Hash" => ("std::hash::Hash".into(), "std::hash::Hash".into()),
        "Ord" => ("std::cmp::Ord".into(), "std::cmp::Ord".into()),
        "PartialEq" => (
            format!("std::cmp::PartialEq<{self_ty}>"),
            "std::cmp::PartialEq".into(),
        ),
        "Serialize" => (
            String::from("std::json::Serialize"),
            String::from("std::json::Serialize"),
        ),
        "Deserialize" => (
            String::from("std::json::Deserialize"),
            String::from("std::json::Deserialize"),
        ),
        _ => (
            format!("std::cmp::PartialOrd<{self_ty}>"),
            "std::cmp::PartialOrd".into(),
        ),
    };
    let mut bounds = String::new();
    for (index, param) in target.type_params.iter().enumerate() {
        bounds.push_str(if index == 0 { " where " } else { ", " });
        bounds.push_str(&format!("{param}: {bound}"));
        if matches!(trait_, "PartialEq" | "PartialOrd") {
            bounds.push_str(&format!("<{param}>"));
        }
    }
    let header = format!("impl{} {path} for {self_ty}{bounds}", target.params);
    let mut out = Out {
        text: String::new(),
        depth: 0,
    };
    if matches!(trait_, "Copy" | "Eq") {
        out.line(&format!("{header} {{}}"));
        return out.text;
    }
    out.line(&format!("{header} {{"));
    match trait_ {
        "Clone" => {
            out.line(&format!("fn clone(&self) -> {self_ty} {{"));
            for_each_arm(&mut out, target, "f", |out, variant, side| {
                let values: Vec<String> = variant
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| {
                        let place = side.place(field, index);
                        match field.class {
                            // `.clone()` on it would find the `Clone` of what it refers to.
                            _ if matches!(field.ty.kind, TypeKind::Ref(_, Mutability::Not, _)) => {
                                place
                            }
                            // By the trait's path, here and in the other derives: a type may have a
                            // method of its own with that name.
                            Class::Other => format!("std::clone::Clone::clone(&{place})"),
                            _ => place,
                        }
                    })
                    .collect();
                out.line(&format!("return {}", construct(target, variant, &values)));
            });
        }
        "Debug" => {
            out.line("fn fmt(&self, formatter: &mut std::fmt::Formatter) {");
            for_each_arm(&mut out, target, "f", |out, variant, side| {
                let tuple = variant.shape == Shape::Tuple;
                if variant.shape == Shape::Unit || variant.fields.is_empty() {
                    write_str(out, &variant.name);
                    return;
                }
                // `debug_entry` puts each field on its own line under `{:#?}`.
                let open = format!("{}{}", variant.name, if tuple { "(" } else { " {" });
                for (index, field) in variant.fields.iter().enumerate() {
                    out.line(&format!(
                        "formatter.debug_entry({}, \"{open}\", {})",
                        index == 0,
                        !tuple
                    ));
                    if let Some(label) = &field.label {
                        out.line(&format!("formatter.write_literal(\"{label}: \")"));
                    }
                    out.line(&format!(
                        "formatter.write_debug(&{})",
                        side.place(field, index)
                    ));
                }
                out.line(&format!(
                    "formatter.debug_close(true, \"\", \"{}\", {})",
                    if tuple { ")" } else { "}" },
                    !tuple
                ));
            });
        }
        "Default" => {
            out.line(&format!("fn default() -> {self_ty} {{"));
            // An enum's is its `#[default]` unit variant (`refusal` checked).
            let variant = target
                .variants
                .iter()
                .find(|variant| variant.default)
                .unwrap_or(&target.variants[0]);
            let values: Vec<String> = variant
                .fields
                .iter()
                .map(|field| default_value(field).unwrap_or_default())
                .collect();
            out.line(&format!("return {}", construct(target, variant, &values)));
        }
        "Hash" => {
            // `H` may be the type or one of its parameters.
            let mut hasher = String::from("H");
            while (self_ty.split(|c: char| !c.is_alphanumeric() && c != '_')).any(|w| w == hasher) {
                hasher.push('H');
            }
            out.line(&format!(
                "fn hash<{hasher}>(&self, state: &mut {hasher}) where {hasher}: std::hash::Hasher {{"
            ));
            let tagged = target.is_enum && target.variants.len() > 1;
            let mut tags = 0..;
            for_each_arm(&mut out, target, "f", |out, variant, side| {
                if tagged {
                    match target.discr {
                        Some(int) => {
                            out.line(&format!("let tag: {int} = {}", discr_read("self", int)));
                        }
                        None => out.line(&format!("let tag: usize = {}", tags.next().unwrap_or(0))),
                    }
                    out.line("std::hash::Hash::hash(&tag, &mut *state)");
                }
                for (index, field) in variant.fields.iter().enumerate() {
                    let place = side.place(field, index);
                    out.line(&format!("std::hash::Hash::hash(&{place}, &mut *state)"));
                }
            });
        }
        "PartialEq" => {
            out.line(&format!("fn eq(&self, other: &{self_ty}) -> bool {{"));
            compare(&mut out, target, Compare::Eq);
            out.line("return true");
        }
        "PartialOrd" => {
            out.line(&format!(
                "fn partial_cmp(&self, other: &{self_ty}) -> std::option::Option<{ORDERING}> {{"
            ));
            compare(&mut out, target, Compare::PartialOrd);
            out.line(&format!("return {SOME}({ORDERING}::Equal)"));
        }
        "Serialize" => {
            out.line("fn to_json(&self) -> std::json::Value {");
            if target.is_enum {
                out.line(target.match_self());
                for variant in &target.variants {
                    out.line(&format!("{} => {{", pattern(target, variant, Some("l"))));
                    serialize(&mut out, target, variant, Side::Ref("l"));
                    out.line("}");
                }
                out.line("}");
            } else {
                serialize(&mut out, target, &target.variants[0], Side::Field("self"));
            }
        }
        "Deserialize" => {
            out.line(&format!(
                "fn from_json(value: &std::json::Value) -> std::result::Result<{self_ty}, std::json::JsonError> {{"
            ));
            if target.is_enum {
                deserialize_enum(&mut out, target);
            } else {
                deserialize_struct(&mut out, target);
            }
        }
        _ => {
            out.line(&format!(
                "fn cmp(&self, other: &{self_ty}) -> {ORDERING} {{"
            ));
            compare(&mut out, target, Compare::Ord);
            out.line(&format!("return {ORDERING}::Equal"));
        }
    }
    out.line("}");
    if trait_ == "Deserialize" {
        keys_method(&mut out, target);
        read_method(&mut out, target, self_ty);
    }
    out.line("}");
    if trait_ == "Deserialize" && target.is_enum && target.json.untagged {
        out.line(&format!("impl{} {self_ty}{bounds} {{", target.params));
        untagged_reads(&mut out, target, self_ty);
        out.line("}");
    }
    if trait_ == "Serialize" && !target.json.views.is_empty() {
        out.line(&format!("impl{} {self_ty}{bounds} {{", target.params));
        for view in &target.json.views {
            out.line(&format!(
                "pub fn to_json_{}(&self) -> std::json::Value {{",
                view.name
            ));
            write_view(&mut out, target, view);
            out.line("}");
        }
        out.line("}");
    }
    out.text
}

/// `formatter.write_str("text")`
fn write_str(out: &mut Out, text: &str) {
    out.line(&format!("formatter.write_str(\"{text}\")"));
}

/// `Name { a: x }`, `Name::V(x, y)` or `Name::V`.
fn construct(target: &Target, variant: &VariantRef, values: &[String]) -> String {
    let path = path_of(target, variant);
    match variant.shape {
        Shape::Unit => path,
        Shape::Tuple => format!("{path}({})", values.join(", ")),
        Shape::Named => {
            let parts: Vec<String> = variant
                .fields
                .iter()
                .zip(values)
                .map(|(field, value)| format!("{}: {value}", field.suffix))
                .collect();
            format!("{path} {{ {} }}", parts.join(", "))
        }
    }
}

fn path_of(target: &Target, variant: &VariantRef) -> String {
    if target.is_enum {
        format!("{}::{}", target.name, variant.name)
    } else {
        target.name.clone()
    }
}

/// A pattern for `variant` binding each field to `<prefix><index>`, or with
/// every field ignored when `prefix` is `None`.
fn pattern(target: &Target, variant: &VariantRef, prefix: Option<&str>) -> String {
    let path = path_of(target, variant);
    let bind = |index: usize| prefix.map_or_else(|| "_".to_string(), |p| format!("{p}{index}"));
    match variant.shape {
        Shape::Unit => path,
        Shape::Tuple => {
            let parts: Vec<String> = (0..variant.fields.len()).map(bind).collect();
            format!("{path}({})", parts.join(", "))
        }
        Shape::Named if prefix.is_none() => format!("{path} {{ .. }}"),
        Shape::Named => {
            let parts: Vec<String> = variant
                .fields
                .iter()
                .enumerate()
                .map(|(index, field)| format!("{}: {}", field.suffix, bind(index)))
                .collect();
            format!("{path} {{ {} }}", parts.join(", "))
        }
    }
}

/// Run `body` once per variant: for a struct with `self.<field>`, for an enum
/// inside an arm of `match self` that binds each field as `&T`.
fn for_each_arm(
    out: &mut Out,
    target: &Target,
    prefix: &'static str,
    mut body: impl FnMut(&mut Out, &VariantRef, Side),
) {
    if !target.is_enum {
        body(out, &target.variants[0], Side::Field("self"));
        return;
    }
    out.line(target.match_self());
    for variant in &target.variants {
        out.line(&format!("{} => {{", pattern(target, variant, Some(prefix))));
        body(out, variant, Side::Ref(prefix));
        out.line("}");
    }
    out.line("}");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Compare {
    Eq,
    PartialOrd,
    Ord,
}

/// The field-by-field comparison of `self` and `other`, returning early on
/// the first difference. An enum compares variant positions first.
fn compare(out: &mut Out, target: &Target, how: Compare) {
    if !target.is_enum {
        let (left, right) = (Side::Field("self"), Side::Field("other"));
        compare_fields(out, &target.variants[0], left, right, how);
        return;
    }
    let several = target.variants.len() > 1;
    if how == Compare::Eq {
        // A different variant is unequal.
        out.line(target.match_self());
        for variant in &target.variants {
            out.line(&format!("{} => {{", pattern(target, variant, Some("l"))));
            out.line("match other {");
            out.line(&format!("{} => {{", pattern(target, variant, Some("r"))));
            compare_fields(out, variant, Side::Ref("l"), Side::Ref("r"), how);
            out.line("return true");
            out.line("}");
            if several {
                out.line("_ => {");
                out.line("return false");
                out.line("}");
            }
            out.line("}");
            out.line("}");
        }
        out.line("}");
        return;
    }
    if several {
        for (name, scrutinee) in [("left", "self"), ("right", "other")] {
            // rustc orders by discriminant.
            if let Some(int) = target.discr {
                let read = discr_read(scrutinee, int);
                out.line(&format!("let {name}: {int} = {read}"));
                continue;
            }
            out.line(&format!("let {name}: usize = match {scrutinee} {{"));
            for (index, variant) in target.variants.iter().enumerate() {
                out.line(&format!("{} => {{", pattern(target, variant, None)));
                out.line(&index.to_string());
                out.line("}");
            }
            out.line("}");
        }
        let (less, greater) = ordering_results(how);
        out.line("if left < right {");
        out.line(&format!("return {less}"));
        out.line("}");
        out.line("if right < left {");
        out.line(&format!("return {greater}"));
        out.line("}");
    }
    out.line(target.match_self());
    for variant in &target.variants {
        out.line(&format!("{} => {{", pattern(target, variant, Some("l"))));
        if !variant.fields.is_empty() {
            out.line("match other {");
            out.line(&format!("{} => {{", pattern(target, variant, Some("r"))));
            compare_fields(out, variant, Side::Ref("l"), Side::Ref("r"), how);
            out.line("}");
            // The variants already compared equal; `other` is a reference,
            // so every other variant is listed.
            for other in &target.variants {
                if other.name != variant.name {
                    out.line(&format!("{} => {{}}", pattern(target, other, None)));
                }
            }
            out.line("}");
        }
        out.line("}");
    }
    out.line("}");
}

/// What `Less` and `Greater` are written as in the comparison's result type.
fn ordering_results(how: Compare) -> (String, String) {
    match how {
        Compare::Ord => (format!("{ORDERING}::Less"), format!("{ORDERING}::Greater")),
        _ => (
            format!("{SOME}({ORDERING}::Less)"),
            format!("{SOME}({ORDERING}::Greater)"),
        ),
    }
}

/// Compare each field of `variant`, `left` against `right`.
fn compare_fields(out: &mut Out, variant: &VariantRef, left: Side, right: Side, how: Compare) {
    let (less, greater) = ordering_results(how);
    for (index, field) in variant.fields.iter().enumerate() {
        let l = left.place(field, index);
        let r = right.place(field, index);
        match (how, field.class) {
            (Compare::Eq, Class::Prim | Class::Float) => {
                out.line(&format!("if {l} != {r} {{"));
                out.line("return false");
                out.line("}");
            }
            (Compare::Eq, Class::Other) => {
                out.line(&format!("if !std::cmp::PartialEq::eq(&{l}, &{r}) {{"));
                out.line("return false");
                out.line("}");
            }
            (_, Class::Prim) => {
                out.line(&format!("if {l} < {r} {{"));
                out.line(&format!("return {less}"));
                out.line("}");
                out.line(&format!("if {r} < {l} {{"));
                out.line(&format!("return {greater}"));
                out.line("}");
            }
            (Compare::PartialOrd, _) => {
                out.line(&format!(
                    "let order{index} = std::cmp::PartialOrd::partial_cmp(&{l}, &{r})"
                ));
                out.line(&format!("match order{index} {{"));
                out.line(&format!("{SOME}({ORDERING}::Equal) => {{}}"));
                out.line("_ => {");
                out.line(&format!("return order{index}"));
                out.line("}");
                out.line("}");
            }
            _ => {
                out.line(&format!(
                    "let order{index} = std::cmp::Ord::cmp(&{l}, &{r})"
                ));
                out.line(&format!("match order{index} {{"));
                out.line(&format!("{ORDERING}::Equal => {{}}"));
                out.line("_ => {");
                out.line(&format!("return order{index}"));
                out.line("}");
                out.line("}");
            }
        }
    }
}

/// The body of a derived `to_json`: a unit variant is a string, a newtype its
/// field's JSON, a longer tuple an array, a named one an object, and an enum wraps a payload in a one-member
/// object named after the variant unless it is tagged or untagged.
fn serialize(out: &mut Out, target: &Target, variant: &VariantRef, side: Side) {
    let tag = target.json.tag.as_deref();
    let untagged = target.json.untagged;
    if variant.shape == Shape::Unit {
        if !target.is_enum || untagged {
            out.line("return std::json::Value::Null");
            return;
        }
        if let Some(tag) = tag {
            out.line("let mut fields = std::json::Object::new()");
            push_tag(out, tag, &target.variant_name(variant));
            out.line("return std::json::Value::Object(fields)");
            return;
        }
        out.line(&format!(
            "return std::json::Value::String(std::string::String::from(\"{}\"))",
            target.variant_name(variant)
        ));
        return;
    }
    let adjacent = tag.zip(target.json.content.as_deref());
    let tag = tag.filter(|_| adjacent.is_none());
    if variant.shape == Shape::Tuple && variant.fields.len() == 1 {
        let field = &variant.fields[0];
        out.line(&format!(
            "let payload = {}",
            encoded(field, &side.place(field, 0))
        ));
    } else if variant.shape == Shape::Tuple {
        out.line("let mut items: std::vec::Vec<std::json::Value> = std::vec::Vec::new()");
        for (index, field) in variant.fields.iter().enumerate() {
            out.line(&format!(
                "items.push({})",
                encoded(field, &side.place(field, index))
            ));
        }
        out.line("let payload = std::json::Value::Array(items)");
    } else {
        out.line("let mut fields = std::json::Object::new()");
        if let Some(tag) = tag {
            push_tag(out, tag, &target.variant_name(variant));
        }
        write_members(out, target, variant, side);
        out.line("let payload = std::json::Value::Object(fields)");
    }
    if !target.is_enum || untagged || tag.is_some() {
        out.line("return payload");
        return;
    }
    if let Some((tag, content)) = adjacent {
        out.line("let mut fields = std::json::Object::new()");
        push_tag(out, tag, &target.variant_name(variant));
        out.line(&format!(
            "fields.insert(std::string::String::from(\"{content}\"), payload)"
        ));
        out.line("return std::json::Value::Object(fields)");
        return;
    }
    out.line("let mut members = std::json::Object::new()");
    out.line(&format!(
        "members.insert(std::string::String::from(\"{}\"), payload)",
        target.variant_name(variant)
    ));
    out.line("return std::json::Value::Object(members)");
}

/// `fields.insert("<tag>", "Variant")`.
fn push_tag(out: &mut Out, tag: &str, name: &str) {
    out.line(&format!(
        "fields.insert(std::string::String::from(\"{tag}\"), std::json::Value::String(std::string::String::from(\"{name}\")))"
    ));
}

/// One `fields.insert` per member, honouring `skip`, `skip_if_none`,
/// `flatten` and the member's name.
fn write_members(out: &mut Out, target: &Target, variant: &VariantRef, side: Side) {
    for (index, field) in variant.fields.iter().enumerate() {
        if !field.json.skip {
            write_member(
                out,
                field,
                &side.place(field, index),
                &target.field_name(field),
            );
        }
    }
}

/// `to_json_<name>`'s body: the listed fields in order, `skip` ignored.
fn write_view(out: &mut Out, target: &Target, view: &View) {
    out.line("let mut fields = std::json::Object::new()");
    let fields = &target.variants[0].fields;
    for (name, member, _) in &view.fields {
        // `check_views` found every field.
        let Some(field) = fields.iter().find(|f| f.label.as_deref() == Some(name)) else {
            continue;
        };
        let member = member.clone().unwrap_or_else(|| target.field_name(field));
        write_member(out, field, &format!("self.{}", field.suffix), &member);
    }
    out.line("return std::json::Value::Object(fields)");
}

/// One member `name` from `place`, honouring `flatten`, `with`, `skip_if_none` and `skip_if`.
fn write_member(out: &mut Out, field: &FieldRef, place: &str, name: &str) {
    if field.json.flatten {
        out.line(&format!("match {}.as_object() {{", to_json(place)));
        out.line("std::option::Option::Some(inner) => {");
        out.line("fields.merge(inner)");
        out.line("}");
        out.line("std::option::Option::None => {");
        // A unit variant is its name with `null` here.
        out.line(&format!(
            "if let std::json::Value::String(name) = {} {{",
            to_json(place)
        ));
        out.line("fields.insert(name, std::json::Value::Null)");
        out.line("}");
        out.line("}");
        out.line("}");
        return;
    }
    let value = encoded(field, place);
    let guard = match (&field.json.skip_if, field.json.skip_if_none) {
        (Some(path), _) => Some(format!("if !{path}(&{place}) {{")),
        (None, true) => Some(format!("if {place}.is_some() {{")),
        _ => None,
    };
    if let Some(guard) = &guard {
        out.line(guard);
    }
    out.line(&format!(
        "fields.insert(std::string::String::from(\"{name}\"), {value})"
    ));
    if guard.is_some() {
        out.line("}");
    }
}

/// The call of `Serialize` for `place`.
fn to_json(place: &str) -> String {
    format!("std::json::Serialize::to_json(&{place})")
}

/// `place`'s JSON: `m::to_json(&place)` under `with = "m"`, else that of its `Serialize`.
fn encoded(field: &FieldRef, place: &str) -> String {
    match &field.json.with {
        Some((module, _)) => format!("{module}::to_json(&{place})"),
        None => to_json(place),
    }
}

/// `let members = match value.as_object() { ... }`, returning early when the
/// value is not an object.
fn object_binding(out: &mut Out) {
    object_or(out, "std::json::JsonError::of(\"expected an object\")");
}

/// [`object_binding`] with the error `otherwise`.
fn object_or(out: &mut Out, otherwise: &str) {
    out.line("let members = match value.as_object() {");
    out.line("std::option::Option::Some(members) => {");
    out.line("members");
    out.line("}");
    out.line("std::option::Option::None => {");
    out.line(&format!("return std::result::Result::Err({otherwise})"));
    out.line("}");
    out.line("}");
}

/// Whether a missing member makes the field `Default::default()`.
fn missing_is_default(field: &FieldRef) -> bool {
    matches!(field.json.default, Some(None)) || (is_option(field.ty) && !field.json.whole)
}

/// What a missing member makes the field, unless it is the default of its type:
/// a call of the function it names, or its place in the struct's own default.
fn own_default(field: &FieldRef) -> Option<String> {
    match &field.json.default {
        Some(Some(path)) => Some(format!("{path}()")),
        None if field.json.whole => Some(format!("__json_default.{}", field.suffix)),
        _ => None,
    }
}

/// The names that field `index` reads, its own first: not one that an earlier field has as its
/// name or an alias, as in serde, nor the tag as an alias. Empty when it never reads.
fn names_of(target: &Target, variant: &VariantRef, index: usize) -> Vec<String> {
    let mut taken: Vec<String> = Vec::new();
    for field in &variant.fields[..index] {
        if !field.json.unread() && !field.json.flatten {
            taken.push(target.field_name(field));
            taken.extend(field.json.aliases.iter().cloned());
        }
    }
    let field = &variant.fields[index];
    let mut names = Vec::new();
    let mut add = |name: String| {
        if !taken.contains(&name) {
            taken.push(name.clone());
            names.push(name);
        }
    };
    add(target.field_name(field));
    let tag = target
        .json
        .tag
        .as_ref()
        .filter(|_| target.json.content.is_none());
    for alias in &field.json.aliases {
        if Some(alias) != tag {
            add(alias.clone());
        }
    }
    names
}

/// The member that holds field `index` when a struct is read from an array. One that no name is
/// left for reads only there, so its member has a name that no text would use.
fn slot_of(target: &Target, variant: &VariantRef, index: usize) -> String {
    let first = names_of(target, variant, index).into_iter().next();
    first.unwrap_or_else(|| format!("\\0{index}"))
}

/// Read one named field of `source` into `f<index>`, then run its `check`.
fn field_read(out: &mut Out, target: &Target, variant: &VariantRef, index: usize, source: &str) {
    let field = &variant.fields[index];
    let names = names_of(target, variant, index);
    if names.len() > 1 && !field.json.unread() && !field.json.flatten {
        out.line(&format!(
            "std::json::check_once({source}, \"{}\", &[{}])?",
            target.field_name(field),
            quoted(&names)
        ));
    }
    read_value(out, target, variant, index, source);
    field_check(out, field, index);
}

/// Run the `check` of the field read into `f<index>`.
fn field_check(out: &mut Out, field: &FieldRef, index: usize) {
    check_call(out, field, &format!("&f{index}"));
}

/// Run the `check` of `field` on the reference `value`.
fn check_call(out: &mut Out, field: &FieldRef, value: &str) {
    if let Some(path) = &field.json.check {
        out.line(&format!(
            "if let std::result::Result::Err(text) = {path}({value}) {{"
        ));
        out.line("return std::result::Result::Err(std::json::JsonError::of(&text))");
        out.line("}");
    }
}

fn read_value(out: &mut Out, target: &Target, variant: &VariantRef, index: usize, source: &str) {
    let field = &variant.fields[index];
    let var = format!("f{index}");
    let name = target.field_name(field);
    if field.json.flatten {
        out.line(&format!(
            "let {var} = std::json::read_flat(&mut __json_rest, \"{name}\")?"
        ));
        return;
    }
    if field.json.unread() {
        // serde's `skip` and `skip_deserializing`: the member is never read.
        let value =
            own_default(field).unwrap_or_else(|| "std::default::Default::default()".to_string());
        out.line(&format!("let {var} = {value}"));
        return;
    }
    let mut names = names_of(target, variant, index);
    if names.is_empty() {
        names.push(slot_of(target, variant, index));
    }
    let names = quoted(&names);
    let args = format!("{source}, \"{name}\", &[{names}]");
    let member = format!("std::json::member_opt({source}, &[{names}])");
    if field.json.lenient || field.json.error.is_some() {
        lenient_read(out, field, &var, &args, &member);
        return;
    }
    if let Some((module, _)) = &field.json.with {
        let missing = match own_default(field) {
            Some(value) => value,
            _ if missing_is_default(field) => "std::default::Default::default()".to_string(),
            _ => format!(
                "return std::result::Result::Err(std::json::JsonError::of(\"missing field `{name}`\"))"
            ),
        };
        out.line(&format!("let {var} = match {member} {{"));
        out.line("std::option::Option::Some(found) => {");
        out.line(&format!("match {module}::from_json(found) {{"));
        out.line("std::result::Result::Ok(inner) => {");
        out.line("inner");
        out.line("}");
        out.line("std::result::Result::Err(error) => {");
        out.line(&format!(
            "return std::result::Result::Err(std::json::JsonError::at(\"{name}\", error))"
        ));
        out.line("}");
        out.line("}");
        out.line("}");
        out.line("std::option::Option::None => {");
        out.line(&missing);
        out.line("}");
        out.line("}");
        return;
    }
    if let Some(value) = own_default(field) {
        out.line(&format!(
            "let {var} = match std::json::read_field({args})? {{"
        ));
        out.line("std::option::Option::Some(found) => {");
        out.line("found");
        out.line("}");
        out.line("std::option::Option::None => {");
        out.line(&value);
        out.line("}");
        out.line("}");
    } else if missing_is_default(field) {
        out.line(&format!(
            "let {var} = std::json::read_field_or_default({args})?"
        ));
    } else {
        out.line(&format!("let {var} = std::json::require_field({args})?"));
    }
}

/// A `lenient` or `error` field's read: a missing member gives the default or
/// the error, a mistyped one the default (`lenient`) or the error.
fn lenient_read(out: &mut Out, field: &FieldRef, var: &str, args: &str, member: &str) {
    let default = match own_default(field) {
        Some(value) => Some(value),
        _ if field.json.lenient || missing_is_default(field) => {
            Some("std::default::Default::default()".to_string())
        }
        _ => None,
    };
    let refuse = field.json.error.as_ref().map(|text| {
        let text = text
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        format!("return std::result::Result::Err(std::json::JsonError::of(\"{text}\"))")
    });
    // `lenient` always has a default; otherwise `error` is set.
    let mistyped = if field.json.lenient {
        &default
    } else {
        &refuse
    };
    let mistyped = mistyped.clone().unwrap_or_default();
    let missing = default.or(refuse).unwrap_or_default();
    if let Some((module, _)) = &field.json.with {
        out.line(&format!("let {var} = match {member} {{"));
        out.line("std::option::Option::Some(found) => {");
        out.line(&format!("match {module}::from_json(found) {{"));
        out.line("std::result::Result::Ok(inner) => {");
        out.line("inner");
        out.line("}");
        out.line("std::result::Result::Err(_) => {");
        out.line(&mistyped);
        out.line("}");
        out.line("}");
        out.line("}");
        out.line("std::option::Option::None => {");
    } else {
        out.line(&format!(
            "let {var} = match std::json::read_field({args}) {{"
        ));
        out.line("std::result::Result::Ok(std::option::Option::Some(found)) => {");
        out.line("found");
        out.line("}");
        out.line("std::result::Result::Err(_) => {");
        out.line(&mistyped);
        out.line("}");
        out.line("std::result::Result::Ok(std::option::Option::None) => {");
    }
    out.line(&missing);
    out.line("}");
    out.line("}");
}

/// The expressions a variant's fields are built from, after their reads.
fn field_values(out: &mut Out, target: &Target, variant: &VariantRef, source: &str) -> Vec<String> {
    if variant.shape == Shape::Tuple && variant.fields.len() == 1 {
        // A newtype is its payload's JSON, as serde.
        return vec![format!("std::json::Deserialize::from_json({source})?")];
    }
    if variant.shape == Shape::Tuple {
        return variant
            .fields
            .iter()
            .enumerate()
            .map(|(index, _)| format!("std::json::read_element({source}, {index})?"))
            .collect();
    }
    if flattens(variant) {
        // serde: a flattened field sees what no other field reads, the tag too.
        let mut known = members_read(target, variant);
        if target.is_enum && target.json.content.is_none() {
            known.extend(target.json.tag.clone());
        }
        out.line(&format!(
            "let mut __json_rest = std::json::unread({source}, &[{}])",
            quoted(&known)
        ));
    }
    let mut values = Vec::new();
    for index in 0..variant.fields.len() {
        field_read(out, target, variant, index, source);
        values.push(format!("f{index}"));
    }
    if target.json.deny_unknown_fields && flattens(variant) {
        // serde: only a struct or an enum takes what it reads, a map does not.
        out.line(&format!(
            "std::json::check_unknown(&__json_rest, &[{}])?",
            quoted(&target.json.allow)
        ));
    }
    values
}

/// Whether a field of `variant` reads what the others leave.
fn flattens(variant: &VariantRef) -> bool {
    variant.fields.iter().any(|field| field.json.flatten)
}

/// The member names and aliases the fields of `variant` read themselves.
fn members_read(target: &Target, variant: &VariantRef) -> Vec<String> {
    let mut read = Vec::new();
    for (index, field) in variant.fields.iter().enumerate() {
        if !field.json.unread() && !field.json.flatten {
            read.extend(names_of(target, variant, index));
        }
    }
    read
}

/// The end of a call that reads `variant` from an array, as serde: what is expected, the
/// names of the fields in order, those that must be there, and those whose `error` tells
/// that they are missing. `None` with a flattened field, and for a `lenient` struct, which
/// would make defaults of any array.
fn by_position(target: &Target, variant: &VariantRef) -> Option<String> {
    if variant.shape != Shape::Named || flattens(variant) || target.json.lenient {
        return None;
    }
    let (mut names, mut needed, mut told) = (Vec::new(), Vec::new(), Vec::new());
    let read = variant.fields.iter().enumerate();
    for (index, field) in read.filter(|(_, field)| !field.json.unread()) {
        let (json, name) = (&field.json, slot_of(target, variant, index));
        names.push(name.clone());
        if json.default.is_some() || json.whole || json.lenient {
            continue;
        }
        // serde: an `Option` too must be there.
        if json.error.is_some() && !is_option(field.ty) {
            told.push(name);
        } else {
            needed.push(name);
        }
    }
    let expected = if target.is_enum {
        format!("struct variant {}::{}", target.name, variant.name)
    } else {
        format!("struct {}", target.name)
    };
    Some(format!(
        "\"{expected}\", &[{}], &[{}], &[{}]",
        quoted(&names),
        quoted(&needed),
        quoted(&told)
    ))
}

/// `"a", "b"`.
fn quoted(names: &[String]) -> String {
    let list: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    list.join(", ")
}

/// The `__json_keys` override: a newtype's are its field's, a plain struct's
/// its members, an externally tagged enum's its variants, one's with `tag` and `content`
/// those two. Others take none.
fn keys_method(out: &mut Out, target: &Target) {
    const HEADER: &str =
        "fn __json_keys() -> std::option::Option<(std::vec::Vec<std::string::String>, bool)> {";
    const OWN: &str = "fn __json_own(__json_own: &std::json::Value, __json_taken: &mut usize) -> \
        std::result::Result<Self, std::json::JsonError> {";
    let mut one = false;
    let keys = if let (true, Some(tag), Some(content)) =
        (target.is_enum, &target.json.tag, &target.json.content)
    {
        let names: Vec<String> = (target.variants.iter())
            .map(|variant| target.variant_name(variant))
            .collect();
        out.line(OWN);
        out.line(&format!(
            "return std::json::read_tagged(__json_own, \"{tag}\", &[{}], __json_taken)",
            quoted(&names)
        ));
        out.line("}");
        vec![tag.clone(), content.clone()]
    } else if target.is_enum {
        if target.json.tag.is_some() || target.json.untagged {
            return;
        }
        one = true;
        target
            .variants
            .iter()
            .map(|variant| target.variant_name(variant))
            .collect()
    } else if target.variants[0].shape == Shape::Named {
        let first = &target.variants[0];
        let read = members_read(target, first);
        if flattens(first) || read.is_empty() {
            return;
        }
        out.line(OWN);
        read_own(out, target, first);
        out.line("}");
        read
    } else if target.variants[0].shape == Shape::Tuple {
        out.line(HEADER);
        out.line(&format!(
            "return std::json::keys_through::<_, {}>({})",
            target.self_ty, target.name
        ));
        out.line("}");
        // A lenient one makes a default of what does not read, in `from_json`.
        if !target.variants[0].fields[0].json.lenient {
            out.line(OWN);
            out.line(&format!(
                "return std::result::Result::Ok({}(std::json::Deserialize::__json_own(__json_own, __json_taken)?))",
                target.name
            ));
            out.line("}");
        }
        return;
    } else {
        return;
    };
    if keys.is_empty() {
        return;
    }
    let list: Vec<String> = keys
        .iter()
        .map(|key| format!("std::string::String::from(\"{key}\")"))
        .collect();
    out.line(HEADER);
    out.line("let mut keys: std::vec::Vec<std::string::String> = std::vec::Vec::new()");
    for key in list {
        out.line(&format!("keys.push({key})"));
    }
    out.line(&format!("return {SOME}((keys, {one}))"));
    out.line("}");
}

/// The `None` that a field's variable starts as. A `check` runs before the constructor tells
/// the type, so it is told here where that can be done.
fn none_of(target: &Target, field: &FieldRef) -> String {
    match &field.json.default {
        _ if field.json.check.is_none() => NONE.to_string(),
        _ if !target.is_enum => {
            format!(
                "std::json::no_field(fn(own: &Self) {{ &own.{} }})",
                field.suffix
            )
        }
        Some(Some(path)) => format!("std::json::no_default({path})"),
        _ => NONE.to_string(),
    }
}

/// The body of a plain struct's `__json_own`: as serde, the members are read once, in the order
/// of the document, up to one that does not read or that its field already has.
fn read_own(out: &mut Out, target: &Target, variant: &VariantRef) {
    let read = |index: &usize| !variant.fields[*index].json.unread();
    let all = 0..variant.fields.len();
    default_binding(out, target);
    for index in all.clone().filter(read) {
        out.line(&format!("let mut __json_seen{index} = false"));
        let none = none_of(target, &variant.fields[index]);
        out.line(&format!("let mut __json_f{index} = {none}"));
    }
    out.line("let mut __json_at = 0usize");
    out.line("if let std::option::Option::Some(members) = __json_own.as_object() {");
    out.line("for (__json_key, __json_member) in members.iter() {");
    out.line("__json_at += 1");
    let refuse = |out: &mut Out| {
        out.line("*__json_taken = __json_at");
        out.line("return std::result::Result::Err(std::json::JsonError::of(\"no value\"))");
    };
    for index in all.clone().filter(read) {
        let field = &variant.fields[index];
        let tests: Vec<String> = (names_of(target, variant, index).iter())
            .map(|name| format!("__json_key.as_str() == \"{name}\""))
            .collect();
        if tests.is_empty() {
            continue;
        }
        out.line(&format!("if {} {{", tests.join(" || ")));
        out.line(&format!("if __json_seen{index} {{"));
        refuse(out);
        out.line("}");
        out.line(&format!("__json_seen{index} = true"));
        let from = match &field.json.with {
            Some((module, _)) => format!("{module}::from_json"),
            None => "std::json::from_value".to_string(),
        };
        out.line(&format!("match {from}(__json_member) {{"));
        out.line(&format!("std::result::Result::Ok(f{index}) => {{"));
        out.line(&format!("__json_f{index} = {SOME}(f{index})"));
        if let Some(path) = &field.json.check {
            out.line(&format!(
                "if let {SOME}(__json_found) = &__json_f{index} {{"
            ));
            out.line(&format!(
                "if let std::result::Result::Err(_) = {path}(__json_found) {{"
            ));
            refuse(out);
            out.line("}");
            out.line("}");
        }
        out.line("}");
        if field.json.with.is_some() && !field.json.lenient && field.json.error.is_none() {
            // As in `from_json`, for a function generic in its error.
            out.line("std::result::Result::Err(error) => {");
            out.line("let _: std::json::JsonError = error");
        } else {
            out.line("std::result::Result::Err(_) => {");
        }
        // A `lenient` field becomes what it is when missing.
        if !field.json.lenient {
            refuse(out);
        }
        out.line("}");
        out.line("}");
        out.line("continue");
        out.line("}");
    }
    out.line("}");
    out.line("}");
    out.line("let __json_none = std::json::Value::Null");
    let mut values = Vec::new();
    for index in all {
        if read(&index) {
            out.line(&format!("let f{index} = match __json_f{index} {{"));
            out.line("std::option::Option::Some(found) => {");
            out.line("found");
            out.line("}");
            out.line("std::option::Option::None => {");
            field_read(out, target, variant, index, "&__json_none");
            out.line(&format!("f{index}"));
            out.line("}");
            out.line("}");
        } else {
            field_read(out, target, variant, index, "&__json_none");
        }
        values.push(format!("f{index}"));
    }
    out.line(&format!(
        "return std::result::Result::Ok({})",
        construct(target, variant, &values)
    ));
}

/// The `__json_read` override: from the text, with no `Value` of the whole. What needs
/// one (`flatten`, a tagged or untagged enum, `lenient`) keeps the trait's.
fn read_method(out: &mut Out, target: &Target, self_ty: &str) {
    let first = &target.variants.first();
    let kept = if target.is_enum {
        target.json.tag.is_some() || target.json.untagged
    } else {
        first.is_some_and(|first| {
            flattens(first) || (first.shape == Shape::Tuple && first.fields[0].json.lenient)
        })
    };
    if kept || target.variants.is_empty() {
        return;
    }
    out.line(&format!(
        "fn __json_read(__json_input: &mut std::json::Reader) -> std::result::Result<{self_ty}, std::json::JsonError> {{"
    ));
    if target.is_enum {
        read_external(out, target);
    } else {
        let variant = &target.variants[0];
        match variant.shape {
            Shape::Unit => small_only(out),
            Shape::Tuple => {
                let made = construct(target, variant, &["__json_input.read()?".to_string()]);
                out.line(&format!("return std::result::Result::Ok({made})"));
            }
            Shape::Named => {
                out.line("if !__json_input.open_object()? {");
                if by_position(target, variant).is_some() {
                    told_of(out, "value");
                } else {
                    small_only(out);
                }
                out.line("}");
                let values = read_members(out, target, variant, target.json.deny_unknown_fields);
                let made = construct(target, variant, &values);
                out.line(&format!("return std::result::Result::Ok({made})"));
            }
        }
    }
    out.line("}");
}

/// Read a value that is no container, or refuse one that is.
fn small_only(out: &mut Out) {
    told_of(out, "small");
}

/// Leave the next value, as the reader's method `read` gives it, to `from_json`.
fn told_of(out: &mut Out, read: &str) {
    out.line(&format!("let __json_value = __json_input.{read}()?"));
    out.line(
        "return __json_input.told(<Self as std::json::Deserialize>::from_json(&__json_value))",
    );
}

/// An externally tagged enum: the name says what to read the payload as.
fn read_external(out: &mut Out, target: &Target) {
    out.line("if !__json_input.open_object()? {");
    small_only(out);
    out.line("}");
    out.line("let mut __json_members = std::json::Object::new()");
    out.line(&format!(
        "if let {SOME}(__json_name) = __json_input.next_key()? {{"
    ));
    let mut whole = Vec::new();
    for variant in &target.variants {
        let name = target.variant_name(variant);
        let open = match variant.shape {
            Shape::Unit => continue,
            Shape::Named if flattens(variant) => {
                whole.push(name);
                continue;
            }
            Shape::Named => {
                // It may be an array.
                whole.push(name.clone());
                "__json_input.open_object()?"
            }
            Shape::Tuple if variant.fields.len() == 1 => "true",
            Shape::Tuple => "__json_input.open_array()?",
        };
        out.line(&format!(
            "if __json_name.as_str() == \"{name}\" && {open} {{"
        ));
        let values = match variant.shape {
            Shape::Named => read_members(out, target, variant, target.json.deny_unknown_fields),
            _ if variant.fields.len() == 1 => {
                out.line("let f0 = __json_input.read()?");
                vec!["f0".to_string()]
            }
            _ => {
                let count = variant.fields.len();
                let expected = format!("\"tuple variant {}::{}\"", target.name, variant.name);
                for index in 0..count {
                    out.line(&format!(
                        "let f{index} = __json_input.element({index}, {count}, {expected})?"
                    ));
                }
                out.line(&format!(
                    "__json_input.close_elements({count}, {expected})?"
                ));
                (0..count).map(|index| format!("f{index}")).collect()
            }
        };
        out.line("__json_input.close_variant()?");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            construct(target, variant, &values)
        ));
        out.line("}");
    }
    let small = "__json_input.small()?";
    let payload = if whole.is_empty() {
        small.to_string()
    } else {
        let tests: Vec<String> = (whole.iter())
            .map(|name| format!("__json_name.as_str() == \"{name}\""))
            .collect();
        out.line(&format!("let __json_whole = {}", tests.join(" || ")));
        format!("if __json_whole {{ __json_input.value()? }} else {{ {small} }}")
    };
    // A unit variant, or no payload of its variant: `from_json` has the errors.
    out.line(&format!("let __json_payload = {payload}"));
    out.line("__json_input.close_variant()?");
    out.line("__json_members.insert(__json_name, __json_payload)");
    out.line("}");
    out.line("return __json_input.told(<Self as std::json::Deserialize>::from_json(&std::json::Value::Object(__json_members)))");
}

/// Read the members of the open object into the fields of `variant`. A field with
/// aliases or an attribute on how it is read goes through a `Value`, as in `from_json`.
fn read_members(out: &mut Out, target: &Target, variant: &VariantRef, strict: bool) -> Vec<String> {
    let direct = |field: &FieldRef| {
        let json = &field.json;
        !(json.unread() || json.lenient)
            && json.error.is_none()
            && json.with.is_none()
            && json.aliases.is_empty()
    };
    let mut kept: Vec<String> = Vec::new();
    for (index, field) in variant.fields.iter().enumerate() {
        if direct(field) {
            let none = none_of(target, field);
            out.line(&format!("let mut __json_r{index} = {none}"));
        } else if !field.json.unread() {
            kept.extend(names_of(target, variant, index));
        }
    }
    if !kept.is_empty() {
        out.line("let mut __json_kept = std::json::Object::new()");
    }
    out.line(&format!(
        "while let {SOME}(__json_key) = __json_input.next_key()? {{"
    ));
    for (index, field) in variant.fields.iter().enumerate() {
        if direct(field) && !names_of(target, variant, index).is_empty() {
            let name = target.field_name(field);
            out.line(&format!("if __json_key.as_str() == \"{name}\" {{"));
            // As serde, also when the first one was `null`.
            out.line(&format!("if __json_r{index}.is_some() {{"));
            out.line("return std::result::Result::Err(std::json::duplicate_field(&__json_key))");
            out.line("}");
            out.line(&format!("let f{index} = __json_input.field(\"{name}\")?"));
            out.line(&format!("__json_r{index} = {SOME}(f{index})"));
            if field.json.check.is_some() {
                out.line(&format!("if let {SOME}(f{index}) = &__json_r{index} {{"));
                check_call(out, field, &format!("f{index}"));
                out.line("}");
            }
            out.line("continue");
            out.line("}");
        }
    }
    if !kept.is_empty() {
        let tests: Vec<String> = (kept.iter())
            .map(|name| format!("__json_key.as_str() == \"{name}\""))
            .collect();
        out.line(&format!("if {} {{", tests.join(" || ")));
        out.line("if __json_kept.contains_key(&__json_key) {");
        out.line("return std::result::Result::Err(std::json::duplicate_field(&__json_key))");
        out.line("}");
        out.line("let __json_member = __json_input.value()?");
        out.line("__json_kept.insert(__json_key, __json_member)");
        out.line("continue");
        out.line("}");
    }
    if strict {
        for name in &target.json.allow {
            out.line(&format!("if __json_key.as_str() == \"{name}\" {{"));
            out.line("__json_input.pass_over()?");
            out.line("continue");
            out.line("}");
        }
        let nothing = target.json.allow.is_empty() && members_read(target, variant).is_empty();
        let error = if nothing {
            "std::json::JsonError::of(\"unknown field\")"
        } else {
            "std::json::unknown_field(&__json_key)"
        };
        out.line(&format!("return std::result::Result::Err({error})"));
    } else {
        out.line("__json_input.pass_over()?");
    }
    out.line("}");
    if !target.is_enum {
        default_binding(out, target);
    }
    if !kept.is_empty() {
        out.line("let __json_kept = std::json::Value::Object(__json_kept)");
        // The text is read: an error from here on is the type's own.
        out.line("__json_input.set_own(true)");
    }
    let mut values = Vec::new();
    for (index, field) in variant.fields.iter().enumerate() {
        values.push(format!("f{index}"));
        if !direct(field) {
            field_read(out, target, variant, index, "&__json_kept");
            continue;
        }
        let missing = match own_default(field) {
            Some(value) => value,
            None if missing_is_default(field) => "std::default::Default::default()".to_string(),
            None => format!(
                "std::json::missing_content(\"{}\")?",
                target.field_name(field)
            ),
        };
        out.line(&format!("let f{index} = match __json_r{index} {{"));
        out.line(&format!("{SOME}(__json_found) => {{"));
        out.line("__json_found");
        out.line("}");
        out.line("std::option::Option::None => {");
        if field.json.check.is_some() {
            out.line(&format!("let f{index} = {missing}"));
            field_check(out, field, index);
            out.line(&format!("f{index}"));
        } else {
            out.line(&missing);
        }
        out.line("}");
        out.line("}");
    }
    if !kept.is_empty() {
        out.line("__json_input.set_own(false)");
    }
    values
}

/// `let __json_default`, for a struct with a `default` of its own.
fn default_binding(out: &mut Out, target: &Target) {
    if let Some(path) = &target.json.default {
        let path = path.as_deref().unwrap_or("std::default::Default::default");
        out.line(&format!("let __json_default: Self = {path}()"));
    }
}

/// The `check_unknown` call `deny_unknown_fields` asks for, on the object `value`,
/// whose members are `members`. With a flattened field, [`field_values`] makes it.
fn unknown_check(out: &mut Out, target: &Target, variant: &VariantRef) {
    if !target.json.deny_unknown_fields || flattens(variant) {
        return;
    }
    let mut known: Vec<String> = Vec::new();
    for (index, field) in variant.fields.iter().enumerate() {
        if !field.json.unread() {
            known.extend(names_of(target, variant, index));
            if names_of(target, variant, index).is_empty() {
                known.push(slot_of(target, variant, index));
            }
        }
    }
    known.extend(target.json.allow.iter().cloned());
    if target.is_enum && target.json.content.is_none() {
        known.extend(target.json.tag.clone());
    }
    if known.is_empty() {
        out.line("if !members.is_empty() {");
        out.line("return std::result::Result::Err(std::json::JsonError::of(\"unknown field\"))");
        out.line("}");
        return;
    }
    let list: Vec<String> = known.iter().map(|name| format!("\"{name}\"")).collect();
    out.line(&format!(
        "std::json::check_unknown(value, &[{}])?",
        list.join(", ")
    ));
}

/// The body of a derived `from_json` for a struct: each field is the member of
/// the same name, and a missing one is an `Err` unless a default covers it.
fn deserialize_struct(out: &mut Out, target: &Target) {
    let variant = &target.variants[0];
    if variant.shape == Shape::Unit {
        null_only(out, "value", &format!("unit struct {}", target.name));
        out.line(&format!(
            "return std::result::Result::Ok({})",
            path_of(target, variant)
        ));
        return;
    }
    // `refusal` let only a newtype through.
    let values = if variant.shape == Shape::Tuple {
        newtype_read(out, &variant.fields[0]);
        vec![String::from("f0")]
    } else {
        if let Some(rest) = by_position(target, variant) {
            out.line("if value.is_array() {");
            out.line(&format!(
                "return std::json::read_by_position(value, 0, {NONE}, {rest})"
            ));
            out.line("}");
        }
        object_or(
            out,
            &format!("std::json::wrong_type(value, \"struct {}\")", target.name),
        );
        unknown_check(out, target, variant);
        default_binding(out, target);
        field_values(out, target, variant, "value")
    };
    out.line(&format!(
        "return std::result::Result::Ok({})",
        construct(target, variant, &values)
    ));
}

/// Read a newtype struct's `f0` from the whole value. A tuple field takes no
/// attribute, so only the struct's `lenient` reaches it.
fn newtype_read(out: &mut Out, field: &FieldRef) {
    let read = "std::json::Deserialize::from_json(value)";
    if !field.json.lenient {
        out.line(&format!("let f0 = {read}?"));
        return;
    }
    out.line(&format!("let f0 = match {read} {{"));
    out.line("std::result::Result::Ok(inner) => {");
    out.line("inner");
    out.line("}");
    out.line("std::result::Result::Err(_) => {");
    out.line("std::default::Default::default()");
    out.line("}");
    out.line("}");
}

/// The body of a derived `from_json` for an enum.
fn deserialize_enum(out: &mut Out, target: &Target) {
    if target.json.tag.is_some() || target.json.untagged {
        out.line("if std::json::is_fitted() {");
        out.line("return std::json::read_as_written(value)");
        out.line("}");
    }
    if let (Some(tag), Some(content)) = (&target.json.tag, &target.json.content) {
        deserialize_adjacent(out, target, tag, content);
        return;
    }
    if let Some(tag) = target.json.tag.as_deref() {
        deserialize_tagged(out, target, tag);
        return;
    }
    if target.json.untagged {
        deserialize_untagged(out, target);
        return;
    }
    deserialize_external(out, target);
}

/// Externally tagged: a unit variant is a bare string or its name with `null`, a payload
/// variant a one-member object.
fn deserialize_external(out: &mut Out, target: &Target) {
    let units: Vec<&VariantRef> = target
        .variants
        .iter()
        .filter(|variant| variant.shape == Shape::Unit)
        .collect();
    if !units.is_empty() {
        out.line("match value.as_str() {");
        out.line("std::option::Option::Some(name) => {");
        for variant in &units {
            out.line(&format!(
                "if name == \"{}\" {{",
                target.variant_name(variant)
            ));
            out.line(&format!(
                "return std::result::Result::Ok({})",
                path_of(target, variant)
            ));
            out.line("}");
        }
        for variant in &target.variants {
            let kind = match variant.shape {
                Shape::Unit => continue,
                Shape::Named => "struct",
                Shape::Tuple if variant.fields.len() == 1 => "newtype",
                Shape::Tuple => "tuple",
            };
            out.line(&format!(
                "if name == \"{}\" {{",
                target.variant_name(variant)
            ));
            out.line(&format!(
                "return std::result::Result::Err(std::json::JsonError::of(\"invalid type: unit variant, expected {kind} variant\"))"
            ));
            out.line("}");
        }
        match units.iter().find(|variant| variant.json.other) {
            Some(other) => {
                out.line("if !std::json::is_fitted() {");
                out.line(&format!(
                    "return std::result::Result::Ok({})",
                    path_of(target, other)
                ));
                out.line("}");
                other_variant(out, target, "expected a known variant");
            }
            None => other_variant(out, target, "expected a known variant"),
        }
        out.line("}");
        out.line("std::option::Option::None => {}");
        out.line("}");
    }
    let any = units.len() < target.variants.len();
    let what = if any { "an object" } else { "a variant" };
    object_or(
        out,
        &format!("std::json::JsonError::of(\"expected {what}\")"),
    );
    out.line("if members.len() != 1 {");
    out.line(
        "return std::result::Result::Err(std::json::JsonError::of(\"expected an object with one variant\"))",
    );
    out.line("}");
    out.line("for (name, payload) in members.iter() {");
    for variant in &target.variants {
        let name = target.variant_name(variant);
        out.line(&format!("if name.as_str() == \"{name}\" {{"));
        let values = if variant.shape == Shape::Unit {
            null_only(
                out,
                "payload",
                &format!("unit variant {}::{name}", target.name),
            );
            Vec::new()
        } else {
            if variant.shape == Shape::Tuple && variant.fields.len() > 1 {
                out.line(&format!(
                    "std::json::check_length(payload, \"tuple variant {}::{}\", {})?",
                    target.name,
                    variant.name,
                    variant.fields.len()
                ));
            }
            if variant.shape == Shape::Named {
                let what = format!("struct variant {}::{}", target.name, variant.name);
                if let Some(rest) = by_position(target, variant) {
                    out.line("if payload.is_array() {");
                    out.line(&format!(
                        "return std::json::read_by_position(payload, 0, {SOME}(\"{name}\"), {rest})"
                    ));
                    out.line("}");
                }
                out.line("let value = payload");
                object_or(out, &format!("std::json::wrong_type(value, \"{what}\")"));
                unknown_check(out, target, variant);
            }
            field_values(out, target, variant, "payload")
        };
        out.line(&format!(
            "return std::result::Result::Ok({})",
            construct(target, variant, &values)
        ));
        out.line("}");
    }
    if let Some(other) = units.iter().find(|variant| variant.json.other) {
        out.line("if !std::json::is_fitted() {");
        let what = format!("unit variant {}::{}", target.name, other.name);
        null_only(out, "payload", &what);
        out.line(&format!(
            "return std::result::Result::Ok({})",
            path_of(target, other)
        ));
        out.line("}");
    }
    out.line("}");
    other_variant(out, target, "expected a known variant");
}

/// The end for a value that names no variant.
fn other_variant(out: &mut Out, target: &Target, error: &str) {
    let names: Vec<String> = (target.variants.iter())
        .map(|variant| format!("\"{}\"", target.variant_name(variant)))
        .collect();
    out.line(&format!(
        "return std::json::read_other_variant(value, &[{}], \"{error}\")",
        names.join(", ")
    ));
}

/// Refuse `source` unless it is `null`.
fn null_only(out: &mut Out, source: &str, wanted: &str) {
    out.line(&format!("if !{source}.is_null() {{"));
    out.line(&format!(
        "return std::result::Result::Err(std::json::wrong_type({source}, \"{wanted}\"))"
    ));
    out.line("}");
}

/// Internally tagged: `{"<tag>": "Variant", ...fields}`.
fn deserialize_tagged(out: &mut Out, target: &Target, tag: &str) {
    // serde: also `["Variant", field, ...]`.
    out.line("if let std::option::Option::Some(items) = value.as_array() {");
    out.line("if let std::option::Option::Some(first) = items.first() {");
    for variant in &target.variants {
        let rest = match by_position(target, variant) {
            Some(rest) => rest,
            None if variant.shape == Shape::Unit => {
                format!(
                    "\"unit variant {}::{}\", &[], &[], &[]",
                    target.name, variant.name
                )
            }
            None => {
                out.line(&format!(
                    "if first.as_str() == {SOME}(\"{}\") {{",
                    target.variant_name(variant)
                ));
                out.line(&format!(
                    "return std::result::Result::Err(std::json::wrong_type(value, \"struct variant {}::{}\"))",
                    target.name, variant.name
                ));
                out.line("}");
                continue;
            }
        };
        out.line(&format!(
            "if first.as_str() == {SOME}(\"{}\") {{",
            target.variant_name(variant)
        ));
        out.line(&format!(
            "return std::json::read_by_position(value, 1, {SOME}(\"{tag}\"), {rest})"
        ));
        out.line("}");
    }
    if let Some(other) = target.variants.iter().find(|variant| variant.json.other) {
        out.line("if items.len() == 1 && first.is_string() && !std::json::is_fitted() {");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            path_of(target, other)
        ));
        out.line("}");
    }
    out.line("}");
    out.line("}");
    object_binding(out);
    out.line(&format!(
        "let name = match std::json::member(value, \"{tag}\") {{"
    ));
    out.line("std::result::Result::Ok(found) => {");
    out.line("match found.as_str() {");
    out.line("std::option::Option::Some(name) => {");
    out.line("name");
    out.line("}");
    out.line("std::option::Option::None => {");
    out.line(&format!(
        "return std::result::Result::Err(std::json::JsonError::of(\"expected a string in `{tag}`\"))"
    ));
    out.line("}");
    out.line("}");
    out.line("}");
    out.line("std::result::Result::Err(error) => {");
    out.line("return std::result::Result::Err(error)");
    out.line("}");
    out.line("}");
    for variant in &target.variants {
        out.line(&format!(
            "if name == \"{}\" {{",
            target.variant_name(variant)
        ));
        // serde: a unit variant takes any other member.
        if variant.shape == Shape::Named {
            unknown_check(out, target, variant);
        }
        let values = field_values(out, target, variant, "value");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            construct(target, variant, &values)
        ));
        out.line("}");
    }
    if let Some(other) = target.variants.iter().find(|variant| variant.json.other) {
        out.line("if !std::json::is_fitted() {");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            path_of(target, other)
        ));
        out.line("}");
    }
    out.line("return std::result::Result::Err(std::json::JsonError::of(\"unknown variant\"))");
}

/// Adjacently tagged: `{"<tag>": "Variant", "<content>": payload}`.
fn deserialize_adjacent(out: &mut Out, target: &Target, tag: &str, content: &str) {
    let names: Vec<String> = (target.variants.iter())
        .map(|variant| target.variant_name(variant))
        .collect();
    let name = &target.name;
    out.line(&format!(
        "let (name, content) = std::json::read_adjacent(value, \"{tag}\", \"{content}\", \"{name}\", &[{}], {})?",
        quoted(&names),
        target.json.deny_unknown_fields
    ));
    for variant in &target.variants {
        out.line(&format!(
            "if name == \"{}\" {{",
            target.variant_name(variant)
        ));
        let path = format!("{name}::{}", variant.name);
        let missing = match variant.shape {
            Shape::Unit => format!("return std::result::Result::Ok({})", path_of(target, variant)),
            Shape::Tuple if variant.fields.len() == 1 => {
                let held = vec![format!("std::json::missing_content(\"{content}\")?")];
                let made = construct(target, variant, &held);
                format!("return std::result::Result::Ok({made})")
            }
            _ => format!(
                "return std::result::Result::Err(std::json::JsonError::of(\"missing field `{content}`\"))"
            ),
        };
        out.line("let value = match content {");
        out.line("std::option::Option::Some(value) => {");
        out.line("value");
        out.line("}");
        out.line("std::option::Option::None => {");
        out.line(&missing);
        out.line("}");
        out.line("}");
        match variant.shape {
            Shape::Unit => {
                out.line("if !value.is_null() {");
                out.line(&format!(
                    "return std::result::Result::Err(std::json::wrong_type(value, \"unit variant {path}\"))"
                ));
                out.line("}");
            }
            Shape::Tuple if variant.fields.len() == 1 => {}
            Shape::Tuple => out.line(&format!(
                "std::json::check_length(value, \"tuple variant {path}\", {})?",
                variant.fields.len()
            )),
            Shape::Named => {
                object_or(
                    out,
                    &format!("std::json::wrong_type(value, \"struct variant {path}\")"),
                );
                unknown_check(out, target, variant);
            }
        }
        let values = field_values(out, target, variant, "value");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            construct(target, variant, &values)
        ));
        out.line("}");
    }
    out.line("return std::result::Result::Err(std::json::JsonError::of(\"unknown variant\"))");
}

/// Untagged, as serde: each variant in order, the first that reads wins.
/// `untagged_reads` holds the per-variant attempts.
fn deserialize_untagged(out: &mut Out, target: &Target) {
    for index in 0..target.variants.len() {
        out.line(&format!(
            "if let std::result::Result::Ok(found) = Self::__json_untagged_{index}(value) {{"
        ));
        out.line("return std::result::Result::Ok(found)");
        out.line("}");
    }
    out.line(&format!(
        "return std::result::Result::Err(std::json::JsonError::of(\"data did not match any variant of untagged enum {}\"))",
        target.name
    ));
}

/// One `__json_untagged_<i>` per variant: unit reads `null`, a newtype its
/// payload's own JSON, a tuple an array of exactly its arity, a named variant
/// an object.
fn untagged_reads(out: &mut Out, target: &Target, self_ty: &str) {
    for (index, variant) in target.variants.iter().enumerate() {
        out.line(&format!(
            "fn __json_untagged_{index}(value: &std::json::Value) -> std::result::Result<{self_ty}, std::json::JsonError> {{"
        ));
        match variant.shape {
            Shape::Unit => {
                out.line("if !value.is_null() {");
                out.line(
                    "return std::result::Result::Err(std::json::JsonError::of(\"expected null\"))",
                );
                out.line("}");
            }
            Shape::Tuple if variant.fields.len() > 1 => {
                out.line("let count = match value.as_array() {");
                out.line("std::option::Option::Some(items) => {");
                out.line("items.len()");
                out.line("}");
                out.line("std::option::Option::None => {");
                out.line("return std::result::Result::Err(std::json::JsonError::of(\"expected an array\"))");
                out.line("}");
                out.line("}");
                out.line(&format!("if count != {} {{", variant.fields.len()));
                out.line(
                    "return std::result::Result::Err(std::json::JsonError::of(\"invalid length\"))",
                );
                out.line("}");
            }
            Shape::Tuple => {}
            Shape::Named => {
                object_binding(out);
                unknown_check(out, target, variant);
            }
        }
        let values = field_values(out, target, variant, "value");
        out.line(&format!(
            "return std::result::Result::Ok({})",
            construct(target, variant, &values)
        ));
        out.line("}");
    }
}
