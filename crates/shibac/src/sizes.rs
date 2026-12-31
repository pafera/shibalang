//! `build --sizes` — where the linked program's bytes go.
//!
//! Reads the codegen-unit objects the split backend writes beside the output
//! (`<name>.o`, `<name>.1.o`, …) and reports the largest functions and the
//! largest generics.
//!
//! Sizes come from **address deltas within `__TEXT,__text`**, not from the
//! symbol table's size field: Mach-O `nlist` carries no size for a symbol, so
//! `nm -S` and `object`'s `Symbol::size()` both report 0 for every `T` symbol.
//! Sorting a section's symbols by address and taking the gap to the next one is
//! the only way to get a function's extent from the object file. The linked
//! binary is no help either: macOS strips it by default.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One function's extent in the text section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Func {
    /// The demangled name, generic arguments intact.
    pub name: String,
    /// The name with generic arguments and instantiating types stripped, so
    /// every instantiation of one generic groups together.
    pub generic: String,
    pub bytes: usize,
}

/// What `--sizes` reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    /// Largest functions, by bytes.
    pub functions: Vec<Func>,
    /// Largest generics, summed over their instantiations.
    pub generics: Vec<(String, usize, usize)>,
    /// How many symbols were measured, and how many objects read.
    pub symbols: usize,
    pub objects: usize,
    /// Every function measured, before the top 30 is taken. `measure_all`
    /// needs them to sum several object sets together.
    pub functions_all: Vec<Func>,
}

/// The objects a build of `name` wrote, wherever the backend put them.
///
/// Two layouts exist. A release build writes `<name>.o`, `<name>.1.o`, … beside
/// the artifact; a debug build writes content-hashed `<hash>.o` files under
/// `.incremental/cgu/`, because a debug link reuses the incremental store
/// rather than a per-target directory. Both are tried, release first.
pub fn objects_for(dir: &Path, name: &str) -> Vec<PathBuf> {
    // No name means "whatever this directory holds" — the caller has only the
    // profile directory, not an artifact to take a stem from.
    if name.is_empty() {
        let all = objects_in(dir);
        if !all.is_empty() {
            return all;
        }
    }
    let mut beside = objects_beside(dir, name);
    if beside.is_empty() {
        beside = objects_in(&dir.join(shiba_pkg::out::INCREMENTAL).join("cgu"));
    }
    beside
}

/// Every `.o` in one directory, sorted by name so two runs agree.
fn objects_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "o"))
        .collect();
    found.sort();
    found
}

/// The `<name>.o`, `<name>.<n>.o` objects beside an artifact, in index order.
///
/// The backend names the first object `<name>.o` and the rest `<name>.<n>.o`,
/// so a directory scan has to sort numerically — `10` before `9` by name, which
/// is the wrong order for nothing here but confusing to read.
fn objects_beside(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(text) = file.to_str() else { continue };
        // `<name>.o` and `<name>.<n>.o`, and nothing else: a sibling called
        // `<name>_extra.o` is not this artifact's.
        let Some(rest) = text.strip_prefix(name) else {
            continue;
        };
        if rest == ".o" {
            found.push((0, entry.path()));
            continue;
        }
        let Some(rest) = rest.strip_prefix('.').and_then(|r| r.strip_suffix(".o")) else {
            continue;
        };
        let Ok(index) = rest.parse::<u32>() else {
            continue;
        };
        found.push((index, entry.path()));
    }
    found.sort_by_key(|(index, _)| *index);
    found.into_iter().map(|(_, path)| path).collect()
}

/// Measure several object sets as one program: every function, with the
/// generics summed across all of them.
pub fn measure_all(sets: &[Vec<PathBuf>]) -> Sizes {
    let mut all: Vec<Func> = Vec::new();
    let mut symbols = 0usize;
    let mut objects = 0usize;
    for set in sets {
        let one = measure(set);
        all.extend(one.functions_all);
        symbols += one.symbols;
        objects += one.objects;
    }
    summarize(all, symbols, objects)
}

