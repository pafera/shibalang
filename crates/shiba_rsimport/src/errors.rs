//! R21: `#[derive(thiserror::Error)]` as the impls it stands for.

use std::ops::Range;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{Attribute, Data, DeriveInput, Fields, Type};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{conditions, count, range, whole_line, Rewritten};
use crate::soa;

const RULE: &str = "R21 thiserror";
pub const CRATE: &str = "thiserror";

/// All of a file's, or none of one type's: a type with something this does not
/// know keeps its derive, which is an error in shiba.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let uses = names::uses(file);
    let named: Vec<&str> = (uses.iter().flat_map(|item| &item.leaves))
        .filter(|leaf| is_derive(&leaf.path, crates))
        .map(names::Leaf::local)
        .collect();
    let mut found = Types(Vec::new());
    found.visit_file(file);
    let mut kept = false;
    for input in &found.0 {
        let Some((attribute, list)) = derive(input, &named, crates) else {
            continue;
        };
        let Some(made) = Made::of(text, input) else {
            kept = true;
            continue;
        };
        let rest: Vec<&str> = (list.iter())
            .filter(|path| !names_it(path, &named, crates))
            .map(|path| &text[range(path)])
            .collect();
        if rest.is_empty() {
            edits.replace(whole_line(text, range(attribute)), "");
        } else {
            edits.replace(range(&list), rest.join(", "));
        }
        for place in made.gone {
            edits.replace(place, "");
        }
        edits.after(range(input).end, made.impls);
        count(&mut out.counts, RULE, 1);
    }
    if kept {
        return;
    }
    for item in &uses {
        if let [leaf] = item.leaves.as_slice() {
            if is_derive(&leaf.path, crates) {
                edits.replace(whole_line(text, item.place.clone()), "");
            }
        }
    }
}

/// The crates of derives that are in `text`, and not once their rule has rewritten it.
pub fn replaced(text: &str, crates: &Crate) -> Vec<&'static str> {
    type Rule = fn(&str, &syn::File, &Crate, &mut Edits, &mut Rewritten);
    let rules: [(&str, &str, Rule); 2] = [
        (CRATE, "Error", rewrite),
        (soa::CRATE, soa::TRAIT, soa::rewrite),
    ];
    let has = |text: &str, name: &str| {
        (crate::deps::sites(text, crates).iter()).any(|(package, _, _)| package == name)
    };
    (rules.into_iter())
        .filter(|(name, word, _)| text.contains(word) && has(text, name))
        .filter(|(name, _, rule)| {
            let Ok(file) = crate::tree::parse(text, syn::parse_file) else {
                return false;
            };
            let mut edits = Edits::default();
            rule(text, &file, crates, &mut edits, &mut Rewritten::default());
            // `pub use soa_derive::StructOfArray as Soa` is no site.
            let named = |new: &str| *name == soa::CRATE && new.contains(soa::CRATE);
            (edits.apply(text)).is_some_and(|new| !has(&new, name) && !named(&new))
        })
        .map(|(name, _, _)| name)
        .collect()
}

fn is_derive(path: &[String], crates: &Crate) -> bool {
    matches!(path, [head, name] if name == "Error" && crates.package(head) == Some(CRATE))
}

fn names_it(path: &syn::Path, named: &[&str], crates: &Crate) -> bool {
    let parts: Vec<String> = (path.segments.iter())
        .map(|part| part.ident.to_string())
        .collect();
    match parts.as_slice() {
        [one] => named.contains(&one.as_str()),
        parts => is_derive(parts, crates),
    }
}

pub type Paths = syn::punctuated::Punctuated<syn::Path, syn::Token![,]>;

fn derive<'a>(
    input: &'a DeriveInput,
    named: &[&str],
    crates: &Crate,
) -> Option<(&'a Attribute, Paths)> {
    (input.attrs.iter())
        .filter(|attribute| attribute.path().is_ident("derive"))
        .find_map(|attribute| {
            let list = attribute.parse_args_with(Paths::parse_terminated).ok()?;
            let it = list.iter().any(|path| names_it(path, named, crates));
            it.then_some((attribute, list))
        })
}

/// Every struct and enum, in blocks too.
pub struct Types(pub Vec<DeriveInput>);

impl<'ast> Visit<'ast> for Types {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.0.push(item.clone().into());
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.0.push(item.clone().into());
        visit::visit_item_enum(self, item);
    }
}

