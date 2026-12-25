use crate::prelude::*;
use crate::t;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Not the one of `std`.
#[derive(Debug)]
struct String(&'static str);

struct Card<T> {
    head: &'static str,
    of: T,
    body: Option<Markup>,
}

impl<T: Render> Render for Card<T> {
    fn render(&self) -> Markup {
        html! {
            .card {
                h2 { (self.head) }
                (self.of)
                @if let Some(body) = &self.body { hr; (body) }
            }
        }
    }
}

trait View {
    const NAME: &'static str;
    fn view(&self) -> Markup {
        html! { b { (Self::NAME) } }
    }
}

struct A;
impl View for A {
    const NAME: &'static str = "a&";
}

struct B;
impl View for B {
    const NAME: &'static str = "b";
    fn view(&self) -> Markup {
        html! { (A.view()) i { (Self::NAME) } }
    }
}

fn sum(texts: &[&str]) -> Result<Markup, std::num::ParseIntError> {
    let all: Result<Vec<Markup>, std::num::ParseIntError> = texts
        .iter()
        .map(|text| {
            let n = html! { li { (text.parse::<i32>()? + 1) } };
            Ok(n)
        })
        .collect();
    Ok(html! { ul { @for one in all? { (one) } } })
}

fn rows<'a>(rows: impl Iterator<Item = (&'a str, u8)> + 'a) -> impl Iterator<Item = Markup> + 'a {
    rows.map(move |(name, n)| html! { tr { td { (name) } td { (n) } } })
}

fn status(n: u16) -> (u16, Markup) {
    match n {
        0 => (200, html! { "ok" (n) }),
        _ if n > 5 => return (n, html! { "big" }),
        _ => {
            let label = if n % 2 == 0 { "even" } else { "odd" };
            (n, html! { (label) })
        }
    }
}

fn tree(depth: u32) -> Markup {
    html! {
        li {
            (depth)
            @if depth > 0 {
                ul { @for _ in 0..2 { (tree(depth - 1)) } }
            }
        }
    }
}

pub fn run() {
    t("n1", html! { (Card { head: "h", of: 5, body: Some(html! { "b" (1) }) }) });
    t("n2", html! { (Card { head: "h", of: Card { head: "i", of: "<", body: None }, body: None }) });
    t("n3", html! { (A.view()) (B.view()) });
    t("n4", sum(&["1", "2"]).unwrap());
    println!("{:?} {:?}", sum(&["1", "x"]).map(|m| m.0).is_err(), String("s"));
    t("n5", html! { table { @for row in rows([("a", 1), ("b<", 2)].into_iter()) { (row) } } });
    for n in [0, 3, 4, 9] {
        let (code, body) = status(n);
        t("n6", html! { (code) ":" (body) });
    }
    t("n7", tree(2));
    let map = Mutex::new(BTreeMap::from([("k", vec!["v<", "w"])]));
    t("n8", html! {
        @if let Some(v) = map.lock().unwrap().get("k") { @for x in v { (x) } }
        @match map.lock().unwrap().get("z") { Some(v) => (v.len()), None => "none" }
        @let k = map.lock().unwrap().len();
        (k)
        @for (k, v) in map.lock().unwrap().iter().filter(|(_, v)| v.len() > 1) { (k) "=" (v.join("|")) }
    });
    t("n9", html! {
        (1 // one
        )
        ( /* two */ 2)
        @if true /* yes */ { "y" }
        p /* name */ .a // class
          title="t" // title
        { "p" }
    });
    t("n10", html! { @if (1 > 0) { "paren" } @if !matches!(status(1).0, 2..=5) { "m" } });
    let boxed: Box<dyn Render> = Box::new(html! { "boxed" (1) });
    t("n11", html! { (boxed) (&*boxed) });
    let text: std::string::String = html! { "into" (2) }.into();
    t("n12", text);
    let value = Some("v<");
    let maud = 3;
    t("n13", html! { a title=[value] rel=[value.filter(|v| v.is_empty())] { (maud) } });
    let texts: Vec<_> = ["a", "b"].iter().map(|&x| html! { (x) }.into_string() + "!").collect();
    t("n14", texts.concat());
    let mut page = html! { "start" (1) };
    page.0.push_str(&html! { "more" (2) }.0);
    page = html! { main { (page) } };
    t("n15", page);
    let n = 2;
    let part = loop {
        if n > 1 {
            break html! { "broke" (n) };
        }
    };
    t("n16", part);
    t("n17", (|| -> Option<Markup> { Some(html! { (value?) (None::<i32>?) }) })().unwrap_or(html! { "no" (n) }));
    t("n18", html! { script { "\n  let a = \"x\";\n  // js\n" } style { (PreEscaped("a > b {\n  c: \"d\" }\n")) } });
    t("n19", html! { @let f = |x: i32| html! { u { (x) } }; (f(1)) (f(2)) });
    t("n20", html! { @let x = 5; @let x = x + 1; p.{ "c" (x) } { @let y = x * 2; (y) } });
    t("n21", html! { button type="button" onclick={ "go('" (n) "', \"" ("a\"b") "\")" } { "x" } });
    t("n22", html! { @for (i, x) in ["a", "b", "c"].iter().enumerate() { @if i == 1 { ({ continue; #[allow(unreachable_code)] "" }) } (x) } });
}
