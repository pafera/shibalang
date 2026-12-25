//! R32: the derives of `sqlx`, as the impls they stand for, and what else its
//! stand-in cannot tell from Rust's way to write it.

use std::ops::Range;

use syn::visit::{self, Visit};
use syn::{Attribute, Data, DeriveInput, Expr, Fields, LitStr, Meta, Token};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};

const RULE: &str = "R32 sqlx";
const CRATE: &str = "sqlx";
const DERIVES: &[&str] = &["FromRow", "Type", "Encode", "Decode"];

type Paths = syn::punctuated::Punctuated<syn::Path, Token![,]>;

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates.standing.contains(CRATE) {
        return;
    }
    let mut values = Values::default();
    values.visit_file(file);
    count(
        &mut out.counts,
        RULE,
        values.numbers.len() + values.hooks.len(),
    );
    for at in values.numbers {
        edits.after(at, "i32");
    }
    for (whole, block) in values.hooks {
        edits.replace(whole.start..block.start, "");
        edits.replace(block.end..whole.end, "");
    }
    derives(text, file, crates, edits, out);
}

/// `#[derive(FromRow)]` and the like. A type with something this does not know
/// keeps its derive, which is an error in shiba.
fn derives(text: &str, file: &syn::File, crates: &Crate, edits: &mut Edits, out: &mut Rewritten) {
    let uses = names::uses(file);
    // What each name in a derive is, and the name the crate has here.
    let named: Vec<(&str, &str)> = (uses.iter().flat_map(|item| &item.leaves))
        .filter_map(|leaf| Some((leaf.local(), derive_of(&leaf.path, crates)?)))
        .collect();
    let which = |path: &syn::Path| {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        match parts.as_slice() {
            [one] => (named.iter())
                .find(|(local, _)| local == one)
                .map(|(_, derive)| *derive),
            parts => derive_of(parts, crates),
        }
    };
    let mut found = Types(Vec::new());
    found.visit_file(file);
    let mut skip: Vec<Range<usize>> = uses.iter().map(|item| item.place.clone()).collect();
    for input in &found.0 {
        let lists: Vec<(&Attribute, Paths)> = (input.attrs.iter())
            .filter(|one| one.path().is_ident("derive"))
            .filter_map(|one| Some((one, one.parse_args_with(Paths::parse_terminated).ok()?)))
            .collect();
        let wanted: Vec<&str> = lists
            .iter()
            .flat_map(|(_, list)| list)
            .filter_map(which)
            .collect();
        if wanted.is_empty() {
            continue;
        }
        let made = (wanted.iter())
            .map(|derive| one(text, input, derive, crates))
            .collect::<Option<String>>();
        let Some(made) = made else {
            continue;
        };
        for (attribute, list) in &lists {
            let rest: Vec<&str> = (list.iter())
                .filter(|path| which(path).is_none())
                .map(|path| &text[range(path)])
                .collect();
            if rest.is_empty() {
                edits.replace(whole_line(text, range(attribute)), "");
            } else if rest.len() < list.len() {
                edits.replace(range(list), rest.join(", "));
            }
            skip.push(range(attribute));
        }
        for attribute in attributes(input) {
            if attribute.path().is_ident("sqlx") {
                edits.replace(whole_line(text, range(attribute)), "");
            }
        }
        edits.after(range(input).end, made);
        count(&mut out.counts, RULE, 1);
    }
    let mut written = Impls(Vec::new());
    written.visit_file(file);
    for item in &written.0 {
        if let Some(made) = owned_twin(text, item, which, head(crates)) {
            edits.after(range(item).end, made);
            count(&mut out.counts, RULE, 1);
        }
    }
    let Ok(tokens) = text.parse() else {
        return;
    };
    // A name that only the derives needed.
    let written = names::paths(tokens, &skip);
    for item in &uses {
        let unused = |leaf: &&names::Leaf| {
            derive_of(&leaf.path, crates).is_some()
                && leaf.alias.is_none()
                && !(written.iter()).any(|path| path.parts[0].0 == leaf.local())
        };
        let rest: Vec<String> = (item.leaves.iter())
            .filter(|leaf| !unused(leaf))
            .map(|leaf| {
                let mut path = leaf.path.join("::");
                if leaf.glob {
                    path.push_str("::*");
                }
                if let Some(alias) = &leaf.alias {
                    path.push_str(&format!(" as {alias}"));
                }
                format!("{}use {path};", &text[item.before.clone()])
            })
            .collect();
        if rest.is_empty() {
            edits.replace(whole_line(text, item.place.clone()), "");
        } else if rest.len() < item.leaves.len() {
            edits.replace(item.place.clone(), rest.join("\n"));
        }
    }
}

fn derive_of(path: &[String], crates: &Crate) -> Option<&'static str> {
    let [head, .., name] = path else {
        return None;
    };
    if crates.package(head) != Some(CRATE) {
        return None;
    }
    DERIVES.iter().find(|derive| *derive == name).copied()
}

/// Every struct and enum, in blocks too.
struct Types(Vec<DeriveInput>);

impl<'ast> Visit<'ast> for Types {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.0.push(item.clone().into());
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.0.push(item.clone().into());
        visit::visit_item_enum(self, item);
    }
}

/// Every impl of a trait, in blocks too.
struct Impls(Vec<syn::ItemImpl>);

impl<'ast> Visit<'ast> for Impls {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if item.trait_.is_some() {
            self.0.push(item.clone());
        }
        visit::visit_item_impl(self, item);
    }
}

