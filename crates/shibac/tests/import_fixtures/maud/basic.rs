use crate::t;
use maud::{html, Markup, PreEscaped, DOCTYPE};

pub fn run() {
    t("b1", html! {});
    t("b2", html! { "text" });
    t("b3", html! { "a" "b" "c" });
    t("b4", html! { "<b>&amp; \"q\" 'a'</b>" });
    t("b5", html! { "line\nbreak\ttab \\ back" });
    t("b6", html! { r#"raw "quoted" \n <x>"# });
    t("b7", html! { "é 日本語 🦊 👩‍👩‍👧 e\u{301} \u{0} \u{7f} \u{200d}" });
    t("b8", html! { "{} {braces} {{double}}" });
    t("b9", html! { p { "x" } });
    t("b10", html! { br; });
    t("b11", html! { br; hr; input; });
    t("b12", html! { p { b { "x" } i { "y" } } });
    t("b13", html! { div { { "a" { "b" } } "c" } });
    t("b14", html! { ; ; "x"; ; });
    t("b15", html! { .a { "x" } });
    t("b16", html! { #i { "x" } });
    t("b17", html! { .a.b.c #i { "x" } });
    t("b18", html! { #i.a .b { "x" } });
    t("b19", html! { p.a #i title="t" .late { "x" } });
    t("b20", html! { p title="t" .z #last data-x="1" { } });
    t("b21", html! { p."sm:w-1/2"."a b" { } });
    t("b22", html! { p # "quoted id" { } });
    t("b23", html! { p."<&>\"" { } });
    t("b24", html! { p.(1 + 1) { } });
    t("b25", html! { p.{ "a" (2) "-c" } { } });
    t("b26", html! { p #(3) { } });
    t("b27", html! { p #{ "id-" (4) } { } });
    t("b28", html! { p.a-b-c.d:e { } });
    t("b29", html! { p.mt-4 .w-1:2 { } });
    t("b30", html! { input type="text" value="a & b" disabled; });
    t("b31", html! { input checked? disabled?; });
    t("b32", html! { a href={ "/x/" (5) "?q=" ("a&b") } { "l" } });
    t("b33", html! { a href=(6) { "l" } });
    t("b34", html! { x-el data-foo-bar="1" aria-label="l" { } });
    t("b35", html! { svg:rect xml:lang="en" xlink:href="#a" { } });
    t("b36", html! { div "@click"="go()" "x.y"="1" ":bind"="z" "data-1"="2" { } });
    t("b37", html! { div x-on:click="open = !open" hx-on:htmx:after="f(\"x\")" { } });
    t("b38", html! { div hx-on--after="x" { } });
    t("b39", html! { h1 { "1" } h2 { "2" } });
    t("b40", html! { input type="checkbox" for="x" r#type="y"; });
    t("b41", html! { div data-2x="1" col-3="c" { } });
    t("b42", html! { p title="" class="own" id="own" { } });
    t("b43", html! { p.a class="second" { } });
    let on = true;
    let off = false;
    t("b44", html! { p.a[on].b[off].c { } });
    t("b45", html! { p.a[off].b[on] { } });
    t("b46", html! { p.b[on].a { } });
    t("b47", html! { p."x y"[on].(7)[off].{ "z" (8) }[on] { } });
    t("b48", html! { input disabled[on] checked[off] readonly?[on]; });
    t("b49", html! { input disabled[1 < 2 && on] hidden[!on || off]; });
    let some = Some("a<b");
    let none: Option<&str> = None;
    t("b50", html! { p title=[some] alt=[none] { } });
    t("b51", html! { p title=[Some(9)] alt=[some.map(|s| s.len())] { } });
    t("b52", html! { p title=[&some] alt=[none.or(Some("z"))] { } });
    t("b53", html! {
        (DOCTYPE)
        html lang="en" {
            head { meta charset="utf-8"; title { "T" } link rel="stylesheet" href="/a.css"; }
            body.dark #top {
                // a comment
                p { "one" } // after it
                /* a block
                   comment */
                p { "two" }
                /* // both */
                script { (PreEscaped("if (a < b && c) { alert(\"x\") }")) }
            }
            // at the end
        }
    });
    t("b54", html! { "a" /* in */ "b" // x
        "c" });
    t("b55", html! { textarea { "\n  keep  \n" } });
    t("b56", html! { p { true } p { false } });
    t("b57", html!("parens" p { "x" }));
    t("b58", html!["brackets" br;]);
    t("b59", maud::html! { p { "full path" } });
    t("b60", ::maud::html! { p { "global path" } });
    t("b61", tail());
    t("b62", early(3).unwrap_or_default());
    t("b63", early(0).unwrap_or_default());
    t("b64", text());
    t("b65", static_only());
    t("b66", format!("{}|{}", html! { "a" (1) }.into_string(), html! { "b" }.into_string()));
    let list = vec![html! { "a" (1) }, html! { "b" }, html! {}];
    t("b67", html! { @for one in &list { li { (one) } } });
    t("b68", html! { "#hash\"# end" a href="#x" {} });
    t("b69", html! { div class={ "a" @if on { " b" } @else { " c" } } { } });
    t("b70", html! { div style={ @for i in 0..3 { "p" (i) ";" } } { } });
    t("b71", html! { r#for r#type="x" { } });
    t("b72", html! { p title=((1, 2).0) { } });
    t("b73", html! { p.a.(9)[on] #{ "x" "y" } { } });
    assert_eq!(html! { p { (1) } }.into_string(), "<p>1</p>");
    let size = html! { "abc" }.into_string().len();
    t("b74", html! { (size) });
    let r = html! { p { (size) } }.0.replace("<", "[");
    t("b75", r);
    t("b76", match html! { (size) }.into_string().as_str() {
        "3" => html! { "three" },
        _ => html! { "other" (size) },
    });
    t("b77", if html! { (size) }.into_string() == "3" { "yes" } else { "no" });
    t("b78", html! { ("literal <in> \"splice\"") ('<') });
}

fn tail() -> Markup {
    let out = "mine";
    let html = 1;
    html! {
        p { (out) (html) }
    }
}

fn early(n: i32) -> Option<Markup> {
    if n == 0 {
        return Some(html! { "zero" (n) });
    }
    Some(html! { "more" })
}

fn text() -> String {
    let n = 4;
    html! { b { (n) } }.into_string()
}

fn static_only() -> String {
    html! { b { "s\"" } }.into_string()
}