/// Measure every function in `objects`.
///
/// A section's symbols are sorted by address and each takes the gap to the
/// next one as its size; the last takes the gap to the section's end. A symbol
/// whose address is past the section end (a section the object declares but
/// does not fill) is skipped rather than given a bogus size.
pub fn measure(objects: &[PathBuf]) -> Sizes {
    let mut all: Vec<Func> = Vec::new();
    let mut symbols = 0usize;
    let mut read = 0usize;
    for path in objects {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(file) = object::File::parse(bytes.as_slice()) else {
            continue;
        };
        read += 1;
        use object::{Object, ObjectSection, ObjectSymbol};
        for section in file.sections() {
            // The executable text of this object. On Mach-O the name is
            // `__text`; on ELF it is `.text`.
            let name = section.name().unwrap_or_default();
            if name != "__text" && name != ".text" {
                continue;
            }
            // A section with no file range (zero-fill) has no code to measure.
            if section
                .data_range(section.address(), section.size())
                .is_err()
            {
                continue;
            }
            let start = section.address();
            let end = start.saturating_add(section.size());
            let mut here: Vec<(u64, String)> = Vec::new();
            for symbol in file.symbols() {
                if symbol.section_index() != Some(section.index()) {
                    continue;
                }
                if !symbol.is_definition() || symbol.is_common() {
                    continue;
                }
                let address = symbol.address();
                if address < start || address >= end {
                    continue;
                }
                let Ok(raw) = symbol.name() else { continue };
                here.push((address, raw.to_string()));
            }
            if here.is_empty() {
                continue;
            }
            symbols += here.len();
            here.sort_by_key(|(address, _)| *address);
            for (index, (address, raw)) in here.iter().enumerate() {
                // The gap to the next symbol, or to the section's end.
                let next = here.get(index + 1).map(|(at, _)| *at).unwrap_or(end);
                let bytes = next.saturating_sub(*address) as usize;
                all.push(Func {
                    generic: generic_of(raw),
                    name: demangle(raw),
                    bytes,
                });
            }
        }
    }
    summarize(all, symbols, read)
}

/// Turn every measured function into the two tables `--sizes` reports.
fn summarize(all: Vec<Func>, symbols: usize, objects: usize) -> Sizes {
    let mut functions = all.clone();
    functions.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    functions.truncate(30);
    // Sum each generic over its instantiations.
    let mut sums: HashMap<&str, (usize, usize)> = HashMap::new();
    for func in &all {
        let slot = sums.entry(func.generic.as_str()).or_insert((0, 0));
        slot.0 += func.bytes;
        slot.1 += 1;
    }
    let mut generics: Vec<(String, usize, usize)> = sums
        .into_iter()
        .map(|(name, (bytes, count))| (name.to_string(), bytes, count))
        .collect();
    generics.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    generics.truncate(30);
    Sizes {
        functions,
        generics,
        symbols,
        objects,
        functions_all: all,
    }
}

/// The name a reader recognises: the compiler's `__S<package>::` prefix off,
/// and `::{closure#n}` left in place (a closure is part of the function that
/// defines it).
fn demangle(raw: &str) -> String {
    let name = raw.strip_prefix("__S").unwrap_or(raw);
    // The trailing `::<16 hex>` is the instantiation hash, not part of the
    // path; it is what makes two monomorphizations of one generic distinct.
    match name.rfind("::") {
        Some(at) => {
            let tail = &name[at + 2..];
            if tail.len() == 16 && tail.chars().all(|c| c.is_ascii_hexdigit()) {
                return name[..at].to_string();
            }
            name.to_string()
        }
        None => name.to_string(),
    }
}

/// `demangle` with generic arguments and instantiating types removed, so every
/// instantiation of one generic groups together.
///
/// `pkg::vec::Vec<u8>::push` and `pkg::vec::Vec<i32>::push` both become
/// `pkg::vec::Vec::push`; `Option<T>::is_some` becomes `Option::is_some`.
pub fn generic_of(raw: &str) -> String {
    let name = demangle(raw);
    let mut out = String::with_capacity(name.len());
    let mut depth = 0usize;
    for ch in name.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ => out.push(ch),
        }
    }
    // `Option::<u8>::is_some` (a turbofish) leaves `::` where the argument
    // was, so trim the trailing separator — otherwise it groups under
    // `Option::` and never matches the `Option<T>::is_some` spelling.
    let mut out = out.replace("::::", "::");
    while out.ends_with("::") {
        out.truncate(out.len() - 2);
    }
    out
}

