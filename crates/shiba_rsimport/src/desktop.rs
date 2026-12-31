//! R57: the `cfg`s that `tauri-build` sets. Shiba has no target that is a phone, so `desktop`
//! holds and `mobile` does not. `dev` is a debug build.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::{Meta, Token};

use crate::cargo::CargoPackage;
use crate::expand::{files_of, moved, Expanded, Spans};
use crate::rules::range;
use crate::scripts::{line_of, walk};
use crate::{edits::Edits, features, tree, Finding, Kind};

/// What stands for `dev`.
const DEV: &str = "debug_assertions";
const SAID: &str = "`cfg(dev)` is `cfg(debug_assertions)` here: Tauri sets it for a build without \
                    the feature `custom-protocol`, which `tauri build` turns on";

/// The most `cfg_attr`s in each other.
const DEPTH: usize = 8;

pub fn run(
    source: &Path,
    packages: &[CargoPackage],
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
    // Those with a line of the file as it was.
    lined: &mut Vec<Finding>,
) {
    let mut first = None;
    for package in packages {
        // Both set them, and for the package's own code only.
        let sets = |name: &str| ["tauri-build", "tauri-plugin"].contains(&name);
        if package.script.is_none() || !package.build.iter().any(|dep| sets(&dep.package)) {
            continue;
        }
        let has_dev = package.build.iter().any(|dep| dep.package == "tauri-build");
        for file in files_of(source, &package.dir) {
            if package.script.as_ref() == Some(&file) {
                continue;
            }
            let whole = source.join(&file);
            let Some(mut text) = features::read(source, &whole, files) else {
                continue;
            };
            let (mut changed, mut is_phone) = (false, false);
            for _ in 0..DEPTH {
                let spans = places(&text.text, has_dev);
                for (at, _) in spans.iter().filter(|(_, new)| new == DEV) {
                    let line = text.text[..at.start].matches('\n').count();
                    let line = text.lines.get(line).copied().unwrap_or(0);
                    lined.push(Finding::new(Kind::Check, &file, line, SAID.to_string()));
                }
                is_phone |= spans.iter().any(|(_, new)| new != DEV);
                let mut edits = Edits::default();
                for (at, new) in &spans {
                    edits.replace(at.clone(), new.clone());
                }
                let Some(new) = edits.apply(&text.text).filter(|_| !spans.is_empty()) else {
                    break;
                };
                text.lines = moved(&text.text, &text.lines, &spans);
                text.text = new;
                changed = true;
            }
            if changed {
                files.insert(whole, Arc::new(text));
            }
            if is_phone {
                first.get_or_insert_with(|| package.dir.join("Cargo.toml"));
            }
        }
    }
    if let Some(manifest) = first {
        let text =
            "`cfg(desktop)` holds and `cfg(mobile)` does not: `tauri-build` sets one of them \
                    by the target, and shiba builds for no phone";
        findings.push(Finding::new(Kind::Manifest, &manifest, 0, text.to_string()));
    }
}

/// What to change in `text`; a second call finds what is in the attributes this gives.
fn places(text: &str, has_dev: bool) -> Spans {
    let mut spans = Vec::new();
    let has = |word: &str| text.contains(word);
    if !(has("desktop") || has("mobile") || has_dev && has("dev")) {
        return spans;
    }
    let tokens = tree::parse(text, str::parse::<TokenStream>).unwrap_or_default();
    walk(tokens, &mut |all, at| {
        let mark = |token: Option<&TokenTree>, wanted: char| matches!(token, Some(TokenTree::Punct(mark)) if mark.as_char() == wanted);
        if let [TokenTree::Ident(word), _, TokenTree::Group(group), ..] = &all[at..] {
            if word == "cfg" && mark(all.get(at + 1), '!') {
                conditions(group.stream(), &mut spans);
            }
        }
        if !mark(all.get(at), '#') {
            return;
        }
        let inner = usize::from(mark(all.get(at + 1), '!'));
        if let Some(TokenTree::Group(group)) = all.get(at + 1 + inner) {
            if group.delimiter() == Delimiter::Bracket {
                let start = all[at].span().byte_range().start;
                let whole = start..group.span().byte_range().end;
                let mark = if inner == 1 { "#!" } else { "#" };
                attribute(text, group.stream(), Some((whole, mark)), &mut spans);
            }
        }
    });
    if !has_dev {
        spans.retain(|(_, new)| new != DEV);
    }
    spans
}

