use crate::t;
use maud::{display, html, Escaper, Markup, PreEscaped, Render};
use std::borrow::Cow;
use std::fmt::{self, Display, Write as _};
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

struct Shown(i32);
impl Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<shown {}>", self.0)
    }
}

struct Both;
impl Display for Both {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("display")
    }
}
impl Render for Both {
    fn render(&self) -> Markup {
        html! { i { "render" } }
    }
}

struct To<'a>(&'a str);
impl Render for To<'_> {
    fn render_to(&self, buffer: &mut String) {
        buffer.push_str("<to>");
        let _ = Escaper::new(buffer).write_str(self.0);
        buffer.push_str("</to>");
    }
}

struct Page<'a> {
    title: &'a str,
    tags: Vec<String>,
    log: &'a Mutex<Vec<String>>,
}

impl Page<'_> {
    fn note(&self, what: &str) -> String {
        self.log.lock().unwrap().push(what.to_string());
        what.to_uppercase()
    }
    fn view(&self) -> Markup {
        html! {
            h1 { (self.title) }
            @for tag in &self.tags { span.tag { (tag) } }
            p.(self.note("class")) #(self.note("id")) title=(self.note("title")) .(self.note("second"))[self.note("cond").len() > 2] {
                (self.note("body"))
            }
        }
    }
    fn try_view(&self, n: &str) -> Result<Markup, std::num::ParseIntError> {
        Ok(html! {
            p { "n=" (n.parse::<i32>()?) }
            p { (self.note(n)) }
        })
    }
}

fn wrap(inner: Markup) -> Markup {
    html! { div.wrap { (inner) } }
}

fn generic<T: Render>(x: T) -> Markup {
    html! { (x) }
}
fn generic_display<T: Display>(x: T) -> Markup {
    html! { (x) }
}
fn implied(x: impl Render, y: &dyn Render, z: Box<dyn Display>) -> Markup {
    html! { (x) (y) (z) }
}

fn early(x: Option<&str>) -> Markup {
    html! {
        "a"
        (match x { Some(x) => x, None => return html! { "early" } })
        "b"
    }
}