/// Of a type that keeps nothing of its row: shiba has no `for<'r> FromRow<'r, PgRow>`,
/// so `rs_sqlx` has a trait that says it.
fn owned(derive: &str, of: &str, head: &str) -> String {
    let (name, method, given) = if derive == "FromRow" {
        let row = format!("{head}::postgres::PgRow");
        let method = format!("from_row(row: &{row}) -> std::result::Result<Self, {head}::Error>");
        (format!("FromRow<{row}>"), method, "row")
    } else {
        let value = format!("{head}::postgres::PgValueRef<'_>");
        let error = format!("{head}::error::BoxDynError");
        let method = format!("decode(value: {value}) -> std::result::Result<Self, {error}>");
        (format!("Decode<{head}::Postgres>"), method, "value")
    };
    let call = method.split('(').next().unwrap_or_default();
    format!(
        "\n\nimpl {head}::{derive}Owned for {of} {{\n    fn {method} {{\n        \
         <Self as {head}::{name}>::{call}({given})\n    }}\n}}"
    )
}

/// The same for `impl<'r> FromRow<'r, PgRow> for A` and that of `Decode`, written by hand.
fn owned_twin<'a>(
    text: &str,
    item: &syn::ItemImpl,
    which: impl Fn(&syn::Path) -> Option<&'a str>,
    head: &str,
) -> Option<String> {
    let (path, _) = item.trait_.as_ref()?;
    let derive = which(path)?;
    let of = match derive {
        "FromRow" => "PgRow",
        "Decode" => "Postgres",
        _ => return None,
    };
    let syn::PathArguments::AngleBracketed(given) = &path.segments.last()?.arguments else {
        return None;
    };
    let mut given = given.args.iter();
    let (Some(syn::GenericArgument::Lifetime(row)), Some(syn::GenericArgument::Type(from))) =
        (given.next(), given.next())
    else {
        return None;
    };
    let syn::Type::Path(from) = from else {
        return None;
    };
    let from = &from.path.segments.last()?.ident;
    let of_all = |param: &syn::GenericParam| match param {
        syn::GenericParam::Lifetime(one) => one.lifetime == *row,
        // `impl<'r, R: Row> FromRow<'r, R>`.
        syn::GenericParam::Type(one) => one.ident == *from,
        syn::GenericParam::Const(_) => false,
    };
    let is_any = item.generics.type_params().next().is_some();
    if row.ident == "static"
        || !item.generics.params.iter().all(of_all)
        || !is_any && from != of
        || Lifetimes::any_in(&item.self_ty)
    {
        return None;
    }
    let cfg = (item.attrs.iter())
        .filter(|one| one.path().is_ident("cfg"))
        .map(|one| format!("{}\n", &text[range(one)]))
        .collect::<String>();
    let made = owned(derive, &text[range(&item.self_ty)], head);
    Some(made.replacen("\n\n", &format!("\n\n{cfg}"), 1))
}

/// Whether a type names a lifetime or leaves one out.
#[derive(Default)]
struct Lifetimes(bool);

impl Lifetimes {
    fn any_in(ty: &syn::Type) -> bool {
        let mut found = Lifetimes::default();
        found.visit_type(ty);
        found.0
    }
}

impl<'ast> Visit<'ast> for Lifetimes {
    fn visit_lifetime(&mut self, _: &'ast syn::Lifetime) {
        self.0 = true;
    }

    fn visit_type_reference(&mut self, _: &'ast syn::TypeReference) {
        self.0 = true;
    }
}

/// Those of the type and of its fields or variants.
fn attributes(input: &DeriveInput) -> Vec<&Attribute> {
    let mut all: Vec<&Attribute> = input.attrs.iter().collect();
    match &input.data {
        Data::Struct(data) => all.extend(data.fields.iter().flat_map(|field| &field.attrs)),
        Data::Enum(data) => all.extend(data.variants.iter().flat_map(|one| &one.attrs)),
        Data::Union(_) => {}
    }
    all
}

/// What `#[sqlx(..)]` says.
#[derive(Default)]
struct Says {
    rename: Option<String>,
    rename_all: Option<String>,
    type_name: Option<String>,
    try_from: Option<String>,
    default: bool,
    flatten: bool,
    skip: bool,
    transparent: bool,
    no_pg_array: bool,
    /// `Some(true)`: `json(nullable)`.
    json: Option<bool>,
}

impl Says {
    fn of(attributes: &[Attribute]) -> Option<Says> {
        let mut says = Says::default();
        for one in attributes {
            // What depends on the build is not known here.
            if one.path().is_ident("cfg_attr") {
                let words = one.meta.require_list().ok()?.tokens.to_string();
                if words.contains(CRATE) || words.contains("FromRow") {
                    return None;
                }
            }
            if !one.path().is_ident(CRATE) {
                continue;
            }
            one.parse_nested_meta(|meta| {
                let text = || syn::Result::Ok(Some(meta.value()?.parse::<LitStr>()?.value()));
                let name = meta.path.require_ident()?.to_string();
                match name.as_str() {
                    "rename" => says.rename = text()?,
                    "rename_all" => says.rename_all = text()?,
                    "type_name" => says.type_name = text()?,
                    "try_from" => says.try_from = text()?,
                    "default" => says.default = true,
                    "flatten" => says.flatten = true,
                    "skip" => says.skip = true,
                    "transparent" => says.transparent = true,
                    "no_pg_array" => says.no_pg_array = true,
                    "json" => {
                        let mut nullable = false;
                        if meta.input.peek(syn::token::Paren) {
                            meta.parse_nested_meta(|inner| {
                                nullable = inner.path.is_ident("nullable");
                                Ok(())
                            })?;
                        }
                        says.json = Some(nullable);
                    }
                    _ => return Err(meta.error("not known")),
                }
                Ok(())
            })
            .ok()?;
        }
        Some(says)
    }
}

