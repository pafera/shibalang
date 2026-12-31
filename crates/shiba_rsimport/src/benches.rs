//! Benchmarks as shiba has them: `#[bench]` functions in a module of test code. What `criterion`
//! measures with `bench_function` and `iter` is written as such.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::TokenTree;
use quote::ToTokens;
use syn::visit::{self, Visit};

use crate::cargo::CargoPackage;
use crate::comments::code_only;
use crate::expand::{files_of, moved, Expanded};
use crate::features::read;
use crate::layout::words;
use crate::rules::range;
use crate::{shown, tree, Finding, Kind};

const CRATE: &str = "criterion";
const CRITERION: &str = "Criterion";

/// Methods that say how to measure, or that it is done.
const SETTINGS: [&str; 10] = [
    "sample_size",
    "measurement_time",
    "warm_up_time",
    "throughput",
    "sampling_mode",
    "noise_threshold",
    "confidence_level",
    "significance_level",
    "nresamples",
    "plot_config",
];

/// What is left to do for a bench that stays behind, and `why` it does.
#[must_use]
pub fn left_behind(why: &str) -> String {
    format!(
        "a bench: {why}. Write it as `#[bench] fn name(b: &mut Bencher)` with \
         `b.iter(..)` in a module of test code, which `shibac bench` runs"
    )
}

/// Make each bench a file of tests, or say why it stays behind. The Rust files made one.
pub fn run(
    source: &Path,
    packages: &mut [CargoPackage],
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) -> BTreeSet<PathBuf> {
    let mut made = BTreeSet::new();
    for package in packages {
        let mut done = BTreeSet::new();
        for mut bench in std::mem::take(&mut package.benches) {
            let file = source.join(&bench.path);
            let old = read(source, &file, files);
            let mut find = |text: String| {
                findings.push(Finding::new(Kind::NotConverted, &bench.path, 0, text));
            };
            let Some(old) = old.filter(|_| crate::paths::inside(source, &bench.path)) else {
                find(format!(
                    "the bench `{}` has no such file",
                    shown(&bench.name)
                ));
                continue;
            };
            match converted(&old.text) {
                Ok(None) => {}
                Ok(Some((spans, settings))) => {
                    let mut text = old.text.clone();
                    for (at, new) in spans.iter().rev() {
                        text.replace_range(at.clone(), new);
                    }
                    let lines = moved(&old.text, &old.lines, &spans);
                    files.insert(file, Arc::new(Expanded { text, lines, ..old }));
                    if settings {
                        find(
                            "what the bench tells `criterion` about how to measure is left out: \
                             `shibac bench` measures each function for a second"
                                .to_string(),
                        );
                    }
                }
                Err(why) => {
                    find(left_behind(&why));
                    continue;
                }
            }
            done.insert(bench.path.clone());
            bench.name.push_str("_bench");
            package.tests.push(bench);
        }
        // Nothing is left to be replaced.
        let named = |file: &PathBuf| {
            let text = shiba_pkg::files::read_to_string(source.join(file)).unwrap_or_default();
            !done.contains(file) && words(&code_only(&text)).contains(CRATE)
        };
        if !done.is_empty() && !files_of(source, &package.dir).iter().any(named) {
            package.deps.retain(|dep| dep.package != CRATE);
        }
        made.extend(done);
    }
    made
}

type Spans = Vec<(Range<usize>, String)>;