struct Made {
    /// The attributes that go.
    gone: Vec<Range<usize>>,
    impls: String,
}

/// One variant, or the struct.
struct Case {
    /// Its `#[cfg(..)]`s.
    cfg: String,
    /// `Name::Variant` or `Name`.
    path: String,
    fields: Vec<Field>,
    named: bool,
    /// The arguments of its `#[error(..)]`.
    message: Option<TokenStream>,
}

struct Field {
    /// As a pattern binds it: `_0`, or the name.
    local: String,
    ty: String,
    source: bool,
    from: bool,
    /// A `Box`.
    boxed: bool,
}

impl Made {
    fn of(text: &str, input: &DeriveInput) -> Option<Made> {
        // Rust bounds each parameter by what the messages do with it.
        let plain = |param| matches!(param, &syn::GenericParam::Lifetime(_));
        if !input.generics.params.iter().all(plain) {
            return None;
        }
        let mut gone = Vec::new();
        let name = input.ident.to_string();
        let cases = match &input.data {
            Data::Struct(data) => vec![Case::of(
                text,
                &input.attrs,
                name.clone(),
                &data.fields,
                &mut gone,
            )?],
            Data::Enum(data) => {
                // A message for every variant that has none.
                if input.attrs.iter().any(|one| one.path().is_ident("error")) {
                    return None;
                }
                (data.variants.iter())
                    .map(|one| {
                        let path = format!("{name}::{}", one.ident);
                        Case::of(text, &one.attrs, path, &one.fields, &mut gone)
                    })
                    .collect::<Option<Vec<_>>>()?
            }
            Data::Union(_) => return None,
        };
        let (generics, arguments, bounds) = input.generics.split_for_impl();
        let compact = |tokens: TokenStream| tokens.to_string().replace("' ", "'");
        let of = format!(
            "{name}{} {}",
            compact(arguments.to_token_stream()),
            compact(bounds.to_token_stream())
        );
        let of = of.trim_end();
        let generics = compact(generics.to_token_stream());
        let outer = conditions(&input.attrs, text);
        let mut impls = String::new();
        // With no message at all, the program has a `Display` of its own.
        let shown = cases.iter().filter(|case| case.message.is_some()).count();
        if shown > 0 || cases.is_empty() {
            if shown < cases.len() {
                return None;
            }
            let arms = (cases.iter())
                .map(Case::display)
                .collect::<Option<String>>()?;
            impls.push_str(&format!(
                "\n\n{outer}impl{generics} std::fmt::Display for {of} {{\n    fn fmt(&self, \
                 formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n        \
                 match self {{\n{arms}        }}\n    }}\n}}"
            ));
        }
        let sources: String = cases.iter().filter_map(Case::source).collect();
        if sources.is_empty() {
            impls.push_str(&format!(
                "\n\n{outer}impl{generics} std::error::Error for {of} {{}}"
            ));
        } else {
            let all = cases.iter().all(|case| case.source().is_some());
            let rest = if all { "" } else { "            _ => None,\n" };
            impls.push_str(&format!(
                "\n\n{outer}impl{generics} std::error::Error for {of} {{\n    fn source(&self) -> \
                 Option<&(dyn std::error::Error + 'static)> {{\n        match self {{\n\
                 {sources}{rest}        }}\n    }}\n}}"
            ));
        }
        for case in &cases {
            let Some(field) = case.fields.iter().find(|field| field.from) else {
                continue;
            };
            if case.fields.len() > 1 {
                return None;
            }
            let value = if case.named {
                format!("{} {{ {}: value }}", case.path, field.local)
            } else {
                format!("{}(value)", case.path)
            };
            impls.push_str(&format!(
                "\n\n{outer}{}impl{generics} From<{}> for {of} {{\n    fn from(value: {}) -> Self \
                 {{\n        {value}\n    }}\n}}",
                case.cfg, field.ty, field.ty
            ));
        }
        Some(Made { gone, impls })
    }
}