/// The name the crate has here.
fn head(crates: &Crate) -> &str {
    (crates.crates.iter())
        .find(|(_, package)| *package == CRATE)
        .map_or(CRATE, |(name, _)| name)
}

/// The impls of one derive, after the type.
fn one(text: &str, input: &DeriveInput, derive: &str, crates: &Crate) -> Option<String> {
    let lifetimes = |param| matches!(param, &syn::GenericParam::Lifetime(_));
    // Rust bounds each type parameter by what the fields do with it.
    if !input.generics.params.iter().all(lifetimes) || input.generics.where_clause.is_some() {
        return None;
    }
    let has_cfg =
        |attributes: &[Attribute]| attributes.iter().any(|one| one.path().is_ident("cfg"));
    let conditional = match &input.data {
        Data::Struct(data) => data.fields.iter().any(|field| has_cfg(&field.attrs)),
        Data::Enum(data) => data.variants.iter().any(|one| has_cfg(&one.attrs)),
        Data::Union(_) => true,
    };
    if conditional {
        return None;
    }
    let mut made = if derive == "FromRow" {
        from_row(text, input, crates)?
    } else {
        let codec = Codec::of(text, input, head(crates))?;
        let mut made = String::new();
        for part in ["Type", "Encode", "Decode"] {
            if derive == "Type" || derive == part {
                made.push_str(&codec.part(part));
            }
        }
        made
    };
    if input.generics.params.is_empty() && ["FromRow", "Type", "Decode"].contains(&derive) {
        made.push_str(&owned(
            if derive == "FromRow" {
                derive
            } else {
                "Decode"
            },
            &input.ident.to_string(),
            head(crates),
        ));
    }
    let cfg = (input.attrs.iter())
        .filter(|one| one.path().is_ident("cfg"))
        .map(|one| format!("{}\n", &text[range(one)]))
        .collect::<String>();
    Some(made.replace("\n\nimpl", &format!("\n\n{cfg}impl")))
}

/// The lifetimes an impl declares, and the type with its own.
fn generics(input: &DeriveInput, first: &str) -> (String, String) {
    let own: Vec<String> = (input.generics.lifetimes())
        .map(|one| one.lifetime.to_string())
        .collect();
    let name = &input.ident;
    let of = if own.is_empty() {
        name.to_string()
    } else {
        format!("{name}<{}>", own.join(", "))
    };
    let mut all = own;
    if !all.iter().any(|one| one == first) {
        all.insert(0, first.to_string());
    }
    (all.join(", "), of)
}

fn from_row(text: &str, input: &DeriveInput, crates: &Crate) -> Option<String> {
    let head = head(crates);
    let Data::Struct(data) = &input.data else {
        return None;
    };
    let whole = Says::of(&input.attrs)?;
    // A field that borrows does so from the row.
    let row = (input.generics.lifetimes().next())
        .map_or("'r".to_string(), |one| one.lifetime.to_string());
    let (declared, of) = generics(input, &row);
    let mut body = String::new();
    let value = match &data.fields {
        Fields::Unit => return None,
        Fields::Unnamed(fields) => {
            let gets: Vec<String> = (0..fields.unnamed.len())
                .map(|at| format!("__row.try_get({at}usize)?"))
                .collect();
            format!("Self({})", gets.join(", "))
        }
        Fields::Named(fields) => {
            if whole.default {
                body.push_str("        let __default: Self = Default::default();\n");
            }
            let mut names = Vec::new();
            for field in &fields.named {
                let id = field.ident.as_ref()?.to_string();
                let ty = &text[range(&field.ty)];
                let expr = read(&id, ty, &Says::of(&field.attrs)?, &whole, crates)?;
                body.push_str(&format!("        let {id}: {ty} = {expr};\n"));
                names.push(id);
            }
            format!("Self {{ {} }}", names.join(", "))
        }
    };
    Some(format!(
        "\n\nimpl<{declared}> {head}::FromRow<{row}, {head}::postgres::PgRow> for {of} {{\n    \
         fn from_row(__row: &{row} {head}::postgres::PgRow) -> \
         std::result::Result<Self, {head}::Error> {{\n{body}        Ok({value})\n    }}\n}}"
    ))
}

