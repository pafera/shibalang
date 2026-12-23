//! The tree generators' scratch-crate `lib.rs` (deps `html2text = "=0.16.7"`,
//! `html5ever = "=0.38.0"`, `markup5ever = "=0.38.0"`, `tendril = "=0.5.1"`). `rcdom.rs` beside it
//! is a verbatim copy of html2text's private `src/markup5ever_rcdom.rs` (its `NodeData` is
//! not exported); every parse is checked against html2text's own `as_dom_string`.
//! Shared by the tree generators: the html2text 0.16.7 parse, the dump, FNV, Lcg.
pub mod rcdom;
use rcdom::{Handle, NodeData, RcDom};
use html5ever::tendril::TendrilSink;
use html5ever::interface::QuirksMode;
use markup5ever::ns;

pub struct Lcg(pub u64);
impl Lcg {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// JSON string: `\\`, `"`, controls < 0x20 as \u00xx; all else raw.
pub fn esc(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// (sorted html5lib dump, hash of "q<n>\n" + dump with attributes in DOM order).
pub fn parse_dump(input: &[u8]) -> (String, String) {
    // html2text's own parse (lib.rs:2950-2962) with a copy of its private rcdom module;
    // checked against html2text's public `as_dom_string`.
    let opts = html5ever::ParseOpts {
        tree_builder: html5ever::tree_builder::TreeBuilderOpts { scripting_enabled: false, ..Default::default() },
        ..Default::default()
    };
    let mut r = input;
    let dom = html5ever::parse_document(RcDom::default(), opts).from_utf8().read_from(&mut r).unwrap();
    let real = html2text::config::plain().parse_html(input).unwrap();
    assert_eq!(dom.as_dom_string(), real.as_dom_string(), "rcdom copy differs from html2text");
    assert_eq!(dom.quirks_mode.get(), real.quirks_mode.get());
    let q = match dom.quirks_mode.get() {
        QuirksMode::NoQuirks => 0,
        QuirksMode::LimitedQuirks => 1,
        QuirksMode::Quirks => 2,
    };
    let mut sorted = String::new();
    let mut raw = format!("q{q}\n");
    for c in dom.document.children.borrow().iter() {
        dump(c, 0, true, &mut sorted);
        dump(c, 0, false, &mut raw);
    }
    (sorted, fnv(&raw))
}

fn line(out: &mut String, depth: usize, s: &str) {
    out.push('|');
    for _ in 0..(1 + 2 * depth) {
        out.push(' ');
    }
    out.push_str(s);
    out.push('\n');
}

pub fn dump(h: &Handle, depth: usize, sort: bool, out: &mut String) {
    match &h.data {
        NodeData::Document => line(out, depth, "#document"),
        NodeData::Doctype { name, public_id, system_id } => {
            if public_id.is_empty() && system_id.is_empty() {
                line(out, depth, &format!("<!DOCTYPE {}>", name));
            } else {
                line(out, depth, &format!("<!DOCTYPE {} \"{}\" \"{}\">", name, public_id, system_id));
            }
        }
        NodeData::Text { contents } => line(out, depth, &format!("\"{}\"", contents.borrow())),
        NodeData::Comment { contents } => line(out, depth, &format!("<!-- {} -->", contents)),
        NodeData::ProcessingInstruction { target, contents } => line(out, depth, &format!("<?{} {}>", target, contents)),
        NodeData::Element { name, attrs, template_contents, .. } => {
            let pre = if name.ns == ns!(svg) {
                "svg "
            } else if name.ns == ns!(mathml) {
                "math "
            } else {
                ""
            };
            line(out, depth, &format!("<{pre}{}>", name.local));
            let mut a: Vec<String> = attrs
                .borrow()
                .iter()
                .map(|at| {
                    let p = if at.name.ns == ns!(xlink) {
                        "xlink "
                    } else if at.name.ns == ns!(xml) {
                        "xml "
                    } else if at.name.ns == ns!(xmlns) {
                        "xmlns "
                    } else {
                        ""
                    };
                    format!("{p}{}=\"{}\"", at.name.local, at.value)
                })
                .collect();
            if sort {
                a.sort();
            }
            for s in &a {
                line(out, depth + 1, s);
            }
            if let Some(t) = template_contents.borrow().as_ref() {
                line(out, depth + 1, "content");
                for c in t.children.borrow().iter() {
                    dump(c, depth + 2, sort, out);
                }
            }
        }
    }
    for c in h.children.borrow().iter() {
        dump(c, depth + 1, sort, out);
    }
}
