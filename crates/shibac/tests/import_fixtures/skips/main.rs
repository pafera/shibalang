use serde::{Deserialize, Serialize};
fn seven() -> u32 { 7 }
fn made() -> C { C { a: 1, on: true, n: 5 } }

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
struct A {
    a: u32,
    #[serde(skip_serializing)]
    on: bool,
    #[serde(skip)]
    n: u32,
    #[serde(skip, default = "seven")]
    q: u32,
}
impl Default for A {
    fn default() -> A { A { a: 9, on: true, n: 5, q: 1 } }
}

#[derive(Debug, Serialize, Deserialize)]
struct B {
    a: u32,
    #[serde(skip_deserializing)]
    on: bool,
    #[serde(skip_deserializing, default)]
    n: u32,
    #[serde(skip, default = "seven")]
    q: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(default = "made")]
struct C {
    a: u32,
    #[serde(skip_serializing)]
    on: bool,
    #[serde(skip)]
    n: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct D {
    a: u32,
    #[serde(skip)]
    n: u32,
}
impl Default for D {
    fn default() -> D { D { a: 4, n: 6 } }
}

#[derive(Debug, Serialize, Deserialize)]
enum E {
    V {
        a: u32,
        #[serde(skip)]
        n: u32,
        #[serde(skip, default = "seven")]
        q: u32,
    },
}

fn show<T: Serialize + std::fmt::Debug>(name: &str, read: Result<T, serde_json::Error>) {
    match read {
        Ok(v) => println!("{name} {v:?} {}", serde_json::to_string(&v).unwrap()),
        Err(_) => println!("{name} error"),
    }
}

fn main() {
    for text in [
        "{}",
        r#"{"a":2}"#,
        r#"{"a":2,"on":false,"n":3,"q":4}"#,
        r#"{"a":2,"on":"x"}"#,
        r#"{"a":2,"n":[],"q":{}}"#,
    ] {
        show("A", serde_json::from_str::<A>(text));
        show("B", serde_json::from_str::<B>(text));
        show("C", serde_json::from_str::<C>(text));
        show("D", serde_json::from_str::<D>(text));
    }
    for text in [r#"{"V":{"a":2}}"#, r#"{"V":{"a":2,"n":"x","q":1}}"#] {
        show("E", serde_json::from_str::<E>(text));
    }
}
