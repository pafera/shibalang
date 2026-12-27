//! Editing `shiba.toml` in place, keeping its comments and layout.

use toml_edit::{DocumentMut, Item, Table, Value};

use crate::is_valid_name;
use crate::manifest::Turn;

/// What `add_path_dependency` did to the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    New,
    /// The dependency was listed already; its path was replaced.
    Replaced,
}

/// `text` with `name = { path = "<path>" }` under `[dependencies]`. Its
/// features and whether it is optional stay; `optional` makes it so.
pub fn add_path_dependency(
    text: &str,
    name: &str,
    path: &str,
    optional: bool,
) -> Result<(String, Added), String> {
    if name == "std" {
        return Err("`std` is the standard library and is always available".into());
    }
    if !is_valid_name(name) {
        return Err(format!(
            "`{name}` is not a valid package name: use lower-case letters, digits and `_`, \
             starting with a letter"
        ));
    }
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    let table = doc
        .entry("dependencies")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or("`dependencies` is not a table")?;
    let added = if table.contains_key(name) {
        Added::Replaced
    } else {
        Added::New
    };
    let mut inline = toml_edit::InlineTable::new();
    inline.insert("path", Value::from(path));
    keep_options(&mut inline, table.get(name), optional);
    table.insert(name, Item::Value(Value::InlineTable(inline)));
    Ok((doc.to_string(), added))
}

/// Copy to `inline` what `entry` says besides its source, and set `optional`.
fn keep_options(inline: &mut toml_edit::InlineTable, entry: Option<&Item>, optional: bool) {
    for key in [
        "features",
        "default-features",
        "default_features",
        "optional",
    ] {
        if let Some(value) = entry.and_then(|entry| entry.get(key)?.as_value()) {
            inline.insert(key, value.clone());
        }
    }
    if optional {
        inline.insert("optional", Value::from(true));
    }
    inline.fmt();
}

/// `text` with `name = "<req>"` under `[dependencies]`. Its features and
/// whether it is optional stay; `optional` makes it so.
pub fn add_registry_dependency(
    text: &str,
    name: &str,
    req: &str,
    optional: bool,
) -> Result<(String, Added), String> {
    if name == "std" {
        return Err("`std` is the standard library and is always available".into());
    }
    if !is_valid_name(name) {
        return Err(format!(
            "`{name}` is not a valid package name: use lower-case letters, digits and `_`, \
             starting with a letter"
        ));
    }
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    let table = doc
        .entry("dependencies")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or("`dependencies` is not a table")?;
    let added = if table.contains_key(name) {
        Added::Replaced
    } else {
        Added::New
    };
    let mut inline = toml_edit::InlineTable::new();
    inline.insert("version", Value::from(req));
    keep_options(&mut inline, table.get(name), optional);
    let value = if inline.len() > 1 {
        Value::InlineTable(inline)
    } else {
        Value::from(req)
    };
    table.insert(name, Item::Value(value));
    Ok((doc.to_string(), added))
}

/// `text` with `name = { header = "…", … }` under `[dependencies.c]`.
pub fn add_c_dependency(
    text: &str,
    name: &str,
    header: &str,
    link: &[String],
    include: &[String],
    sources: &[String],
) -> Result<(String, Added), String> {
    if !is_valid_name(name) {
        return Err(format!(
            "`{name}` is not a valid package name: use lower-case letters, digits and `_`, \
             starting with a letter"
        ));
    }
    if header.is_empty() {
        return Err("a C dependency needs the header `import c` names".into());
    }
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    doc.entry("dependencies")
        .or_insert_with(|| Item::Table(Table::new()));
    let dependencies = doc
        .get_mut("dependencies")
        .ok_or("`dependencies` is missing")?
        .as_table_like_mut()
        .ok_or("`dependencies` is not a table")?;
    if !dependencies.contains_key("c") {
        dependencies.insert("c", Item::Table(Table::new()));
    }
    let c = dependencies
        .get_mut("c")
        .ok_or("`dependencies.c` is missing")?
        .as_table_like_mut()
        .ok_or("`dependencies.c` is not a table")?;
    let added = if c.contains_key(name) {
        Added::Replaced
    } else {
        Added::New
    };
    let mut inline = toml_edit::InlineTable::new();
    inline.insert("header", Value::from(header));
    for (key, values) in [("sources", sources), ("include", include), ("link", link)] {
        if values.is_empty() {
            continue;
        }
        let mut array = toml_edit::Array::new();
        for value in values {
            array.push(value.as_str());
        }
        inline.insert(key, Value::Array(array));
    }
    c.insert(name, Item::Value(Value::InlineTable(inline)));
    Ok((doc.to_string(), added))
}

