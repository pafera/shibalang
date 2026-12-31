//! R28: the commands of a Tauri program, as calls of its stand-in. `#[tauri::command]`
//! gives a function a second one, `name__command`, that reads the arguments of a request;
//! `generate_handler!` and `collect_commands!` list those.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{ReturnType, Token, Type};

use crate::apart::MARK;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{conditions, count, range, Rewritten};
use crate::scopes::{Called, Here, Ty};
use crate::{calls, paths, shown};

const RULE: &str = "R28 tauri";

fn stands(crates: &Crate) -> bool {
    crates.standing.contains("tauri")
}

/// The items `commands` lists.
fn lists() -> [(&'static str, &'static str); 2] {
    [
        ("tauri", "generate_handler"),
        ("tauri-specta", "collect_commands"),
    ]
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !stands(crates) {
        return;
    }
    for (package, name) in lists() {
        for found in calls::of_these(text, file, crates, package, &[name]) {
            let Some(group) = found.given.filter(|_| found.name == name) else {
                continue;
            };
            let place = found.start..group.span_close().byte_range().end;
            match list(group.stream()) {
                Some(new) => {
                    count(&mut out.counts, RULE, 1);
                    edits.replace(place, new);
                }
                None => out.findings.push((
                    group.span_open().start().line,
                    format!("`{name}!` takes only paths here: write a `Vec` of `name__command()`"),
                )),
            }
        }
    }
    let mut plugins = Plugins {
        text,
        crates,
        edits,
        out,
    };
    syn::visit::Visit::visit_file(&mut plugins, file);
    let mut commands = Commands {
        text,
        crates,
        here: Here::new(here.calls, here.at.clone()),
        edits,
        out,
    };
    commands.here.test.clone_from(&here.test);
    commands.items(&file.items);
}

/// `.plugin(tauri_plugin_x::init())` of a plugin that no bundled package stands in for goes.
struct Plugins<'a, 'e> {
    text: &'a str,
    crates: &'a Crate,
    edits: &'e mut Edits,
    out: &'e mut Rewritten,
}

impl Plugins<'_, '_> {
    /// The plugin that `value` makes, if nothing stands in for it.
    fn missing(&self, value: &syn::Expr) -> Option<String> {
        let mut at = value;
        let path = loop {
            at = match at {
                syn::Expr::MethodCall(call) => &call.receiver,
                syn::Expr::Call(call) => &call.func,
                syn::Expr::Paren(inner) => &inner.expr,
                syn::Expr::Path(path) => break &path.path,
                _ => return None,
            };
        };
        let first = path.segments.first()?.ident.to_string();
        let head = match self.crates.imported.get(&first) {
            Some(from) if path.segments.len() < 3 => from.first()?.first()?.clone(),
            _ => first,
        };
        let package = self.crates.package(&head)?;
        (package.starts_with("tauri-plugin-") && !self.crates.standing.contains(package))
            .then(|| package.to_string())
    }
}

impl<'ast> syn::visit::Visit<'ast> for Plugins<'_, '_> {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, call);
        // `app.handle().plugin(..)` gives a `Result`, `builder.plugin(..)` the builder.
        let on_handle =
            matches!(&*call.receiver, syn::Expr::MethodCall(on) if on.method == "handle");
        if call.method != "plugin" || call.args.len() != 1 || on_handle {
            return;
        }
        let Some(package) = self.missing(&call.args[0]) else {
            return;
        };
        let gap = range(&*call.receiver).end..range(call).end;
        if self.text[gap.clone()].contains("//") || self.text[gap.clone()].contains("/*") {
            return;
        }
        self.edits.replace(gap, "");
        count(&mut self.out.counts, RULE, 1);
        self.out.findings.push((
            call.method.span().start().line,
            format!("the plugin `{package}` was dropped: nothing stands in for it, so what the page asks of it fails"),
        ));
    }
}

