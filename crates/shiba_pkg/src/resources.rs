//! `[resources]`: the files that a build puts beside the program (SPEC §12.2).

use std::collections::BTreeMap;

use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_span::{FileId, Span};
use toml::Spanned;

/// One entry: what to copy, and to where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// A file, a folder or a pattern with `*`, from the package's directory.
    pub from: String,
    /// The place, from the program's directory; a folder if it ends in `/`.
    pub to: String,
    pub from_span: Span,
    pub to_span: Span,
}

/// The table as the manifest writes it.
pub(crate) type Raw = BTreeMap<Spanned<String>, Spanned<String>>;

/// The entries of `raw`, each checked as far as its text tells.
pub(crate) fn read(raw: Raw, id: FileId, sink: &mut ErrorSink) -> Vec<Resource> {
    let mut found = Vec::new();
    for (from, to) in raw {
        let at =
            |place: std::ops::Range<usize>| Span::new(id, place.start as u32, place.end as u32);
        let one = Resource {
            from_span: at(from.span()),
            to_span: at(to.span()),
            from: from.into_inner(),
            to: to.into_inner(),
        };
        let wrong = [
            (from_fault(&one.from), one.from_span),
            (to_fault(&one.to), one.to_span),
        ];
        let mut is_right = true;
        for (why, span) in wrong {
            if let Some(why) = why {
                sink.emit(Diagnostic::error(codes::E1022, span, why));
                is_right = false;
            }
        }
        if is_right {
            found.push(one);
        }
    }
    found
}

fn from_fault(path: &str) -> Option<String> {
    if Resource::parts(path).next().is_none() {
        return Some("this names no file or folder of the package".to_string());
    }
    if Resource::parts(path).any(|part| part.contains("**") && part != "**") {
        return Some(format!(
            "`{path}`: `**` stands for folders and has to be alone between two `/`"
        ));
    }
    fault(path, "the package")
}

fn to_fault(path: &str) -> Option<String> {
    if path.contains('*') {
        return Some(format!(
            "`{path}`: a place has no `*`; write the folder that the files go to"
        ));
    }
    fault(path, "the folder of the program")
}

/// What is wrong with `path` on either side, on every system.
fn fault(path: &str, inside: &str) -> Option<String> {
    if path.contains(['\\', ':']) {
        return Some(format!(
            "`{path}`: write a relative path with `/`, without `\\` and `:`"
        ));
    }
    if path.starts_with('/') || Resource::parts(path).any(|part| part == "..") {
        return Some(format!("`{path}` leaves {inside}"));
    }
    let rest = path.replace("{target}", "").replace("{exe}", "");
    if rest.contains(['{', '}']) {
        return Some(format!(
            "`{path}`: only `{{target}}` and `{{exe}}` can be in braces"
        ));
    }
    None
}

impl Resource {
    /// The names in `path`.
    pub fn parts(path: &str) -> impl Iterator<Item = &str> {
        path.split('/').filter(|part| !matches!(*part, "" | "."))
    }

    /// `path` with `{target}` and `{exe}` replaced.
    #[must_use]
    pub fn fill(path: &str, target: &str, exe: &str) -> String {
        path.replace("{target}", target).replace("{exe}", exe)
    }
}
