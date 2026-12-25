//! R23: the event macros of `tracing`, as calls of its stand-in; a span is none.

use proc_macro2::{Group, TokenStream};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::{Expr, LitStr, Token};

use crate::calls;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{count, range, Rewritten};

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
    if !crates.standing.contains("tracing") {
        return;
    }
    let mut done = 0;
    for found in calls::of(text, file, crates, "tracing") {
        let level = match found.name.as_str() {
            "error" | "warn" | "info" | "debug" | "trace" => found.name.to_uppercase(),
            "span" | "error_span" | "warn_span" | "info_span" | "debug_span" | "trace_span" => {
                if let Some(group) = found.given.filter(|_| found.start >= done) {
                    done = end(&group);
                    let new = format!("{}::Span::none()", found.head);
                    edits.replace(found.start..done, new);
                    count(&mut out.counts, RULE, 1);
                }
                continue;
            }
            _ => continue,
        };
        // One in another's arguments stays, and so is an error.
        let Some(group) = found.given.filter(|_| found.start >= done) else {
            continue;
        };
        let Ok(event) = (|input: ParseStream| event(input, text)).parse2(group.stream()) else {
            continue;
        };
        let head = &found.head;
        let target = event.target.unwrap_or_else(|| {
            let path = std::iter::once(module).chain(found.within.iter().map(String::as_str));
            format!("{:?}", path.collect::<Vec<_>>().join("::"))
        });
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
        let message = match event.message {
            Some(message) => format!("&format!({message})"),
            None => "\"\"".to_string(),
        };
        let new = format!(
            "if {head}::enabled({head}::Level::{level}, {target}) {{ \
             {head}::event({head}::Level::{level}, {target}, {message}, &[{}]) }}",
            fields.join(", ")
        );
        done = end(&group);
        edits.replace(found.start..done, new);
        count(&mut out.counts, RULE, 1);
    }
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
    fn a_span_is_none() {
        assert_eq!(
            after("use tracing::{info_span, Span};\nfn f() -> Span { info_span!(\"m\", a = tracing::field::Empty) }\n"),
            "use tracing::Span;\nfn f() -> Span { tracing::Span::none() }\n"
        );
    }

    #[test]
    fn a_form_the_stand_in_lacks_stays() {
        for text in [
            "fn f() { tracing::info!({ a = 1 }, \"m\"); }\n",
            "fn f() { tracing::info!(\"quoted\" = 1, \"m\"); }\n",
            "fn f() { tracing::info!(parent: &s, \"m\"); }\n",
            "use log::warn;\nfn f() { warn!(\"m\"); }\n",
        ] {
            assert_eq!(after(text), text);
        }
    }
}