/// `a::f, b::g::<R>` as `vec![a::f__command(), b::g__command()]`.
fn list(given: TokenStream) -> Option<String> {
    let paths = Punctuated::<syn::Path, Token![,]>::parse_terminated
        .parse2(given)
        .ok()?;
    let one = |path: &syn::Path| {
        let names: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let (last, before) = names.split_last()?;
        let last = second(last);
        let start = if path.leading_colon.is_some() {
            "::"
        } else {
            ""
        };
        let before: String = before.iter().map(|name| format!("{name}::")).collect();
        Some(format!("{start}{before}{last}()"))
    };
    let all: Vec<String> = paths.iter().map(one).collect::<Option<_>>()?;
    Some(format!("vec![{}]", all.join(", ")))
}

fn second(name: &str) -> String {
    format!("{}__command", name.trim_start_matches("r#"))
}

/// What `#[tauri::command(..)]` says.
#[derive(Default)]
struct Options {
    async_: bool,
    snake: bool,
    name: Option<String>,
}

/// `Err` holds what this does not know.
fn options(attribute: &syn::Attribute) -> Result<Options, String> {
    let mut options = Options::default();
    let syn::Meta::List(list) = &attribute.meta else {
        return Ok(options);
    };
    let tokens: Vec<TokenTree> = list.tokens.clone().into_iter().collect();
    for one in
        tokens.split(|token| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ','))
    {
        let text: Vec<String> = one.iter().map(ToString::to_string).collect();
        let value = match one {
            [_, _, TokenTree::Literal(value)] => syn::parse_str::<syn::LitStr>(&value.to_string())
                .ok()
                .map(|value| value.value()),
            _ => None,
        };
        let words: Vec<&str> = text.iter().map(String::as_str).collect();
        match (words.as_slice(), value.as_deref()) {
            // `root` is where the macro finds the crate.
            ([] | ["root", ..], _) | (["rename_all", "=", _], Some("camelCase")) => {}
            (["async"], _) => options.async_ = true,
            (["rename_all", "=", _], Some("snake_case")) => options.snake = true,
            (["rename", "=", _], Some(name)) => options.name = Some(name.to_string()),
            _ => return Err(text.concat()),
        }
    }
    Ok(options)
}

/// The key of the argument `name`, as Tauri's macro makes it. `None` where words are not
/// told apart by `_` alone.
fn key(name: &str, snake: bool) -> Option<String> {
    let name = name.trim_start_matches("r#");
    if !(name.chars()).all(|ch| ch == '_' || ch.is_ascii_lowercase() || ch.is_ascii_digit()) {
        return None;
    }
    let words: Vec<&str> = name.split('_').filter(|word| !word.is_empty()).collect();
    let (first, rest) = words.split_first()?;
    if snake {
        return Some(words.join("_"));
    }
    let rest = rest.iter().map(|word| {
        let (head, tail) = word.split_at(1);
        head.to_ascii_uppercase() + tail
    });
    Some(std::iter::once((*first).to_string()).chain(rest).collect())
}

struct Commands<'a, 'e> {
    text: &'a str,
    crates: &'a Crate,
    here: Here<'a>,
    edits: &'e mut Edits,
    out: &'e mut Rewritten,
}

