//! Types whose parameters have defaults, used with a part of their arguments.
use chrono::{DateTime, Utc};
use far::*;
use specta::Type;
use specta_typescript::{export, Typescript};
mod far {
    use chrono::{DateTime as When, Utc as Zone};
    #[derive(specta::Type)]
    pub struct Own(pub u8);
    #[derive(specta::Type)]
    pub enum S0<T, U = std::collections::BTreeMap<String, T>> {
        F0(T),
        F1(Option<U>),
    }
    pub type A0<T = bool> = S0<T>;
    #[derive(specta::Type)]
    pub struct S1<'a, T, U> {
        pub text: &'a str,
        pub f0: T,
        pub f1: Vec<U>,
    }
    pub type A1<'a, T = bool, U = When<Zone>> = S1<'a, T, U>;
    #[derive(specta::Type)]
    pub struct S2<'a, T = bool> {
        pub text: &'a str,
        pub f0: Option<T>,
    }
    pub type A2<'a> = S2<'a>;
    #[derive(specta::Type)]
    pub enum S3<T, U, V = U, W = u8> {
        F0(Vec<T>),
        F1(Vec<U>),
        F2(Vec<V>),
        F3(Option<W>),
    }
    pub type A3<T = Vec<When<Zone>>, U = bool> = S3<T, U>;
    #[derive(specta::Type)]
    pub enum S4<T, U, V = Option<U>, W = U> {
        F0(Option<T>),
        F1(Option<U>),
        F2(Vec<V>),
        F3(W),
    }
    pub type A4<T = bool, U = Vec<When<Zone>>> = S4<T, U>;
    #[derive(specta::Type)]
    pub enum S5<T> {
        F0(T),
    }
    pub type A5<T = When<Zone>> = S5<T>;
    #[derive(specta::Type)]
    pub struct S6<T> {
        pub f0: Option<T>,
    }
    pub type A6<T = bool> = S6<T>;
    #[derive(specta::Type)]
    pub enum S7<'a, const T: usize, U = Vec<When<Zone>>> {
        Text(&'a str),
        F0([u8; T]),
        F1(U),
    }
    pub type A7<'a, const T: usize> = S7<'a, T>;
    #[derive(specta::Type)]
    pub struct S8<T = u8, U = bool, V = Vec<U>, W = (U, u8)> {
        pub f0: T,
        pub f1: U,
        pub f2: V,
        pub f3: Vec<W>,
    }
    pub type A8 = S8;
    #[derive(specta::Type)]
    pub struct S9<T, U, V = Vec<When<Zone>>> {
        pub f0: T,
        pub f1: U,
        pub f2: Option<V>,
    }
    pub type A9<T = Own, U = When<Zone>> = S9<T, U>;
    #[derive(specta::Type)]
    pub struct S10<T, U, V> {
        pub f0: Vec<T>,
        pub f1: U,
        pub f2: V,
    }
    pub type A10<T = bool, U = Own, V = When<Zone>> = S10<T, U, V>;
    #[derive(specta::Type)]
    pub struct S11<T = u8, U = Option<T>> {
        pub f0: Option<T>,
        pub f1: Vec<U>,
    }
    pub type A11 = S11;
    #[derive(specta::Type)]
    pub struct S12<'a, T = bool> {
        pub text: &'a str,
        pub f0: T,
    }
    pub type A12<'a> = S12<'a>;
    #[derive(specta::Type)]
    pub enum S13<const T: usize, U = String, V = bool, W = std::collections::BTreeMap<String, U>> {
        F0([u8; T]),
        F1(U),
        F2(Option<V>),
        F3(W),
    }
    pub type A13<const T: usize> = S13<T>;
}

#[derive(Type)]
struct Use0 {
    a: S0<DateTime<Utc>>,
    #[specta(inline)]
    b: S0<Vec<DateTime<Utc>>>,
    c: Vec<S0<u8, Vec<DateTime<Utc>>>>,
    d: A0,
    #[specta(inline)]
    e: A0,
}

#[derive(Type)]
struct Use1 {
    a: S1<'static, Vec<DateTime<Utc>>, Option<u32>>,
    #[specta(inline)]
    b: S1<'static, Vec<DateTime<Utc>>, Option<u32>>,
    c: Vec<S1<'static, Vec<DateTime<Utc>>, Option<u32>>>,
    d: A1<'static>,
    #[specta(inline)]
    e: A1<'static>,
}

