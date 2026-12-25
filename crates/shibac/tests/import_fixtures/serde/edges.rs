#![allow(dead_code)]
use serde::de::{
    value::Error as PlainError, DeserializeOwned, DeserializeSeed, Deserializer, IntoDeserializer,
    MapAccess, SeqAccess, Visitor,
};
use serde::ser::{SerializeSeq, Serializer};
use serde::{forward_to_deserialize_any, Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

/// A trait of its own with that name.
trait Codec: Sized {
    fn deserialize(bytes: &[u8]) -> Option<Self>;
}
#[derive(Debug, PartialEq, Clone)]
struct Byte(u8);
impl Codec for Byte {
    fn deserialize(bytes: &[u8]) -> Option<Byte> {
        bytes.first().copied().map(Byte)
    }
}

/// `?` and `return` in a `serialize`.
struct Early(Option<Vec<i32>>);
impl Serialize for Early {
    fn serialize<S>(&self, mut_free: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let Some(list) = &self.0 else {
            return mut_free.serialize_none();
        };
        if list.is_empty() {
            return mut_free.serialize_str("empty");
        }
        let mut seq = mut_free.serialize_seq(Some(list.len()))?;
        list.iter().try_for_each(|n| {
            if *n < 0 {
                return Ok(());
            }
            seq.serialize_element(n)
        })?;
        // a last note
        seq.end()
    }
}

/// Two statements and no `?`.
struct Plain(i32);
impl Serialize for Plain {
    #[inline]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let doubled = self.0 * 2;
        // the answer
        serializer.serialize_i32(doubled) // here
    }
}

/// An error that a check in `serialize` makes.
struct Even(i32);
impl Serialize for Even {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0 % 2 != 0 {
            return Err(serde::ser::Error::custom(format_args!("{} is odd", self.0)));
        }
        self.0.serialize(s)
    }
}

/// A list of anything, or one of it.
fn one_or_many<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct V<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("one or many")
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Vec<T>, E> {
            T::deserialize(v.into_deserializer()).map(|one| vec![one])
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Vec<T>, E> {
            T::deserialize(v.into_deserializer()).map(|one| vec![one])
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Vec<T>, E> {
            let one = T::deserialize(v.into_deserializer())?;
            Ok(vec![one])
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::new();
            while let Some(one) = seq.next_element()? {
                out.push(one);
            }
            Ok(out)
        }
    }
    d.deserialize_any(V(PhantomData))
}

/// `impl Trait` as the parameter.
struct Flag(bool);
impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let n: u8 = Deserialize::deserialize(d)?;
        match n {
            0 => Ok(Flag(false)),
            1 => Ok(Flag(true)),
            _ => Err(D::Error::invalid_value(
                serde::de::Unexpected::Unsigned(n.into()),
                &"0 or 1",
            )),
        }
    }
}
use serde::de::Error as _;

/// Two levels by a seed.
struct Depth(usize);
impl<'de> DeserializeSeed<'de> for Depth {
    type Value = usize;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<usize, D::Error> {
        struct V(usize);
        impl<'de> Visitor<'de> for V {
            type Value = usize;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "nested arrays at {}", self.0)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<usize, A::Error> {
                let mut deepest = self.0;
                while let Some(depth) = seq.next_element_seed(Depth(self.0 + 1))? {
                    deepest = deepest.max(depth);
                }
                Ok(deepest)
            }
        }
        d.deserialize_seq(V(self.0))
    }
}
struct Nested(usize);
impl<'de> Deserialize<'de> for Nested {
    fn deserialize<D>(d: D) -> Result<Nested, D::Error>
    where
        D: Deserializer<'de>,
    {
        DeserializeSeed::deserialize(Depth(1), d).map(Nested)
    }
}

/// A deserializer of its own: a query string.
struct Query<'a>(std::str::Split<'a, char>, Option<&'a str>);
impl<'a> Query<'a> {
    fn new(text: &'a str) -> Self {
        Query(text.split('&'), None)
    }
}
impl<'de, 'a> Deserializer<'de> for Query<'a> {
    type Error = PlainError;
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(self)
    }
    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}
