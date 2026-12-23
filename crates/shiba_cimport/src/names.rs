//! C names become shiba names (SPEC §2's casing rules).

use std::collections::HashMap;

/// What a declaration is, which decides the case its name takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A function: `lower_snake_case`.
    Fn,
    /// A struct, union, enum or typedef: an uppercase first letter.
    Type,
    /// A struct field: `lower_snake_case`.
    Field,
    /// An enum constant or a `#define`: `SCREAMING_SNAKE_CASE`.
    Const,
}

impl Kind {
    fn case(self) -> u8 {
        match self {
            Kind::Fn => 0,
            Kind::Type => 1,
            Kind::Field => 2,
            Kind::Const => 3,
        }
    }
}

/// Hands out one shiba name per C name, and reports a clash.
#[derive(Debug, Default)]
pub struct Renamer {
    /// The shiba name each `(kind, C name)` was given.
    assigned: HashMap<(u8, String), String>,
    /// The C name that took each shiba name.
    taken: HashMap<String, String>,
}

impl Renamer {
    #[must_use]
    pub fn new() -> Renamer {
        Renamer::default()
    }

    /// The shiba name of `c`, which must not clash with one already handed
    /// out. The error names both C declarations.
    pub fn name(&mut self, c: &str, kind: Kind) -> Result<String, String> {
        if c.is_empty() {
            return Err("a declaration with no name cannot be bound".to_string());
        }
        let key = (kind.case(), c.to_string());
        if let Some(name) = self.assigned.get(&key) {
            return Ok(name.clone());
        }
        let name = candidate(c, kind);
        if let Some(first) = self.taken.get(&name) {
            if first != c {
                return Err(format!(
                    "`{c}` and `{first}` both become `{name}`; rename one in the header"
                ));
            }
        }
        self.taken.insert(name.clone(), c.to_string());
        self.assigned.insert(key, name.clone());
        Ok(name)
    }
}

/// The shiba name of a C declaration of `kind`, before any clash is known.
#[must_use]
pub fn candidate(c: &str, kind: Kind) -> String {
    let mut name = match kind {
        Kind::Fn | Kind::Field => snake(c),
        Kind::Type => type_name(c),
        Kind::Const => snake(c).to_ascii_uppercase(),
    };
    if !name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') {
        name.insert(0, if kind == Kind::Type { 'C' } else { '_' });
    }
    name
}

/// `lower_snake_case`: `zlibVersion` and `SQLITE_OK` become `zlib_version`
/// and `sqlite_ok`.
#[must_use]
pub fn snake(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() {
                let previous = index.checked_sub(1).map(|at| chars[at]);
                let next = chars.get(index + 1).copied();
                let boundary = match previous {
                    Some(previous)
                        if previous.is_ascii_lowercase() || previous.is_ascii_digit() =>
                    {
                        true
                    }
                    Some(previous) if previous.is_ascii_uppercase() => {
                        next.is_some_and(|next| next.is_ascii_lowercase())
                    }
                    _ => false,
                };
                if boundary && !out.is_empty() && !out.ends_with('_') {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// A type name: an uppercase first letter, `CamelCase` over the snake parts.
#[must_use]
pub fn type_name(text: &str) -> String {
    let snake = snake(text);
    let mut out = String::new();
    for part in snake.split('_').filter(|part| !part.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_handles_c_casing() {
        assert_eq!(snake("zlibVersion"), "zlib_version");
        assert_eq!(snake("SQLITE_OK"), "sqlite_ok");
        assert_eq!(snake("HTTPServer"), "http_server");
        assert_eq!(snake("sqlite3_open"), "sqlite3_open");
        assert_eq!(snake("already_snake"), "already_snake");
        assert_eq!(snake("lib.foo-bar"), "lib_foo_bar");
    }

    #[test]
    fn type_names_start_uppercase() {
        assert_eq!(type_name("sqlite3_stmt"), "Sqlite3Stmt");
        assert_eq!(type_name("Point"), "Point");
        assert_eq!(type_name("z_stream"), "ZStream");
        assert_eq!(type_name("3d_point"), "3dPoint");
        let mut renamer = Renamer::new();
        // A name that starts with a digit cannot be an identifier.
        assert_eq!(renamer.name("3d_point", Kind::Type).unwrap(), "C3dPoint");
        assert_eq!(renamer.name("3d", Kind::Fn).unwrap(), "_3d");
    }

    #[test]
    fn a_clash_is_reported() {
        let mut renamer = Renamer::new();
        assert_eq!(
            renamer.name("zlibVersion", Kind::Fn).unwrap(),
            "zlib_version"
        );
        let error = renamer.name("zlib_version", Kind::Fn).unwrap_err();
        assert!(error.contains("zlib_version"), "{error}");
    }
}
