//! Types of other crates by other ways than their own path, and names that are taken.
use base::ids::{Both, Ids};
use chrono::prelude::*;
use specta::{Type, TypeCollection};
use specta_typescript::Typescript;
use url::Url;

type Days = [Option<NaiveDate>; 2];
type Texts = Vec<String>;
type Some<T = uuid::Uuid, U = T> = Vec<(T, Option<U>)>;
type Plain<T = u8> = Vec<T>;

#[derive(Type)]
struct Held<T, U = Url> {
    one: T,
    other: U,
}

#[derive(Type)]
struct Ways {
    ids: Ids,
    named: base::ids::Named<u8>,
    both: Both,
    days: Days,
    at: DateTime<Utc>,
    given: base::Uuid,
    given_at: Option<base::DateTime<base::Utc>>,
    link: Url,
    texts: Texts,
    out: <u8 as Tr>::Out,
    outs: Vec<<u8 as Tr>::Out>,
    some: Some,
    some_more: Some<u8>,
    plain: Plain,
    held: Held<i32>,
}

trait Tr {
    type Out;
}

impl Tr for u8 {
    type Out = i16;
}

fn own(types: &mut TypeCollection) {
    #[derive(Type)]
    struct Url {
        host: String,
    }
    #[derive(Type)]
    struct Link {
        to: Url,
        more: Vec<Url>,
    }
    types.register::<Link>();
}

#[derive(Type)]
struct Of<Url> {
    inner: Url,
}

fn main() {
    let mut types = TypeCollection::default();
    types.register::<Ways>().register::<Of<i32>>();
    own(&mut types);
    println!("{}", Typescript::default().export(&types).unwrap());
}