impl<'de, 'a> MapAccess<'de> for Query<'a> {
    type Error = PlainError;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some(pair) = self.0.next().filter(|pair| !pair.is_empty()) else {
            return Ok(None);
        };
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| Self::Error::custom("no `=`"))?;
        self.1 = Some(value);
        seed.deserialize(key.into_deserializer()).map(Some)
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self
            .1
            .take()
            .ok_or_else(|| Self::Error::custom("no value"))?;
        seed.deserialize(value.into_deserializer())
    }
}
fn query<T: DeserializeOwned>(text: &str) -> Result<T, PlainError> {
    T::deserialize(Query::new(text))
}

#[derive(Debug, Deserialize)]
struct Search {
    q: String,
    #[serde(default)]
    sort: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Borrowed<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow, default)]
    other: Cow<'a, str>,
}

mod secs {
    use serde::{self, Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        u64::deserialize(d).map(Duration::from_secs)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Mixed {
    #[serde(deserialize_with = "one_or_many")]
    names: Vec<String>,
    #[serde(deserialize_with = "one_or_many", default)]
    nums: Vec<i32>,
    #[serde(with = "secs")]
    wait: std::time::Duration,
    #[serde(
        serialize_with = "secs::serialize",
        deserialize_with = "secs::deserialize",
        default
    )]
    idle: std::time::Duration,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Wait {
        #[serde(with = "secs")]
        for_: std::time::Duration,
    },
    Stop,
}

fn main() {
    println!(
        "{:?} {:?}",
        Byte::deserialize(&[7, 8]),
        Byte::deserialize(&[])
    );
    for v in [
        Early(None),
        Early(Some(vec![])),
        Early(Some(vec![1, -2, 3])),
    ] {
        println!("{}", serde_json::to_string(&v).unwrap());
    }
    println!(
        "{} {}",
        serde_json::to_string(&Plain(4)).unwrap(),
        serde_json::to_string(&Even(4)).unwrap()
    );
    for text in ["0", "1", "2", "-1", "true"] {
        println!("{:?}", serde_json::from_str::<Flag>(text).map(|f| f.0).ok());
    }
    for text in ["[]", "[[],[[]]]", "[1]", "3"] {
        println!(
            "{:?}",
            serde_json::from_str::<Nested>(text).map(|f| f.0).ok()
        );
    }
    println!(
        "{:?}",
        query::<Search>("q=a&sort=up").map(|s| (s.q, s.sort)).ok()
    );
    println!("{:?}", query::<Search>("q=a").map(|s| (s.q, s.sort)).ok());
    println!("{}", query::<Search>("q").unwrap_err());
    println!("{}", query::<Search>("sort=a").unwrap_err());
    let mut all: Vec<(String, String)> = query::<HashMap<String, String>>("b=1&a=2")
        .unwrap()
        .into_iter()
        .collect();
    all.sort();
    println!("{all:?}");
    let text = r#"{"name":"a\"b"}"#;
    let b: Borrowed = serde_json::from_str(text).unwrap();
    println!("{b:?} {}", serde_json::to_string(&b).unwrap());
    for text in [
        r#"{"names":"a","wait":3}"#,
        r#"{"names":["a","b"],"nums":5,"wait":3,"idle":9}"#,
        r#"{"names":["a","b"],"nums":[5,-6],"wait":3}"#,
        r#"{"names":[1],"wait":3}"#,
        r#"{"names":[],"nums":"x","wait":3}"#,
        r#"{"names":[],"wait":-3}"#,
        r#"{"names":[]}"#,
        r#"{"names":[],"nums":5000000000,"wait":3}"#,
    ] {
        match serde_json::from_str::<Mixed>(text) {
            Ok(v) => println!(
                "{} {} {}",
                v.names.len(),
                v.nums.len(),
                serde_json::to_string(&v).unwrap()
            ),
            Err(_) => println!("error"),
        }
    }
    for text in [
        r#"{"kind":"wait","for_":2}"#,
        r#"{"kind":"stop"}"#,
        r#"{"kind":"wait"}"#,
    ] {
        println!("{:?}", serde_json::from_str::<Event>(text).ok());
    }
}