/// The value of the field `id`.
fn read(id: &str, ty: &str, says: &Says, whole: &Says, crates: &Crate) -> Option<String> {
    let head = head(crates);
    if says.skip {
        return Some("Default::default()".to_string());
    }
    let plain = id.trim_start_matches("r#");
    let column = match (&says.rename, &whole.rename_all) {
        (Some(name), _) => name.clone(),
        (None, Some(pattern)) => renamed(plain, pattern)?,
        (None, None) => plain.to_string(),
    };
    let column = format!("{column:?}");
    let from = says.try_from.as_deref();
    let json = format!("{head}::types::Json");
    let source = from.unwrap_or(ty);
    let got = match (says.flatten, says.json) {
        (true, None) => {
            format!("<{source} as {head}::FromRow<{head}::postgres::PgRow>>::from_row(__row)")
        }
        (false, None) => format!("__row.try_get::<{source}, _>({column})"),
        (false, Some(false)) => format!("__row.try_get::<{json}<{source}>, _>({column})"),
        (false, Some(true)) if from.is_none() => {
            // Rust has `Option<Json<_>>` of an `Option`, which it flattens.
            let inner = ty.trim().strip_suffix('>')?.trim_start();
            let inner = (inner.strip_prefix("Option<"))
                .or_else(|| inner.strip_prefix("std::option::Option<"))?;
            format!("__row.try_get::<Option<{json}<Option<{inner}>>>, _>({column})")
        }
        _ => return None,
    };
    let read = match says.json {
        Some(true) => "value.and_then(|value| value.0)",
        Some(false) => "value.0",
        None => "value",
    };
    let value = match from {
        None => read.to_string(),
        // Each `From` is a `TryFrom` in Rust.
        Some(from) if has_from(ty, from, crates) => format!("From::from({read})"),
        Some(from) => format!(
            "match <{ty} as TryFrom<{from}>>::try_from({read}) {{\n                \
             Ok(value) => value,\n                Err(e) => return Err({head}::Error::ColumnDecode {{ \
             index: {column}.to_string(), source: e.into() }}),\n            }}"
        ),
    };
    let default = match (says.default, whole.default) {
        (true, _) => Some("Default::default()".to_string()),
        (false, true) => Some(format!("__default.{id}")),
        (false, false) => None,
    };
    Some(match default {
        None if value == "value" => format!("{got}?"),
        None => format!("match {got}? {{\n            value => {value},\n        }}"),
        Some(default) => format!(
            "match {got} {{\n            Ok(value) => {value},\n            \
             Err({head}::Error::ColumnNotFound(_)) => {default},\n            \
             Err(e) => return Err(e),\n        }}"
        ),
    })
}

/// Whether the project has an `impl From<from> for ty`.
fn has_from(ty: &str, from: &str, crates: &Crate) -> bool {
    let last = ty.rsplit("::").next().unwrap_or(ty).trim();
    let Ok(source) = from.parse::<proc_macro2::TokenStream>() else {
        return false;
    };
    crates
        .froms
        .contains(&(last.to_string(), source.to_string()))
}

/// How a type goes to a column and back.
struct Codec {
    head: String,
    name: String,
    /// Its name with its lifetimes.
    of: String,
    /// The lifetimes of the impl of `Encode`, that of the row, and those of the others.
    encode: String,
    decode: String,
    plain: String,
    /// Its type in the database; `None` for that of `inner`.
    type_name: Option<String>,
    array: bool,
    kind: Kind,
}

enum Kind {
    /// A struct with one field: its type, its name.
    Newtype(String, String),
    /// Each variant and its label.
    Labels(Vec<(String, String)>),
    /// Each variant, and the integer type that holds it.
    Numbers(Vec<String>, String),
}

impl Codec {
    fn of(text: &str, input: &DeriveInput, head: &str) -> Option<Codec> {
        let says = Says::of(&input.attrs)?;
        let name = input.ident.to_string();
        let mut type_name = Some(says.type_name.clone().unwrap_or_else(|| name.clone()));
        let kind = match &input.data {
            Data::Struct(data) => {
                let mut fields = data.fields.iter();
                let field = fields.next()?;
                // A row type needs all its fields' types.
                if fields.next().is_some() || field.ident.is_some() && !says.transparent {
                    return None;
                }
                if says.rename_all.is_some() || Says::of(&field.attrs)?.rename.is_some() {
                    return None;
                }
                if says.transparent {
                    type_name = None;
                }
                let place = (field.ident.as_ref()).map_or("0".to_string(), ToString::to_string);
                Kind::Newtype(text[range(&field.ty)].to_string(), place)
            }
            Data::Enum(data) => {
                let bare = |one: &syn::Variant| matches!(one.fields, Fields::Unit);
                if says.transparent || !data.variants.iter().all(bare) {
                    return None;
                }
                let (number, is_c) = repr(&input.attrs)?;
                let labels = (data.variants.iter())
                    .map(|one| {
                        let own = Says::of(&one.attrs)?;
                        let id = one.ident.to_string();
                        let label = match (own.rename, &says.rename_all) {
                            (Some(label), _) => label,
                            (None, Some(pattern)) => renamed(&id, pattern)?,
                            (None, None) => id.clone(),
                        };
                        Some((id, label))
                    })
                    .collect::<Option<Vec<_>>>()?;
                match number {
                    Some(number) => {
                        if labels.iter().any(|(id, label)| id != label) {
                            return None;
                        }
                        type_name = None;
                        Kind::Numbers(labels.into_iter().map(|(id, _)| id).collect(), number)
                    }
                    None if is_c => return None,
                    None => Kind::Labels(labels),
                }
            }
            Data::Union(_) => return None,
        };
        let (encode, of) = generics(input, "'q");
        let own: Vec<String> = (input.generics.lifetimes())
            .map(|one| one.lifetime.to_string())
            .collect();
        // Decoded, a field that borrows does so from the row.
        let decode = match own.as_slice() {
            [] => "'r".to_string(),
            [one] => one.clone(),
            _ => return None,
        };
        let plain = if own.is_empty() {
            String::new()
        } else {
            format!("<{}>", own.join(", "))
        };
        Some(Codec {
            head: head.to_string(),
            name,
            of,
            encode,
            decode,
            plain,
            type_name,
            array: !says.no_pg_array,
            kind,
        })
    }

    /// The type that a value goes as.
    fn inner(&self) -> &str {
        match &self.kind {
            Kind::Newtype(ty, _) => ty,
            Kind::Labels(_) => "&str",
            Kind::Numbers(_, number) => number,
        }
    }

