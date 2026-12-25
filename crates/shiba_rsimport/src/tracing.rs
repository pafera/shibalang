//! R23: the macros of `tracing`, as calls of its stand-in.

use proc_macro2::{Group, TokenStream};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::visit::{self, Visit};
use syn::{Expr, LitStr, Token};

use crate::calls;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R23 tracing";

/// `module` is the file's, as `module_path!()` has it.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    module: &str,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if crates.standing.contains("tracing-log") {
        let mut asked = Asked {
            text,
            crates,
            module: vec![module.to_string()],
            edits,
            out,
        };
        asked.visit_file(file);
    }
    if !crates.standing.contains("tracing") {
        return;
    }
    let mut done = 0;
    for found in calls::of(text, file, crates, "tracing") {
        let name = found.name.as_str();
        let level = match name.strip_suffix("_span").unwrap_or(name) {
            "error" | "warn" | "info" | "debug" | "trace" => {
                let level = name.strip_suffix("_span").unwrap_or(name).to_uppercase();
                Some(format!("{}::Level::{level}", found.head))
            }
            "span" | "enabled" => None,
            _ => continue,
        };
        // One in another's arguments stays, and so is an error.
        let Some(group) = found.given.filter(|_| found.start >= done) else {
            continue;
        };
        let head = &found.head;
        let here = || {
            let path = std::iter::once(module).chain(found.within.iter().map(String::as_str));
            format!("{:?}", path.collect::<Vec<_>>().join("::"))
        };
        let new = if name == "span" || name == "enabled" || name.ends_with("_span") {
            let parse = |input: ParseStream| span(input, text, level.clone(), name != "enabled");
            let Ok(span) = parse.parse2(group.stream()) else {
                continue;
            };
            let target = span.target.unwrap_or_else(here);
            let level = span.level;
            match (span.name, span.parent) {
                (None, _) => format!("{head}::enabled({level}, {target})"),
                (Some(name), None) => {
                    let values = values(&span.fields, head);
                    format!("{head}::span({level}, {target}, {name}, &[{values}])")
                }
                (Some(name), Some(parent)) => {
                    let values = values(&span.fields, head);
                    let start = match parent.as_str() {
                        "None" => "new_root(".to_string(),
                        _ => format!("child_of({parent}, "),
                    };
                    format!(
                        "{head}::Span::{start}\
                         {head}::Metadata::new({name}, {target}, {level}, None, None, None), \
                         &[{values}])"
                    )
                }
            }
        } else {
            let Ok(event) = (|input: ParseStream| event(input, text)).parse2(group.stream()) else {
                continue;
            };
            let level = level.unwrap_or_default();
            let target = event.target.clone().unwrap_or_else(here);
            sent(&event, head, &level, &target)
        };
        done = end(&group);
        edits.replace(found.start..done, new);
        count(&mut out.counts, RULE, 1);
    }
}

/// `log_enabled!` of the `log` in `tracing_log`, as a call.
struct Asked<'a> {
    text: &'a str,
    crates: &'a Crate,
    module: Vec<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl<'ast> Visit<'ast> for Asked<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.module.push(item.ident.to_string());
        visit::visit_item_mod(self, item);
        self.module.pop();
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let path: Vec<String> = (call.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        // In the arguments of another too.
        for argument in arguments(call) {
            Visit::visit_expr(self, &argument);
        }
        let [head, log, name] = path.as_slice() else {
            return;
        };
        if (log.as_str(), name.as_str()) != ("log", "log_enabled")
            || self.crates.package(head) != Some("tracing-log")
        {
            return;
        }
        let parts = |input: ParseStream| {
            let mut target = None;
            if input.peek(word::target) && input.peek2(Token![:]) {
                input.parse::<word::target>()?;
                input.parse::<Token![:]>()?;
                target = Some(input.parse::<Expr>()?);
                input.parse::<Token![,]>()?;
            }
            let level: Expr = input.parse()?;
            input.parse::<Option<Token![,]>>()?;
            Ok((target, level))
        };
        let Ok((target, level)) = call.parse_body_with(parts) else {
            return;
        };
        let target = target.map_or_else(
            || format!("{:?}", self.module.join("::")),
            |target| self.text[range(&target)].to_string(),
        );
        let new = format!(
            "{}({}, {target})",
            &self.text[range(&call.path)],
            &self.text[range(&level)]
        );
        self.edits.replace(range(call), new);
        count(&mut self.out.counts, RULE, 1);
    }
}

