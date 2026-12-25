# rs_maud

The API of the Rust crate `maud` 0.27, for programs made by `shibac import`.

shiba has no macros, so the importer writes each `html!` as the calls it stands for:

```shiba
use rs_maud::Markup

fn greeting(name: &str) -> Markup {
    let mut markup = String::new()
    markup.push_str("<p>Hi, ")
    (&&rs_maud::splice(name)).put(&mut markup)
    markup.push_str("</p>")
    rs_maud::PreEscaped(markup)
}

fn main() {
    // <p>Hi, &lt;b&gt;</p>
    println("{}", greeting("<b>").into_string())
}
```

`splice(&value)` adds a value by its `Render`, or by its `Display` if it has none,
and escapes it. The `&&` is what puts `Render` first. `PreEscaped` goes in as it is.
Implement `Render` for a type of your own to choose its HTML.

The package has `Render`, `PreEscaped`, `Markup`, `DOCTYPE`, `Escaper` and `display`.
The HTML is the same as in Rust, byte for byte.

Left out: `Render` for `fmt::Arguments`, and the responses for `axum`, `actix-web`,
`rocket` and other servers. Give those `markup.into_string()` with the type
`text/html; charset=utf-8`.