    fn part(&self, part: &str) -> String {
        let (head, of, name) = (&self.head, &self.of, &self.name);
        let inner = self.inner();
        let database = format!("{head}::Postgres");
        match part {
            "Type" => {
                let mut made = format!(
                    "\n\nimpl{} {head}::Type<{database}> for {of} {{\n",
                    self.plain
                );
                let info = format!("{head}::postgres::PgTypeInfo");
                let (own, array) = match &self.type_name {
                    Some(name) => (
                        format!("{info}::with_name({name:?})"),
                        format!("{info}::array_of({name:?})"),
                    ),
                    None => (
                        format!("<{inner} as {head}::Type<{database}>>::type_info()"),
                        format!("<{inner} as {head}::postgres::PgHasArrayType>::array_type_info()"),
                    ),
                };
                made.push_str(&format!(
                    "    fn type_info() -> {info} {{\n        {own}\n    }}\n"
                ));
                if self.type_name.is_none() {
                    made.push_str(&format!(
                        "\n    fn compatible(ty: &{info}) -> bool {{\n        \
                         <{inner} as {head}::Type<{database}>>::compatible(ty)\n    }}\n"
                    ));
                }
                made.push('}');
                if self.array {
                    made.push_str(&format!(
                        "\n\nimpl{} {head}::postgres::PgHasArrayType for {of} {{\n    \
                         fn array_type_info() -> {info} {{\n        {array}\n    }}\n}}",
                        self.plain
                    ));
                }
                made
            }
            "Encode" => {
                let value = match &self.kind {
                    Kind::Newtype(_, place) => format!("&self.{place}"),
                    Kind::Labels(labels) => self.arms(
                        labels
                            .iter()
                            .map(|(id, label)| (id.as_str(), format!("{label:?}"))),
                    ),
                    Kind::Numbers(ids, number) => self.arms(
                        ids.iter()
                            .map(|id| (id.as_str(), format!("{name}::{id} as {number}"))),
                    ),
                };
                let (before, value) = match &self.kind {
                    Kind::Newtype(..) => (String::new(), value),
                    _ => (
                        format!("        let value: {inner} = {value};\n"),
                        "&value".to_string(),
                    ),
                };
                format!(
                    "\n\nimpl<{}> {head}::Encode<'q, {database}> for {of} {{\n    \
                     fn encode_by_ref(&self, buf: &mut {head}::postgres::PgArgumentBuffer) -> \
                     std::result::Result<{head}::encode::IsNull, {head}::error::BoxDynError> {{\n\
                     {before}        <{inner} as {head}::Encode<{database}>>::encode_by_ref({value}, buf)\n    \
                     }}{}\n}}",
                    self.encode,
                    match &self.kind {
                        Kind::Newtype(_, place) => format!(
                            "\n\n    fn produces(&self) -> Option<{head}::postgres::PgTypeInfo> {{\n        \
                             <{inner} as {head}::Encode<{database}>>::produces(&self.{place})\n    }}"
                        ),
                        _ => String::new(),
                    }
                )
            }
            _ => {
                let row = &self.decode;
                let read = match &self.kind {
                    Kind::Labels(_) => "&str",
                    _ => inner,
                };
                let wrong = format!("format!(\"invalid value {{:?}} for enum {name}\", value)");
                let value = match &self.kind {
                    Kind::Newtype(_, place) if place == "0" => "Ok(Self(value))".to_string(),
                    Kind::Newtype(_, place) => format!("Ok(Self {{ {place}: value }})"),
                    Kind::Labels(labels) => {
                        let arms: String = (labels.iter())
                            .map(|(id, label)| {
                                format!("            {label:?} => Ok({name}::{id}),\n")
                            })
                            .collect();
                        format!("match value {{\n{arms}            _ => Err({wrong}.into()),\n        }}")
                    }
                    Kind::Numbers(ids, number) => {
                        let tests: String = (ids.iter())
                            .map(|id| {
                                format!(
                                    "if value == ({name}::{id} as {number}) {{\n            \
                                     return Ok({name}::{id});\n        }}\n        "
                                )
                            })
                            .collect();
                        format!("{tests}Err(Box::new({head}::Error::Decode({wrong}.into())))")
                    }
                };
                format!(
                    "\n\nimpl<{row}> {head}::Decode<{row}, {database}> for {of} {{\n    \
                     fn decode(value: {head}::postgres::PgValueRef<{row}>) -> \
                     std::result::Result<Self, {head}::error::BoxDynError> {{\n        \
                     let value = <{read} as {head}::Decode<{database}>>::decode(value)?;\n        \
                     {value}\n    }}\n}}"
                )
            }
        }
    }

    fn arms<'a>(&self, arms: impl Iterator<Item = (&'a str, String)>) -> String {
        let arms: String = arms
            .map(|(id, value)| format!("            {}::{id} => {value},\n", self.name))
            .collect();
        format!("match self {{\n{arms}        }}")
    }
}

/// The integer type of `#[repr(..)]`, and whether it is `C`.
fn repr(attributes: &[Attribute]) -> Option<(Option<String>, bool)> {
    let (mut number, mut is_c) = (None, false);
    for one in attributes.iter().filter(|one| one.path().is_ident("repr")) {
        let list =
            one.parse_args_with(syn::punctuated::Punctuated::<Meta, Token![,]>::parse_terminated);
        for meta in list.ok()? {
            let Some(name) = meta.path().get_ident().map(ToString::to_string) else {
                continue;
            };
            let digits = name.strip_prefix(['i', 'u']).unwrap_or_default();
            if digits == "size" || !digits.is_empty() && digits.parse::<u8>().is_ok() {
                number = Some(name);
            } else if name == "C" {
                is_c = true;
            }
        }
    }
    Some((number, is_c))
}

