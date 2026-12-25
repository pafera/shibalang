# rs_maud

HTML templates with the API of the Rust crate `maud` 0.27, for programs made by
`shibac import`.

`shibac import` writes each `html!` as the code it stands for:

```shiba
use maud::Markup    // this package, by the crate's name

fn greet(name: &str) -> Markup {    // html! { p.hello { "Hi, " (name) } }
    let mut out = String::with_capacity(26)
    out.push_str(r#"<p class="hello">Hi, "#)
    maud::splice(&name).put(&mut out)
    out.push_str("</p>")
    maud::PreEscaped(out)
}
```

It has `Markup`, `PreEscaped`, `Render`, `Escaper`, `display` and `DOCTYPE`. `splice` stands
for a value in parentheses: it is written by its `Render`, or else by its `Display`, escaped.

A handler of [`rs_axum`](../rs_axum/README.md) can return `Markup`. That impl is in `rs_axum`,
so this package needs no other.

Left out, so a use of one does not compile: `Render` for `fmt::Arguments`, which is no value in
shiba (`(format_args!(..))` in an `html!` becomes `format`), and the parts for web servers other
than `axum`.