#[derive(Type)]
struct Use2 {
    a: S2<'static, bool>,
    #[specta(inline)]
    b: S2<'static, DateTime<Utc>>,
    c: Vec<S2<'static>>,
    d: A2<'static>,
    #[specta(inline)]
    e: A2<'static>,
}

#[derive(Type)]
struct Use3 {
    a: S3<u8, String>,
    #[specta(inline)]
    b: S3<Option<u32>, Option<u32>, u8>,
    c: Vec<S3<Option<u32>, Option<u32>>>,
    d: A3,
    #[specta(inline)]
    e: A3,
}

#[derive(Type)]
struct Use4 {
    a: S4<Option<u32>, bool, String>,
    #[specta(inline)]
    b: S4<bool, DateTime<Utc>, DateTime<Utc>, u8>,
    c: Vec<S4<DateTime<Utc>, DateTime<Utc>>>,
    d: A4,
    #[specta(inline)]
    e: A4,
}

#[derive(Type)]
struct Use5 {
    a: S5<Vec<DateTime<Utc>>>,
    #[specta(inline)]
    b: S5<Vec<DateTime<Utc>>>,
    c: Vec<S5<DateTime<Utc>>>,
    d: A5,
    #[specta(inline)]
    e: A5,
}

#[derive(Type)]
struct Use6 {
    a: S6<bool>,
    #[specta(inline)]
    b: S6<bool>,
    c: Vec<S6<u8>>,
    d: A6,
    #[specta(inline)]
    e: A6,
}

#[derive(Type)]
struct Use7 {
    a: S7<'static, 2>,
    #[specta(inline)]
    b: S7<'static, 1>,
    c: Vec<S7<'static, 2, String>>,
    d: A7<'static, 2>,
    #[specta(inline)]
    e: A7<'static, 2>,
}

#[derive(Type)]
struct Use8 {
    a: S8<Option<u32>>,
    #[specta(inline)]
    b: S8<u8, Vec<DateTime<Utc>>, String, Option<u32>>,
    c: Vec<S8>,
    d: A8,
    #[specta(inline)]
    e: A8,
}

#[derive(Type)]
struct Use9 {
    a: S9<Vec<DateTime<Utc>>, bool>,
    #[specta(inline)]
    b: S9<Option<u32>, u8, u8>,
    c: Vec<S9<bool, String, DateTime<Utc>>>,
    d: A9,
    #[specta(inline)]
    e: A9,
}

#[derive(Type)]
struct Use10 {
    a: S10<DateTime<Utc>, bool, Option<u32>>,
    #[specta(inline)]
    b: S10<u8, Option<u32>, bool>,
    c: Vec<S10<bool, Option<u32>, u8>>,
    d: A10,
    #[specta(inline)]
    e: A10,
}

#[derive(Type)]
struct Use11 {
    a: S11,
    #[specta(inline)]
    b: S11<Vec<DateTime<Utc>>, DateTime<Utc>>,
    c: Vec<S11>,
    d: A11,
    #[specta(inline)]
    e: A11,
}

#[derive(Type)]
struct Use12 {
    a: S12<'static>,
    #[specta(inline)]
    b: S12<'static>,
    c: Vec<S12<'static>>,
    d: A12<'static>,
    #[specta(inline)]
    e: A12<'static>,
}

#[derive(Type)]
struct Use13 {
    a: S13<1>,
    #[specta(inline)]
    b: S13<1, bool>,
    c: Vec<S13<3>>,
    d: A13<2>,
    #[specta(inline)]
    e: A13<2>,
}

/// A default that must be written out comes after ones that need not.
#[derive(Type)]
struct Three<T = DateTime<Utc>, U = u8, V = Vec<T>> {
    a: T,
    b: U,
    c: V,
}

#[derive(Type)]
struct Page<T = DateTime<Utc>, C = u32, L = Option<T>> {
    items: Vec<T>,
    count: C,
    last: L,
}

#[derive(Type)]
struct Two<T = u8, U = DateTime<Utc>>(T, U);

#[derive(Type)]
struct Hand {
    three: Three,
    #[specta(inline)]
    page: Page,
    two: Two,
    some: Vec<Three<bool>>,
    both: Option<Page<Two>>,
}

fn main() {
    let ts = Typescript::default();
    println!("{}", export::<Hand>(&ts).unwrap());
    println!("{}", export::<Use0>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use1>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use2>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use3>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use4>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use5>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use6>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use7>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use8>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use9>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use10>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use11>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use12>(&ts).unwrap_or_else(|e| e.to_string()));
    println!("{}", export::<Use13>(&ts).unwrap_or_else(|e| e.to_string()));
}
