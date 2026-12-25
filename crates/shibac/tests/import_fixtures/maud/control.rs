use crate::prelude::*;
use crate::t;

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Dot,
    Round(u32),
    Box { w: u32, h: u32 },
    Named(String),
}

struct Point {
    x: i32,
}

fn shapes() -> Vec<Shape> {
    vec![
        Shape::Dot,
        Shape::Round(3),
        Shape::Round(30),
        Shape::Box { w: 2, h: 5 },
        Shape::Named("<n>".into()),
    ]
}

pub fn run() {
    for n in 0..4 {
        t("c1", html! { @if n == 1 { "one" } });
        t("c2", html! { @if n == 1 { "one" } @else { "not" } });
        t("c3", html! { @if n == 1 { "one" } @else if n == 2 { b { "two" } } @else { "not" } });
        t("c4", html! { @if n > 0 && n < 3 { (n) } @else if n > 2 { ">" } });
    }
    let some = Some(5);
    let none: Option<i32> = None;
    t("c5", html! { @if let Some(x) = some { (x) } @else { "none" } });
    t("c6", html! { @if let Some(x) = none { (x) } @else { "none" } });
    t("c7", html! { @if let Some(x) = none { (x) } @else if let Some(y) = some { "y" (y) } });
    t("c8", html! { @if let Some(x) = some && x > 3 { "chain" (x) } });
    t("c9", html! { @if let Some(x) = some && let Some(y) = none && x > y { "no" } @else { "else" } });
    t("c10", html! { @if let Shape::Round(1..=9) | Shape::Dot = shapes()[1] { "small" } });
    t("c11", html! { @for i in 0..4 { li { (i) } } });
    t("c12", html! { ul { @for s in &shapes() { li { (format!("{s:?}")) } } } });
    t("c13", html! { @for (i, c) in "a<b".chars().enumerate() { (i) "=" (c) @if i < 2 { ", " } } });
    t("c14", html! { @for Point { x } in [Point { x: 1 }, Point { x: 2 }] { (x) } });
    let mut n = 0;
    t("c15", html! { @while n < 3 { (n) ({ n += 1; "" }) } });
    let mut stack = vec![1, 2, 3];
    t("c16", html! { @while let Some(top) = stack.pop() { (top) "." } });
    for s in shapes() {
        t("c17", html! {
            @match s {
                Shape::Dot => "dot",
                Shape::Round(r) if r > 10 => { "big" (r) }
                Shape::Round(r) => { "small" (r) },
                Shape::Box { w, h } => p.b title=(w) { (h) },
                Shape::Named(ref n) => (n),
            }
        });
        t("c18", html! {
            @match &s {
                Shape::Dot | Shape::Box { .. } => {},
                Shape::Named(n) if n.is_empty() => br;
                Shape::Named(n) => {
                    @let up = n.to_uppercase();
                    (up)
                    @if up.len() > 2 { "!" }
                }
                other => @if other == &Shape::Round(3) { "three" } @else { "more" }
            }
        });
        t("c19", html! { @match s { Shape::Dot => @let z = 4;, _ => ; } });
        t("c20", html! { @match &s { Shape::Round(r) => @match r { 3 => "3", _ => "n" }, _ => @for i in 0..2 { (i) } } });
    }
    t("c21", html! { @let a = 1; (a) });
    t("c22", html! { @let a = 1; { @let a = 2; (a) } (a) });
    t("c23", html! { @let a = 1; p { @let a = 2; (a) } (a) });
    t("c24", html! { p { @let a = 7; } (a) }
        .into_string());
    t("c25", html! { @let (a, b): (i64, &str) = (1, "x"); (a) (b) });
    t("c26", html! { @let Some(a) = some else { return }; (a) });
    t("c27", html! { @let inner = html! { b { "i" } }; (inner) (inner) });
    t("c28", html! { @let mut v = vec![3, 1, 2]; @let _ = v.sort(); @for x in &v { (x) } });
    t("c29", html! { @if (Point { x: 1 }).x == 1 { "p" } });
    t("c30", html! { @if true { @if false { "a" } @else { "b" } } "c" });
    t("c31", html! { p title={ @match some { Some(1) => "one", Some(x) => { "n" (x) }, None => "" } } { } });
    t("c32", html! { p.{ @if some.is_some() { "s" } "x" } #{ @let k = 5; "k" (k) } { } });
    t("c33", html! { p title=@if some.is_some() { "s" } @else { "n" } { } });
    t("c34", html! { p.@if n > 1 { "many" } { } });
    t("c35", html! { input disabled[Point { x: 1 }.x == 1] title=[Some(Point { x: 3 }.x)]; });
    t("c36", html! { @for x in (Point { x: 3 }.x)..5 { (x) } });
    t("c37", html! { @for row in [[1, 2], [3, 4]].iter() { tr { @for cell in row { td { (cell) } } } } });
    t("c38", html! { @let a = 1; @if a == 1 { @let a = 5; (a) } (a) });
    t("c39", html! {
        // before the if
        @if n == 3 {
            // in it
            "x"
            // after x
        } @else {
            // nothing
        }
        // before the match
        @match n {
            // an arm
            3 => "three", // it is
            _ => "other",
        }
    });
    'outer: for i in 0..5 {
        for j in 0..3 {
            t("c40", html! { (i) (if j == 1 { continue 'outer } else { j }) @if i == 2 { (if j == 0 { break 'outer } else { 0 }) } });
        }
    }
    t("c41", html! { @for (k, v) in [("a", Some(1)), ("b", None)] { (k) @if let Some(v) = v { ":" (v) } ";" } });
    t("c42", pages(3));
}

fn pages(n: usize) -> Markup {
    html! {
        @for p in 1..=n {
            @let current = p == 2;
            a.page.current[current] href={ "?p=" (p) } aria-current=[current.then_some("page")] { (p) }
        }
    }
}
