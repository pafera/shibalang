//! Every form of a type that the derive takes, as TypeScript.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use specta::{Type, TypeCollection};
use specta_typescript::{BigIntExportBehavior, Typescript};
use url::Url;
use uuid::Uuid;

mod more;

/// All that a number may be.
///
/// With *more* than one line, `code` and "quotes" \ back.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
struct Numbers {
    a: i8,
    b: u16,
    c: i32,
    d: f32,
    e: f64,
    /// A big one.
    f: u64,
    h: usize,
    j: std::sync::Arc<u8>,
}

#[derive(Type)]
#[specta(rename_all = "camelCase")]
pub struct Texts<'a> {
    plain_text: String,
    r#type: char,
    borrowed: &'a str,
    maybe_cow: Cow<'a, str>,
    /// Indented
    ///   more
    path: PathBuf,
    #[specta(rename = "with-dash")]
    dashed: Box<str>,
    #[specta(rename = "1st")]
    first: bool,
    ip_v4: std::net::Ipv4Addr,
    http2_url: Url,
    id: Uuid,
    at: DateTime<Utc>,
    days: Vec<NaiveDate>,
    maybe: Option<Arc<DateTime<Utc>>>,
}

#[derive(Serialize, Deserialize, Type)]
struct Lists {
    a: Vec<String>,
    b: [u8; 3],
    c: Vec<Option<String>>,
    d: HashSet<i32>,
    f: Vec<Vec<Unit>>,
    g: Option<Vec<Option<u8>>>,
    h: [Option<u8>; 2],
    i: Vec<(String, i32)>,
    j: Vec<HashMap<String, i32>>,
    k: Option<Option<i32>>,
}

#[derive(Type)]
struct Tuples {
    a: (),
    b: (String,),
    c: (String, i32, Option<Unit>),
    d: ((i32, i32), Vec<(i32, Pair)>),
}

#[derive(Serialize, Deserialize, Type, Clone, Default, PartialEq, Eq, Hash)]
struct Unit;

#[derive(Type)]
struct Odd {
    big: i128,
    set: VecDeque<BTreeSet<bool>>,
    a: std::num::NonZeroU32,
    b: std::sync::atomic::AtomicU64,
    c: std::rc::Rc<std::cell::RefCell<Vec<Unit>>>,
    d: std::sync::RwLock<(Unit, u8)>,
    e: &'static [Unit],
}

#[derive(Serialize, Deserialize, Type)]
struct Empty {}

#[derive(Type)]
#[specta(tag = "kind")]
struct EmptyTagged {}

#[derive(Type)]
struct NoFields();

#[derive(Serialize, Deserialize, Type, Clone)]
struct Newtype(String);

