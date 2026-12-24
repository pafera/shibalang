//! R20: the names and the callbacks of foreign functions.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{Expr, ForeignItem, Lit, Meta, Visibility};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R20 foreign names";

/// `fn GetTickCount()` in an `extern` block becomes `get_tick_count` with
/// `#[export(name = "GetTickCount")]`, and `link_name` that attribute.
/// `extern "C" fn(..)` as a type is `fn(..)`, and a function is cast to an
/// address by way of that. `t.dwLow` of a struct from elsewhere is `t.dw_low`.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut found = Foreign::default();
    found.visit_file(file);
    let mut fields = Fields(Vec::new());
    fields.visit_file(file);
    fields.tokens(file.to_token_stream());
    for (name, place) in fields.0 {
        let new = snake(&name);
        let own = crates.typed.contains_key(&format!(".{name}"));
        if new != name
            && !own
            && !found.names.contains_key(&name)
            && syn::parse_str::<syn::Ident>(&new).is_ok()
        {
            edits.replace(place, new);
            count(&mut out.counts, RULE, 1);
        }
    }
    count(&mut out.counts, RULE, found.callbacks.len());
    for place in std::mem::take(&mut found.callbacks) {
        edits.replace(place, "");
    }
    for (name, place) in std::mem::take(&mut found.casts) {
        if found.bound.contains(&name) {
            continue;
        }
        if let Some(Some(ty)) = found
            .functions
            .get(&name)
            .map(|f| pointer(text, f.as_ref()?))
        {
            edits.replace(place, ty);
            count(&mut out.counts, RULE, 1);
        }
    }
    if found.names.is_empty() && found.links.is_empty() {
        return;
    }
    let mut words = BTreeSet::new();
    names::words(file.to_token_stream(), &mut words);
    let mut uses = Uses::default();
    uses.tokens(file.to_token_stream());
    for (name, places) in found.names {
        let new = snake(&name);
        if uses.pathed.contains(&name)
            || words.contains(&new)
            || syn::parse_str::<syn::Ident>(&new).is_err()
        {
            continue;
        }
        for place in uses.places.remove(&name).unwrap_or_default() {
            edits.replace(place, new.clone());
        }
        for (at, linked) in places {
            if !linked {
                edits.before(at, format!("#[export(name = \"{name}\")]\n"));
            }
        }
        count(&mut out.counts, RULE, 1);
    }
    for (place, symbol) in found.links {
        edits.replace(place, format!("export(name = {symbol})"));
        count(&mut out.counts, RULE, 1);
    }
}

/// The names of fields where they are used: `a.b`, `S { b: 1 }`.
struct Fields(Vec<(String, std::ops::Range<usize>)>);

impl Fields {
    fn add(&mut self, name: &syn::Ident) {
        self.0.push((name.to_string(), name.span().byte_range()));
    }

    /// `a.b`, inside macros too.
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let is = |at: Option<usize>, ch: char| {
            matches!(at.and_then(|at| tokens.get(at)),
                Some(TokenTree::Punct(punct)) if punct.as_char() == ch)
        };
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(name) => {
                    // `a..B` is a range, `a.b()` and `a.b::<T>()` are calls.
                    let field = is(at.checked_sub(1), '.') && !is(at.checked_sub(2), '.');
                    let call = is(Some(at + 1), ':')
                        || matches!(tokens.get(at + 1), Some(TokenTree::Group(group))
                            if group.delimiter() == proc_macro2::Delimiter::Parenthesis);
                    if field && !call {
                        self.add(name);
                    }
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Fields {
    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if let (syn::Member::Named(name), Some(_)) = (&field.member, field.colon_token) {
            self.add(name);
        }
        visit::visit_field_value(self, field);
    }

    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        if let (syn::Member::Named(name), Some(_)) = (&field.member, field.colon_token) {
            self.add(name);
        }
        visit::visit_field_pat(self, field);
    }
}

#[derive(Default)]
struct Foreign {
    /// Private functions with upper case: where each starts, and whether it
    /// has a `link_name`.
    names: BTreeMap<String, Vec<(usize, bool)>>,
    links: Vec<(std::ops::Range<usize>, String)>,
    /// The `extern "C" ` of each function type.
    callbacks: Vec<std::ops::Range<usize>>,
    /// Every function by its name, `None` if there are more of them.
    functions: BTreeMap<String, Option<syn::Signature>>,
    /// The names of locals and parameters.
    bound: BTreeSet<String>,
    /// The `*const ()` of each `name as *const () as usize`.
    casts: Vec<(String, std::ops::Range<usize>)>,
}

/// `fn(i32) -> i32` for that signature.
fn pointer(text: &str, signature: &syn::Signature) -> Option<String> {
    let whole = &text[range(signature)];
    if !signature.generics.params.is_empty()
        || signature.variadic.is_some()
        || !matches!(signature.safety, syn::Safety::Default)
        || whole.matches("extern").count() > usize::from(signature.abi.is_some())
    {
        return None;
    }
    let mut inputs = Vec::new();
    for input in &signature.inputs {
        let syn::FnArg::Typed(input) = input else {
            return None;
        };
        inputs.push(&text[range(&input.ty)]);
    }
    let output = match &signature.output {
        syn::ReturnType::Default => String::new(),
        syn::ReturnType::Type(_, ty) => format!(" -> {}", &text[range(ty)]),
    };
    Some(format!("fn({}){output}", inputs.join(", ")))
}

