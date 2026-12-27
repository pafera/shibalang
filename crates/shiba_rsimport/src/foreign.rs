//! R20: the names and the callbacks of foreign functions.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{Expr, ForeignItem, Lit, Meta, Visibility};

use crate::bindings;
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R20 foreign names";

/// `fn GetTickCount()` in an `extern` block becomes `get_tick_count` with
/// `#[export(name = "GetTickCount")]`, and `link_name` that attribute.
/// `extern "C" fn(..)` as a type is `fn(..)`, and a function is cast to an
/// address by way of that. There is no `unsafe fn(..)` type: it is `fn(..)` too, and an
/// `unsafe fn` that is passed on is a safe one with an `unsafe` body. `t.dwLow` of a struct from elsewhere is `t.dw_low`.
/// A block has one visibility for its items, so one whose items differ in it is cut in parts.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut found = Foreign::default();
    found.visit_file(file);
    count(&mut out.counts, RULE, found.apart.len());
    for (items, head) in std::mem::take(&mut found.apart) {
        let gap = &text[items.clone()];
        // A comment behind an item stays with it.
        let line = gap.find('\n').filter(|_| !gap.contains("/*"));
        let at = line.map_or(items.end, |line| items.start + line + 1);
        let head: Vec<&str> = head.into_iter().map(|part| &text[part]).collect();
        edits.before(at, format!("}}\n{} {{\n", head.join("\n")));
    }
    let mut fields = Fields(Vec::new());
    fields.visit_file(file);
    fields.tokens(file.to_token_stream());
    let shared = renamed(crates);
    let mut done = BTreeSet::new();
    for (name, place) in fields.0 {
        // `a.await`.
        if syn::parse_str::<syn::Ident>(&name).is_err() {
            continue;
        }
        let new = if crates.bindings.is_empty() {
            snake(&name)
        } else {
            bindings::field_name(&name)
        };
        let own = crates.typed.contains_key(&format!(".{name}"));
        if new != name
            && !own
            && (shared.contains(&name) || !found.names.contains_key(&name))
            && syn::parse_str::<syn::Ident>(&new).is_ok()
        {
            done.insert(place.start);
            edits.replace(place, new);
            count(&mut out.counts, RULE, 1);
        }
    }
    count(&mut out.counts, RULE, found.callbacks.len());
    for place in std::mem::take(&mut found.callbacks) {
        edits.replace(place, "");
    }
    let mut passed = Passed::default();
    passed.visit_file(file);
    for (name, places) in passed.functions {
        let [Some(one)] = places.as_slice() else {
            continue;
        };
        if !passed.values.contains(&name) || found.bound.contains(&name) {
            continue;
        }
        if one.public {
            let why = format!(
                "`{name}` is a public `unsafe fn` that is passed on, and shiba passes on safe ones only: pass on a private one that calls it"
            );
            out.findings.push((one.line, why));
            continue;
        }
        edits.replace(one.word.clone(), "");
        edits.before(one.body.start + 1, " unsafe {".to_string());
        edits.before(one.body.end - 1, "} ".to_string());
        count(&mut out.counts, RULE, 1);
        let why = format!(
            "`{name}` is no longer an `unsafe fn`, as it is passed on: calling it needs no `unsafe`"
        );
        out.differ.push((one.line, why));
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
    if found.names.is_empty() && found.links.is_empty() && shared.is_empty() {
        return;
    }
    let mut words = BTreeSet::new();
    names::words(file.to_token_stream(), &mut words);
    let mut uses = Uses::default();
    uses.tokens(file.to_token_stream());
    let elsewhere = |head: &String| {
        crates.crates.contains_key(head) || matches!(head.as_str(), "std" | "core" | "alloc")
    };
    for name in &shared {
        let mut places = uses.places.remove(name).unwrap_or_default();
        places.retain(|place| {
            !done.contains(&place.start) && !uses.heads.get(&place.start).is_some_and(elsewhere)
        });
        count(&mut out.counts, RULE, usize::from(!places.is_empty()));
        for place in places {
            edits.replace(place, snake(name));
        }
        for (at, linked) in found.names.remove(name).unwrap_or_default() {
            if !linked {
                edits.before(at, format!("#[export(name = \"{name}\")]\n"));
            }
        }
    }
    for (name, places) in found.names {
        let new = snake(&name);
        // Another file may name one that is not private.
        if found.shared.contains(&name)
            || uses.pathed.contains(&name)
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

/// Put the functions with upper case of `file` in `crates`: those of `extern` blocks that are
/// not private, and what else gives a name to something. Another file may be parsed since, so
/// no place counts.
pub fn shared(file: &syn::File, crates: &mut Crate) {
    struct Shared<'a>(&'a mut Crate);
    impl Shared<'_> {
        fn other(&mut self, name: &syn::Ident) {
            let name = name.to_string();
            if has_upper(&name) {
                self.0.bodies.insert(name);
            }
        }
    }
    impl<'ast> Visit<'ast> for Shared<'_> {
        fn visit_foreign_item_fn(&mut self, item: &'ast syn::ForeignItemFn) {
            let name = item.sig.ident.to_string();
            if !matches!(item.vis, Visibility::Inherited) && has_upper(&name) {
                self.0.foreign.insert(name);
            }
        }

        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            self.other(&item.sig.ident);
            visit::visit_item_fn(self, item);
        }

        fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
            self.other(&name.ident);
            visit::visit_pat_ident(self, name);
        }

        fn visit_use_rename(&mut self, name: &'ast syn::UseRename) {
            self.other(&name.rename);
        }

        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            self.other(&item.ident);
            visit::visit_item_const(self, item);
        }

        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            self.other(&item.ident);
            visit::visit_item_static(self, item);
        }

        fn visit_foreign_item_static(&mut self, item: &'ast syn::ForeignItemStatic) {
            self.other(&item.ident);
        }

        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            self.other(&item.ident);
            visit::visit_impl_item_const(self, item);
        }

        fn visit_impl_item_type(&mut self, item: &'ast syn::ImplItemType) {
            self.other(&item.ident);
        }

        fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
            self.other(&item.ident);
            visit::visit_trait_item_const(self, item);
        }

        fn visit_trait_item_type(&mut self, item: &'ast syn::TraitItemType) {
            self.other(&item.ident);
        }

        fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
            self.other(&param.ident);
            visit::visit_type_param(self, param);
        }

        fn visit_const_param(&mut self, param: &'ast syn::ConstParam) {
            self.other(&param.ident);
        }

        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            item.ident.iter().for_each(|name| self.other(name));
        }
    }
    Shared(crates).visit_file(file);
}

