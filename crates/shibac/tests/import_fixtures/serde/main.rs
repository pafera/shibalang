#![allow(dead_code)]
mod wires;

use serde::de::{
    self, Deserializer, Error as _, IgnoredAny, MapAccess, SeqAccess, Unexpected, Visitor,
};
use serde::ser::{SerializeMap, SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use wires::lenient;

// ---- a string on the wire ----

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Color {
    Red,
    Green,
}

impl Color {
    pub fn as_str(self) -> &'static str {
        match self {
            Color::Red => "red",
            Color::Green => "green",
        }
    }
}

impl FromStr for Color {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s {
            "red" => Ok(Color::Red),
            "green" => Ok(Color::Green),
            _ => Err(()),
        }
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse()
            .map_err(|_| serde::de::Error::custom(format!("invalid color {s:?}")))
    }
}

/// `None` is `""`.
pub mod color_wire {
    use super::Color;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Color>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(v.map_or("", Color::as_str))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Color>, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            return Ok(None);
        }
        s.parse()
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("invalid color {s:?}")))
    }
}

// ---- a row by position ----

#[derive(Debug, Default)]
struct Row {
    id: String,
    size: i64,
    ratio: f64,
    tags: Vec<String>,
    level: i32,
}

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Row;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a row of at least three elements")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Row, A::Error> {
                use serde::de::Error;
                let short = |n| A::Error::invalid_length(n, &"at least three elements");
                let id = s.next_element()?.ok_or_else(|| short(0))?;
                let size = s.next_element()?.ok_or_else(|| short(1))?;
                let ratio = s.next_element()?.ok_or_else(|| short(2))?;
                let tags = s.next_element()?.unwrap_or_default();
                let level = s.next_element()?.unwrap_or(-1);
                while s.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Row {
                    id,
                    size,
                    ratio,
                    tags,
                    level,
                })
            }
        }
        d.deserialize_seq(V)
    }
}

/// Takes only two, so a third is an error.
#[derive(Debug)]
struct Pair(u8, u8);

impl<'de> Deserialize<'de> for Pair {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PairVisitor;
        impl<'de> Visitor<'de> for PairVisitor {
            type Value = Pair;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "two {}", "bytes")
            }
            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let a = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let b = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                Ok(Pair(a, b))
            }
        }
        deserializer.deserialize_tuple(2, PairVisitor)
    }
}

impl Serialize for Pair {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq([self.0, self.1])
    }
}

// ---- a struct by hand ----

#[derive(Debug, PartialEq)]
struct Span {
    start: u32,
    end: Option<u32>,
}

impl Serialize for Span {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut st = serializer.serialize_struct("Span", 2)?;
        st.serialize_field("start", &self.start)?;
        if let Some(end) = &self.end {
            st.serialize_field("end", end)?;
        } else {
            st.skip_field("end")?;
        }
        st.end()
    }
}

const FIELDS: &[&str] = &["start", "end"];

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        enum Field {
            Start,
            End,
        }
        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Field, D::Error> {
                struct FieldVisitor;
                impl Visitor<'_> for FieldVisitor {
                    type Value = Field;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str("`start` or `end`")
                    }
                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Field, E> {
                        match value {
                            "start" => Ok(Field::Start),
                            "end" => Ok(Field::End),
                            _ => Err(de::Error::unknown_field(value, FIELDS)),
                        }
                    }
                }
                deserializer.deserialize_identifier(FieldVisitor)
            }
        }
        struct SpanVisitor;
        impl<'de> Visitor<'de> for SpanVisitor {
            type Value = Span;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("struct Span")
            }
            fn visit_seq<V: SeqAccess<'de>>(self, mut seq: V) -> Result<Span, V::Error> {
                let start = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let end = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                Ok(Span { start, end })
            }
            fn visit_map<V: MapAccess<'de>>(self, mut map: V) -> Result<Span, V::Error> {
                let mut start = None;
                let mut end = None;
                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Start => {
                            if start.is_some() {
                                return Err(de::Error::duplicate_field("start"));
                            }
                            start = Some(map.next_value()?);
                        }
                        Field::End => {
                            end = map.next_value()?;
                        }
                    }
                }
                let start: u32 = start.ok_or_else(|| de::Error::missing_field("start"))?;
                if let Some(end) = end {
                    if end < start {
                        return Err(V::Error::invalid_value(
                            Unexpected::Unsigned(u64::from(end)),
                            &"an end after the start",
                        ));
                    }
                }
                Ok(Span { start, end })
            }
        }
        deserializer.deserialize_struct("Span", FIELDS, SpanVisitor)
    }
}