/// `text` with `name = { path = "…" }` under `[dependencies.rust]`.
pub fn add_rust_dependency(
    text: &str,
    name: &str,
    path: &str,
    header: Option<&str>,
) -> Result<(String, Added), String> {
    if !is_valid_name(name) {
        return Err(format!(
            "`{name}` is not a valid package name: use lower-case letters, digits and `_`, \
             starting with a letter"
        ));
    }
    if path.is_empty() {
        return Err("a rust dependency needs the directory of its crate".into());
    }
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    doc.entry("dependencies")
        .or_insert_with(|| Item::Table(Table::new()));
    let dependencies = doc
        .get_mut("dependencies")
        .ok_or("`dependencies` is missing")?
        .as_table_like_mut()
        .ok_or("`dependencies` is not a table")?;
    if !dependencies.contains_key("rust") {
        dependencies.insert("rust", Item::Table(Table::new()));
    }
    let rust = dependencies
        .get_mut("rust")
        .ok_or("`dependencies.rust` is missing")?
        .as_table_like_mut()
        .ok_or("`dependencies.rust` is not a table")?;
    let added = if rust.contains_key(name) {
        Added::Replaced
    } else {
        Added::New
    };
    let mut inline = toml_edit::InlineTable::new();
    inline.insert("path", Value::from(path));
    if let Some(header) = header {
        inline.insert("header", Value::from(header));
    }
    rust.insert(name, Item::Value(Value::InlineTable(inline)));
    Ok((doc.to_string(), added))
}

/// `text` with the `path` of each named dependency replaced by its version, and
/// by `registry` when that is not the default one, so that another registry's
/// package of the same name is never used instead.
pub(crate) fn path_to_version(
    text: &str,
    deps: &[(&String, String)],
    registry: &str,
) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    for key in ["dependencies", "dev-dependencies", "dev_dependencies"] {
        let Some(table) = doc.get_mut(key).and_then(Item::as_table_like_mut) else {
            continue;
        };
        for (name, version) in deps {
            let entry = table.get_mut(name).and_then(Item::as_table_like_mut);
            if let Some(entry) = entry.filter(|entry| entry.contains_key("path")) {
                entry.remove("path");
                entry.insert("version", Item::Value(Value::from(version.as_str())));
                if registry != "default" {
                    entry.insert("registry", Item::Value(Value::from(registry)));
                }
                entry.fmt();
            }
        }
    }
    Ok(doc.to_string())
}

/// `text` without the dependency `name` and what `[features]` says of it;
/// `None` when it is not listed.
pub fn remove_dependency(text: &str, name: &str) -> Result<Option<String>, String> {
    let mut doc: DocumentMut = text.parse().map_err(|why| format!("{why}"))?;
    let mut found = false;
    for key in ["dependencies", "dev-dependencies", "dev_dependencies"] {
        if let Some(table) = doc.get_mut(key).and_then(Item::as_table_like_mut) {
            found |= table.remove(name).is_some();
        }
    }
    if let Some(features) = doc.get_mut("features").and_then(Item::as_table_like_mut) {
        let own = features.contains_key(name);
        for (_, list) in features.iter_mut() {
            let Some(list) = list.as_array_mut() else {
                continue;
            };
            list.retain(|on| match on.as_str().map(Turn::of) {
                Some(Turn::Dep(dep) | Turn::In { dep, .. }) => dep != name,
                Some(Turn::Feature(on)) => own || on != name,
                None => true,
            });
        }
    }
    Ok(found.then(|| doc.to_string()))
}