#[derive(Type)]
struct Pair(i32, #[specta(default)] String);

#[derive(Type)]
struct HalfPair(i32, #[specta(skip)] String);

#[derive(Type)]
#[specta(transparent)]
struct Clear {
    inside: Vec<Unit>,
    #[specta(skip)]
    #[specta(skip)]
    other: u8,
}

#[derive(Type)]
#[repr(transparent)]
struct ClearRepr(Newtype);

#[derive(Type)]
struct Maps {
    a: HashMap<String, i32>,
    b: BTreeMap<Plain, Vec<Unit>>,
    c: HashMap<u32, HashMap<String, Option<Newtype>>>,
    d: HashMap<Key, Uuid>,
    e: Option<BTreeMap<Uuid, (u8, u8)>>,
}

#[derive(Type, PartialEq, Eq, Hash)]
#[specta(untagged)]
enum Key { Text(String), Number(i32) }

#[derive(Serialize, Deserialize, Type, Default)]
#[serde(default, rename_all = "SCREAMING_SNAKE_CASE")]
struct Attributes {
    #[serde(default)]
    with_default: i32,
    #[serde(default = "five")]
    with_path: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    if_some: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    if_full: Vec<i32>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    if_full_too: Vec<i32>,
    #[serde(skip)]
    hidden: i32,
    #[serde(skip_serializing)]
    half_hidden: i32,
    #[specta(skip_deserializing)]
    other_half: i32,
    #[specta(optional)]
    maybe: Option<i32>,
    #[specta(type = String)]
    other_type: i32,
    #[specta(type = Vec<Newtype>)]
    other_types: i32,
    #[specta(inline)]
    written_out: Point<Unit>,
    #[specta(rename = "ours")]
    #[serde(rename = "theirs")]
    twice_named: bool,
    #[deprecated]
    old: i32,
    /// Said.
    #[deprecated = "use `new`"]
    older: i32,
    #[deprecated(note = "gone soon")]
    oldest: i32,
    sha256_sum: u8,
    a_b_c: u8,
    x1y2: u8,
}

fn five() -> i32 {
    5
}

#[derive(Serialize, Deserialize, Type)]
struct Flat {
    /// Of the inner one.
    #[serde(flatten)]
    inner: Point<i32>,
    own: String,
    #[serde(flatten)]
    rest: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Type)]
struct OnlyFlat {
    #[serde(flatten)]
    inner: Point<i32>,
}

#[derive(Type)]
struct FlatOf<T> {
    #[specta(flatten)]
    inner: Point<T>,
    #[specta(flatten)]
    other: Shape,
    more: T,
}

#[derive(Serialize, Deserialize, Type, Default)]
struct Point<T> {
    /// Left.
    x: T,
    y: Option<T>,
}

#[derive(Serialize, Deserialize, Type)]
struct Many<K: Eq + std::hash::Hash, V = String>
where
    V: Clone,
{
    all: HashMap<String, V>,
    list: Vec<(K, V)>,
    nested: Vec<Many<K, V>>,
    #[specta(inline)]
    out: Point<V>,
    #[serde(skip)]
    mark: PhantomData<K>,
}

#[derive(Type)]
struct Uses {
    a: Point<String>,
    b: Point<Point<u8>>,
    c: Many<String, Vec<i32>>,
    d: Point<(i32, Option<i32>)>,
    e: Point<Vec<Unit>>,
    f: Pointed,
    g: Vec<Swap<i32, String>>,
    h: Shared<Unit>,
}

type Pointed = Point<Unit>;
type Swap<A, B> = Either<B, A>;
type Shared<T> = Arc<Mutex<T>>;

#[derive(Serialize, Deserialize, Type)]
enum Either<A, B> {
    Left(A),
    Right { other: B, both: (A, B) },
}

#[derive(Serialize, Deserialize, Type)]
#[specta(inline)]
struct Inline<T> {
    only: T,
    list: Vec<T>,
}

#[derive(Type)]
struct UsesInline {
    a: Inline<Unit>,
    b: Option<Inline<Point<i32>>>,
}

#[derive(Type, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[specta(rename_all = "snake_case")]
enum Plain {
    One,
    /// The second.
    TwoWords,
    #[specta(rename = "THREE")]
    Three,
    Step2,
    HTTPServer,
    #[deprecated(note = "no")]
    Old,
}

#[derive(Type)]
#[specta(rename_all = "kebab-case")]
enum External {
    UnitOne,
    Newtype(String),
    Maybe(Option<i32>),
    Tuple(i32, String),
    EmptyTuple(),
    NamedOne {
        some_field: i32,
        #[specta(skip_serializing_if = "Option::is_none")]
        other: Option<String>,
        /// Said.
        said: bool,
    },
    EmptyNamed {},
    #[specta(rename_all = "camelCase")]
    CamelFields { some_field: i32 },
    #[specta(skip)]
    Hidden(i32),
    SkippedInside(#[specta(skip)] i32),
    HalfSkipped(#[specta(skip)] i32, String),
    #[specta(inline)]
    WrittenOut(Point<i32>),
    /// With a comment
    Nested(Box<External>),
}

#[derive(Type)]
#[specta(tag = "type", rename_all = "camelCase")]
enum Shape {
    NoFields,
    /// Round.
    Circle {
        /// From the middle.
        radius_len: f64,
    },
    PointOf(Point<i32>),
    OfUnit(Unit),
    OfEmpty(Empty),
    OfObjects(Objects),
    OfValue(Kept),
    Mapped(HashMap<String, i32>),
}

#[derive(Type)]
#[specta(tag = "t", content = "c")]
enum Adjacent {
    A,
    B(i32),
    C(i32, i32),
    D { x: i32, y_z: Option<i32> },
    #[specta(skip_deserializing)]
    E,
    F(#[specta(skip)] i32),
}

#[derive(Type)]
#[specta(untagged)]
enum Objects {
    None,
    One { a: i32 },
    Other(Point<u8>),
}

#[derive(Type)]
#[specta(tag = "kept")]
struct Kept {
    a: i32,
}

/// One of them.
#[derive(Type)]
#[specta(untagged)]
enum Union {
    Nothing,
    Number(i32),
    Same(i32),
    Text(String),
    /// Object.
    Object { a: i32, #[specta(default)] b: i32 },
    Many(i32, String),
    Ref(Newtype),
}

#[derive(Serialize, Deserialize, Type)]
enum Never {}

#[derive(Type)]
#[specta(tag = "op", rename = "Renamed", rename_all = "PascalCase")]
struct Tagged {
    a_field: i32,
    b2b: i32,
}

/// Old one.
#[derive(Type)]
#[deprecated(note = "Use the *other*")]
struct Old {
    json: serde_json::Value,
    object: serde_json::Map<String, serde_json::Value>,
    time: std::time::Duration,
    range: std::ops::Range<i32>,
}

#[derive(Serialize, Deserialize, Type)]
struct Tree {
    value: i32,
    children: Vec<Tree>,
    parent: Box<Self>,
}

#[cfg(not(any()))]
#[derive(Serialize, Deserialize, Type)]
struct Picked {
    #[cfg(any())]
    gone: i32,
    #[cfg(not(any()))]
    there: i32,
    always: i32,
}

fn all() -> TypeCollection {
    let mut types = TypeCollection::default();
    types
        .register::<Numbers>()
        .register::<Texts>()
        .register::<Lists>()
        .register::<Tuples>()
        .register::<Odd>()
        .register::<EmptyTagged>()
        .register::<NoFields>()
        .register::<HalfPair>()
        .register::<Clear>()
        .register::<ClearRepr>()
        .register::<Maps>()
        .register::<Attributes>()
        .register::<Flat>()
        .register::<OnlyFlat>()
        .register::<FlatOf<Unit>>()
        .register::<Many<String, Newtype>>()
        .register::<Uses>()
        .register::<UsesInline>()
        .register::<External>()
        .register::<Shape>()
        .register::<Union>()
        .register::<Adjacent>()
        .register::<Never>()
        .register::<Tagged>()
        .register::<Old>()
        .register::<Tree>()
        .register::<Picked>()
        .register::<more::Cases>()
        .register::<more::Spelled>();
    types
}

fn show<T: Type>(what: &str) {
    let conf = Typescript::default().bigint(BigIntExportBehavior::BigInt);
    match specta_typescript::inline::<T>(&conf) {
        Ok(text) => println!("{what}: {text}"),
        Err(error) => println!("{what}: error: {error}"),
    }
}

fn main() {
    let ts = Typescript::default()
        .header("/* eslint-disable */")
        .bigint(BigIntExportBehavior::Number);
    match ts.export(&all()) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
    for bigint in [
        BigIntExportBehavior::String,
        BigIntExportBehavior::BigInt,
        BigIntExportBehavior::Fail,
        BigIntExportBehavior::FailWithReason("no"),
    ] {
        match specta_typescript::export::<Numbers>(&Typescript::default().bigint(bigint)) {
            Ok(text) => println!("{text}"),
            Err(error) => println!("error: {error}"),
        }
    }
    show::<Vec<Option<Unit>>>("list");
    show::<Point<Tree>>("point");
    show::<(u64, Vec<(i8, String)>)>("tuple");
    show::<Shape>("shape");
    show::<more::AnyKey<String>>("any key");
    show::<more::BadKey>("bad key");
    show::<more::BadTag>("bad tag");
    show::<more::AllSkipped>("all skipped");
    show::<more::BoolKey>("bool key");
    show::<more::TaggedTuple>("tagged tuple");
    let mut twice = TypeCollection::default();
    twice.register::<more::one::Same>();
    twice.register::<more::two::Same>();
    match ts.export(&twice) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
    match specta_typescript::export::<more::Face>(&ts) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
}