fn has_upper(name: &str) -> bool {
    name.contains(|ch: char| ch.is_ascii_uppercase())
}

/// The functions of `crates.foreign` that get a new name in the whole crate.
pub fn renamed(crates: &Crate) -> BTreeSet<String> {
    let all = crates.foreign.iter();
    all.filter(|name| is_own(name, crates)).cloned().collect()
}

/// Whether `name` is of one function of the crate alone, whose new name is free.
fn is_own(name: &str, crates: &Crate) -> bool {
    let outside = |path: &Vec<String>| {
        path.first().is_some_and(|head| {
            crates.crates.contains_key(head) && !crates.bindings.contains_key(head)
        })
    };
    let new = snake(name);
    let same = crates.foreign.iter().filter(|one| snake(one) == new);
    same.count() == 1
        && ![&crates.defined, &crates.variants, &crates.methods, &crates.bodies]
            .iter()
            .any(|names| names.contains(name))
        && !crates.typed.contains_key(&format!(".{name}"))
        // It could be taken for what has the name already.
        && !crates.words.contains(&new)
        && !(crates.imported.get(name)).is_some_and(|paths| paths.iter().any(outside))
        && syn::parse_str::<syn::Ident>(&new).is_ok()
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
    /// Functions with upper case: where each starts, and whether it has a
    /// `link_name`.
    names: BTreeMap<String, Vec<(usize, bool)>>,
    /// Those that are not private.
    shared: BTreeSet<String>,
    links: Vec<(std::ops::Range<usize>, String)>,
    /// Between two items of a block that differ in visibility, and the parts of the block's head.
    apart: Vec<(std::ops::Range<usize>, Vec<std::ops::Range<usize>>)>,
    /// The `extern "C" ` of each function type.
    callbacks: Vec<std::ops::Range<usize>>,
    /// Every function by its name, `None` if there are more of them.
    functions: BTreeMap<String, Option<syn::Signature>>,
    /// The names of locals and parameters.
    bound: BTreeSet<String>,
    /// The `*const ()` of each `name as *const () as usize`.
    casts: Vec<(String, std::ops::Range<usize>)>,
}

/// An `unsafe fn`.
struct Unsafe {
    /// Its `unsafe `.
    word: std::ops::Range<usize>,
    body: std::ops::Range<usize>,
    /// Another crate may call it.
    public: bool,
    line: usize,
}