// ---- an enum by hand ----

#[derive(Debug, PartialEq)]
enum Shape {
    Unit,
    Circle(f64),
    Line(i32, i32),
    Rect { w: u32, h: u32 },
}

impl Serialize for Shape {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeStructVariant, SerializeTupleVariant};
        match self {
            Shape::Unit => s.serialize_unit_variant("Shape", 0, "Unit"),
            Shape::Circle(r) => s.serialize_newtype_variant("Shape", 1, "Circle", r),
            Shape::Line(a, b) => {
                let mut t = s.serialize_tuple_variant("Shape", 2, "Line", 2)?;
                t.serialize_field(a)?;
                t.serialize_field(b)?;
                t.end()
            }
            Shape::Rect { w, h } => {
                let mut t = s.serialize_struct_variant("Shape", 3, "Rect", 2)?;
                t.serialize_field("w", w)?;
                t.serialize_field("h", h)?;
                t.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Shape {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{EnumAccess, VariantAccess};
        const NAMES: &[&str] = &["Unit", "Circle", "Line", "Rect"];
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Shape;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("enum Shape")
            }
            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Shape, A::Error> {
                let (name, rest) = data.variant::<String>()?;
                match name.as_str() {
                    "Unit" => {
                        rest.unit_variant()?;
                        Ok(Shape::Unit)
                    }
                    "Circle" => rest.newtype_variant().map(Shape::Circle),
                    "Line" => {
                        let Pair(a, b) = rest.newtype_variant()?;
                        Ok(Shape::Line(a.into(), b.into()))
                    }
                    "Rect" => {
                        struct R;
                        impl<'de> Visitor<'de> for R {
                            type Value = Shape;
                            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                                f.write_str("struct variant Shape::Rect")
                            }
                            fn visit_map<M: MapAccess<'de>>(
                                self,
                                mut map: M,
                            ) -> Result<Shape, M::Error> {
                                let (mut w, mut h) = (0, 0);
                                while let Some((k, v)) = map.next_entry::<String, u32>()? {
                                    match k.as_str() {
                                        "w" => w = v,
                                        "h" => h = v,
                                        other => {
                                            return Err(M::Error::unknown_field(other, &["w", "h"]))
                                        }
                                    }
                                }
                                Ok(Shape::Rect { w, h })
                            }
                        }
                        rest.struct_variant(&["w", "h"], R)
                    }
                    other => Err(de::Error::unknown_variant(other, NAMES)),
                }
            }
        }
        d.deserialize_enum("Shape", NAMES, V)
    }
}

// ---- a string or a struct ----

#[derive(Debug, Deserialize, Serialize, Default)]
struct Source {
    url: String,
    #[serde(default)]
    depth: u8,
}

fn string_or_struct<'de, D: Deserializer<'de>>(d: D) -> Result<Source, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Source;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a string or a map")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Source, E> {
            Ok(Source {
                url: v.to_owned(),
                depth: 1,
            })
        }
        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Source, M::Error> {
            Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_any(V)
}

// ---- everything any ----

#[derive(Debug)]
struct Kind(String);

impl<'de> Deserialize<'de> for Kind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Kind;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Kind, E> {
                Ok(Kind(format!("bool {v}")))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Kind, E> {
                Ok(Kind(format!("i64 {v}")))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Kind, E> {
                Ok(Kind(format!("u64 {v}")))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Kind, E> {
                Ok(Kind(format!("f64 {v:?}")))
            }
            fn visit_str<E>(self, v: &str) -> Result<Kind, E> {
                Ok(Kind(format!("str {v}")))
            }
            fn visit_unit<E>(self) -> Result<Kind, E> {
                Ok(Kind("unit".into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Kind, A::Error> {
                let mut out = Vec::new();
                while let Some(Kind(k)) = s.next_element()? {
                    out.push(k);
                }
                Ok(Kind(format!("[{}]", out.join(", "))))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Kind, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = m.next_key::<String>()? {
                    let Kind(v) = m.next_value()?;
                    out.push(format!("{k}: {v}"));
                }
                Ok(Kind(format!("{{{}}}", out.join(", "))))
            }
        }
        d.deserialize_any(V)
    }
}

/// One type at a time, by the method it asks for.
macro_rules! asks {
    ($name:ident, $method:ident, $visit:ident, $ty:ty) => {
        #[derive(Debug)]
        struct $name($ty);
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str("the one")
                    }
                    fn $visit<E>(self, v: $ty) -> Result<$name, E> {
                        Ok($name(v))
                    }
                }
                d.$method(V)
            }
        }
    };
}
asks!(AskBool, deserialize_bool, visit_bool, bool);
asks!(AskU64, deserialize_u64, visit_u64, u64);
asks!(AskI64, deserialize_i64, visit_i64, i64);
asks!(AskF64, deserialize_f64, visit_f64, f64);