/// The call that sends `event`.
fn sent(event: &Event, head: &str, level: &str, target: &str) -> String {
    let fields: Vec<String> = (event.fields.iter())
        .map(|field| {
            let value = match field.shown {
                Shown::Display => format!("format!(\"{{}}\", {})", field.value),
                Shown::Debug => format!("format!(\"{{:?}}\", {})", field.value),
                Shown::Value => format!("{head}::value(&{})", field.value),
            };
            format!("({:?}, {value})", field.name)
        })
        .collect();
    let message = match &event.message {
        Some(message) => format!("&format!({message})"),
        None => "\"\"".to_string(),
    };
    format!(
        "if {head}::enabled({level}, {target}) {{ \
         {head}::event({level}, {target}, {message}, &[{}]) }}",
        fields.join(", ")
    )
}

/// `value`, so that a `&` before it is of all of it.
fn whole(value: &str) -> String {
    match syn::parse_str::<Expr>(value) {
        Ok(
            Expr::Path(_)
            | Expr::Field(_)
            | Expr::Lit(_)
            | Expr::Call(_)
            | Expr::MethodCall(_)
            | Expr::Macro(_)
            | Expr::Index(_)
            | Expr::Paren(_),
        ) => value.to_string(),
        _ => format!("({value})"),
    }
}

/// The fields of a span, which keep their types.
fn values(fields: &[Field], head: &str) -> String {
    let fields: Vec<String> = (fields.iter())
        .map(|field| {
            let value = match field.shown {
                Shown::Display => format!("{head}::field::display(&{})", whole(&field.value)),
                Shown::Debug => format!("{head}::field::debug(&{})", whole(&field.value)),
                Shown::Value => format!("&{}", field.value),
            };
            format!("({:?}, {head}::field::of({value}))", field.name)
        })
        .collect();
    fields.join(", ")
}

fn end(group: &Group) -> usize {
    group.span_close().byte_range().end
}

#[derive(Default)]
struct Event {
    target: Option<String>,
    fields: Vec<Field>,
    /// The format string and its arguments.
    message: Option<String>,
}

struct Field {
    name: String,
    value: String,
    shown: Shown,
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Value,
    Display,
    Debug,
}

mod word {
    syn::custom_keyword!(target);
    syn::custom_keyword!(parent);
}

struct Span {
    target: Option<String>,
    parent: Option<String>,
    level: String,
    /// None for `enabled!`.
    name: Option<String>,
    fields: Vec<Field>,
}