impl Commands<'_, '_> {
    fn items(&mut self, items: &[syn::Item]) {
        for item in items {
            match item {
                syn::Item::Fn(item) => {
                    let found = (item.attrs.iter()).find_map(|one| Some((one, self.head(one)?)));
                    if let Some((attribute, head)) = found {
                        self.command(item, attribute, &head);
                    }
                }
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let kept = self.here.enter(&item.ident);
                        self.items(items);
                        self.here.leave(kept);
                    }
                }
                _ => {}
            }
        }
    }

    /// The name of the crate here, if this is its attribute.
    fn head(&self, attribute: &syn::Attribute) -> Option<String> {
        match self.here.called(None, attribute.path()) {
            Called::Outside(path) => self.item(&path, "command").then(|| path[0].clone()),
            _ => None,
        }
    }

    fn item(&self, path: &[String], name: &str) -> bool {
        path.len() > 1
            && self.crates.package(&path[0]) == Some("tauri")
            && path.last().is_some_and(|last| last == name)
    }

    fn command(&mut self, item: &syn::ItemFn, attribute: &syn::Attribute, head: &str) {
        let line = item.sig.ident.span().start().line;
        let name = item.sig.ident.to_string();
        let options = match options(attribute) {
            Ok(options) => options,
            Err(what) => {
                let text = format!(
                    "`{name}`: `{}` in `#[tauri::command]` is not known, so nothing calls it",
                    shown(&what)
                );
                self.out.findings.push((line, text));
                return;
            }
        };
        // Neither may hide the command itself.
        let own = if name == "call" { "answer" } else { "call" };
        let asked = if name == "request" {
            "invoke"
        } else {
            "request"
        };
        let mut given = Vec::new();
        for argument in &item.sig.inputs {
            let argument = self.argument(argument, asked, options.snake);
            let Some(argument) = argument else {
                let text = format!("`{name}`: an argument has no plain name, so nothing calls it");
                self.out.findings.push((line, text));
                return;
            };
            given.push(argument);
        }
        count(&mut self.out.counts, RULE, 1);
        let path = syn::Path::from(item.sig.ident.clone());
        let waits = options.async_
            || item.sig.asyncness.is_some()
            || matches!(self.here.called(None, &path), Called::Own(own) if own.waits == Some(true));
        let call = format!("{name}({})", given.join(", "));
        let value = "std::json::Value";
        let body = if self.fails(item, line) {
            format!(
                "match {call} {{\n            Ok(value) => Ok(std::json::to_value(&value)),\n            \
                 Err(error) => Err(std::json::to_value(&error)),\n        }}"
            )
        } else {
            format!("Ok(std::json::to_value(&{call}))")
        };
        let attributes = conditions(&item.attrs, self.text);
        let vis = match &item.vis {
            syn::Visibility::Inherited => String::new(),
            vis => format!("{} ", &self.text[range(vis)]),
        };
        let new = if waits { "new_async" } else { "new" };
        let head = self.crates.renamed.get(head).map_or(head, String::as_str);
        let known = options.name.as_deref();
        let known = known.unwrap_or(name.trim_start_matches("r#"));
        let second = second(&name);
        let request = if given.is_empty() { "_request" } else { asked };
        self.edits.after(
            range(item).end,
            format!(
                "\n\n{attributes}{MARK}{vis}fn {second}() -> {head}::Command {{\n    \
                 fn {own}({request}: &{head}::Invoke) -> Result<{value}, {value}> {{\n        {body}\n    }}\n    \
                 {head}::Command::{new}({known:?}, {own})\n}}"
            ),
        );
    }

    fn argument(&self, argument: &syn::FnArg, asked: &str, snake: bool) -> Option<String> {
        let syn::FnArg::Typed(argument) = argument else {
            return None;
        };
        if let Ty::Outside(path) = self.here.ty(&argument.ty, None) {
            for (names, call) in [
                (["State", "State"], "state()?"),
                (["AppHandle", "AppHandle"], "app()"),
                (["Window", "WebviewWindow"], "window()"),
            ] {
                if names.iter().any(|name| self.item(&path, name)) {
                    return Some(format!("{asked}.{call}"));
                }
            }
        }
        let syn::Pat::Ident(name) = &*argument.pat else {
            return None;
        };
        let key = key(&name.ident.to_string(), snake)?;
        let text = matches!(&*argument.ty, Type::Reference(ty)
            if matches!(&*ty.elem, Type::Path(ty) if ty.path.is_ident("str")));
        Some(if text {
            format!("&{asked}.arg::<String>({key:?})?")
        } else {
            format!("{asked}.arg({key:?})?")
        })
    }

    /// Whether the function gives a `Result`, whose `Err` rejects the request.
    fn fails(&mut self, item: &syn::ItemFn, line: usize) -> bool {
        const PLAIN: &[&str] = &[
            "bool", "char", "str", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "u8",
            "u16", "u32", "u64", "u128", "usize",
        ];
        let ReturnType::Type(_, ty) = &item.sig.output else {
            return false;
        };
        match self.here.ty(ty, None) {
            Ty::Outside(path) => path.last().is_some_and(|last| last == "Result"),
            Ty::Own(_) => false,
            Ty::Unknown => {
                let open = match &**ty {
                    Type::Path(ty) => !PLAIN.iter().any(|name| ty.path.is_ident(name)),
                    Type::Macro(_) => true,
                    _ => false,
                };
                if open {
                    let text = format!(
                        "`{}`: if its type is a `Result`, give the request its `Err`; here both are the answer",
                        item.sig.ident
                    );
                    self.out.differ.push((line, text));
                }
                false
            }
        }
    }
}