/// Integer keys.
struct Keys(Vec<(i32, Value)>);

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, value) in &self.0 {
            write!(f, "{key}: {value}; ")?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Keys;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of integers")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Keys, A::Error> {
                let mut out = Vec::with_capacity(m.size_hint().unwrap_or(0));
                while let Some(pair) = m.next_entry()? {
                    out.push(pair);
                }
                Ok(Keys(out))
            }
        }
        d.deserialize_map(V)
    }
}

impl Serialize for Keys {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

/// A generic wrapper.
#[derive(Debug)]
struct Wrap<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Wrap<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Wrap)
    }
}

impl<T: Serialize> Serialize for Wrap<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

// ---- fields ----

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    #[serde(with = "color_wire")]
    color: Option<Color>,
    #[serde(default, with = "color_wire", rename = "alt_")]
    alt: Option<Color>,
    #[serde(default, deserialize_with = "lenient", alias = "cnt")]
    count: Option<i64>,
    #[serde(default, deserialize_with = "wires::lenient")]
    other: Option<i64>,
    #[serde(serialize_with = "wires::hex", deserialize_with = "wires::unhex")]
    code: u32,
    #[serde(
        serialize_with = "wires::hex",
        default,
        skip_serializing_if = "is_zero"
    )]
    plain: u32,
    #[serde(default, deserialize_with = "wires::size")]
    size: usize,
    #[serde(default, deserialize_with = "wires::or_default")]
    names: Vec<String>,
    #[serde(default, with = "wires::pairs")]
    pairs: BTreeMap<String, i32>,
    #[serde(default, deserialize_with = "string_or_struct")]
    source: Source,
    #[serde(skip, default)]
    hidden: u8,
    #[serde(flatten)]
    rest: serde_json::Map<String, Value>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Which members may be missing.
#[derive(Debug, Serialize, Deserialize)]
struct Must {
    #[serde(with = "color_wire", skip_serializing_if = "Option::is_none")]
    a: Option<Color>,
    #[serde(
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none",
        default
    )]
    b: Option<i64>,
    #[serde(serialize_with = "some_hex")]
    c: Option<u32>,
}
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Filled {
    #[serde(deserialize_with = "lenient")]
    a: Option<i64>,
    #[serde(deserialize_with = "wires::unhex")]
    b: u32,
}
fn some_hex<S: Serializer>(v: &Option<u32>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(v) => wires::hex(v, s),
        None => s.serialize_none(),
    }
}

struct Tagged<'a> {
    name: &'a str,
    nums: &'a [i64],
}

impl Serialize for Tagged<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        map.serialize_entry("name", self.name)?;
        map.serialize_key("nums")?;
        map.serialize_value(self.nums)?;
        map.serialize_entry(&1u8, &(1, "two", 3.5, 'c', true, ()))?;
        map.serialize_entry("f", &[f64::NAN, 1.0, 1e21, 0.1])?;
        map.serialize_entry("none", &None::<u8>)?;
        map.end()
    }
}

struct Bytes(Vec<u8>, f32, i8);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut t = s.serialize_tuple(4)?;
        t.serialize_element(&self.0)?;
        t.serialize_element(&self.1)?;
        t.serialize_element(&self.2)?;
        t.serialize_element(&Wrap(Some(self.1)))?;
        t.end()
    }
}

struct Text(f64);
impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{:.2}>", self.0)
    }
}
impl Serialize for Text {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
struct Generic<T>(T);
impl<T: fmt::Display> Serialize for Generic<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map([("a", self.0.to_string()), ("b", String::new())])
    }
}