/// `level` is the macro's own, or comes first.
fn span(input: ParseStream, text: &str, level: Option<String>, named: bool) -> syn::Result<Span> {
    let (mut target, mut parent) = (None, None);
    while (input.peek(word::target) || input.peek(word::parent)) && input.peek2(Token![:]) {
        let to = if input.peek(word::target) {
            &mut target
        } else {
            &mut parent
        };
        syn::Ident::parse_any(input)?;
        input.parse::<Token![:]>()?;
        *to = Some(text[range(&input.parse::<Expr>()?)].to_string());
        input.parse::<Token![,]>()?;
    }
    let level = if let Some(level) = level {
        level
    } else {
        let level = text[range(&input.parse::<Expr>()?)].to_string();
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
        level
    };
    let mut name = None;
    if named {
        name = Some(text[range(&input.parse::<Expr>()?)].to_string());
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    let rest = event(input, text)?;
    if rest.message.is_some() || rest.target.is_some() || !named && !rest.fields.is_empty() {
        return Err(input.error("another form"));
    }
    Ok(Span {
        target,
        parent,
        level,
        name,
        fields: rest.fields,
    })
}

fn event(input: ParseStream, text: &str) -> syn::Result<Event> {
    let mut event = Event::default();
    if input.peek(word::target) && input.peek2(Token![:]) {
        input.parse::<word::target>()?;
        input.parse::<Token![:]>()?;
        let target: Expr = input.parse()?;
        event.target = Some(text[range(&target)].to_string());
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    while !input.is_empty() {
        if input.peek(LitStr) {
            if input.peek2(Token![=]) {
                return Err(input.error("a quoted name"));
            }
            let start = input.span().byte_range().start;
            let rest: TokenStream = input.parse()?;
            let end = (rest.into_iter().last()).map_or(start, |last| last.span().byte_range().end);
            event.message = Some(text[start..end].to_string());
            break;
        }
        let mut shown = shown(input)?;
        let start = input.span().byte_range().start;
        // `self.id` too.
        let mut name = syn::Ident::parse_any(input)?.to_string();
        while input.peek(Token![.]) {
            input.parse::<Token![.]>()?;
            name = format!("{name}.{}", input.parse::<syn::Ident>()?);
        }
        // `message = ..` is the message; a raw name loses its mark.
        if name == "message" || name.contains('#') {
            return Err(input.error("another form"));
        }
        let mut value = text[start..start + name.len()].to_string();
        if shown == Shown::Value && input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            shown = self::shown(input)?;
            let given: Expr = input.parse()?;
            value = text[range(&given)].to_string();
            let plain = matches!(given, Expr::Path(_) | Expr::Field(_) | Expr::Lit(_));
            if shown == Shown::Value && !plain {
                value = format!("({value})");
            }
        }
        event.fields.push(Field { name, value, shown });
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(event)
}

fn shown(input: ParseStream) -> syn::Result<Shown> {
    if input.peek(Token![%]) {
        input.parse::<Token![%]>()?;
        return Ok(Shown::Display);
    }
    if input.peek(Token![?]) {
        input.parse::<Token![?]>()?;
        return Ok(Shown::Debug);
    }
    Ok(Shown::Value)
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        crates.standing.insert("tracing".into());
        crates.crates.insert("tracing".into(), "tracing".into());
        crate::rules::rewrite_in(
            text,
            &crates,
            &crate::scopes::Here::new(&crate::scopes::Calls::default(), (0, Vec::new())),
            "app::a",
        )
        .unwrap()
        .unwrap()
        .text
    }

    #[test]
    fn an_event_is_a_call() {
        let call = |level: &str, target: &str, rest: &str| {
            format!(
                "if tracing::enabled(tracing::Level::{level}, {target}) {{ \
                 tracing::event(tracing::Level::{level}, {target}, {rest}) }}"
            )
        };
        for (rust, wanted) in [
            (
                "tracing::warn!(\"slow {k} {}\", a,)",
                call("WARN", "\"app::a\"", "&format!(\"slow {k} {}\", a,), &[]"),
            ),
            (
                "tracing::info!(target: \"db\", error = %e, rows, n = ?x.y(), \"m\")",
                call(
                    "INFO",
                    "\"db\"",
                    "&format!(\"m\"), &[(\"error\", format!(\"{}\", e)), \
                     (\"rows\", tracing::value(&rows)), (\"n\", format!(\"{:?}\", x.y()))]",
                ),
            ),
            (
                "tracing::debug!(%self.id, n = a + 1)",
                call(
                    "DEBUG",
                    "\"app::a\"",
                    "\"\", &[(\"self.id\", format!(\"{}\", self.id)), \
                     (\"n\", tracing::value(&(a + 1)))]",
                ),
            ),
        ] {
            let text = format!("fn f() {{ match x {{ Err(e) => {rust}, _ => {{}} }} }}\n");
            assert_eq!(after(&text), text.replace(rust, &wanted));
        }
        let new = after("use tracing::{warn, Level};\nmod b { fn f() { warn!(\"a\"); } }\n");
        assert!(new.starts_with("use tracing::Level;\n"), "{new}");
        assert!(new.contains("Level::WARN, \"app::a::b\")"), "{new}");
    }

    #[test]
    fn a_span_is_a_call() {
        for (rust, wanted) in [
            (
                "info_span!(\"m\", a.b = %x.y(), n = 1, z, e = tracing::field::Empty,)",
                "tracing::span(tracing::Level::INFO, \"app::a\", \"m\", \
                 &[(\"a.b\", tracing::field::of(tracing::field::display(&x.y()))), \
                 (\"n\", tracing::field::of(&1)), (\"z\", tracing::field::of(&z)), \
                 (\"e\", tracing::field::of(&tracing::field::Empty))])",
            ),
            (
                "span!(target: \"t\", Level::WARN, \"m\", q = ?a + b)",
                "tracing::span(Level::WARN, \"t\", \"m\", \
                 &[(\"q\", tracing::field::of(tracing::field::debug(&(a + b))))])",
            ),
            (
                "span!(parent: &p, Level::WARN, \"m\")",
                "tracing::Span::child_of(&p, tracing::Metadata::new(\"m\", \"app::a\", \
                 Level::WARN, None, None, None), &[])",
            ),
            (
                "tracing::enabled!(Level::WARN)",
                "tracing::enabled(Level::WARN, \"app::a\")",
            ),
        ] {
            let text =
                |body: &str, uses: &str| format!("use tracing::{uses};\nfn f() {{ g({body}) }}\n");
            let new = after(&text(rust, "{info_span, span, Level}"));
            assert_eq!(new, text(wanted, "Level"));
        }
    }

    #[test]
    fn a_form_the_stand_in_lacks_stays() {
        for text in [
            "fn f() { tracing::info!({ a = 1 }, \"m\"); }\n",
            "fn f() { tracing::info!(\"quoted\" = 1, \"m\"); }\n",
            "fn f() { tracing::info!(parent: &s, \"m\"); }\n",
            "fn f() { tracing::info_span!(\"m\", \"quoted\" = 1); }\n",
            "use log::warn;\nfn f() { warn!(\"m\"); }\n",
        ] {
            assert_eq!(after(text), text);
        }
    }
}