/// What to write where in the bench `text`, and whether that leaves settings out. `None` if it
/// has shiba's form already.
fn converted(text: &str) -> Result<Option<(Spans, bool)>, String> {
    let file = tree::parse(text, syn::parse_file).map_err(|_| "it cannot be read".to_string())?;
    if !words(&code_only(text)).contains(CRATE) {
        let is_bench = |item: &syn::Item| {
            let syn::Item::Fn(item) = item else {
                return false;
            };
            item.attrs.iter().any(|attr| attr.path().is_ident("bench"))
        };
        return if file.items.iter().any(is_bench) {
            Ok(from_std(text, &file))
        } else {
            Err("it has no `#[bench]` function".to_string())
        };
    }
    let mut spans = Spans::new();
    let mut targets = BTreeSet::new();
    let mut settings = false;
    let mut imported = BTreeSet::from([CRATE.to_string()]);
    for item in &file.items {
        match item {
            syn::Item::Use(item) => {
                let leaves = crate::names::leaves(&item.tree);
                if leaves
                    .iter()
                    .all(|leaf| leaf.path.first().is_none_or(|head| head != CRATE))
                {
                    continue;
                }
                plain(&item.attrs)?;
                let mut new = "";
                for leaf in leaves {
                    if leaf.glob {
                        return Err("it takes all names of `criterion`".to_string());
                    }
                    if leaf.local() == "black_box" {
                        new = "use std::hint::black_box;";
                    } else {
                        imported.insert(leaf.local().to_string());
                    }
                }
                spans.push((range(item), new.to_string()));
            }
            syn::Item::Macro(item) if item.mac.path.is_ident("criterion_group") => {
                plain(&item.attrs)?;
                let (names, config) = group(item.mac.tokens.clone())?;
                targets.extend(names);
                settings |= config;
                spans.push((range(item), String::new()));
            }
            syn::Item::Macro(item) if item.mac.path.is_ident("criterion_main") => {
                plain(&item.attrs)?;
                spans.push((range(item), String::new()));
            }
            _ => {}
        }
    }
    if targets.is_empty() {
        return Err("it has no `criterion_group!`".to_string());
    }
    let constants: BTreeSet<String> = (file.items.iter())
        .filter_map(|item| match item {
            syn::Item::Const(item) => constant(item),
            _ => None,
        })
        .collect();
    let mut taken: BTreeSet<String> = words(&code_only(text)).into_iter().collect();
    for name in &targets {
        let mut items = file.items.iter();
        let item = items.find_map(|item| match item {
            syn::Item::Fn(item) if item.sig.ident == name => Some(item),
            _ => None,
        });
        let item = item.ok_or_else(|| format!("`{name}` is not a function of the file"))?;
        let (new, more) = function(text, item, constants.clone(), &mut taken)?;
        settings |= more;
        spans.push((range(item), new));
    }
    spans.sort_by_key(|(at, _)| at.start);
    let mut left = text.to_string();
    for (at, new) in spans.iter().rev() {
        left.replace_range(at.clone(), new);
    }
    if let Some(name) = imported
        .intersection(&words(&code_only(&left)).into_iter().collect())
        .next()
    {
        return Err(format!("it does more with `{name}` than `bench_function`"));
    }
    Ok(Some((spans, settings)))
}

/// The crate `test` that a file names itself is `std::test`.
fn from_std(text: &str, file: &syn::File) -> Option<(Spans, bool)> {
    let item = file.items.iter().find(|item| {
        matches!(item, syn::Item::ExternCrate(one) if one.ident == "test" && one.rename.is_none())
    })?;
    let mut spans = vec![(range(item), String::new())];
    let tokens = tree::parse(text, str::parse::<proc_macro2::TokenStream>).ok()?;
    let mut queue = vec![tokens];
    while let Some(tokens) = queue.pop() {
        let all: Vec<TokenTree> = tokens.into_iter().collect();
        let colon =
            |at: usize| matches!(all.get(at), Some(TokenTree::Punct(one)) if one.as_char() == ':');
        for (at, tree) in all.iter().enumerate() {
            match tree {
                TokenTree::Group(group) => queue.push(group.stream()),
                TokenTree::Ident(name)
                    if name == "test"
                        && colon(at + 1)
                        && colon(at + 2)
                        && !(at > 1 && colon(at - 1) && colon(at - 2)) =>
                {
                    spans.push((name.span().byte_range(), "std::test".to_string()));
                }
                _ => {}
            }
        }
    }
    spans.sort_by_key(|(at, _)| at.start);
    Some((spans, false))
}

/// The functions of a `criterion_group!`, and whether it has a configuration.
fn group(tokens: proc_macro2::TokenStream) -> Result<(Vec<String>, bool), String> {
    let all: Vec<TokenTree> = tokens.into_iter().collect();
    let is =
        |tree: &TokenTree, mark: char| matches!(tree, TokenTree::Punct(p) if p.as_char() == mark);
    let long = all.iter().any(|tree| is(tree, '='));
    let config = (all.split(|tree| is(tree, ';')))
        .find(|part| matches!(part, [TokenTree::Ident(word), ..] if long && word == "config"));
    if let Some(config) = config {
        let value = config.iter().skip(2).cloned().collect();
        if !syn::parse2(value).is_ok_and(|value| is_settings(&value)) {
            return Err("the `config` of its `criterion_group!` is more than settings".to_string());
        }
    }
    let from = if long {
        let at =
            (all.iter()).position(|tree| matches!(tree, TokenTree::Ident(it) if it == "targets"));
        at.map(|at| at + 2)
    } else {
        all.iter().position(|tree| is(tree, ',')).map(|at| at + 1)
    };
    let mut names = Vec::new();
    for part in all
        .get(from.unwrap_or(all.len())..)
        .unwrap_or(&[])
        .split(|tree| is(tree, ','))
    {
        match part {
            [] => {}
            [TokenTree::Ident(name)] => names.push(name.to_string()),
            _ => return Err("its `criterion_group!` names a function by a path".to_string()),
        }
    }
    Ok((names, config.is_some()))
}