pub fn run() {
    let s = String::from("a<b>&\"c\"'");
    t("s1", html! { (s) (&s) (s.as_str()) (&&s) (s[1..]) (&s[..2]) (*s) });
    t("s2", html! { (1i8) (-2i64) (3u128) (usize::MAX) (i128::MIN) });
    t("s3", html! { (1.0) " " (0.1f32) " " (1e21) " " (f64::NAN) " " (-0.0) " " (1.5e-7) " " (f64::INFINITY) });
    t("s4", html! { ('<') ('"') ('é') });
    t("s5", html! { (true) (false) });
    t("s6", html! { (Cow::Borrowed("<c>")) (Cow::<str>::Owned("o&".into())) });
    t("s7", html! { (Box::new("b<")) (Arc::new(s.clone())) (Rc::new(5)) (Box::<str>::from("<")) });
    t("s8", html! { (PreEscaped("<raw>")) (PreEscaped(s.clone())) (PreEscaped(&s)) });
    t("s9", html! { (Shown(1)) (Both) (&Both) (To("x<")) });
    t("s10", html! { (display(Shown(2))) (display("<d>")) (display(Both)) });
    t("s11", html! { (Ipv4Addr::new(127, 0, 0, 1)) });
    t("s12", html! { (format!("<{}>", 5)) (format_args!("<{}>", s)) (format_args!("{s}")) });
    t("s13", html! { (1 + 2 * 3) (!true) (-(4)) (5 as f64 / 2.0) (7 % 4) });
    t("s14", html! { (if s.is_empty() { "e" } else { "full" }) });
    t("s15", html! { (match s.len() { 0 => "zero", 1..=3 => "few", _ => "many" }) });
    t("s16", html! { ({ let x = 5; x * 2 }) });
    t("s17", html! { ((1..4).map(|x| x.to_string()).collect::<Vec<_>>().join("<")) });
    t("s18", html! { (html! { b { "inner" } }) });
    t("s19", html! { (html! { b { (html! { i { (1) } }) } }) (html! { @let q = 3; (q) }) });
    t("s20", html! { (wrap(html! { p { "w" (2) } })) });
    let render = |n: i32| html! { em { (n) } };
    t("s21", html! { (render(1)) (render(2)) });
    t("s22", html! { ([1, 2].iter().map(|n| html! { li { (n) } }.into_string()).collect::<String>()) });
    t("s23", html! { (PreEscaped([1, 2].iter().map(|n| html! { li { (n) } }.into_string()).collect::<String>())) });
    let log = Mutex::new(Vec::new());
    let page = Page { title: "T & t", tags: vec!["<x>".into(), "y".into()], log: &log };
    t("s24", page.view());
    t("s25", log.lock().unwrap().join(","));
    t("s26", match page.try_view("12") { Ok(m) => m.into_string(), Err(e) => e.to_string() });
    t("s27", match page.try_view("zz") { Ok(m) => m.into_string(), Err(e) => e.to_string() });
    t("s28", log.lock().unwrap().join(","));
    t("s29", early(Some("x<")));
    t("s30", early(None));
    t("s31", generic("g<"));
    t("s32", generic(Both));
    t("s33", generic_display(Both));
    t("s34", implied(3, &Both, Box::new("z<")));
    t("s35", html! { (page.log.lock().unwrap().len()) (page.log.lock().unwrap()[0]) (page.log.lock().unwrap().first().unwrap().trim()) });
    t("s36", html! { (s.to_uppercase().trim()) (s.split('<').next().unwrap()) (s.chars().rev().collect::<String>()) });
    let mut count = 0;
    let mut next = || { count += 1; count };
    t("s37", html! { (next()) p title=(next()) data-a=[Some(next())] { (next()) } (next()) });
    t("s38", html! { p.x[next() > 5].y.(next()) #(next()) { } });
    t("s39", Both.render().into_string());
    t("s40", { let mut b = String::from("<"); To("&").render_to(&mut b); b });
    t("s41", String::from(html! { "from" (1) }));
    t("s42", { let mut b = String::new(); write!(Escaper::new(&mut b), "{}<{}", 1, "\"").unwrap(); b });
    t("s43", Markup::default());
    t("s44", format!("{:?} {:?}", PreEscaped("a\"b"), html! { "x" }));
    let copied = PreEscaped("<c>");
    let again = copied;
    t("s45", html! { (copied) (again) });
    let mut m = String::from("mut<");
    t("s46", html! { (&mut m) (m) });
    t("s47", html! { ({ m.push('!'); &m }) (m.len()) });
    let opt: Option<String> = Some("o<".into());
    t("s48", html! { (opt.as_deref().unwrap_or("-")) (opt.clone().unwrap_or_default()) p title=[opt.as_ref()] alt=[&opt] {} p title=[opt] {} });
    let parts: Vec<Markup> = (0..3).map(|i| html! { (i) @if i < 2 { "," } }).collect();
    t("s49", html! { @for p in parts { (p) } });
    let f: Box<dyn Fn(&str) -> Markup> = Box::new(|x| html! { u { (x) } });
    t("s50", html! { (f("a")) (f("<")) });
    t("s51", html! { (&&&5) (*&6) (&Some(7).unwrap()) });
    t("s52", html! { (s.len() as i32 - 20) (s.len() > 3) (s == "x") ((1, 2).1) ([8, 9][1]) });
    t("s53", html! { (std::iter::repeat("ab<").take(3).collect::<String>()) (concat!("a", 1)) (stringify!(x)) });
    let long: String = "x<y&z\"".repeat(1000);
    t("s54", html! { (long) });
    t("s55", html! { p { (s) } p { (&s
        .replace("<", "[")
        // in the middle
        .replace(">", "]")) } });
    t("s56", html! { (1
        + 2
        - 4) });
    t("s57", {
        let out = 1;
        let value = "v";
        html! { (out) (value) p title=[Some(value)] { (format!("{out}")) } }
    });
}