/// `sizes` as text: the two tables, largest first.
pub fn render(sizes: &Sizes) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} functions over {} objects ({} symbols)\n",
        sizes.symbols, sizes.objects, sizes.symbols
    ));
    out.push_str("\nlargest functions\n");
    for func in &sizes.functions {
        out.push_str(&format!("{:>9}  {}\n", func.bytes, func.name));
    }
    out.push_str("\nlargest generics, summed over instantiations\n");
    for (name, bytes, count) in &sizes.generics {
        out.push_str(&format!("{bytes:>9}  {count:>4}x  {name}\n"));
    }
    out
}

/// `sizes` as the `--json` object.
pub fn to_json(sizes: &Sizes) -> serde_json::Value {
    let functions: Vec<serde_json::Value> = sizes
        .functions
        .iter()
        .map(|func| {
            serde_json::json!({ "name": func.name, "generic": func.generic, "bytes": func.bytes })
        })
        .collect();
    let generics: Vec<serde_json::Value> = sizes
        .generics
        .iter()
        .map(|(name, bytes, count)| {
            serde_json::json!({ "name": name, "bytes": bytes, "instances": count })
        })
        .collect();
    serde_json::json!({
        "symbols": sizes.symbols,
        "objects": sizes.objects,
        "functions": functions,
        "generics": generics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generic_groups_every_instantiation() {
        let raw = "__Sshibac::pkg::vec::Vec<u8>::push::a1b2c3d4e5f60718";
        assert_eq!(demangle(raw), "shibac::pkg::vec::Vec<u8>::push");
        assert_eq!(generic_of(raw), "shibac::pkg::vec::Vec::push");
        let other = "__Sshibac::pkg::vec::Vec<i32>::push::a1b2c3d4e5f60718";
        assert_eq!(generic_of(other), generic_of(raw));
    }

    #[test]
    fn a_turbofish_spelling_matches_the_angle_bracket_one() {
        let a = "__Sshibac::pkg::option::Option<u8>::is_some::0011223344556677";
        let b = "__Sshibac::pkg::option::Option::<u8>::is_some::0011223344556677";
        assert_eq!(generic_of(a), generic_of(b));
    }

    #[test]
    fn a_closure_stays_part_of_its_function() {
        let raw = "__Sshibac::pkg::agent::run::{closure#3}::840233dd84642f37";
        assert_eq!(demangle(raw), "shibac::pkg::agent::run::{closure#3}");
        // And the generic form keeps the closure marker, since two closures in
        // one function are different code.
        assert_eq!(generic_of(raw), "shibac::pkg::agent::run::{closure#3}");
    }

    /// The point of the table: one generic used at three types is ONE row
    /// with THREE instances, and its bytes are the sum.
    #[test]
    fn a_generic_at_three_types_is_one_row_of_three_instances() {
        let all = vec![
            Func {
                name: "app::pick::<i64>".into(),
                generic: generic_of("app::pick::<i64>"),
                bytes: 100,
            },
            Func {
                name: "app::pick::<i32>".into(),
                generic: generic_of("app::pick::<i32>"),
                bytes: 120,
            },
            Func {
                name: "app::pick::<u8>".into(),
                generic: generic_of("app::pick::<u8>"),
                bytes: 80,
            },
            Func {
                name: "app::main".into(),
                generic: generic_of("app::main"),
                bytes: 500,
            },
        ];
        let sizes = summarize(all, 4, 1);
        let pick = sizes
            .generics
            .iter()
            .find(|(name, _, _)| name == "app::pick")
            .unwrap_or_else(|| panic!("no `app::pick` row: {:?}", sizes.generics));
        assert_eq!(pick.1, 300, "the bytes are summed over instantiations");
        assert_eq!(pick.2, 3, "three instantiations, one row");
        // `main` is not generic, so it is its own row with one instance.
        let main = sizes
            .generics
            .iter()
            .find(|(name, _, _)| name == "app::main")
            .expect("main row");
        assert_eq!(main.2, 1);
    }

    #[test]
    fn objects_sort_numerically() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["app.o", "app.1.o", "app.10.o", "app.2.o", "other.o"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let found = objects_for(dir.path(), "app");
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["app.o", "app.1.o", "app.2.o", "app.10.o"]);
    }
}