impl Case {
    fn of(
        text: &str,
        attributes: &[Attribute],
        path: String,
        fields: &Fields,
        gone: &mut Vec<Range<usize>>,
    ) -> Option<Case> {
        let mut case = Case {
            cfg: String::new(),
            path,
            fields: Vec::new(),
            named: matches!(fields, Fields::Named(_)),
            message: None,
        };
        for one in attributes {
            if one.path().is_ident("error") {
                case.message = Some(one.meta.require_list().ok()?.tokens.clone());
                gone.push(whole_line(text, range(one)));
            } else if one.path().is_ident("cfg") {
                case.cfg.push_str(&format!("{}\n", &text[range(one)]));
            }
        }
        for (at, field) in fields.iter().enumerate() {
            let local = match &field.ident {
                Some(name) => name.to_string(),
                None => format!("_{at}"),
            };
            let (mut source, mut from) = (local == "source", false);
            for one in &field.attrs {
                let path = one.path();
                if path.is_ident("from") || path.is_ident("source") {
                    source = true;
                    from |= path.is_ident("from");
                    gone.push(whole_line(text, range(one)));
                } else if path.is_ident("backtrace") || path.is_ident("cfg") {
                    return None;
                }
            }
            let last = match &field.ty {
                Type::Path(ty) => ty.path.segments.last()?.ident.to_string(),
                _ => String::new(),
            };
            // `r#type`, a `Backtrace`, an optional source.
            if local.contains('#')
                || local == "formatter"
                || last == "Backtrace"
                || source && last == "Option"
            {
                return None;
            }
            case.fields.push(Field {
                local,
                ty: text[range(&field.ty)].to_string(),
                source,
                from,
                boxed: last == "Box",
            });
        }
        (case.fields.iter().filter(|field| field.source).count() < 2).then_some(case)
    }

    fn transparent(&self) -> bool {
        (self.message.as_ref()).is_some_and(|message| message.to_string() == "transparent")
    }

    /// The pattern that binds the fields `wanted` says.
    fn pattern(&self, wanted: impl Fn(&Field) -> bool) -> String {
        let all = self.fields.iter().all(&wanted);
        let bound = |field: &Field| {
            if wanted(field) {
                Some(field.local.clone())
            } else {
                (!self.named).then(|| "_".to_string())
            }
        };
        let mut list: Vec<String> = self.fields.iter().filter_map(bound).collect();
        if self.named {
            if !all {
                list.push("..".to_string());
            }
            return format!("{} {{ {} }}", self.path, list.join(", "));
        }
        if list.is_empty() {
            return self.path.clone();
        }
        format!("{}({})", self.path, list.join(", "))
    }

    fn display(&self) -> Option<String> {
        let body;
        let pattern;
        if self.transparent() {
            let [field] = self.fields.as_slice() else {
                return None;
            };
            pattern = self.pattern(|_| true);
            body = format!("std::fmt::Display::fmt({}, formatter)", field.local);
        } else {
            let (message, used) = self.message(self.message.clone()?)?;
            pattern = self.pattern(|field| used.contains(&field.local));
            body = format!("write!(formatter, {message})");
        }
        Some(format!(
            "            {}{pattern} => {body},\n",
            self.cfg.replace('\n', "\n            ")
        ))
    }

    fn source(&self) -> Option<String> {
        let cfg = self.cfg.replace('\n', "\n            ");
        if self.transparent() {
            let [field] = self.fields.as_slice() else {
                return None;
            };
            let value = if field.boxed {
                format!("{}.as_ref()", field.local)
            } else {
                field.local.clone()
            };
            // Its `source` is a method of its own: `anyhow::Error` is no `Error`.
            let source = match field.ty.as_str() {
                "anyhow::Error" => format!("{value}.source()"),
                _ => format!("std::error::Error::source({value})"),
            };
            return Some(format!(
                "            {cfg}{} => {source},\n",
                self.pattern(|_| true)
            ));
        }
        let field = self.fields.iter().find(|field| field.source)?;
        let as_ref = if field.boxed { ".as_ref()" } else { "" };
        Some(format!(
            "            {cfg}{} => Some({}{as_ref}),\n",
            self.pattern(|field| field.source),
            field.local
        ))
    }

    /// The arguments of `#[error(..)]` as `write!` takes them, and the fields
    /// they use.
    fn message(&self, tokens: TokenStream) -> Option<(String, Vec<String>)> {
        let mut tokens = tokens.into_iter();
        let TokenTree::Literal(literal) = tokens.next()? else {
            return None;
        };
        let written = literal.to_string();
        if !written.starts_with(['"', 'r']) {
            return None;
        }
        let mut used = Vec::new();
        let mut out = self.format(&written, &mut used)?;
        arguments(tokens.collect(), &mut out, &mut used)?;
        used.retain(|name| self.fields.iter().any(|field| field.local == *name));
        Some((out, used))
    }