/// The functions of a file, and which of them are values and not only called.
#[derive(Default)]
struct Passed {
    /// `None` for one that is safe already.
    functions: BTreeMap<String, Vec<Option<Unsafe>>>,
    values: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Passed {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let place = match &item.sig.safety {
            syn::Safety::Unsafe(word) => {
                let next = match &item.sig.abi {
                    Some(abi) => range(abi).start,
                    None => range(&item.sig.fn_token).start,
                };
                Some(Unsafe {
                    word: range(word).start..next,
                    body: range(&item.block),
                    public: matches!(item.vis, Visibility::Public(_)),
                    line: item.sig.ident.span().start().line,
                })
            }
            _ => None,
        };
        let name = item.sig.ident.to_string();
        self.functions.entry(name).or_default().push(place);
        visit::visit_item_fn(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &crate::rules::arguments(call) {
            Passed::visit_expr(self, argument);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if !matches!(&*call.func, Expr::Path(_)) {
            self.visit_expr(&call.func);
        }
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let mut names: Vec<String> = (path.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let last = names.pop();
        // `T::name` is of a type.
        let modules = names.iter().all(|name| !has_upper(name));
        if path.qself.is_none() && modules {
            self.values.extend(last);
        }
    }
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

fn visibility(item: &ForeignItem) -> Option<String> {
    let own = match item {
        ForeignItem::Fn(item) => &item.vis,
        ForeignItem::Static(item) => &item.vis,
        ForeignItem::Type(item) => &item.vis,
        _ => return None,
    };
    Some(own.to_token_stream().to_string())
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
        let name = (ty.abi.as_ref()).map(|abi| abi.name.as_ref().map(syn::LitStr::value));
        let known = matches!(
            name.as_ref().map(Option::as_deref),
            None | Some(None | Some("C" | "system"))
        );
        let word = ty.unsafety.as_ref().map(|word| range(word).start);
        let start = word.or(ty.abi.as_ref().map(|abi| range(abi).start));
        if let Some(start) = start.filter(|_| known) {
            self.callbacks.push(start..range(&ty.fn_token).start);
        }
        visit::visit_type_fn_ptr(self, ty);
    }

    fn visit_item_foreign_mod(&mut self, block: &'ast syn::ItemForeignMod) {
        // What each part starts with.
        let outer = (block.attrs.iter())
            .filter(|one| matches!(one.style, syn::AttrStyle::Outer) && !one.path().is_ident("doc"))
            .map(range);
        let words = block.unsafety.as_ref().map(range);
        let start = words.map_or(range(&block.abi).start, |word| word.start);
        let head: Vec<_> = outer
            .chain(std::iter::once(start..range(&block.abi).end))
            .collect();
        for two in block.items.windows(2) {
            let [before, after] = two else { continue };
            if let (Some(old), Some(new)) = (visibility(before), visibility(after)) {
                if old != new {
                    let gap = range(before).end..range(after).start;
                    self.apart.push((gap, head.clone()));
                }
            }
        }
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
            if has_upper(&name) {
                let mut start = range(&item.sig).start;
                if !matches!(item.vis, Visibility::Inherited) {
                    self.shared.insert(name.clone());
                    start = range(&item.vis).start;
                }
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
    /// What the path to a place starts with.
    heads: BTreeMap<usize, String>,
}

impl Uses {
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let joins = |at: Option<usize>| {
            at.and_then(|at| tokens.get(at)).is_some_and(
                |token| matches!(token, TokenTree::Punct(mark) if ".:".contains(mark.as_char())),
            )
        };
        let quoted = |at: usize| {
            let before = at.checked_sub(2).map(|at| tokens[at].to_string());
            matches!(before.as_deref(), Some("stringify" | "concat"))
                && tokens[at - 1].to_string() == "!"
        };
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(_) if quoted(at) => {}
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(name) => {
                    let name = name.to_string();
                    if joins(at.checked_sub(1)) || joins(Some(at + 1)) {
                        self.pathed.insert(name.clone());
                    }
                    let place = token.span().byte_range();
                    let colon = |at: usize| matches!(&tokens[at], TokenTree::Punct(mark) if mark.as_char() == ':');
                    let mut first = at;
                    while first >= 3
                        && colon(first - 1)
                        && colon(first - 2)
                        && matches!(tokens[first - 3], TokenTree::Ident(_))
                    {
                        first -= 3;
                    }
                    if first < at {
                        self.heads.insert(place.start, tokens[first].to_string());
                    }
                    self.places.entry(name).or_default().push(place);
                }
                _ => {}
            }
        }
    }
}

/// `SetHTTPName` as `set_http_name`.
pub fn snake(name: &str) -> String {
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

    fn after_in(text: &str, crates: &Crate) -> String {
        crate::rules::rewrite(text, crates).unwrap().unwrap().text
    }

    #[test]
    fn unsafe_callbacks() {
        assert_eq!(
            after(
                "struct S { f: Option<unsafe extern \"system\" fn(u32) -> i32>, g: unsafe fn() }\n"
            ),
            "struct S { f: Option<fn(u32) -> i32>, g: fn() }\n"
        );
        let used = "fn a() { unsafe { set(Some(on), b(2)) } }\n";
        assert_eq!(
            after(&format!("unsafe extern \"system\" fn on(a: u32) -> i32 {{ b(a) }}\nunsafe fn b(a: u32) -> i32 {{ 1 }}\n{used}")),
            format!("extern \"system\" fn on(a: u32) -> i32 {{ unsafe {{ b(a) }} }}\nunsafe fn b(a: u32) -> i32 {{ 1 }}\n{used}")
        );
        for (vis, safe) in [("pub(crate) ", true), ("pub ", false)] {
            let text = format!("{vis}unsafe fn on() {{}}\nfn a() {{ set(on) }}\n");
            let out = crate::rules::rewrite(&text, &Crate::default())
                .unwrap()
                .unwrap();
            assert_eq!(!out.text.contains("unsafe fn"), safe);
            let told = if safe { &out.differ } else { &out.findings };
            assert!(
                told.iter()
                    .any(|(line, why)| *line == 1 && why.contains("`on`")),
                "{told:?}"
            );
        }
        // Of a type.
        let left = "unsafe fn on() {}\nfn a() { b(T::on); }\n";
        assert_eq!(after(left), left);
        // Not clear which one is meant.
        let left = "unsafe fn on() {}\nfn a() { let on = 1; b(on); }\n";
        assert_eq!(after(left), left);
    }

    #[test]
    fn a_block_has_one_visibility() {
        assert_eq!(
            after("/// D.\n#[cfg(unix)]\nextern \"C\" {\n    pub fn a(); // A.\n    // B.\n    fn b();\n    static C: i32; pub static D: i32;\n}\n"),
            "/// D.\n#[cfg(unix)]\nextern \"C\" {\n    pub fn a(); // A.\n}\n#[cfg(unix)]\nextern \"C\" {\n    // B.\n    fn b();\n    static C: i32; }\n#[cfg(unix)]\nextern \"C\" {\npub static D: i32;\n}\n"
        );
    }

    #[test]
    fn public_foreign_functions() {
        let of = "#[cfg(windows)]\nextern \"system\" {\n    /// D.\n    pub fn GetIt(a: i32);\n    pub static X: i32;\n}\n";
        let user = "use crate::of::GetIt;\nfn a() { of::GetIt(1); GetIt(2) }\n";
        let mut crates = Crate::default();
        for text in [of, user] {
            let file: syn::File = syn::parse_str(text).unwrap();
            let tokens = quote::ToTokens::to_token_stream(&file);
            crates.add(&file, tokens);
        }
        let new = |text: &str| crate::rules::rewrite(text, &crates).unwrap().unwrap().text;
        assert_eq!(
            new(of),
            "#[cfg(windows)]\nextern \"system\" {\n    /// D.\n    #[export(name = \"GetIt\")]\npub fn get_it(a: i32);\n    pub static X: i32;\n}\n"
        );
        assert_eq!(new(user), user.replace("GetIt", "get_it"));
        let quoted = "fn a() { b(stringify!(GetIt)) }\n";
        assert_eq!(new(quoted), quoted);
        // A field, another function or one with a body has the name too.
        for other in [
            "struct S { pub GetIt: i32 }",
            "extern \"C\" { pub fn GetIT(); }",
            "extern \"C\" fn GetIt() {}",
            "use a::B as GetIt;",
            "impl S { const GetIt: i32 = 1; }",
            "fn f() { let GetIt = 1; g!(\"{GetIt}\"); }",
        ] {
            let mut more = Crate::default();
            for text in [of, other] {
                let file: syn::File = syn::parse_str(text).unwrap();
                more.add(&file, quote::ToTokens::to_token_stream(&file));
            }
            assert_eq!(
                crate::rules::rewrite(user, &more).unwrap().unwrap().text,
                user
            );
        }
        // The new name would be that of something else.
        let mut taken = Crate::default();
        taken.foreign.insert("GetIt".into());
        taken.words.insert("get_it".into());
        assert_eq!(
            crate::rules::rewrite(user, &taken).unwrap().unwrap().text,
            user
        );
        // A field of a type from elsewhere, once.
        assert_eq!(
            new("fn a(t: T) { t.GetIt = 1; }\n"),
            "fn a(t: T) { t.get_it = 1; }\n"
        );
        // One of another crate has the name too.
        crates.crates.insert("b".into(), "b".into());
        assert_eq!(
            after_in("fn a() { b::c::GetIt(); GetIt() }\n", &crates),
            "fn a() { b::c::GetIt(); get_it() }\n"
        );
        let theirs = crates.imported.entry("GetIt".into()).or_default();
        theirs.insert(vec!["b".into(), "GetIt".into()]);
        assert_eq!(
            crate::rules::rewrite(user, &crates).unwrap().unwrap().text,
            user
        );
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
