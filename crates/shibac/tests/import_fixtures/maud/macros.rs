use crate::t;
use maud::{html as markup, Markup};

macro_rules! item {
    ($name:expr) => {
        markup! { li { ($name) } }
    };
    ($name:expr, $($class:ident),+) => {
        markup! { li $(.$class)+ { ($name) } }
    };
}

macro_rules! list {
    ($($x:expr),* $(,)?) => {
        maud::html! { ul { $(li { ($x) })* } }
    };
}

macro_rules! titled {
    ($x:expr) => {{
        let title = $x;
        maud::html! { title title=(title) { (title) } }
    }};
}

macro_rules! block {
    ($($body:tt)*) => { maud::html! { section { $($body)* } } };
}

macro_rules! five {
    () => { 5 };
}

pub fn run() {
    t("m1", item!("a<"));
    t("m2", item!(1 + 2, big, red));
    t("m3", list![1, "b<", 'c']);
    t("m4", titled!("x"));
    let title = "outer";
    t("m5", titled!(title.len()));
    t("m6", block! { p.a { "in" (title) } @if title.len() > 2 { br; } });
    t("m7", markup! { (five!()) p.(five!()) title=(item!(five!()).into_string()) { (item!("n")) } });
    t("m8", markup! { @for x in [five!(), 6] { (x) } });
    let v: Vec<Markup> = vec![markup! { "a" }, item!(2), markup! { (3) }];
    t("m9", markup! { @for x in &v { (x) } });
    println!("{} {:?}", markup! { b { (title) } }.into_string(), markup! { (1) });
    assert!(!markup! { (title) }.into_string().is_empty(), "{}", markup! { "m" }.into_string());
    let o = Some(markup! { (1) });
    if let Some(m) = &o {
        t("m10", markup! { (m) });
    }
    t("m11", if matches!(markup! { (2) }.into_string().as_str(), "2") { "two" } else { "no" });
}