/// What `generate_context!` becomes, and what a person has to look at.
pub struct Context {
    pub text: String,
    pub findings: Vec<(usize, String)>,
    pub differ: Vec<(usize, String)>,
}

/// Write `generate_context!()` of `text` as the files it reads. `package` is the crate's
/// directory and `rust` the file, both under `source`.
pub fn context(
    text: &str,
    crates: &Crate,
    source: &Path,
    package: &Path,
    rust: &Path,
) -> Option<Context> {
    if !stands(crates) || !text.contains("generate_context") {
        return None;
    }
    let file = syn::parse_file(text).ok()?;
    let mut edits = Edits::default();
    let mut out = Context {
        text: String::new(),
        findings: Vec::new(),
        differ: Vec::new(),
    };
    for found in calls::of(text, &file, crates, "tauri") {
        let Some(group) = found.given.filter(|_| found.name == "generate_context") else {
            continue;
        };
        let line = group.span_open().start().line;
        let given = syn::parse2::<Option<syn::LitStr>>(group.stream());
        let config = match given {
            Ok(None) => "tauri.conf.json".to_string(),
            Ok(Some(path)) => path.value(),
            Err(_) => {
                let text = "`generate_context!` takes only the path of the configuration here";
                out.findings.push((line, text.to_string()));
                continue;
            }
        };
        let files = Read {
            source,
            package,
            from: rust.parent().unwrap_or(Path::new("")),
            config,
        };
        match files.write(crates, &found.head, line, &mut out) {
            Ok(new) => edits.replace(found.start..group.span_close().byte_range().end, new),
            Err(why) => out
                .findings
                .push((line, format!("`generate_context!`: {why}"))),
        }
    }
    if edits.is_empty() && out.findings.is_empty() {
        return None;
    }
    out.text = edits.apply(text)?;
    Some(out)
}

struct Read<'a> {
    source: &'a Path,
    package: &'a Path,
    /// The directory of the Rust file.
    from: &'a Path,
    config: String,
}