    /// `{0}` is a field, which the pattern calls `_0`.
    fn format(&self, written: &str, used: &mut Vec<String>) -> Option<String> {
        let raw = written.starts_with('r');
        let mut out = String::new();
        let mut rest = written;
        while let Some(at) = rest.find('{') {
            let (before, after) = rest.split_at(at);
            out.push_str(before);
            out.push('{');
            rest = &after[1..];
            if let Some(next) = rest.strip_prefix('{') {
                out.push('{');
                rest = next;
                continue;
            }
            // `\u{41}`; `\\u{0}` is a field after a backslash.
            let slashes = before
                .strip_suffix('u')
                .map_or(0, |start| start.len() - start.trim_end_matches('\\').len());
            if !raw && slashes % 2 == 1 {
                continue;
            }
            let end = shiba_ast::hole_end(rest)?;
            let (name, spec) = rest[..end].split_at(rest[..end].find(':').unwrap_or(end));
            // A width that is an argument, a raw name.
            if spec.contains('$') || name.contains('#') {
                return None;
            }
            let numbered = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit());
            let name = if numbered && !self.named {
                format!("_{name}")
            } else {
                name.to_string()
            };
            out.push_str(&name);
            used.push(name);
            rest = &rest[end - spec.len()..];
        }
        out.push_str(rest);
        Some(out)
    }
}

/// `.0` and `.name` are fields where no value is before the dot.
fn arguments(tokens: TokenStream, out: &mut String, used: &mut Vec<String>) -> Option<()> {
    let mut value = false;
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match &token {
            TokenTree::Punct(mark) if mark.as_char() == '.' && !value => {
                // `..` is a range.
                let field = match tokens.next()? {
                    TokenTree::Ident(name) => name.to_string(),
                    TokenTree::Literal(number) => format!("_{number}"),
                    _ => return None,
                };
                used.push(field.split('.').next()?.to_string());
                out.push(' ');
                out.push_str(&field);
                value = true;
            }
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ('(', ')'),
                    Delimiter::Bracket => ('[', ']'),
                    Delimiter::Brace => ('{', '}'),
                    Delimiter::None => (' ', ' '),
                };
                out.push(open);
                arguments(group.stream(), out, used)?;
                out.push(close);
                value = true;
            }
            TokenTree::Punct(mark) => {
                out.push(mark.as_char());
                if mark.spacing() == proc_macro2::Spacing::Alone && mark.as_char() != '.' {
                    out.push(' ');
                }
                value = mark.as_char() == '?';
            }
            TokenTree::Ident(_) | TokenTree::Literal(_) => {
                if !out.ends_with(['.', '(', '[', ':', '&', '*', '!', ' ', '\'']) {
                    out.push(' ');
                }
                out.push_str(&token.to_string());
                value = true;
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        let name = String::from("thiserror");
        crates.crates.insert(name.clone(), name);
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn a_derive_becomes_its_impls() {
        let new = after(
            "use thiserror::Error;\n#[derive(Error)]\n#[error(\"a {0}\")]\npub struct A(#[from] B);\n",
        );
        assert!(
            !new.contains("thiserror") && !new.contains("derive"),
            "{new}"
        );
        assert!(
            new.contains("pub struct A(B);\n\nimpl std::fmt::Display for A {"),
            "{new}"
        );
        assert!(
            new.contains("A(_0) => write!(formatter, \"a {_0}\")"),
            "{new}"
        );
        assert!(new.contains("A(_0) => Some(_0)"), "{new}");
        assert!(new.contains("impl From<B> for A {"), "{new}");
    }

    #[test]
    fn a_type_with_something_unknown_keeps_its_derive() {
        for item in [
            "#[error(\"a {0}\")]\nstruct A<T>(T);\n",
            "#[error(fmt = show)]\nstruct A(i32);\n",
            "#[error(\"a\")]\nstruct A { backtrace: Backtrace }\n",
            "#[error(\"a\")]\nstruct A { source: Option<B> }\n",
            "#[error(\"{0:1$}\")]\nstruct A(i32, usize);\n",
            "enum A {\n    #[error(\"a\")]\n    B,\n    C,\n}\n",
        ] {
            let text = format!("use thiserror::Error;\n#[derive(Debug, Error)]\n{item}");
            assert_eq!(after(&text), text);
        }
        // Another crate's derive of that name.
        let other = "use failure::Error;\n#[derive(Error)]\nstruct A(i32);\n";
        assert_eq!(after(other), other);
    }
}
