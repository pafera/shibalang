// Read by `import_rules.rs` twice: as Rust, and imported. No doc comments, so
// that `include!` takes it.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub device_name: String,
    #[serde(default)]
    pub rated_power: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(rename = "ID", alias = "id")]
    pub key: u32,
    #[serde(skip)]
    pub cache: i64,
    #[serde(default = "five")]
    pub retries: i64,
    #[serde(flatten)]
    pub place: Place,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Place {
    pub site: String,
    pub floor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    PowerOn { at: i64 },
    PowerOff,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mode {
    GridForming,
    Level(i64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Number(i64),
    Text(String),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strict {
    pub a: i64,
}

fn five() -> i64 {
    5
}

fn total(values: &Map<String, Value>) -> i64 {
    values.values().filter_map(Value::as_i64).sum()
}

fn written<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap()
}

fn text(value: Value) -> String {
    value.to_string()
}

pub fn lines() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let read: Device = serde_json::from_str(
        r#"{"deviceName":"a","id":7,"site":"x","floor":null,"extra":1}"#,
    )
    .unwrap();
    out.push(format!("{:?}", read));
    out.push(written(&read));
    out.push(written(&Device {
        note: Some("n".to_string()),
        tags: vec!["t".to_string()],
        rated_power: 2.5,
        cache: 9,
        ..read
    }));
    let back: Value = serde_json::from_str(r#"{"ID":1,"deviceName":"b","note":"n","site":"y","tags":["t"]}"#).unwrap();
    out.push(text(back));
    for bad in [r#"{"deviceName":"a"}"#, r#"{"deviceName":3,"ID":1,"site":"y"}"#, "[]", "{"] {
        let read: Result<Device, serde_json::Error> = serde_json::from_str(bad);
        out.push(format!("{}", read.is_err()));
    }
    for good in [r#"{"kind":"power_on","at":3}"#, r#"{"kind":"power_off"}"#] {
        let read: Event = serde_json::from_str(good).unwrap();
        out.push(written(&read));
        out.push(format!("{:?}", read));
    }
    for good in [r#""GRID_FORMING""#, r#"{"LEVEL":4}"#] {
        let read: Mode = serde_json::from_str(good).unwrap();
        out.push(written(&read));
        out.push(format!("{:?}", read));
    }
    for good in ["3", r#""x""#] {
        let read: Id = serde_json::from_str(good).unwrap();
        out.push(written(&read));
        out.push(format!("{:?}", read));
    }
    let strict: Result<Strict, serde_json::Error> = serde_json::from_str(r#"{"a":1,"b":2}"#);
    out.push(format!("{}", strict.is_err()));

    let mut members = Map::new();
    members.insert("a".to_string(), json!(1));
    members.insert("b".to_string(), serde_json::json!({"c": [1, 2.5, null, true, "é\n"]}));
    out.push(format!("{} {}", total(&members), Value::Object(members.clone())));
    let whole: serde_json::Map<String, serde_json::Value> = members;
    out.push(format!("{}", whole.len()));
    out
}