/// `name` in the case that `rename_all` asks for, as the crate `heck` does it.
fn renamed(name: &str, pattern: &str) -> Option<String> {
    let lower = |separator: &str| {
        let words: Vec<String> = words(name).iter().map(|word| word.to_lowercase()).collect();
        words.join(separator)
    };
    let pascal = |from: usize| -> String {
        (words(name).iter().enumerate())
            .map(|(at, word)| {
                let word = word.to_lowercase();
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) if at >= from => first.to_uppercase().chain(chars).collect(),
                    _ => word,
                }
            })
            .collect()
    };
    Some(match pattern {
        "lowercase" => name.to_lowercase(),
        "UPPERCASE" => name.to_uppercase(),
        "snake_case" => lower("_"),
        "SCREAMING_SNAKE_CASE" => lower("_").to_uppercase(),
        "kebab-case" => lower("-"),
        "camelCase" => pascal(1),
        "PascalCase" => pascal(0),
        _ => return None,
    })
}

/// The words of `aB`, `ABc` (`A`, `Bc`) and `a_b`.
fn words(name: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in name.split(|ch: char| !ch.is_alphanumeric()) {
        let chars: Vec<char> = part.chars().collect();
        let mut from = 0;
        // Whether the last letter with a case was an upper one.
        let mut upper = None;
        for at in 0..chars.len().saturating_sub(1) {
            let (ch, next) = (chars[at], chars[at + 1]);
            let now = match (ch.is_lowercase(), ch.is_uppercase()) {
                (true, _) => Some(false),
                (_, true) => Some(true),
                _ => upper,
            };
            if now == Some(false) && next.is_uppercase() {
                found.push(chars[from..=at].iter().collect());
                from = at + 1;
                upper = None;
            } else if upper == Some(true) && ch.is_uppercase() && next.is_lowercase() {
                found.push(chars[from..at].iter().collect());
                from = at;
                upper = None;
            } else {
                upper = now;
            }
        }
        if from < chars.len() {
            found.push(chars[from..].iter().collect());
        }
    }
    found
}

/// Whole numbers and hooks given to `sqlx`.
#[derive(Default)]
struct Values {
    /// The ends of the literals that are `i32` in Rust, and `i64` in shiba.
    numbers: Vec<usize>,
    /// `Box::pin(async move { .. })`, and its block: a hook is a plain closure.
    hooks: Vec<(Range<usize>, Range<usize>)>,
}

impl<'ast> Visit<'ast> for Values {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        visit::visit_expr_method_call(self, call);
        let Some(given) = call.args.first().filter(|_| call.args.len() == 1) else {
            return;
        };
        match call.method.to_string().as_str() {
            "bind" | "push_bind" => self.number(given),
            "after_connect" | "before_acquire" | "after_release" => {
                let Expr::Closure(closure) = given else {
                    return;
                };
                // `{ Box::pin(..) }` too.
                let body = match &*closure.body {
                    Expr::Block(block) => match block.block.stmts.as_slice() {
                        [syn::Stmt::Expr(only, None)] => only,
                        _ => return,
                    },
                    body => body,
                };
                let Expr::Call(boxed) = body else {
                    return;
                };
                let is_pin = matches!(&*boxed.func, Expr::Path(path)
                    if path.path.segments.last().is_some_and(|last| last.ident == "pin"));
                if let (true, Some(Expr::Async(work))) = (is_pin, boxed.args.first()) {
                    self.hooks.push((range(boxed), range(&work.block)));
                }
            }
            _ => {}
        }
    }
}

