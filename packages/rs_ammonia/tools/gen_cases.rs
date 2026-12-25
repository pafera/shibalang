//! Writes `fixtures/cases.txt`: HTML, and what ammonia 4.2.7 makes of it with each of the
//! settings in `src/tests.shiba`. Run it in a Cargo project with `ammonia = "=4.2.7"`, with
//! the old file as input: `cargo run < cases.txt > new.txt`.
use ammonia::{Builder, Url, UrlRelative};
use std::io::Read;

const TAGS: [&str; 24] = [
    "svg", "math", "mi", "mtext", "annotation-xml", "foreignObject", "title", "animate", "set", "style", "iframe", "noscript",
    "textarea", "xmp", "select", "option", "selectedcontent", "template", "form", "input", "source", "mglyph", "desc", "plaintext",
];
const ATTRIBUTES: [&str; 12] = ["href", "src", "srcset", "id", "class", "attributeName", "values", "from", "to", "encoding", "title", "action"];

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r").replace('\0', "\\0").replace('\t', "\\t")
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(if c != '\\' {
            c
        } else {
            match chars.next().unwrap() {
                'n' => '\n',
                'r' => '\r',
                '0' => '\0',
                't' => '\t',
                c => c,
            }
        });
    }
    out
}

fn main() {
    let mut wide = Builder::default();
    wide.rm_clean_content_tags(&["style"]).add_tags(&TAGS).add_generic_attributes(&ATTRIBUTES).strip_comments(false);
    let mut strict = Builder::default();
    strict
        .add_tags(&["svg", "animate", "set"])
        .add_generic_attributes(&["attributeName", "values", "from", "to", "id", "srcset"])
        .url_schemes(["https"].into())
        .url_relative(UrlRelative::RewriteWithBase(Url::parse("https://base.org/a/b").unwrap()))
        .link_rel(None)
        .id_prefix(Some("my-"))
        .add_allowed_classes("p", &["a"]);
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    for input in text.lines().step_by(4) {
        let html = unescape(input);
        println!("{input}");
        for builder in [&Builder::default(), &wide, &strict] {
            println!("{}", escape(&builder.clean(&html).to_string()));
        }
    }
}
