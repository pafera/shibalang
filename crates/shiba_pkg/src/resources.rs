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

/// A path is refused on every system if it is wrong on one, so each is read as on both kinds.
const ENDS: [&str; 2] = ["", ".exe"];
/// Stands for any triple, which is a plain name.
const TRIPLE: &str = "t";

fn from_fault(path: &str) -> Option<String> {
    for exe in ENDS {
        match Resource::source(path, TRIPLE, exe) {
            Ok(names) if names.is_empty() => {
                return Some("this names no file or folder of the package".to_string())
            }
            Ok(_) => {}
            Err(why) => return Some(why),
        }
    }
    None
}

fn to_fault(path: &str) -> Option<String> {
    ENDS.into_iter()
        .find_map(|exe| Resource::place(path, TRIPLE, exe).err())
}

/// The names in `path`, after `{target}` and `{exe}` are replaced: that can make a `..`, or
/// nothing, of what was a name. A `.` in the text itself and a `/` at its end say nothing.
fn names(path: &str, target: &str, exe: &str, inside: &str) -> Result<Vec<String>, String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    let mut names = Vec::new();
    for (nth, part) in parts.into_iter().enumerate() {
        if part == "." {
            continue;
        }
        let name = fill(part, target, exe)
            .ok_or_else(|| format!("`{path}`: only `{{target}}` and `{{exe}}` can be in braces"))?;
        if name == ".." || name.is_empty() && nth == 0 {
            return Err(format!("`{path}` leaves {inside}"));
        }
        if name.contains(['\\', ':', '/']) {
            return Err(format!(
                "`{path}`: write a relative path with `/`, without `\\` and `:`"
            ));
        }
        // In a key `*` is a pattern; in a value it was refused before.
        if !Resource::is_name(&name.replace('*', "x")) {
            return Err(format!(
                "`{path}`: `{name}` between two `/` is no name that every system has"
            ));
        }
        names.push(name);
    }
    Ok(names)
}

/// `part` with `{target}` and `{exe}` replaced, or `None` if it has another brace.
fn fill(part: &str, target: &str, exe: &str) -> Option<String> {
    let mut full = String::new();
    let mut rest = part;
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}')?;
        full.push_str(before);
        full.push_str(match name {
            "target" => target,
            "exe" => exe,
            _ => return None,
        });
        rest = after;
    }
    full.push_str(rest);
    (!full.contains('}')).then_some(full)
}

impl Resource {
    /// Whether a file can have the name on every system. Windows drops a dot or a space at the
    /// end, and takes `con.txt` for the console.
    #[must_use]
    pub fn is_name(name: &str) -> bool {
        let stem = name.split('.').next().unwrap_or_default();
        let stem = stem.trim_end().to_uppercase();
        let port = (stem.strip_prefix("COM")).or_else(|| stem.strip_prefix("LPT"));
        let is_port = port.is_some_and(|rest| {
            let mut all = rest.chars();
            let first = all.next();
            all.next().is_none() && first.is_some_and(|ch| "0123456789¹²³".contains(ch))
        });
        let is_device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&&*stem);
        let is_wrong = |ch: char| ch.is_control() || "<>:\"/\\|?*".contains(ch);
        !(name.is_empty()
            || name.ends_with(['.', ' '])
            || name.contains(is_wrong)
            || is_device
            || is_port)
    }

    /// The names in `from` for a target, each plain or a pattern; none for the package itself.
    pub fn source(from: &str, target: &str, exe: &str) -> Result<Vec<String>, String> {
        let names = names(from, target, exe, "the package")?;
        let is_deep = |name: &String| name.contains("**");
        let written = from.split('/').filter(|part| *part == "**").count();
        if names.iter().any(|name| is_deep(name) && name != "**")
            || names.iter().filter(|name| is_deep(name)).count() != written
        {
            return Err(format!(
                "`{from}`: `**` stands for folders and has to be alone between two `/`"
            ));
        }
        Ok(names)
    }

    /// The names in `to` for a target, each plain; none for the program's folder.
    pub fn place(to: &str, target: &str, exe: &str) -> Result<Vec<String>, String> {
        if to.contains('*') {
            return Err(format!(
                "`{to}`: a place has no `*`; write the folder that the files go to"
            ));
        }
        names(to, target, exe, "the folder of the program")
    }

    /// Whether `to` is the folder for a file, not its new name.
    #[must_use]
    pub fn is_folder(to: &str) -> bool {
        matches!(to, "" | ".") || to.ends_with('/') || to.ends_with("/.")
    }
}