impl Values {
    fn number(&mut self, value: &Expr) {
        match value {
            Expr::Lit(one) => {
                if let syn::Lit::Int(number) = &one.lit {
                    if number.suffix().is_empty() {
                        self.numbers.push(range(value).end);
                    }
                }
            }
            Expr::Unary(one) => self.number(&one.expr),
            Expr::Paren(one) => self.number(&one.expr),
            Expr::Call(call) => {
                let some = matches!(&*call.func, Expr::Path(path) if path.path.is_ident("Some"));
                if let (true, [Some(one), None]) = (some, [call.args.first(), call.args.get(1)]) {
                    self.number(one);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::renamed;
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        crates.standing.insert("sqlx".into());
        crates.crates.insert("sqlx".into(), "sqlx".into());
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn names_change_case_as_in_heck() {
        for (name, snake, camel, pascal) in [
            ("GrossNet", "gross_net", "grossNet", "GrossNet"),
            (
                "XMLHttpRequest",
                "xml_http_request",
                "xmlHttpRequest",
                "XmlHttpRequest",
            ),
            ("user_id2", "user_id2", "userId2", "UserId2"),
            ("A1B", "a1b", "a1b", "A1b"),
            ("aB2C", "a_b2c", "aB2c", "AB2c"),
        ] {
            assert_eq!(renamed(name, "snake_case").unwrap(), snake);
            assert_eq!(renamed(name, "camelCase").unwrap(), camel);
            assert_eq!(renamed(name, "PascalCase").unwrap(), pascal);
        }
        assert_eq!(renamed("GrossNet", "kebab-case").unwrap(), "gross-net");
        assert_eq!(
            renamed("GrossNet", "SCREAMING_SNAKE_CASE").unwrap(),
            "GROSS_NET"
        );
        assert_eq!(renamed("GrossNet", "lowercase").unwrap(), "grossnet");
        assert_eq!(renamed("GrossNet", "Title Case"), None);
    }

    #[test]
    fn a_struct_reads_its_columns() {
        let new = after(
            "use sqlx::{FromRow, PgPool};\n#[derive(Debug, FromRow)]\n#[sqlx(rename_all = \"camelCase\")]\n\
             pub struct A {\n    pub id: i64,\n    #[sqlx(rename = \"type\")]\n    kind: String,\n    \
             #[sqlx(default)]\n    is_new: bool,\n    #[sqlx(skip)]\n    seen: u8,\n    \
             #[sqlx(flatten)]\n    b: B,\n    #[sqlx(json)]\n    c: C,\n}\n",
        );
        assert_eq!(
            new,
            "use sqlx::PgPool;\n#[derive(Debug)]\npub struct A {\n    pub id: i64,\n    kind: String,\n    \
             is_new: bool,\n    seen: u8,\n    b: B,\n    c: C,\n}\n\n\
             impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for A {\n    \
             fn from_row(__row: &'r sqlx::postgres::PgRow) -> std::result::Result<Self, sqlx::Error> {\n        \
             let id: i64 = __row.try_get::<i64, _>(\"id\")?;\n        \
             let kind: String = __row.try_get::<String, _>(\"type\")?;\n        \
             let is_new: bool = match __row.try_get::<bool, _>(\"isNew\") {\n            Ok(value) => value,\n            \
             Err(sqlx::Error::ColumnNotFound(_)) => Default::default(),\n            \
             Err(e) => return Err(e),\n        };\n        \
             let seen: u8 = Default::default();\n        \
             let b: B = <B as sqlx::FromRow<sqlx::postgres::PgRow>>::from_row(__row)?;\n        \
             let c: C = match __row.try_get::<sqlx::types::Json<C>, _>(\"c\")? {\n            \
             value => value.0,\n        };\n        \
             Ok(Self { id, kind, is_new, seen, b, c })\n    }\n}\n\n\
             impl sqlx::FromRowOwned for A {\n    \
             fn from_row(row: &sqlx::postgres::PgRow) -> std::result::Result<Self, sqlx::Error> {\n        \
             <Self as sqlx::FromRow<sqlx::postgres::PgRow>>::from_row(row)\n    }\n}\n"
        );
    }

    #[test]
    fn a_conversion_and_a_default_of_the_whole() {
        let new = after(
            "#[derive(sqlx::FromRow)]\n#[sqlx(default)]\nstruct A<'a> {\n    name: &'a str,\n    \
             #[sqlx(try_from = \"String\")]\n    kind: Kind,\n}\n",
        );
        for part in [
            "struct A<'a> {\n    name: &'a str,\n    kind: Kind,\n}",
            "impl<'a> sqlx::FromRow<'a, sqlx::postgres::PgRow> for A<'a>",
            "let __default: Self = Default::default();",
            "Err(sqlx::Error::ColumnNotFound(_)) => __default.name,",
            "match <Kind as TryFrom<String>>::try_from(value)",
            "index: \"kind\".to_string(), source: e.into()",
        ] {
            assert!(new.contains(part), "{part} in {new}");
        }
        assert!(!new.contains("derive"), "{new}");
    }

    #[test]
    fn a_from_is_a_conversion_too() {
        let text = "#[derive(sqlx::FromRow)]\nstruct A {\n    #[sqlx(try_from = \"String\")]\n    a: b::Upper,\n}\n\
                    impl From<String> for Upper {\n    fn from(a: String) -> Upper {\n        Upper(a)\n    }\n}\n";
        let mut crates = Crate::default();
        crates.standing.insert("sqlx".into());
        crates.crates.insert("sqlx".into(), "sqlx".into());
        crates.add(&syn::parse_file(text).unwrap(), text.parse().unwrap());
        let new = crate::rules::rewrite(text, &crates).unwrap().unwrap().text;
        assert!(new.contains("value => From::from(value),"), "{new}");
    }

    #[test]
    fn a_tuple_struct_reads_by_place() {
        let new = after("#[derive(sqlx::FromRow)]\nstruct A(i64, String);\n");
        assert!(
            new.contains("Ok(Self(__row.try_get(0usize)?, __row.try_get(1usize)?))"),
            "{new}"
        );
    }

    #[test]
    fn an_enum_is_its_labels() {
        let new = after(
            "#[derive(Clone, sqlx::Type)]\n#[sqlx(type_name = \"mood\", rename_all = \"snake_case\")]\n\
             enum Mood {\n    VerySad,\n    #[sqlx(rename = \"ok\")]\n    Fine,\n}\n",
        );
        for part in [
            "#[derive(Clone)]\nenum Mood {\n    VerySad,\n    Fine,\n}",
            "impl sqlx::Type<sqlx::Postgres> for Mood",
            "sqlx::postgres::PgTypeInfo::with_name(\"mood\")",
            "impl sqlx::postgres::PgHasArrayType for Mood",
            "Mood::VerySad => \"very_sad\",",
            "\"ok\" => Ok(Mood::Fine),",
            "invalid value {:?} for enum Mood",
        ] {
            assert!(new.contains(part), "{part} in {new}");
        }
    }

    #[test]
    fn an_enum_of_numbers_and_a_newtype() {
        let new = after(
            "#[derive(sqlx::Type)]\n#[repr(i32)]\nenum Level {\n    Low = 1,\n    High = 5,\n}\n\
             #[derive(sqlx::Type)]\n#[sqlx(transparent, no_pg_array)]\nstruct Id(i64);\n",
        );
        for part in [
            "#[repr(i32)]\nenum Level",
            "<i32 as sqlx::Type<sqlx::Postgres>>::type_info()",
            "Level::High => Level::High as i32,",
            "if value == (Level::Low as i32) {",
            "<i64 as sqlx::Encode<sqlx::Postgres>>::encode_by_ref(&self.0, buf)",
            "Ok(Self(value))",
        ] {
            assert!(new.contains(part), "{part} in {new}");
        }
        assert!(!new.contains("PgHasArrayType for Id"), "{new}");
    }

    #[test]
    fn a_newtype_that_borrows_does_so_from_the_row() {
        let new = after("#[derive(sqlx::Type)]\n#[sqlx(transparent)]\nstruct Note<'a>(&'a str);\n");
        for part in [
            "impl<'a> sqlx::Type<sqlx::Postgres> for Note<'a>",
            "impl<'q, 'a> sqlx::Encode<'q, sqlx::Postgres> for Note<'a>",
            "impl<'a> sqlx::Decode<'a, sqlx::Postgres> for Note<'a>",
            "value: sqlx::postgres::PgValueRef<'a>",
        ] {
            assert!(new.contains(part), "{part} in {new}");
        }
    }

    #[test]
    fn only_what_borrows_nothing_is_owned() {
        let owned = |text: &str| after(text).contains("Owned for A {");
        for (text, is_owned) in [
            ("#[derive(sqlx::Type)]\nstruct A(i64);\n", true),
            ("#[derive(sqlx::Decode)]\nstruct A(i64);\n", true),
            ("#[derive(sqlx::Encode)]\nstruct A(i64);\n", false),
            ("#[derive(sqlx::FromRow)]\nstruct A<'a>(&'a str);\n", false),
            ("impl<'r> sqlx::FromRow<'r, PgRow> for A {}\n", true),
            (
                "impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for A {}\n",
                true,
            ),
            ("impl<'r, R: Row> sqlx::FromRow<'r, R> for A {}\n", true),
            ("impl<'r> sqlx::Decode<'r, Postgres> for A {}\n", true),
            ("impl sqlx::FromRow<'static, PgRow> for A {}\n", false),
            ("impl<'r> sqlx::FromRow<'r, SqliteRow> for A {}\n", false),
            ("impl<'r> sqlx::FromRow<'r, PgRow> for A<'r> {}\n", false),
            ("impl<'r, T> sqlx::FromRow<'r, PgRow> for A<T> {}\n", false),
            ("impl<'r> other::FromRow<'r, PgRow> for A {}\n", false),
        ] {
            assert_eq!(owned(text), is_owned, "{text}");
        }
        assert_eq!(
            after("use sqlx::Decode;\n#[cfg(a)]\nimpl<'r> Decode<'r, Postgres> for A {}\n"),
            "use sqlx::Decode;\n#[cfg(a)]\nimpl<'r> Decode<'r, Postgres> for A {}\n\n\
             #[cfg(a)]\nimpl sqlx::DecodeOwned for A {\n    \
             fn decode(value: sqlx::postgres::PgValueRef<'_>) -> \
             std::result::Result<Self, sqlx::error::BoxDynError> {\n        \
             <Self as sqlx::Decode<sqlx::Postgres>>::decode(value)\n    }\n}\n"
        );
    }

    #[test]
    fn what_is_not_known_stays() {
        for text in [
            "#[derive(sqlx::FromRow)]\nstruct A<T> {\n    a: T,\n}\n",
            "#[derive(sqlx::FromRow)]\nstruct A {\n    #[sqlx(new = \"b\")]\n    a: i64,\n}\n",
            "#[derive(sqlx::Type)]\nstruct A {\n    a: i64,\n    b: i64,\n}\n",
            "#[derive(sqlx::Type)]\n#[repr(C)]\nenum A {\n    B,\n}\n",
            "#[derive(other::FromRow)]\nstruct A {\n    a: i64,\n}\n",
        ] {
            assert_eq!(after(text), text);
        }
    }

    #[test]
    fn a_used_name_stays_imported() {
        let new = after(
            "use sqlx::FromRow;\n#[derive(FromRow)]\nstruct A(i64);\nfn f<T: for<'r> FromRow<'r, R>>() {}\n",
        );
        assert!(new.starts_with("use sqlx::FromRow;\nstruct A"), "{new}");
    }

    #[test]
    fn a_number_is_an_i32() {
        assert_eq!(
            after("fn f() {\n    q.bind(5).bind(-1).bind(Some(7)).bind(2i64).bind(n).bind(1.5);\n    b.push_bind(3);\n    m.insert(4);\n}\n"),
            "fn f() {\n    q.bind(5i32).bind(-1i32).bind(Some(7i32)).bind(2i64).bind(n).bind(1.5);\n    b.push_bind(3i32);\n    m.insert(4);\n}\n"
        );
    }

    #[test]
    fn a_hook_is_a_plain_closure() {
        let new = after(
            "fn f() {\n    o.after_connect(|conn, _meta| Box::pin(async move {\n        \
             conn.execute(\"SET a = 1\").await?;\n        Ok(())\n    }));\n}\n",
        );
        let braced = after(
            "fn f() {\n    o.after_release(|c, _| { Box::pin(async move { Ok(true) }) });\n}\n",
        );
        assert!(braced.contains("|c, _| { { Ok(true) } }"), "{braced}");
        assert_eq!(
            new,
            "fn f() {\n    o.after_connect(|conn, _meta| {\n        conn.execute(\"SET a = 1\")?;\n        \
             Ok(())\n    });\n}\n"
        );
    }
}