/// The variable that a pattern is, without its type.
fn variable(pattern: &syn::Pat) -> Option<String> {
    match pattern {
        syn::Pat::Ident(name) if name.subpat.is_none() => Some(name.ident.to_string()),
        syn::Pat::Type(typed) => variable(&typed.pat),
        _ => None,
    }
}

/// The variable that an expression is.
fn is_named(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
        _ => None,
    }
}

/// Nothing says when the code is there, or what else it is for.
fn plain(attrs: &[syn::Attribute]) -> Result<(), String> {
    let is_doc = |attr: &&syn::Attribute| !attr.path().is_ident("doc");
    match attrs.iter().find(is_doc) {
        None => Ok(()),
        Some(attr) => {
            let name = attr.path().to_token_stream().to_string().replace(' ', "");
            Err(format!("a call of `criterion` has a `#[{name}]`"))
        }
    }
}

/// The last two names of a path.
fn ends(path: &syn::Path) -> (String, String) {
    let mut names = path.segments.iter().rev().map(|one| one.ident.to_string());
    let last = names.next().unwrap_or_default();
    (names.next().unwrap_or_default(), last)
}

/// Whether a value of type `ty` shares nothing with its copy.
fn plain_type(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Infer(_) => true,
        syn::Type::Paren(one) => plain_type(&one.elem),
        syn::Type::Group(one) => plain_type(&one.elem),
        syn::Type::Reference(one) => one.mutability.is_none() && plain_type(&one.elem),
        syn::Type::Array(one) => plain_type(&one.elem),
        syn::Type::Slice(one) => plain_type(&one.elem),
        syn::Type::Tuple(all) => all.elems.iter().all(plain_type),
        syn::Type::Path(path) if path.qself.is_none() && path.path.segments.len() == 1 => {
            let one = &path.path.segments[0];
            let name = one.ident.to_string();
            match &one.arguments {
                syn::PathArguments::None => {
                    is_primitive(&name) || ["String", "str"].contains(&name.as_str())
                }
                syn::PathArguments::AngleBracketed(all) => {
                    ["Vec", "Option"].contains(&name.as_str())
                        && all.args.iter().all(
                            |one| matches!(one, syn::GenericArgument::Type(ty) if plain_type(ty)),
                        )
                }
                syn::PathArguments::Parenthesized(_) => false,
            }
        }
        _ => false,
    }
}

fn is_primitive(name: &str) -> bool {
    [
        "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
        "f32", "f64", "bool", "char",
    ]
    .contains(&name)
}

