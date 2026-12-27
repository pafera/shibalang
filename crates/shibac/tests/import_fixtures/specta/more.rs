use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(specta::Type)]
#[specta(rename_all = "camelCase")]
pub struct Camel { one_two: i32, x2_y: i32, a1b2_c3: i32, _lead: i32 }
#[derive(specta::Type)]
#[specta(rename_all = "PascalCase")]
pub struct Pascal { one_two: i32, x2_y: i32, a1b2_c3: i32, _lead: i32 }
#[derive(specta::Type)]
#[specta(rename_all = "snake_case")]
pub struct Snake { one_two: i32, x2_y: i32, a1b2_c3: i32, _lead: i32 }
#[derive(specta::Type)]
#[specta(rename_all = "SCREAMING-KEBAB-CASE")]
pub struct Screaming { one_two: i32, x2_y: i32, a1b2_c3: i32, _lead: i32 }
#[derive(specta::Type)]
#[specta(rename_all = "lowercase")]
pub struct Lower { one_two: i32, x2_y: i32, a1b2_c3: i32, _lead: i32 }
#[derive(specta::Type)]
#[specta(rename_all = "UPPERCASE")]
pub enum Upper { OneTwo, Http2Server, HTTPServer, A1, Step2 }

#[derive(specta::Type)]
pub struct Cases(Camel, Pascal, Snake, Screaming, Lower, Upper, Words);

/// Written with a path.
#[derive(Serialize, Deserialize, specta::Type)]
pub struct Spelled {
    /**
     * A block
     */
    block: std::option::Option<std::vec::Vec<std::string::String>>,
    #[doc = "One"]
    #[doc = "Two"]
    two: super::Point<super::Newtype>,
    #[specta(type = Option<super::Unit>, optional)]
    other: i32,
    #[serde(with = "text")]
    #[specta(type = String)]
    texts: i32,
}

mod text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &i32, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&value.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<i32, D::Error> {
        let text = String::deserialize(from)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(specta::Type)]
pub struct BadKey {
    all: HashMap<super::Unit, i32>,
}

#[derive(specta::Type)]
pub struct BoolKey(HashMap<bool, i32>);

#[derive(specta::Type)]
#[specta(tag = "t")]
pub enum BadTag {
    A(i32, String),
    B(String),
}

#[derive(specta::Type)]
#[specta(tag = "t")]
pub enum TaggedTuple {
    A(super::Pair),
}

#[derive(specta::Type)]
#[specta(rename_all = "PascalCase")]
pub enum Words {
    #[specta(rename_all = "SCREAMING_SNAKE_CASE")]
    HTTPServer { one_two: i32, x2y: i32 },
    A1b2C3,
}

#[derive(specta::Type)]
pub enum AllSkipped {
    #[specta(skip)]
    A,
}

#[derive(specta::Type)]
#[specta(rename = "interface")]
pub struct Face {
    a: i32,
}

pub mod one {
    #[derive(Clone, specta::Type)]
    pub struct Same(i32);
}

pub mod two {
    use specta::Type;
    #[derive(Clone, Type)]
    pub struct Same(String);
}

#[derive(specta::Type)]
pub struct AnyKey<K> {
    all: HashMap<K, i32>,
}
