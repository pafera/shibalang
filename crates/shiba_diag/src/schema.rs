//! The `--json` envelope is a schema, not an example.
//!
//! SPEC §11.2 documents the shape in prose and `render_json` pins one snapshot;
//! per-code `extra` keys were ad-hoc and named only where they were emitted. A
//! machine-facing compiler whose envelope is documented by example is one an
//! agent cannot rely on, so `docs/json.schema.json` is the schema and this test
//! holds the two together.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::{codes, render_json, Diagnostic, Fix, SourceMap};
use shiba_span::Span;

fn schema() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/json.schema.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
    serde_json::from_str(&text).expect("the schema is JSON")
}

/// A validator for the subset of JSON Schema the file uses: `$ref`, `type`,
/// `enum`, `required`, `properties`, `additionalProperties` and `items`.
fn validate(root: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let name = reference
            .strip_prefix("#/$defs/")
            .unwrap_or_else(|| panic!("unsupported $ref `{reference}`"));
        let target = root["$defs"][name].clone();
        return validate(root, &target, value, at);
    }
    if let Some(kind) = schema.get("type").and_then(Value::as_str) {
        let ok = match kind {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "integer" => value.as_u64().is_some() || value.as_i64().is_some(),
            "boolean" => value.is_boolean(),
            other => panic!("unsupported type `{other}`"),
        };
        if !ok {
            return Err(format!("{at}: expected {kind}, found {value}"));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(value) {
            return Err(format!("{at}: {value} is not one of {allowed:?}"));
        }
    }
    if let Some(object) = value.as_object() {
        for name in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(name) {
                return Err(format!("{at}: `{name}` is required"));
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        for (name, item) in object {
            match properties.and_then(|properties| properties.get(name)) {
                Some(subschema) => validate(root, subschema, item, &format!("{at}.{name}"))?,
                None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    return Err(format!("{at}: `{name}` is not in the schema"));
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(array)) = (schema.get("items"), value.as_array()) {
        for (index, item) in array.iter().enumerate() {
            validate(root, items, item, &format!("{at}[{index}]"))?;
        }
    }
    Ok(())
}

/// Every key a `with_extra` call writes, found in the workspace's sources.
fn extra_keys() -> BTreeSet<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut keys = BTreeSet::new();
    let mut dirs = vec![root.join("crates")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read a source directory") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "target") {
                    continue;
                }
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = fs::read_to_string(&path).expect("read a source file");
            for rest in text.split(concat!("with_extra", "(")).skip(1) {
                // rustfmt may put the key on the next line.
                let Some(rest) = rest.trim_start().strip_prefix('"') else {
                    continue;
                };
                let key: String = rest.chars().take_while(|ch| *ch != '"').collect();
                if !key.is_empty() {
                    keys.insert(key);
                }
            }
        }
    }
    assert!(!keys.is_empty(), "no `with_extra` call found");
    keys
}

#[test]
fn every_extra_key_is_in_the_schema() {
    let schema = schema();
    let properties = schema["properties"].as_object().expect("properties");
    for key in extra_keys() {
        assert!(
            properties.contains_key(&key),
            "`with_extra(\"{key}\")` has no entry in docs/json.schema.json"
        );
    }
}

/// `E0009`'s offset goes through `with_extra`, so the scan sees it.
#[test]
fn the_e0009_offset_is_seen() {
    assert!(extra_keys().contains("byte_offset"));
}

#[test]
fn a_rendered_diagnostic_validates() {
    let mut sm = SourceMap::new();
    let file = sm.add_file("src/main.shiba", "fn main() {\n    match x {\n    }\n}\n");
    let span = Span::new(file, 16, 25);
    let diag = Diagnostic::error(codes::E0330, span, "non-exhaustive match")
        .with_label("patterns not covered")
        .with_extra("missing", serde_json::json!(["Shape::Empty"]))
        .with_fix(Fix::insert(
            Span::new(file, 25, 25),
            "    Shape::Empty => {}\n",
        ));
    let value = render_json(&diag, &sm);
    let schema = schema();
    validate(&schema, &schema, &value, "$").expect("the envelope matches the schema");
}

#[test]
fn the_schema_rejects_an_undeclared_key() {
    let schema = schema();
    let value = serde_json::json!({
        "code": "E0330",
        "severity": "error",
        "message": "x",
        "spans": [],
        "explain": "shibac explain E0330",
        "surprise": 1,
    });
    let error = validate(&schema, &schema, &value, "$").expect_err("must reject");
    assert!(error.contains("surprise"), "{error}");
}