/// Whether nothing but its value comes of `expr`. With `names`, that is of its parts too: each
/// copy of the value is one of its own, and these are the variables of which that is known.
fn is_quiet(expr: &syn::Expr, names: Option<&BTreeSet<String>>) -> bool {
    const METHODS: [&str; 20] = [
        "to_string",
        "to_owned",
        "to_vec",
        "clone",
        "cloned",
        "copied",
        "len",
        "is_empty",
        "iter",
        "into_iter",
        "rev",
        "collect",
        "repeat",
        "as_str",
        "as_bytes",
        "as_slice",
        "chars",
        "bytes",
        "min",
        "max",
    ];
    let quiet = |one: &syn::Expr| is_quiet(one, names);
    match expr {
        syn::Expr::Lit(_) => true,
        syn::Expr::Path(path) => match (path.path.get_ident(), names) {
            (Some(name), Some(names)) => names.contains(&name.to_string()),
            (None, Some(_)) => {
                let (of, _) = ends(&path.path);
                path.path.segments.len() == 2 && is_primitive(&of)
            }
            _ => true,
        },
        syn::Expr::Paren(one) => quiet(&one.expr),
        syn::Expr::Group(one) => quiet(&one.expr),
        syn::Expr::Unary(one) => quiet(&one.expr),
        syn::Expr::Reference(one) => one.mutability.is_none() && quiet(&one.expr),
        syn::Expr::Cast(one) => plain_type(&one.ty) && quiet(&one.expr),
        syn::Expr::Binary(one) => {
            let assigns = one.op.to_token_stream().to_string();
            let assigns = assigns.ends_with('=') && !["==", "<=", ">=", "!="].contains(&&*assigns);
            !assigns && quiet(&one.left) && quiet(&one.right)
        }
        syn::Expr::Array(all) => all.elems.iter().all(quiet),
        syn::Expr::Tuple(all) => all.elems.iter().all(quiet),
        syn::Expr::Repeat(one) => quiet(&one.expr) && quiet(&one.len),
        syn::Expr::Index(one) => quiet(&one.expr) && quiet(&one.index),
        syn::Expr::Range(one) => {
            let mut both = one.start.iter().chain(&one.end);
            both.all(|one| quiet(one))
        }
        syn::Expr::MethodCall(call) => {
            let of = call.turbofish.iter().flat_map(|all| &all.args);
            // What is collected into has to be known.
            let into = call.turbofish.as_ref().and_then(|all| all.args.first());
            let is_told = call.method != "collect"
                || names.is_none()
                || into.is_some_and(|one| {
                    !matches!(one, syn::GenericArgument::Type(syn::Type::Infer(_)))
                });
            is_told
                && METHODS.contains(&call.method.to_string().as_str())
                && of
                    .into_iter()
                    .all(|one| matches!(one, syn::GenericArgument::Type(ty) if plain_type(ty)))
                && quiet(&call.receiver)
                && call.args.iter().all(quiet)
        }
        syn::Expr::Call(call) => {
            let syn::Expr::Path(path) = &*call.func else {
                return false;
            };
            let (of, name) = ends(&path.path);
            let known = match of.as_str() {
                "String" | "Vec" => ["from", "new", "with_capacity"].contains(&name.as_str()),
                "Duration" => name.starts_with("from_"),
                "BenchmarkId" | "Throughput" => names.is_none(),
                _ => false,
            };
            known && call.args.iter().all(quiet)
        }
        syn::Expr::Macro(one) => {
            type Items = syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>;
            let name = ends(&one.mac.path).1;
            if !["vec", "format"].contains(&name.as_str()) {
                return false;
            }
            let tokens = one.mac.tokens.clone();
            if let Ok(all) = one.mac.parse_body_with(Items::parse_terminated) {
                return all.iter().all(|one| match one {
                    // `format!("{n}", n = 1)`
                    syn::Expr::Assign(named) if name == "format" => quiet(&named.right),
                    one => quiet(one),
                });
            }
            name == "vec"
                && syn::parse2::<syn::ExprRepeat>(quote::quote!([#tokens]))
                    .is_ok_and(|one| quiet(&one.expr) && quiet(&one.len))
        }
        _ => false,
    }
}

/// Whether each bench may have a `stmt` of its own. `names` are the variables that may be copied.
fn is_copied(stmt: &syn::Stmt, names: &mut BTreeSet<String>) -> bool {
    match stmt {
        syn::Stmt::Local(local) => {
            let (name, ty) = match &local.pat {
                syn::Pat::Type(typed) => (&*typed.pat, Some(&*typed.ty)),
                name => (name, None),
            };
            let syn::Pat::Ident(name) = name else {
                return false;
            };
            let is_plain = |expr: &syn::Expr| match (expr, ty) {
                (syn::Expr::MethodCall(call), Some(ty))
                    if call.method == "collect"
                        && call.turbofish.is_none()
                        && !matches!(ty, syn::Type::Infer(_)) =>
                {
                    is_quiet(&call.receiver, Some(names))
                }
                _ => is_quiet(expr, Some(names)),
            };
            let plain = local.attrs.is_empty()
                && name.mutability.is_none()
                && name.by_ref.is_none()
                && name.subpat.is_none()
                && ty.is_none_or(plain_type)
                && (local.init.as_ref())
                    .is_some_and(|init| init.diverge.is_none() && is_plain(&init.expr));
            if plain {
                names.insert(name.ident.to_string());
            }
            plain
        }
        syn::Stmt::Item(item) => {
            if let syn::Item::Const(item) = item {
                names.extend(constant(item));
            }
            let words = words(&item.to_token_stream().to_string());
            // Each copy of a function has statics of its own.
            !["static", "thread_local"]
                .iter()
                .any(|word| words.contains(*word))
                && matches!(
                    item,
                    syn::Item::Const(_)
                        | syn::Item::Fn(_)
                        | syn::Item::Struct(_)
                        | syn::Item::Enum(_)
                        | syn::Item::Type(_)
                        | syn::Item::Use(_)
                )
        }
        _ => false,
    }
}

/// The name of a constant whose copies share nothing.
fn constant(item: &syn::ItemConst) -> Option<String> {
    plain_type(&item.ty).then(|| item.ident.to_string())
}

/// Whether the `config` of a `criterion_group!` is only settings.
fn is_settings(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::MethodCall(call) => {
            let name = call.method.to_string();
            let known = SETTINGS.contains(&name.as_str())
                || ["configure_from_args", "without_plots", "with_plots"].contains(&name.as_str());
            known && call.args.iter().all(|one| is_quiet(one, None)) && is_settings(&call.receiver)
        }
        syn::Expr::Call(call) => {
            let path = match &*call.func {
                syn::Expr::Path(path) => ends(&path.path),
                _ => return false,
            };
            path == (CRITERION.to_string(), "default".to_string()) && call.args.is_empty()
        }
        _ => false,
    }
}

/// The `#[bench]` functions for one that takes a `&mut Criterion`, and whether settings are lost.
fn function(
    text: &str,
    item: &syn::ItemFn,
    mut names: BTreeSet<String>,
    taken: &mut BTreeSet<String>,
) -> Result<(String, bool), String> {
    let name = item.sig.ident.to_string();
    let first = match item.sig.inputs.first() {
        Some(syn::FnArg::Typed(first)) if item.sig.inputs.len() == 1 && first.attrs.is_empty() => {
            variable(&first.pat)
        }
        _ => None,
    };
    let is_plain = item.sig.generics.params.is_empty()
        && item.sig.asyncness.is_none()
        && matches!(item.sig.safety, syn::Safety::Default)
        && item.sig.abi.is_none()
        && (item.attrs.iter()).all(|attr| matches!(attr.style, syn::AttrStyle::Outer))
        && matches!(item.sig.output, syn::ReturnType::Default);
    let first = first.filter(|_| is_plain);
    let first = first.ok_or_else(|| format!("`{name}` does not only take a `Criterion`"))?;
    let mut givers = BTreeSet::from([first]);
    let mut settings = false;
    // The statements before, and by bench its name, its `Bencher` and what it does.
    let mut before = String::new();
    // Whether each bench may have a copy of these.
    let mut copied = true;
    let mut last = false;
    let mut benches: Vec<(Option<String>, String, String)> = Vec::new();
    let mut at = range(&item.block.brace_token.span.open()).end;
    for stmt in &item.block.stmts {
        let place = range(stmt);
        let lead = text[at..place.start].trim_matches('\n');
        at = place.end;
        let call = match stmt {
            syn::Stmt::Expr(syn::Expr::MethodCall(call), _) => Some(call),
            syn::Stmt::Local(local) => local.init.as_ref().and_then(|init| match &*init.expr {
                syn::Expr::MethodCall(call) if call.method == "benchmark_group" => Some(call),
                _ => None,
            }),
            _ => None,
        };
        let call = call.filter(|call| {
            is_named(&call.receiver).is_some_and(|receiver| givers.contains(&receiver))
        });
        let Some(call) = call else {
            let used = words(&stmt.to_token_stream().to_string());
            if givers.iter().any(|giver| used.contains(giver)) {
                return Err(format!("`{name}` does more than call `bench_function`"));
            }
            last = true;
            copied &= is_copied(stmt, &mut names);
            before.push_str(lead);
            before.push_str(&text[place]);
            before.push('\n');
            continue;
        };
        plain(&call.attrs)?;
        if let syn::Stmt::Local(local) = stmt {
            plain(&local.attrs)?;
        }
        let method = call.method.to_string();
        let args: Vec<&syn::Expr> = call.args.iter().collect();
        let names = args
            .iter()
            .filter(|one| !matches!(one, syn::Expr::Closure(_)));
        if let Some(other) = names.into_iter().find(|one| !is_quiet(one, None)) {
            let other = shown(&text[range(other)]);
            return Err(format!("`{name}` gives `{method}` the result of `{other}`"));
        }
        match (method.as_str(), args.as_slice(), stmt) {
            ("benchmark_group", _, syn::Stmt::Local(local)) => {
                givers.insert(variable(&local.pat).ok_or("its group has no name")?);
            }
            ("bench_function", [id, syn::Expr::Closure(work)], _) => {
                plain(&work.attrs)?;
                let (bencher, body) = measured(text, work)?;
                last = false;
                let id = match id {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(id),
                        ..
                    }) => Some(id.value()),
                    _ => None,
                };
                benches.push((id, bencher, format!("{before}{lead}{body}")));
            }
            ("finish", [], _) => {}
            (setting, _, _) if SETTINGS.contains(&setting) => settings = true,
            _ => return Err(format!("`{name}` calls `{method}`")),
        }
    }
    if benches.is_empty() {
        return Err(format!("`{name}` has no `bench_function`"));
    }
    if last {
        return Err(format!(
            "`{name}` does more after its last `bench_function`"
        ));
    }
    if benches.len() > 1 && !copied {
        return Err(format!(
            "the benches of `{name}` share more than plain values: what is before them would run \
             for each"
        ));
    }
    let head = (item.attrs.last())
        .and_then(|last| text.get(range(item).start..range(last).end))
        .unwrap_or("");
    let several = benches.len() > 1;
    let mut new = String::new();
    for (count, (id, bencher, body)) in benches.into_iter().enumerate() {
        let mut own = name.clone();
        if several {
            let id = id.map_or_else(|| (count + 1).to_string(), |id| plain_name(&id));
            own = format!("{name}_{id}");
            while !taken.insert(own.clone()) {
                own.push('_');
            }
        }
        if count > 0 {
            new.push_str("\n\n");
        }
        if !head.is_empty() {
            new.push_str(head);
            new.push('\n');
        }
        new.push_str(&format!(
            "#[bench]\nfn {own}({bencher}: &mut std::test::Bencher) {{\n{body}\n}}"
        ));
    }
    Ok((new, settings))
}