impl Read<'_> {
    fn write(
        &self,
        crates: &Crate,
        head: &str,
        line: usize,
        out: &mut Context,
    ) -> Result<String, String> {
        let config = &self.config;
        let place = paths::known(&self.package.join(config))
            .filter(|place| paths::inside(self.source, place))
            .ok_or_else(|| {
                format!(
                    "there is no `{}` in the project; only that form is read, not JSON5 or TOML",
                    shown(config)
                )
            })?;
        let text = shiba_pkg::files::read_to_string(self.source.join(&place))
            .map_err(|error| format!("`{}`: {error}", shown(config)))?;
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| format!("`{}` is not plain JSON: {error}", shown(config)))?;
        let base = place.parent().unwrap_or(Path::new(""));
        for system in ["macos", "windows", "linux", "android", "ios"] {
            for name in [
                format!("tauri.{system}.conf.json"),
                format!("Tauri.{system}.toml"),
            ] {
                if self.source.join(base).join(&name).is_file() {
                    out.differ.push((
                        line,
                        format!("`{name}`: its changes to `{}` are not read", shown(config)),
                    ));
                }
            }
        }
        let front = match json.pointer("/build/frontendDist") {
            None => Vec::new(),
            Some(serde_json::Value::String(dist)) if !dist.contains("://") => {
                let dir = paths::known(&base.join(dist)).filter(|dir| {
                    self.source.join(dir).is_dir() && paths::inside(self.source, dir)
                });
                let (why, files) = match dir {
                    Some(dir) => (
                        format!("the front end is the files `{}` had at the import: a new build with other names needs this list changed", shown(dist)),
                        self.files(&dir)?,
                    ),
                    None => (
                        format!("the front end is empty, as `{}` (`frontendDist`) is missing or outside the project: build it, then import again", shown(dist)),
                        Vec::new(),
                    ),
                };
                out.differ.push((line, why));
                files
            }
            Some(_) => {
                return Err("`frontendDist` is not one directory".to_string());
            }
        };
        let mut allowed = Vec::new();
        let dir = base.join("capabilities");
        if self.source.join(&dir).is_dir() {
            for (name, place) in self.files(&dir)? {
                if Path::new(&name)
                    .extension()
                    .is_some_and(|end| end == "json")
                {
                    allowed.push(format!("include_str!({:?})", self.path(&place)));
                } else {
                    let text = format!(
                        "`capabilities/{}` is not JSON, and is not read",
                        shown(&name)
                    );
                    out.findings.push((line, text));
                }
            }
        }
        let front: Vec<String> = front
            .iter()
            .map(|(name, place)| format!("({name:?}, include_bytes!({:?}))", self.path(place)))
            .collect();
        let head = crates.renamed.get(head).map_or(head, String::as_str);
        Ok(format!(
            "{head}::Context::new(include_str!({:?}), {:?}, vec![{}], vec![{}])",
            self.path(&place),
            crates.version,
            front.join(", "),
            allowed.join(", ")
        ))
    }

    fn path(&self, place: &Path) -> String {
        paths::relative(self.from, place)
    }

    /// The files under `dir`: the name there with `/`, and the place. No link is followed.
    fn files(&self, dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
        let mut found = BTreeSet::new();
        let mut left = vec![dir.to_path_buf()];
        while let Some(at) = left.pop() {
            let error =
                |error: std::io::Error| format!("`{}`: {error}", shown(&at.display().to_string()));
            for entry in std::fs::read_dir(self.source.join(&at)).map_err(error)? {
                let entry = entry.map_err(error)?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|name| format!("`{}` is not UTF-8", shown(&name.to_string_lossy())))?;
                let kind = entry.file_type().map_err(error)?;
                let place = at.join(name);
                if kind.is_dir() {
                    left.push(place);
                } else if kind.is_file() {
                    found.insert((paths::relative(dir, &place), place));
                } else {
                    return Err(format!(
                        "`{}` is a link",
                        shown(&place.display().to_string())
                    ));
                }
            }
        }
        Ok(found.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::Rewritten;

    fn run(text: &str) -> Rewritten {
        let mut crates = Crate::default();
        for name in ["tauri", "tauri-specta"] {
            crates.standing.insert(name.into());
            crates.crates.insert(name.replace('-', "_"), name.into());
        }
        crate::rules::rewrite(text, &crates).unwrap().unwrap()
    }

    fn holds(text: &str, wanted: &[&str]) {
        let found = run(text);
        for wanted in wanted {
            assert!(found.text.contains(wanted), "no {wanted} in {}", found.text);
        }
        assert!(found.differ.is_empty(), "{:?}", found.differ);
        assert!(found.findings.is_empty(), "{:?}", found.findings);
    }

    #[test]
    fn a_command_reads_its_arguments() {
        holds(
            "use tauri::State;\ntype Out<T> = Result<T, E>;\n#[tauri::command]\npub async fn save(state: State<'_, A>, \
             app: tauri::AppHandle, stop_affected: Option<bool>, path: &str) -> Out<()> {\n    Ok(())\n}\n",
            &[
                "pub fn save__command() -> tauri::Command {\n    fn call(request: &tauri::Invoke) -> \
                 Result<std::json::Value, std::json::Value> {\n        match save(request.state()?, request.app(), \
                 request.arg(\"stopAffected\")?, &request.arg::<String>(\"path\")?) {\n",
                "Err(error) => Err(std::json::to_value(&error)),",
                "    tauri::Command::new_async(\"save\", call)\n}",
            ],
        );
    }

    #[test]
    fn a_plain_command_answers_with_its_value() {
        holds(
            "use tauri::command;\n#[cfg(unix)]\n#[command(rename_all = \"snake_case\", rename = \"go\")]\n\
             fn run(_a_b: u8) -> Vec<u8> {\n    vec![]\n}\n#[command(async)]\nfn none() {}\n",
            &[
                "#[cfg(unix)]\nfn run__command() -> tauri::Command {",
                "Ok(std::json::to_value(&run(request.arg(\"a_b\")?)))",
                "tauri::Command::new(\"go\", call)",
                "fn call(_request: &tauri::Invoke)",
                "tauri::Command::new_async(\"none\", call)",
            ],
        );
    }

    #[test]
    fn a_plugin_without_a_package_goes() {
        let text = "fn f(b: tauri::Builder<Wry>) {\n    b.plugin(tauri_plugin_x::Builder::new().build())\n        \
                    .plugin(tauri_plugin_y::init())\n        .run();\n    \
                    app.handle().plugin(tauri_plugin_x::init())?;\n}\n";
        let mut crates = Crate::default();
        for name in ["tauri", "tauri-plugin-x", "tauri-plugin-y"] {
            crates.crates.insert(name.replace('-', "_"), name.into());
        }
        crates
            .standing
            .extend(["tauri".to_string(), "tauri-plugin-y".to_string()]);
        let found = crate::rules::rewrite(text, &crates).unwrap().unwrap();
        assert!(
            found
                .text
                .contains("    b\n        .plugin(tauri_plugin_y::init())"),
            "{}",
            found.text
        );
        assert!(found
            .text
            .contains("app.handle().plugin(tauri_plugin_x::init())?"));
        assert_eq!(found.findings.len(), 1);
        assert!(found.findings[0].0 == 2 && found.findings[0].1.contains("`tauri-plugin-x`"));
    }

    #[test]
    fn a_list_names_the_second_functions() {
        holds(
            "use tauri_specta::collect_commands;\nfn f() {\n    a(tauri::generate_handler![x::a, b]);\n    \
             c(collect_commands![crate::c::d::<tauri::Wry>,]);\n}\n",
            &[
                "a(vec![x::a__command(), b__command()]);",
                "c(vec![crate::c::d__command()]);",
            ],
        );
    }

    #[test]
    fn what_is_not_known_is_said() {
        let told = |text: &str| {
            let found = run(text);
            assert!(!found.text.contains("__command()"), "{}", found.text);
            found.findings.len()
        };
        assert_eq!(told("#[tauri::command(other = 1)]\nfn f() {}\n"), 1);
        assert_eq!(told("#[tauri::command]\nfn f((a, b): (u8, u8)) {}\n"), 1);
        assert_eq!(told("#[tauri::command]\nfn f(aB: u8) {}\n"), 1);
        assert_eq!(
            told("fn f() {\n    tauri::generate_handler![#[cfg(unix)] a];\n}\n"),
            1
        );
        let found = run("#[tauri::command]\nfn call(request: u8) {}\n#[tauri::command]\nfn request(call: u8) {}\n").text;
        assert!(found.contains("to_value(&call(request.arg("), "{found}");
        assert!(found.contains("fn answer(request: &"), "{found}");
        assert!(found.contains("to_value(&request(invoke.arg("), "{found}");
        // Another crate's attribute.
        assert_eq!(told("#[mine::command]\nfn f() {}\n"), 0);
        let found = run("use x::*;\n#[tauri::command]\nfn f() -> Answer {\n    a()\n}\n");
        assert_eq!(found.differ.len(), 1);
    }
}