const INPUTS: &[&str] = &[
    "null",
    "true",
    "false",
    "0",
    "-0",
    "1",
    "-1",
    "255",
    "256",
    "4294967295",
    "4294967296",
    "9223372036854775807",
    "9223372036854775808",
    "-9223372036854775808",
    "-9223372036854775809",
    "18446744073709551615",
    "18446744073709551616",
    "1.0",
    "1.5",
    "-2.0",
    "1e3",
    "1e400",
    "1e-7",
    "123456789012345680.0",
    r#""""#,
    r#""red""#,
    r#""green""#,
    r#""blue""#,
    r#""12""#,
    r#"" 12 ""#,
    r#""q\"\n\u00e9""#,
    r#""Unit""#,
    r#""Circle""#,
    r#""Line""#,
    r#""Nope""#,
    "[]",
    "[1]",
    "[1,2]",
    "[1,2,3]",
    "[1,null]",
    "[1,300]",
    "[1,-1]",
    r#"["a"]"#,
    r#"["a",1]"#,
    r#"["a",1,2]"#,
    r#"["a",1,2.5,["x","y"]]"#,
    r#"["a",1,2.5,["x"],7,{"z":[1]},null]"#,
    r#"["a",1,2.5,null]"#,
    r#"["a",1.0,2]"#,
    r#"[1,1,2]"#,
    r#"["a",9223372036854775808,1]"#,
    r#"["a",1,2,[],2147483648]"#,
    "[[1,2],[3]]",
    "{}",
    r#"{"start":1}"#,
    r#"{"start":1,"end":2}"#,
    r#"{"end":2}"#,
    r#"{"start":3,"end":2}"#,
    r#"{"start":1,"end":null}"#,
    r#"{"start":1,"mid":2}"#,
    r#"{"start":-1}"#,
    r#"{"start":"1"}"#,
    r#"{"start":1,"end":2.5}"#,
    r#"{"Unit":null}"#,
    r#"{"Unit":1}"#,
    r#"{"Circle":2}"#,
    r#"{"Circle":"x"}"#,
    r#"{"Line":[1,2]}"#,
    r#"{"Line":[1]}"#,
    r#"{"Line":[1,2,3]}"#,
    r#"{"Rect":{"w":1,"h":2}}"#,
    r#"{"Rect":{"q":1}}"#,
    r#"{"Rect":[1]}"#,
    r#"{"Rect":{},"Unit":null}"#,
    r#"{"Nope":1}"#,
    r#"{"1":2,"-3":[4]}"#,
    r#"{"01":2}"#,
    r#"{"x":2}"#,
    r#"{"1.5":0}"#,
    r#"{"99999999999":0}"#,
    r#"{"":0}"#,
    r#"{"a":{"b":[1,-2,3.25,null,true,"s"]},"c":{}}"#,
];

const RECORDS: &[&str] = &[
    r#"{"color":"red","code":"ff"}"#,
    r#"{"color":"","code":"0","alt_":"green","count":5,"other":"7","size":[1,2,3],"names":["a"],"pairs":["a=1","b=2"],"source":"u","x":1,"y":null}"#,
    r#"{"color":"pink","code":"0"}"#,
    r#"{"code":"0"}"#,
    r#"{"color":"red"}"#,
    r#"{"color":null,"code":"0"}"#,
    r#"{"color":"red","code":"zz"}"#,
    r#"{"color":"red","code":7}"#,
    r#"{"color":"red","code":"1","count":null,"other":[1,2],"size":null,"names":null}"#,
    r#"{"color":"red","code":"1","count":"x","other":{"a":1},"size":"s"}"#,
    r#"{"color":"red","code":"1","count":1.0,"other":18446744073709551615}"#,
    r#"{"color":"red","code":"1","count":1.5,"other":false,"cnt2":3}"#,
    r#"{"color":"red","code":"1","cnt":" 42 "}"#,
    r#"{"color":"red","code":"1","pairs":["a"]}"#,
    r#"{"color":"red","code":"1","pairs":["a=b"]}"#,
    r#"{"color":"red","code":"1","pairs":[1]}"#,
    r#"{"color":"red","code":"1","source":{"url":"v","depth":3}}"#,
    r#"{"color":"red","code":"1","source":{"depth":3}}"#,
    r#"{"color":"red","code":"1","source":5}"#,
    r#"{"color":"red","code":"1","names":[1]}"#,
    r#"{"color":"red","code":"1","plain":17,"hidden":9}"#,
    "[]",
    "null",
];

/// The message without its place.
fn message(e: serde_json::Error) -> String {
    let text = e.to_string();
    text.split(" at line ").next().unwrap_or("").to_string()
}