/// `fib_10` for "fib 10".
fn plain_name(id: &str) -> String {
    let name: String = (id.to_lowercase().chars())
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let parts: Vec<&str> = name.split('_').filter(|part| !part.is_empty()).collect();
    parts.join("_")
}

/// The variable for the `Bencher` that `work` takes, and what it does, if it only calls `iter`.
fn measured(text: &str, work: &syn::ExprClosure) -> Result<(String, String), String> {
    let bencher = match work.inputs.first() {
        Some(first) if work.inputs.len() == 1 => variable(first),
        _ => None,
    };
    let bencher = bencher.ok_or("a closure takes no plain `Bencher`")?;
    struct Calls<'a> {
        bencher: &'a str,
        iters: usize,
        other: Option<String>,
        named: usize,
    }
    impl<'ast> Visit<'ast> for Calls<'_> {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            if is_named(&call.receiver).as_deref() == Some(self.bencher) {
                if call.method == "iter" {
                    self.iters += 1;
                } else {
                    self.other = Some(call.method.to_string());
                }
            }
            visit::visit_expr_method_call(self, call);
        }
        fn visit_ident(&mut self, name: &'ast proc_macro2::Ident) {
            self.named += usize::from(name == self.bencher);
        }
        fn visit_macro(&mut self, one: &'ast syn::Macro) {
            self.named += usize::from(words(&one.tokens.to_string()).contains(self.bencher));
        }
    }
    let mut calls = Calls {
        bencher: &bencher,
        iters: 0,
        other: None,
        named: 0,
    };
    calls.visit_expr(&work.body);
    if let Some(other) = calls.other {
        return Err(format!("it measures with `{other}`"));
    }
    if calls.iters == 0 || calls.iters != calls.named {
        return Err("a closure does more with its `Bencher` than `iter`".to_string());
    }
    let body = match &*work.body {
        syn::Expr::Block(block) if block.label.is_none() && block.attrs.is_empty() => {
            let braces = block.block.brace_token.span;
            text[range(&braces.open()).end..range(&braces.close()).start].to_string()
        }
        body => format!("{};", &text[range(body)]),
    };
    Ok((bencher, body))
}
