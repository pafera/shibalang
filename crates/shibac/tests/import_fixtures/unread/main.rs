use serde::{Deserialize, Serialize};
fn seven() -> u32 { 7 }
fn made() -> C { C { a: 1, on: true, n: 5, q: 3 } }

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
struct A {
    a: u32,
    #[serde(skip_deserializing)]
    on: bool,
    #[serde(skip_deserializing, default)]
    n: u32,
    #[serde(skip_deserializing, default = "seven")]
    q: u32,
}
impl Default for A {
    fn default() -> A { A { a: 9, on: true, n: 5, q: 1 } }
}

#[derive(Debug, Serialize, Deserialize)]
struct B {
    a: u32,
    #[serde(default = "seven")]
    #[serde(skip_deserializing)]
    q: u32,
    #[serde(rename = "m", skip_deserializing)]
    n: u32,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    o: Option<u32>,
    #[serde(skip_deserializing, skip_serializing)]
    p: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(default = "made")]
struct C {
    a: u32,
    #[serde(skip_deserializing)]
    on: bool,
    #[serde(default, skip_deserializing)]
    n: u32,
    #[serde(skip_deserializing)]
    q: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct D {
    a: u32,
    #[serde(skip_deserializing)]
    n: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", content = "c", deny_unknown_fields)]
enum H {
    V {
        a: u32,
        #[serde(skip_deserializing)]
        n: u32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
enum E {
    V {
        a: u32,
        #[serde(skip_deserializing)]
        n: u32,
        #[serde(skip_deserializing, default = "seven")]
        q: u32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
enum G {
    V {
        a: u32,
        #[serde(skip_deserializing)]
        n: u32,
    },
    W {
        #[serde(skip_deserializing)]
        n: u32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum U {
    V {
        a: u32,
        #[serde(skip_deserializing)]
        n: u32,
    },
    W {
        #[serde(skip_deserializing)]
        n: u32,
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
        r#"{"a":2,"m":8,"n":[],"q":{},"o":1,"p":2}"#,
        r#"{"n":3}"#,
    ] {
        show("A", serde_json::from_str::<A>(text));
        show("B", serde_json::from_str::<B>(text));
        show("C", serde_json::from_str::<C>(text));
        show("D", serde_json::from_str::<D>(text));
        show("U", serde_json::from_str::<U>(text));
    }
    for text in [r#"{"V":{"a":2}}"#, r#"{"V":{"a":2,"n":"x","q":1}}"#] {
        show("E", serde_json::from_str::<E>(text));
    }
    for text in [r#"{"kind":"V","a":2,"n":"x"}"#, r#"{"kind":"W","n":4}"#, r#"{"kind":"W"}"#] {
        show("G", serde_json::from_str::<G>(text));
    }
    for text in [r#"{"t":"V","c":{"a":2}}"#, r#"{"t":"V","c":{"a":2,"n":3}}"#] {
        show("H", serde_json::from_str::<H>(text));
    }
    println!("{}", serde_json::to_string(&B { a: 1, q: 2, n: 3, o: Some(4), p: Some(5) }).unwrap());
}