fn read<T: serde::de::DeserializeOwned + fmt::Debug>(name: &str, exact: bool) {
    for input in INPUTS {
        let direct = serde_json::from_str::<T>(input);
        let through =
            serde_json::from_str::<Value>(input).and_then(|v| serde_json::from_value::<T>(v));
        assert_eq!(direct.is_ok(), through.is_ok(), "{name} {input}");
        match direct {
            Ok(v) => println!("{name} {input} => {v:?}"),
            Err(e) if exact => println!("{name} {input} => error: {}", message(e)),
            Err(_) => println!("{name} {input} => error"),
        }
    }
}

fn main() {
    read::<Color>("Color", false);
    read::<Row>("Row", false);
    read::<Pair>("Pair", false);
    read::<Span>("Span", false);
    read::<Shape>("Shape", false);
    read::<Kind>("Kind", true);
    read::<AskBool>("AskBool", true);
    read::<AskU64>("AskU64", true);
    read::<AskI64>("AskI64", true);
    read::<AskF64>("AskF64", true);
    read::<Keys>("Keys", false);
    read::<Wrap<Vec<Wrap<u8>>>>("Wrap", false);
    for input in RECORDS {
        match serde_json::from_str::<Record>(input) {
            Ok(v) => println!("{input} => {v:?}\n  {}", serde_json::to_string(&v).unwrap()),
            Err(_) => println!("{input} => error"),
        }
    }
    for input in [
        "{}",
        r#"{"a":""}"#,
        r#"{"a":"red","b":1,"c":255}"#,
        r#"{"b":1}"#,
        r#"{"a":"red","b":null,"c":null}"#,
    ] {
        match serde_json::from_str::<Must>(input) {
            Ok(v) => println!("{v:?} {}", serde_json::to_string(&v).unwrap()),
            Err(e) => println!("{input}: {}", message(e)),
        }
    }
    for input in ["{}", r#"{"a":"3","b":"a"}"#, r#"{"b":1}"#, r#"{"a":null}"#] {
        println!("{:?}", serde_json::from_str::<Filled>(input).ok());
    }
    for (what, input) in [
        ("short", r#"["a"]"#),
        ("empty", "[]"),
        ("not a row", "{}"),
        ("a number", "7"),
    ] {
        println!(
            "{what}: {}",
            message(serde_json::from_str::<Row>(input).unwrap_err())
        );
    }
    for input in ["[1]", "[]", "3", "[1,2,3]"] {
        println!(
            "{input}: {}",
            message(
                serde_json::from_value::<Pair>(serde_json::from_str(input).unwrap()).unwrap_err()
            )
        );
    }
    for input in [
        r#"{"start":3,"end":2}"#,
        r#"{"mid":1}"#,
        "{}",
        "[4]",
        "1.0",
        "null",
        "\"s\"",
        "true",
        "-4",
    ] {
        println!(
            "{input}: {}",
            message(serde_json::from_str::<Span>(input).unwrap_err())
        );
    }
    for input in [
        r#"{"Nope":1}"#,
        "\"Circle\"",
        "3",
        r#"{"Rect":{"q":1}}"#,
        r#"{"Rect":[1]}"#,
        r#"{"a":1,"b":2}"#,
    ] {
        println!(
            "{input}: {}",
            message(
                serde_json::from_value::<Shape>(serde_json::from_str(input).unwrap()).unwrap_err()
            )
        );
    }
    println!(
        "{}",
        message(serde_json::from_str::<Color>("\"blue\"").unwrap_err())
    );
    println!(
        "{}",
        serde_json::to_string(&Tagged {
            name: "n",
            nums: &[1, -2]
        })
        .unwrap()
    );
    println!(
        "{}",
        serde_json::to_string(&Bytes(vec![1, 255], 0.1, -7)).unwrap()
    );
    println!(
        "{}",
        serde_json::to_string(&[Text(1.0), Text(2.345)]).unwrap()
    );
    println!("{}", serde_json::to_string(&Generic(1.5)).unwrap());
    println!(
        "{}",
        serde_json::to_string(&[
            Span {
                start: 1,
                end: None
            },
            Span {
                start: 1,
                end: Some(2)
            }
        ])
        .unwrap()
    );
    println!(
        "{}",
        serde_json::to_string(&vec![
            Shape::Unit,
            Shape::Circle(1.0),
            Shape::Line(1, 2),
            Shape::Rect { w: 1, h: 2 }
        ])
        .unwrap()
    );
    println!(
        "{}",
        serde_json::to_string(&Keys(vec![(1, Value::Null), (-2, true.into())])).unwrap()
    );
    println!("{}", serde_json::to_string(&Some(Color::Red)).unwrap());
}