impl<'ast> Visit<'ast> for Foreign {
    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        let name = signature.ident.to_string();
        self.functions
            .entry(name)
            .and_modify(|found| *found = None)
            .or_insert_with(|| Some(signature.clone()));
        visit::visit_signature(self, signature);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &crate::rules::arguments(call) {
            Foreign::visit_expr(self, argument);
        }
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.bound.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }

    fn visit_expr_cast(&mut self, cast: &'ast syn::ExprCast) {
        if let (Expr::Cast(inner), syn::Type::Path(ty)) = (&*cast.expr, &*cast.ty) {
            if let (Expr::Path(name), syn::Type::Ptr(_)) = (&*inner.expr, &*inner.ty) {
                if let Some(name) = name.path.get_ident().filter(|_| ty.path.is_ident("usize")) {
                    self.casts.push((name.to_string(), range(&inner.ty)));
                }
            }
        }
        visit::visit_expr_cast(self, cast);
    }

    fn visit_type_fn_ptr(&mut self, ty: &'ast syn::TypeFnPtr) {
        if let Some(abi) = &ty.abi {
            let name = abi.name.as_ref().map(syn::LitStr::value);
            if matches!(name.as_deref(), None | Some("C" | "system")) {
                let start = range(abi).start;
                self.callbacks.push(start..range(&ty.fn_token).start);
            }
        }
        visit::visit_type_fn_ptr(self, ty);
    }

    fn visit_item_foreign_mod(&mut self, block: &'ast syn::ItemForeignMod) {
        for item in &block.items {
            let ForeignItem::Fn(item) = item else {
                continue;
            };
            let mut linked = false;
            for attribute in &item.attrs {
                let Meta::NameValue(meta) = &attribute.meta else {
                    continue;
                };
                if let (true, Expr::Lit(value)) = (meta.path.is_ident("link_name"), &meta.value) {
                    if let Lit::Str(symbol) = &value.lit {
                        self.links
                            .push((range(meta), symbol.to_token_stream().to_string()));
                        linked = true;
                    }
                }
            }
            let name = item.sig.ident.to_string();
            let private = matches!(item.vis, Visibility::Inherited);
            if private && name.contains(|ch: char| ch.is_ascii_uppercase()) {
                let start = range(&item.sig).start;
                self.names.entry(name).or_default().push((start, linked));
            }
        }
        visit::visit_item_foreign_mod(self, block);
    }
}

/// Every place of a name, macros included.
#[derive(Default)]
struct Uses {
    places: BTreeMap<String, Vec<std::ops::Range<usize>>>,
    /// The names next to a `.` or a `:`, which may be something else.
    pathed: BTreeSet<String>,
}

impl Uses {
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let joins = |at: Option<usize>| {
            at.and_then(|at| tokens.get(at)).is_some_and(
                |token| matches!(token, TokenTree::Punct(mark) if ".:".contains(mark.as_char())),
            )
        };
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(name) => {
                    let name = name.to_string();
                    if joins(at.checked_sub(1)) || joins(Some(at + 1)) {
                        self.pathed.insert(name.clone());
                    }
                    let place = token.span().byte_range();
                    self.places.entry(name).or_default().push(place);
                }
                _ => {}
            }
        }
    }
}

/// `SetHTTPName` as `set_http_name`.
fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (at, ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let before = at.checked_sub(1).map(|at| chars[at]);
            let next = chars.get(at + 1).is_some_and(char::is_ascii_lowercase);
            let starts = before.is_some_and(|last| {
                last.is_ascii_lowercase() || last.is_ascii_digit() || last != '_' && next
            });
            if starts {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        crate::rules::rewrite(text, &Crate::default())
            .unwrap()
            .unwrap()
            .text
    }

    #[test]
    fn fields_of_structs_from_elsewhere_are_lower_case() {
        let rust = "fn f(t: FILETIME) -> u32 {\n    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: N };\n    \
                    g!(\"{}\", t.dwLowDateTime);\n    h(0..MAX, t.dwHighDateTime)\n}\n";
        let new = after(rust);
        assert_eq!(
            new,
            rust.replace("dwLowDateTime", "dw_low_date_time")
                .replace("dwHighDateTime", "dw_high_date_time")
        );
    }

    #[test]
    fn a_foreign_name_takes_shibas_casing() {
        let text = "extern \"C\" {\n    fn GetHTTPName(a: i32) -> i32;\n}\n\
                    fn f() -> i32 {\n    unsafe { GetHTTPName(1) }\n}\n";
        let new = after(text);
        assert!(
            new.contains("#[export(name = \"GetHTTPName\")]\nfn get_http_name("),
            "{new}"
        );
        assert!(new.contains("unsafe { get_http_name(1) }"), "{new}");
    }

    #[test]
    fn a_name_that_may_be_something_else_stays() {
        for text in [
            // Another file may call it.
            "extern \"C\" {\n    pub fn GetIt() -> i32;\n}\n",
            // A variant of the same name.
            "extern \"C\" {\n    fn GetIt() -> i32;\n}\nfn f() -> E {\n    E::GetIt\n}\n",
            // The new name is taken.
            "extern \"C\" {\n    fn GetIt() -> i32;\n}\nfn get_it() {}\n",
        ] {
            assert_eq!(after(text), text);
        }
    }
}