/// `cfg(..)` or `cfg_attr(..)`. `whole` is where the attribute is, and what it starts with,
/// if this is all that is in it.
fn attribute(
    text: &str,
    tokens: TokenStream,
    whole: Option<(Range<usize>, &str)>,
    spans: &mut Spans,
) {
    let all: Vec<TokenTree> = tokens.into_iter().collect();
    let [TokenTree::Ident(word), TokenTree::Group(group)] = &all[..] else {
        return;
    };
    if word == "cfg" {
        conditions(group.stream(), spans);
        return;
    }
    if word != "cfg_attr" {
        return;
    }
    let list = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = syn::parse::Parser::parse2(list, group.stream());
    if let (Some((place, mark)), Ok(metas)) = (whole, &metas) {
        let holds = metas.first().and_then(holds);
        if let Some(holds) = holds {
            let new: Vec<String> = (metas.iter().skip(1))
                .filter(|_| holds)
                .map(|meta| format!("{mark}[{}]", &text[range(meta)]))
                .collect();
            let place = if new.is_empty() {
                line_of(text, place)
            } else {
                place
            };
            spans.push((place, new.join(" ")));
            return;
        }
    }
    let parts: Vec<TokenTree> = group.stream().into_iter().collect();
    let is_comma = |one: &TokenTree| matches!(one, TokenTree::Punct(mark) if mark.as_char() == ',');
    for (nth, part) in parts.split(is_comma).enumerate() {
        let part: TokenStream = part.iter().cloned().collect();
        if nth == 0 {
            conditions(part, spans);
        } else {
            attribute(text, part, None, spans);
        }
    }
}

/// Whether a condition holds, if the two alone decide it.
fn holds(when: &Meta) -> Option<bool> {
    if let Meta::Path(path) = when {
        return if path.is_ident("desktop") {
            Some(true)
        } else {
            path.is_ident("mobile").then_some(false)
        };
    }
    let Meta::List(list) = when else {
        return None;
    };
    let metas = (list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)).ok()?;
    let mut all = metas.iter().map(holds);
    if list.path.is_ident("not") {
        return all.next()?.map(|holds| !holds);
    }
    // One of these decides alone.
    let one = list.path.is_ident("any");
    if metas.is_empty() || !one && !list.path.is_ident("all") {
        return None;
    }
    if all.clone().any(|holds| holds == Some(one)) {
        return Some(one);
    }
    all.all(|holds| holds.is_some()).then_some(!one)
}

/// The two in a condition, as what is always or never there.
fn conditions(tokens: TokenStream, spans: &mut Spans) {
    let all: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in all.iter().enumerate() {
        match token {
            TokenTree::Group(group) => conditions(group.stream(), spans),
            TokenTree::Ident(word) => {
                let new = match word.to_string().as_str() {
                    "desktop" => "all()",
                    "mobile" => "any()",
                    "dev" => DEV,
                    _ => continue,
                };
                let is_end = match all.get(at + 1) {
                    None => true,
                    Some(TokenTree::Punct(mark)) => mark.as_char() == ',',
                    Some(_) => false,
                };
                if is_end {
                    spans.push((word.span().byte_range(), new.to_string()));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::places;
    use crate::edits::Edits;

    fn changed(text: &str) -> String {
        let mut text = text.to_string();
        loop {
            let spans = places(&text, true);
            if spans.is_empty() {
                return text;
            }
            let mut edits = Edits::default();
            for (at, new) in spans {
                edits.replace(at, new);
            }
            text = edits.apply(&text).expect("edits");
        }
    }

    #[test]
    fn the_two_are_decided() {
        for (old, new) in [
            ("#[cfg(desktop)] fn a() {}", "#[cfg(all())] fn a() {}"),
            (
                "#[cfg(not(mobile))] fn a() {}",
                "#[cfg(not(any()))] fn a() {}",
            ),
            (
                "#[cfg(any(mobile, all(desktop, unix)))] fn a() {}",
                "#[cfg(any(any(), all(all(), unix)))] fn a() {}",
            ),
            (
                "#[cfg(all(not(dev), desktop))] fn a() { f(cfg!(dev)) }",
                "#[cfg(all(not(debug_assertions), all()))] fn a() { f(cfg!(debug_assertions)) }",
            ),
            (
                "#![cfg_attr(not(dev), a)]",
                "#![cfg_attr(not(debug_assertions), a)]",
            ),
            ("fn a() { f(cfg!(mobile)) }", "fn a() { f(cfg!(any())) }"),
            (
                "a();\n#[cfg_attr(mobile, x::entry)]\nfn a() {}",
                "a();\nfn a() {}",
            ),
            (
                "#![cfg_attr(all(desktop), a, b(1))] fn a() {}",
                "#![a] #![b(1)] fn a() {}",
            ),
            (
                "#[cfg_attr(any(desktop, unix), cfg_attr(not(desktop), a), b)] fn a() {}",
                "#[b] fn a() {}",
            ),
            (
                "#[cfg_attr(all(desktop, unix), a)] fn a() {}",
                "#[cfg_attr(all(all(), unix), a)] fn a() {}",
            ),
            (
                "#[cfg_attr(unix, cfg_attr(mobile, a))] fn a() {}",
                "#[cfg_attr(unix, cfg_attr(any(), a))] fn a() {}",
            ),
        ] {
            assert_eq!(changed(old), new, "{old}");
        }
    }

    #[test]
    fn other_words_stay() {
        for text in [
            "#[cfg(feature = \"desktop\")] fn desktop() { mobile(); }",
            "#[cfg(desktop = \"x\")] fn a() { cfg(desktop); }",
            "#[doc = \"cfg(mobile)\"] fn a() { vec![mobile] } // #[cfg(mobile)]",
            "#[x(mobile)] fn a() {}",
        ] {
            assert_eq!(changed(text), text);
        }
    }
}
