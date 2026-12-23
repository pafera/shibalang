//! Goldens from the real lopdf 0.42.0 for `packages/pdf` (fixtures/pdf.json, fixtures/pdf/).
//! A bin of a scratch crate (lopdf =0.42.0 default-features=false, flate2 =1.1.9,
//! weezl =0.1.12, serde_json, sha2): `cargo run --release --offline -- <package dir>`.
//! Inputs are small base files plus edit recipes (`["trunc", n]`, `["set", pos, byte]`,
//! `["xor", pos, byte]`, `["ins", pos, hex]`, `["del", pos, len]`) the test replays.
use lopdf::content::{Content, Operation};
use lopdf::xref::XrefEntry;
use lopdf::{dictionary, Dictionary, Document, Error, Object, Stream, StringFormat};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}
fn sha(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn canon_dict(d: &Dictionary, decode: bool) -> String {
    let parts: Vec<String> =
        d.iter().map(|(k, v)| format!("{}={}", hex(k), canon(v, decode))).collect();
    format!("<<{}>>", parts.join(" "))
}

/// The text form of `Object::canonical` in src/tests.shiba; a stream shows the hash of
/// its decoded content (or the error) when `decode`, else of its raw content.
fn canon(o: &Object, decode: bool) -> String {
    match o {
        Object::Null => "null".into(),
        Object::Boolean(b) => format!("{b}"),
        Object::Integer(i) => format!("{i}"),
        Object::Real(r) => format!("r{:08x}", r.to_bits()),
        Object::Name(n) => format!("n({})", hex(n)),
        Object::String(t, StringFormat::Literal) => format!("sL({})", hex(t)),
        Object::String(t, StringFormat::Hexadecimal) => format!("sH({})", hex(t)),
        Object::Array(a) => {
            format!("[{}]", a.iter().map(|x| canon(x, decode)).collect::<Vec<_>>().join(" "))
        }
        Object::Dictionary(d) => canon_dict(d, decode),
        Object::Stream(s) => {
            let tail = if decode {
                match s.decompressed_content() {
                    Ok(d) => sha(&d),
                    Err(e) => format!("ERR:{e}"),
                }
            } else {
                sha(&s.content)
            };
            format!("stream{}#{}", canon_dict(&s.dict, decode), tail)
        }
        Object::Reference(id) => format!("R{}.{}", id.0, id.1),
    }
}

fn ops_text(c: &Content) -> Vec<String> {
    c.operations
        .iter()
        .map(|op: &Operation| {
            let args: Vec<String> = op.operands.iter().map(|o| canon(o, false)).collect();
            format!("{}({})", op.operator, args.join(" "))
        })
        .collect()
}

fn entry_text(e: &XrefEntry) -> String {
    match e {
        XrefEntry::Free => "F".into(),
        XrefEntry::UnusableFree => "U".into(),
        XrefEntry::Normal { offset, generation } => format!("N{offset}.{generation}"),
        XrefEntry::Compressed { container, index } => format!("C{container}.{index}"),
    }
}

fn decode_content(data: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| Content::decode(data)));
    match r {
        Err(_) => json!({"panic": true}),
        Ok(Err(e)) => json!({"err": e.to_string()}),
        Ok(Ok(c)) => json!({"ok": ops_text(&c)}),
    }
}

fn dump(bytes: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| match Document::load_mem(bytes) {
        Err(e) => json!({"err": e.to_string()}),
        Ok(doc) => {
            let objects: Vec<Value> = doc
                .objects
                .iter()
                .map(|(id, o)| json!([format!("{} {}", id.0, id.1), canon(o, true)]))
                .collect();
            let xref: Vec<Value> = doc
                .reference_table
                .entries
                .iter()
                .map(|(id, e)| json!([id, entry_text(e)]))
                .collect();
            let pages = doc.get_pages();
            let page_list: Vec<Value> =
                pages.iter().map(|(n, id)| json!([n, format!("{} {}", id.0, id.1)])).collect();
            let contents: Vec<Value> = pages
                .iter()
                .map(|(n, id)| {
                    let c = doc.get_page_content(*id);
                    match c {
                        Ok(c) => json!([n, sha(&c), decode_content(&c)]),
                        Err(e) => json!([n, format!("ERR:{e}"), Value::Null]),
                    }
                })
                .collect();
            let fonts: Vec<Value> = pages
                .iter()
                .map(|(n, id)| match doc.get_page_fonts(*id) {
                    Ok(f) => json!([n, f.iter().map(|(k, v)| json!([hex(k), canon_dict(v, false)])).collect::<Vec<_>>()]),
                    Err(e) => json!([n, format!("ERR:{e}")]),
                })
                .collect();
            json!({"ok": {
                "version": doc.version,
                "binary_mark": hex(&doc.binary_mark),
                "xref_start": doc.xref_start,
                "max_id": doc.max_id,
                "xref_size": doc.reference_table.size,
                "trailer": canon_dict(&doc.trailer, false),
                "encrypted": doc.is_encrypted(),
                "xref": xref,
                "objects": objects,
                "pages": page_list,
                "contents": contents,
                "fonts": fonts,
            }})
        }
    }));
    match r {
        Ok(v) => v,
        Err(_) => json!({"panic": true}),
    }
}

fn apply(mut b: Vec<u8>, muts: &[Value]) -> Vec<u8> {
    for m in muts {
        let a = m.as_array().unwrap();
        let n = |i: usize| a[i].as_u64().unwrap() as usize;
        match a[0].as_str().unwrap() {
            "trunc" => b.truncate(n(1)),
            "set" => {
                if n(1) < b.len() {
                    b[n(1)] = n(2) as u8
                }
            }
            "xor" => {
                if n(1) < b.len() {
                    b[n(1)] ^= n(2) as u8
                }
            }
            "ins" => {
                let h = unhex(a[2].as_str().unwrap());
                let at = n(1).min(b.len());
                b.splice(at..at, h);
            }
            "del" => {
                let at = n(1).min(b.len());
                let end = (at + n(2)).min(b.len());
                b.drain(at..end);
            }
            _ => unreachable!(),
        }
    }
    b
}

/// A classic PDF built by hand: `objs` are `(number, body)`; offsets are right.
fn build(objs: &[(u32, String)], trailer_extra: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offs = Vec::new();
    for (n, body) in objs {
        offs.push((*n, out.len()));
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let max = objs.iter().map(|o| o.0).max().unwrap();
    let start = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max + 1).as_bytes());
    for n in 1..=max {
        match offs.iter().find(|o| o.0 == n) {
            Some((_, o)) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 00000 f \n"),
        }
    }
    out.extend_from_slice(
        format!("trailer\n<</Size {}/Root 1 0 R{trailer_extra}>>\nstartxref\n{start}\n%%EOF\n", max + 1)
            .as_bytes(),
    );
    out
}

fn stream_obj(dict: &str, data: &str) -> String {
    format!("<<{dict}/Length {}>>\nstream\n{data}\nendstream", data.len())
}

fn simple_pages(content: &str) -> Vec<(u32, String)> {
    vec![
        (1, "<</Type/Catalog/Pages 2 0 R>>".into()),
        (2, "<</Type/Pages/Kids[3 0 R]/Count 1>>".into()),
        (3, "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<</Font<</F1 5 0 R>>>>/Contents 4 0 R>>".into()),
        (4, stream_obj("", content)),
        (5, "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".into()),
    ]
}

fn nest(open: &str, close: &str, n: usize) -> String {
    format!("{}{}", open.repeat(n), close.repeat(n))
}

fn lopdf_docs() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mk = |pages: usize| -> Document {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier"});
        let res = doc.add_object(dictionary! {"Font" => dictionary! {"F1" => font}});
        let mut kids = Vec::new();
        for i in 0..pages {
            let text = format!("BT /F1 12 Tf 72 700 Td (Page {} text {}) Tj ET\n", i + 1, "lorem ipsum ".repeat(20 + i));
            let c = doc.add_object(Stream::new(Dictionary::new(), text.into_bytes()));
            let p = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => c, "Resources" => res,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            kids.push(Object::Reference(p));
        }
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => pages as i64,
        }));
        let cat = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", cat);
        doc
    };
    let mut d = mk(2);
    let mut b = Vec::new();
    d.save_to(&mut b).unwrap();
    out.push(("lopdf_plain".to_string(), b));
    let mut d = mk(3);
    d.compress();
    let mut b = Vec::new();
    d.save_to(&mut b).unwrap();
    out.push(("lopdf_compressed".to_string(), b));
    let mut d = mk(4);
    let mut b = Vec::new();
    d.save_modern(&mut b).unwrap();
    out.push(("lopdf_modern".to_string(), b));
    out
}

fn pseudo_text(rng: &mut Lcg, n: usize) -> Vec<u8> {
    let words = ["the", "quick", "brown", "fox", "jumps", "over", "lazy", "dog", "pdf", "stream", "object", "0", "12", "(", ")", "Tj", "BT", "ET", "\n"];
    let mut s = Vec::new();
    while s.len() < n {
        s.extend_from_slice(words[rng.below(words.len())].as_bytes());
        s.push(b' ');
    }
    s.truncate(n);
    s
}

fn zlib(data: &[u8], level: u32) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn ascii85(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in data.chunks(4) {
        let mut v: u32 = 0;
        for i in 0..4 {
            v = (v << 8) | *chunk.get(i).unwrap_or(&0) as u32;
        }
        if chunk.len() == 4 && v == 0 {
            out.push(b'z');
            continue;
        }
        let mut d = [0u8; 5];
        for i in (0..5).rev() {
            d[i] = (v % 85) as u8 + b'!';
            v /= 85;
        }
        out.extend_from_slice(&d[..chunk.len() + 1]);
    }
    out.extend_from_slice(b"~>");
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a_, b_, c_) = (a as i16, b as i16, c as i16);
    let p = a_ + b_ - c_;
    let (pa, pb, pc) = ((p - a_).abs(), (p - b_).abs(), (p - c_).abs());
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

/// PNG-filter `rows` (each `bpr` bytes), row i with filter `i % 5`.
fn png_encode(rows: &[Vec<u8>], bpp: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let zero = vec![0u8; rows[0].len()];
    for (i, row) in rows.iter().enumerate() {
        let prev = if i == 0 { &zero } else { &rows[i - 1] };
        let f = (i % 5) as u8;
        out.push(f);
        for j in 0..row.len() {
            let a = if j >= bpp { row[j - bpp] } else { 0 };
            let b = prev[j];
            let c = if j >= bpp { prev[j - bpp] } else { 0 };
            let pred = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                _ => paeth(a, b, c),
            };
            out.push(row[j].wrapping_sub(pred));
        }
    }
    out
}

fn stream_case(name: &str, base: Option<&str>, data: &[u8], muts: Vec<Value>, filters: &[&str], parms: Option<Value>) -> (Value, Vec<u8>) {
    let input = apply(data.to_vec(), &muts);
    let mut dict = Dictionary::new();
    if filters.len() == 1 {
        dict.set("Filter", Object::Name(filters[0].as_bytes().to_vec()));
    } else if !filters.is_empty() {
        dict.set("Filter", Object::Array(filters.iter().map(|f| Object::Name(f.as_bytes().to_vec())).collect()));
    }
    if let Some(p) = &parms {
        let mut pd = Dictionary::new();
        for (k, v) in p.as_object().unwrap() {
            pd.set(k.as_str(), Object::Integer(v.as_i64().unwrap()));
        }
        dict.set("DecodeParms", Object::Dictionary(pd));
    }
    let s = Stream::new(dict, input.clone());
    let r = catch_unwind(AssertUnwindSafe(|| s.decompressed_content()));
    let expect = match r {
        Err(_) => json!({"panic": true}),
        Ok(Err(e)) => json!({"err": e.to_string()}),
        Ok(Ok(d)) => json!({"ok": {"len": d.len(), "sha": sha(&d)}}),
    };
    (json!({"name": name, "base": base, "hex": if base.is_none() { Some(hex(data)) } else { None }, "mut": muts, "filters": filters, "parms": parms, "expect": expect}), input)
}

fn error_samples() -> Vec<Value> {
    let list: Vec<(&str, Error)> = vec![
        ("Unimplemented:x", Error::Unimplemented("x")),
        ("ObjectType:Name:Array", Error::ObjectType { expected: "Name", found: "Array" }),
        ("DictType:a:b", Error::DictType { expected: "a", found: "b".into() }),
        ("AlreadyEncrypted", Error::AlreadyEncrypted),
        ("CharacterEncoding", Error::CharacterEncoding),
        ("Parse:InvalidFileHeader", Document::load_mem(b"junk").unwrap_err()),
        ("Xref:Start", Document::load_mem(b"%PDF-1.5\n%%EOF\n").unwrap_err()),
        ("Parse:InvalidContentStream", Content::decode(&format!("{}", "[".repeat(101)).into_bytes()).unwrap_err()),
        ("Decompress:Ascii85", Stream::new(dictionary! {"Filter" => "ASCII85Decode"}, b"!!z~>".to_vec()).decompressed_content().unwrap_err()),
        ("DictKey:k", Error::DictKey("k".into())),
        ("InvalidInlineImage:w", Error::InvalidInlineImage("w".into())),
        ("InvalidOutline:w", Error::InvalidOutline("w".into())),
        ("InvalidStream:w", Error::InvalidStream("w".into())),
        ("InvalidObjectStream:w", Error::InvalidObjectStream("w".into())),
        ("InvalidOffset:5", Error::InvalidOffset(5)),
        ("IO:w", Error::IO(std::io::Error::new(std::io::ErrorKind::Other, "w"))),
        ("NoOutline", Error::NoOutline),
        ("NotEncrypted", Error::NotEncrypted),
        ("InvalidPassword", Error::InvalidPassword),
        ("MissingXrefEntry", Error::MissingXrefEntry),
        ("ObjectNotFound:3:4", Error::ObjectNotFound((3, 4))),
        ("ReferenceCycle:3:4", Error::ReferenceCycle((3, 4))),
        ("PageNumberNotFound:2", Error::PageNumberNotFound(2)),
        ("NumericCast:w", Error::NumericCast("w".into())),
        ("ReferenceLimit", Error::ReferenceLimit),
        ("TextStringDecode", Error::TextStringDecode),
        ("IndirectObject:9", Error::IndirectObject { offset: 9 }),
        ("ObjectIdMismatch", Error::ObjectIdMismatch),
        ("Syntax:w", Error::Syntax("w".into())),
        ("TryFromInt", Error::TryFromInt(u8::try_from(300i32).unwrap_err())),
        ("UnsupportedSecurityHandler", Error::UnsupportedSecurityHandler(vec![1])),
        ("InvalidEncodingDifferenceCode:7", Error::InvalidEncodingDifferenceCode { code: 7 }),
        ("InvalidEncodingDifferenceGlyph:g", Error::InvalidEncodingDifferenceGlyph { name: "g".into() }),
    ];
    list.into_iter().map(|(k, e)| json!([k, e.to_string()])).collect()
}

fn main() {
    let dir = std::env::args().nth(1).expect("package dir");
    let fx = format!("{dir}/fixtures");
    std::fs::create_dir_all(format!("{fx}/pdf")).unwrap();
    std::fs::create_dir_all(format!("{fx}/streams")).unwrap();
    std::panic::set_hook(Box::new(|i| {
        if std::env::var("GEN_DEBUG").is_ok() {
            eprintln!("{i}")
        }
    }));
    let mut rng = Lcg(0x5EED);

    // Bases.
    let mut bases: Vec<(String, Vec<u8>)> = lopdf_docs();
    let cr = format!("{}/.cargo/registry/src", std::env::var("HOME").unwrap());
    let reg = std::fs::read_dir(&cr).unwrap().next().unwrap().unwrap().path();
    for (n, p) in [
        ("lopdf_example", "lopdf-0.34.0/assets/example.pdf"),
        ("lopdf_incremental", "lopdf-0.34.0/assets/Incremental.pdf"),
        ("lopdf_unicode", "lopdf-0.34.0/assets/unicode.pdf"),
        ("zlibrs_paper", "zlib-rs-0.6.7/src/deflate/test-data/paper-100k.pdf"),
    ] {
        bases.push((n.to_string(), std::fs::read(reg.join(p)).unwrap()));
    }
    let text = "BT /F1 12 Tf 72 700 Td (Hello \\(world\\)) Tj ET";
    let mut hand: Vec<(String, Vec<u8>)> = Vec::new();
    hand.push(("hand_basic".into(), build(&simple_pages(text), "")));
    {
        let mut o = simple_pages(text);
        o[3] = (4, format!("<</Length 6 0 R>>\nstream\n{text}\nendstream"));
        o.push((6, format!("{}", text.len())));
        hand.push(("hand_len_indirect".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o[3] = (4, format!("<</Length 6 0 R>>\nstream\n{text}\nendstream"));
        o.push((6, "7 0 R".into()));
        o.push((7, stream_obj("", "12345")));
        hand.push(("hand_len_chain".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o[3] = (4, format!("<</Length 6 0 R>>\nstream\n{text}\nendstream"));
        o.push((6, "6 0 R".into()));
        hand.push(("hand_len_self".into(), build(&o, "")));
        for (k, len) in [("short", text.len() - 5), ("long", text.len() + 9), ("neg", 0usize)] {
            let mut o = simple_pages(text);
            let l = if k == "neg" { "-1".to_string() } else { len.to_string() };
            o[3] = (4, format!("<</Length {l}>>\nstream\n{text}\nendstream"));
            hand.push((format!("hand_len_{k}"), build(&o, "")));
        }
        let mut o = simple_pages(text);
        o[3] = (4, format!("<</Filter/FlateDecode/Length 0>>\nstream\n{text}\nendstream"));
        hand.push(("hand_len_zero".into(), build(&o, "")));
    }
    for n in [95usize, 96, 97, 98, 99, 100, 101, 102] {
        let mut o = simple_pages(text);
        o.push((6, nest("[", "]", n)));
        hand.push((format!("hand_array_{n}"), build(&o, "")));
        let mut o = simple_pages(text);
        o.push((6, format!("{}1{}", "<</A".to_string().repeat(1) + &"[".repeat(0), ">>")));
        let inner = (0..n).fold("1".to_string(), |acc, _| format!("<</A {acc}>>"));
        o.pop();
        o.push((6, inner));
        hand.push((format!("hand_dict_{n}"), build(&o, "")));
    }
    for n in [98usize, 99, 100, 101, 102] {
        let mut o = simple_pages(text);
        o.push((6, format!("[({}x{})]", "(".repeat(n), ")".repeat(n))));
        hand.push((format!("hand_string_{n}"), build(&o, "")));
    }
    {
        let mut o = simple_pages(text);
        o.push((6, "7 0 R".into()));
        o.push((7, "6 0 R".into()));
        o[2].1 = "<</Type/Page/Parent 2 0 R/Contents 6 0 R/Resources 6 0 R>>".into();
        hand.push(("hand_ref_cycle".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o[1].1 = "<</Type/Pages/Kids[2 0 R 3 0 R]/Count 2>>".into();
        hand.push(("hand_kids_cycle".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o[2].1 = "<</Type/Page/Parent 2 0 R/Contents[4 0 R 4 0 R 9 0 R]/Resources 5 0 R>>".into();
        hand.push(("hand_contents_array".into(), build(&o, "")));
        // A tree 300 Pages deep: only the first 256 levels are walked.
        let mut o = vec![(1, "<</Type/Catalog/Pages 10 0 R>>".to_string())];
        for i in 0..300u32 {
            o.push((10 + i, format!("<</Type/Pages/Kids[{} 0 R 3 0 R]/Count 1>>", 11 + i)));
        }
        o.push((310, "<</Type/Pages/Kids[3 0 R]/Count 1>>".into()));
        o.push((3, "<</Type/Page/Parent 10 0 R/Contents 4 0 R>>".into()));
        o.push((4, stream_obj("", text)));
        hand.push(("hand_tree_deep".into(), build(&o, "")));
    }
    {
        let base = build(&simple_pages(text), "");
        let s = String::from_utf8_lossy(&base).to_string();
        let sx = s.rfind("startxref\n").unwrap() + 10;
        let start: usize = s[sx..].lines().next().unwrap().parse().unwrap();
        // Prev pointing at itself, and a two-section loop.
        let selfprev = build(&simple_pages(text), &format!("/Prev {start}"));
        let s2 = String::from_utf8_lossy(&selfprev).to_string();
        let sx2 = s2.rfind("startxref\n").unwrap() + 10;
        let start2: usize = s2[sx2..].lines().next().unwrap().parse().unwrap();
        // The Prev above names the offset of the first build's table; make it right for this one.
        let fixed = build(&simple_pages(text), &format!("/Prev {start2}"));
        hand.push(("hand_prev_self".into(), fixed));
        hand.push(("hand_prev_other".into(), selfprev));
        hand.push(("hand_prev_missing".into(), build(&simple_pages(text), "/Prev 99999999")));
        let mut g = b"junk before the header\n".to_vec();
        g.extend_from_slice(&base);
        hand.push(("hand_garbage_prefix".into(), g));
        // Binary mark variants and CR line ends.
        let cr = String::from_utf8_lossy(&base).replace('\n', "\r");
        hand.push(("hand_cr".into(), cr.into_bytes()));
        let crlf = String::from_utf8_lossy(&base).replace('\n', "\r\n");
        hand.push(("hand_crlf".into(), crlf.into_bytes()));
        hand.push(("hand_no_size".into(), String::from_utf8_lossy(&base).replace("/Size 6", "").into_bytes()));
        hand.push(("hand_no_root".into(), String::from_utf8_lossy(&base).replace("/Root 1 0 R", "").into_bytes()));
        // Names and strings with odd syntax in the page dictionary.
        let mut o = simple_pages(text);
        o[4].1 = "<</Type/Font/Subtype/Type1/BaseFont/Hel#76etica/X#4/Y#zz/Z(a\\101\\r\\\nb)/W<4 1 4 2 3>/V -.5/U +3/T 12./S .5e3>>".into();
        hand.push(("hand_syntax".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o[0].1 = "<</Type/Catalog/Pages 2 0 R>> % trailing comment".into();
        o.push((6, "99999999999999999999 0 R".into()));
        o.push((7, "[1 0 R 2 0 R 3 R 4 5 R 4294967295 0 R 1 65536 R 12345678901234567890 7]".into()));
        hand.push(("hand_numbers".into(), build(&o, "")));
        let o = simple_pages(&format!("{text}\n%comment\nBI /W 2 /H 2 /BPC 8 /CS /G ID abcd EI Q"));
        hand.push(("hand_inline_in_page".into(), build(&o, "")));
        let mut o = simple_pages(text);
        o.push((6, "<</Type/Font/Encoding<</Type/Encoding/Differences[1/a/b]>>>>".into()));
        o[2].1 = "<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<</Font 6 0 R>>>>".into();
        hand.push(("hand_resources".into(), build(&o, "")));
    }
    // An object stream, uncompressed, in a classic file (listed in the xref as compressed objects
    // needs an xref stream, so this one is only an ordinary stream object with /Type/ObjStm).
    {
        let inner = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>> [1 2 3]";
        let hdr = "9 0 10 49 ";
        let mut o = simple_pages(text);
        o.push((8, format!("<</Type/ObjStm/N 2/First {}/Length {}>>\nstream\n{hdr}{inner}\nendstream", hdr.len(), hdr.len() + inner.len())));
        hand.push(("hand_objstm_plain".into(), build(&o, "")));
        let mut o = simple_pages(text);
        let z = zlib(format!("{hdr}{inner}").as_bytes(), 6);
        let mut obj = format!("<</Type/ObjStm/N 2/First {}/Filter/FlateDecode/Length {}>>\nstream\n", hdr.len(), z.len()).into_bytes();
        obj.extend_from_slice(&z);
        obj.extend_from_slice(b"\nendstream");
        o.push((8, String::from_utf8_lossy(&obj).to_string()));
        // Lossy text would damage the binary body; build this one by hand.
        let mut bytes = build(&simple_pages(text), "");
        let _ = &mut bytes;
        hand.push(("hand_objstm_flate_skipped".into(), build(&o, "")));
    }
    bases.extend(hand);
    for (n, b) in &bases {
        std::fs::write(format!("{fx}/pdf/{n}.pdf"), b).unwrap();
    }

    // PDF cases: every base as is, then edit recipes on the small ones.
    let mut pdfs: Vec<Value> = Vec::new();
    for (n, b) in &bases {
        pdfs.push(json!({"name": n, "base": format!("pdf/{n}.pdf"), "mut": [], "expect": dump(b)}));
    }
    let small: Vec<&(String, Vec<u8>)> = bases.iter().filter(|(n, b)| b.len() < 20000 && n != "lopdf_modern" || n == "lopdf_modern").collect();
    let kinds = 7;
    let mut count = 0;
    while count < 320 {
        let (n, b) = small[rng.below(small.len())];
        let kind = count % kinds;
        let mut muts: Vec<Value> = Vec::new();
        match kind {
            0 => muts.push(json!(["trunc", 1 + rng.below(b.len() - 1)])),
            1 => {
                // An xref entry's offset off by 1..50.
                let mut at = Vec::new();
                for i in 0..b.len().saturating_sub(20) {
                    let w = &b[i..i + 18];
                    if w[..10].iter().all(u8::is_ascii_digit) && w[10] == b' ' && w[11..16].iter().all(u8::is_ascii_digit) && w[16] == b' ' && w[17] == b'n' {
                        at.push(i);
                    }
                }
                if at.is_empty() {
                    continue;
                }
                let i = at[rng.below(at.len())];
                let old: i64 = std::str::from_utf8(&b[i..i + 10]).unwrap().parse().unwrap();
                let d = 1 + rng.below(50) as i64;
                let new = if rng.below(2) == 0 { old + d } else { (old - d).max(0) };
                for (k, ch) in format!("{new:010}").bytes().enumerate() {
                    muts.push(json!(["set", i + k, ch]));
                }
            }
            2 => {
                let s = String::from_utf8_lossy(b).to_string();
                let idx: Vec<usize> = s.match_indices("/Length ").map(|m| m.0 + 8).collect();
                if idx.is_empty() {
                    continue;
                }
                let i = idx[rng.below(idx.len())];
                muts.push(json!(["set", i, b'0' + rng.below(10) as u8]));
            }
            3 => {
                let s = String::from_utf8_lossy(b).to_string();
                let Some(p) = s.rfind("startxref\n") else { continue };
                muts.push(json!(["set", p + 10 + rng.below(3), b'0' + rng.below(10) as u8]));
            }
            4 => muts.push(json!(["xor", rng.below(b.len()), 1 + rng.below(255)])),
            5 => {
                let at = rng.below(b.len() - 8);
                muts.push(json!(["del", at, 1 + rng.below(8)]));
            }
            _ => {
                let at = rng.below(b.len());
                muts.push(json!(["ins", at, hex(&[b'0' + rng.below(10) as u8, b' ', b'<', b'(', b'/'][..1 + rng.below(4)])]));
            }
        }
        let input = apply(b.clone(), &muts);
        pdfs.push(json!({"name": format!("mut{count:03}_{n}"), "base": format!("pdf/{n}.pdf"), "mut": muts, "expect": dump(&input)}));
        count += 1;
    }

    // Standalone content streams.
    let mut contents: Vec<Value> = Vec::new();
    let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    let cs: Vec<(String, Vec<u8>)> = vec![
        ("text".into(), text.as_bytes().to_vec()),
        ("empty".into(), b"".to_vec()),
        ("only_space".into(), b" \r\n\t ".to_vec()),
        ("comments".into(), b"% first\nq % mid\n1 0 0 1 5 5 cm\n%last".to_vec()),
        ("comment_eof".into(), b"q\n% no newline".to_vec()),
        ("numbers".into(), b"1 -2 +3 .5 -.5 5. 1.5 99999999999999999999 0.1 BT 0 0 Td ET".to_vec()),
        ("names".into(), b"/Foo#20Bar /A#4 /B#zz /C#41 gs".to_vec()),
        ("strings".into(), b"(a\\(b\\)c) (nested (parens) ok) <48656C6C6F> <4 8 6> () Tj".to_vec()),
        ("string_deep".into(), format!("({}x{}) Tj", "(".repeat(100), ")".repeat(100)).into_bytes()),
        ("string_too_deep".into(), format!("({}x{}) Tj", "(".repeat(101), ")".repeat(101)).into_bytes()),
        ("array_ops".into(), b"[(A) -20 (B) 30 (C)] TJ [1 [2 [3]]] d".to_vec()),
        ("dict_op".into(), b"/OC <</Type /OCG /X [1 2 <</Y 3>>]>> BDC EMC".to_vec()),
        ("array_deep99".into(), format!("{} Tj", nested(99)).into_bytes()),
        ("array_deep100".into(), format!("{} Tj", nested(100)).into_bytes()),
        ("array_deep101".into(), format!("{} Tj", nested(101)).into_bytes()),
        ("array_empty".into(), b"[] 0 d [ ] Tj".to_vec()),
        ("quote_ops".into(), b"(a) ' 1 2 (b) \" T* d0 d1 f* B*".to_vec()),
        ("bool_null".into(), b"true false null true BX EX".to_vec()),
        ("trailing_garbage".into(), b"q Q 123".to_vec()),
        ("garbage_mid".into(), b"q ) Q BT ET".to_vec()),
        ("inline_ok".into(), b"q BI /W 2 /H 2 /BPC 8 /CS /G ID abcd EI Q".to_vec()),
        ("inline_abbr_long".into(), b"BI /Width 2 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceRGB ID abcdef EI Q".to_vec()),
        ("inline_mask".into(), b"BI /W 8 /H 2 /BPC 1 /IM true ID ab EI".to_vec()),
        ("inline_bad_cs".into(), b"BI /W 2 /H 2 /BPC 8 /CS /Weird ID abcd EI Q".to_vec()),
        ("inline_pattern".into(), b"BI /W 2 /H 2 /BPC 8 /CS /Pattern ID abcd EI Q".to_vec()),
        ("inline_filter".into(), b"BI /W 2 /H 2 /BPC 8 /CS /G /F /Fl ID abcd EI Q".to_vec()),
        ("inline_filter_arr".into(), b"BI /W 2 /H 2 /BPC 8 /CS /G /F [/Fl] ID abcd EI Q".to_vec()),
        ("inline_filter_int".into(), b"BI /W 2 /H 2 /BPC 8 /CS /G /F 3 ID abcd EI Q".to_vec()),
        ("inline_no_cs".into(), b"BI /W 2 /H 2 /BPC 8 ID abcd EI Q".to_vec()),
        ("inline_no_w".into(), b"BI /H 2 /BPC 8 /CS /G ID abcd EI Q".to_vec()),
        ("inline_short".into(), b"BI /W 2 /H 2 /BPC 8 /CS /G ID ab".to_vec()),
        ("inline_no_ei".into(), b"BI /W 2 /H 2 /BPC 8 /CS /G ID abcd Q".to_vec()),
        ("inline_skip_to_ei".into(), b"BI /W 2 /H 2 /BPC 8 /CS /Weird ID abcd\nEI\nQ BT ET".to_vec()),
        ("inline_no_ei_skip".into(), b"BI /W 2 /H 2 /BPC 8 /CS /Weird ID abcd Q".to_vec()),
        ("inline_no_id".into(), b"BI /W 2 /H 2 ID".to_vec()),
        ("inline_huge".into(), b"BI /W 9999999999999 /H 9999999999999 /BPC 8 /CS /G ID abcd EI".to_vec()),
        ("inline_neg".into(), b"BI /W -1 /H 2 /BPC 8 /CS /G ID abcd EI".to_vec()),
        ("inline_then_text".into(), b"BI /W 1 /H 1 /BPC 8 /CS /G ID a EI BT (x) Tj ET".to_vec()),
        ("bi_operator_like".into(), b"BIX".to_vec()),
        ("op_digits".into(), b"1 2 d0 3 4 5 6 7 8 c1".to_vec()),
        ("cr_only".into(), b"q\rQ\rBT\r(x) Tj\rET".to_vec()),
        ("nul_bytes".into(), b"q\0Q".to_vec()),
    ];
    for (n, b) in &cs {
        contents.push(json!({"name": n, "hex": hex(b), "mut": [], "expect": decode_content(b)}));
    }
    for i in 0..60 {
        let (n, b) = &cs[rng.below(cs.len())];
        if b.len() < 2 {
            continue;
        }
        let kind = i % 4;
        let muts = match kind {
            0 => vec![json!(["trunc", 1 + rng.below(b.len() - 1)])],
            1 => vec![json!(["xor", rng.below(b.len()), 1 + rng.below(255)])],
            2 => vec![json!(["del", rng.below(b.len() - 1), 1])],
            _ => vec![json!(["ins", rng.below(b.len()), hex(&[b"()[]<>/%#\\ \n"[rng.below(12)]])])],
        };
        let input = apply(b.clone(), &muts);
        contents.push(json!({"name": format!("mut{i:02}_{n}"), "hex": hex(b), "mut": muts, "expect": decode_content(&input)}));
    }

    // Stream filters.
    let mut streams: Vec<Value> = Vec::new();
    let payload = pseudo_text(&mut rng, 150_000);
    let z = zlib(&payload, 6);
    std::fs::write(format!("{fx}/streams/flate150k.zlib"), &z).unwrap();
    let small_payload = pseudo_text(&mut rng, 3000);
    let zs = zlib(&small_payload, 9);
    std::fs::write(format!("{fx}/streams/flate3k.zlib"), &zs).unwrap();
    let paper = std::fs::read(reg.join("zlib-rs-0.6.7/src/deflate/test-data/inflate_buf_error.dat")).unwrap();
    std::fs::write(format!("{fx}/streams/inflate_buf_error.dat"), &paper).unwrap();
    let mut push = |streams: &mut Vec<Value>, name: &str, base: Option<&str>, data: &[u8], muts: Vec<Value>, filters: &[&str], parms: Option<Value>| {
        let (v, _) = stream_case(name, base, data, muts, filters, parms);
        streams.push(v);
    };
    let fl = ["FlateDecode"];
    push(&mut streams, "flate_ok", Some("streams/flate150k.zlib"), &z, vec![], &fl, None);
    push(&mut streams, "flate_small_ok", Some("streams/flate3k.zlib"), &zs, vec![], &fl, None);
    push(&mut streams, "flate_empty", None, b"", vec![], &fl, None);
    push(&mut streams, "flate_one_byte", None, b"x", vec![], &fl, None);
    push(&mut streams, "flate_header_only", None, &z[..2], vec![], &fl, None);
    push(&mut streams, "flate_inflate_buf_error", Some("streams/inflate_buf_error.dat"), &paper, vec![], &fl, None);
    // Corrupt the Adler-32.
    for k in 0..4 {
        let at = z.len() - 4 + k;
        push(&mut streams, &format!("flate_adler{k}"), Some("streams/flate150k.zlib"), &z, vec![json!(["xor", at, 0xff])], &fl, None);
        let at = zs.len() - 4 + k;
        push(&mut streams, &format!("flate_small_adler{k}"), Some("streams/flate3k.zlib"), &zs, vec![json!(["xor", at, 0xff])], &fl, None);
    }
    for (i, h) in [(0usize, 0x08u8), (0, 0x18), (0, 0x78), (1, 0x00), (1, 0x20), (1, 0xDA), (0, 0x88)] {
        push(&mut streams, &format!("flate_header{i}_{h:02x}"), Some("streams/flate3k.zlib"), &zs, vec![json!(["set", i, h])], &fl, None);
    }
    for i in 0..60 {
        let n = if i % 2 == 0 { z.len() } else { zs.len() };
        let (base, d) = if i % 2 == 0 { ("streams/flate150k.zlib", &z) } else { ("streams/flate3k.zlib", &zs) };
        let cut = 1 + rng.below(n - 1);
        push(&mut streams, &format!("flate_trunc{i:02}"), Some(base), d, vec![json!(["trunc", cut])], &fl, None);
    }
    for i in 0..120 {
        let (base, d) = if i % 3 == 0 { ("streams/flate3k.zlib", &zs) } else { ("streams/flate150k.zlib", &z) };
        let at = 2 + rng.below(d.len() - 2);
        push(&mut streams, &format!("flate_flip{i:03}"), Some(base), d, vec![json!(["xor", at, 1 + rng.below(255)])], &fl, None);
    }
    // LZW.
    let lz_payload = pseudo_text(&mut rng, 20_000);
    let mut enc = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8);
    let lz1 = enc.encode(&lz_payload).unwrap();
    let mut enc = weezl::encode::Encoder::new(weezl::BitOrder::Msb, 8);
    let lz0 = enc.encode(&lz_payload).unwrap();
    std::fs::write(format!("{fx}/streams/lzw_early.bin"), &lz1).unwrap();
    std::fs::write(format!("{fx}/streams/lzw_late.bin"), &lz0).unwrap();
    let lw = ["LZWDecode"];
    push(&mut streams, "lzw_early_ok", Some("streams/lzw_early.bin"), &lz1, vec![], &lw, None);
    push(&mut streams, "lzw_late_ok", Some("streams/lzw_late.bin"), &lz0, vec![], &lw, Some(json!({"EarlyChange": 0})));
    push(&mut streams, "lzw_early_read_late", Some("streams/lzw_early.bin"), &lz1, vec![], &lw, Some(json!({"EarlyChange": 0})));
    push(&mut streams, "lzw_late_read_early", Some("streams/lzw_late.bin"), &lz0, vec![], &lw, None);
    push(&mut streams, "lzw_empty", None, b"", vec![], &lw, None);
    push(&mut streams, "lzw_bad_first", None, &[0xff, 0xff], vec![], &lw, None);
    push(&mut streams, "lzw_clear_end", None, &[0x80, 0x40, 0x40], vec![], &lw, None);
    for i in 0..40 {
        let (base, d) = if i % 2 == 0 { ("streams/lzw_early.bin", &lz1) } else { ("streams/lzw_late.bin", &lz0) };
        let p = if i % 2 == 0 { None } else { Some(json!({"EarlyChange": 0})) };
        push(&mut streams, &format!("lzw_trunc{i:02}"), Some(base), d, vec![json!(["trunc", 1 + rng.below(d.len() - 1)])], &lw, p);
    }
    for i in 0..80 {
        let (base, d) = if i % 2 == 0 { ("streams/lzw_early.bin", &lz1) } else { ("streams/lzw_late.bin", &lz0) };
        let p = if i % 2 == 0 { None } else { Some(json!({"EarlyChange": 0})) };
        push(&mut streams, &format!("lzw_flip{i:02}"), Some(base), d, vec![json!(["xor", rng.below(d.len()), 1 + rng.below(255)])], &lw, p);
    }
    // ASCII85.
    let a85 = ascii85(&small_payload[..500]);
    std::fs::write(format!("{fx}/streams/a85.txt"), &a85).unwrap();
    let a = ["ASCII85Decode"];
    push(&mut streams, "a85_ok", Some("streams/a85.txt"), &a85, vec![], &a, None);
    push(&mut streams, "a85_no_eod", Some("streams/a85.txt"), &a85, vec![json!(["trunc", a85.len() - 2])], &a, None);
    push(&mut streams, "a85_empty", None, b"", vec![], &a, None);
    push(&mut streams, "a85_eod_only", None, b"~>", vec![], &a, None);
    push(&mut streams, "a85_z", None, b"zz~>", vec![], &a, None);
    push(&mut streams, "a85_z_mid", None, b"!!z~>", vec![], &a, None);
    push(&mut streams, "a85_overflow", None, b"uuuuu~>", vec![], &a, None);
    push(&mut streams, "a85_tail_overflow", None, b"uuuu~>", vec![], &a, None);
    push(&mut streams, "a85_ws", None, b"9jqo^ Bl\nbD-\t~>", vec![], &a, None);
    push(&mut streams, "a85_invalid_stops", None, b"9jqo^\xffBlbD-~>", vec![], &a, None);
    push(&mut streams, "a85_partial", None, b"9jq~>", vec![], &a, None);
    for i in 0..30 {
        push(&mut streams, &format!("a85_flip{i:02}"), Some("streams/a85.txt"), &a85, vec![json!(["xor", rng.below(a85.len()), 1 + rng.below(255)])], &a, None);
    }
    // Chains and other filters.
    let a85z = ascii85(&zs);
    std::fs::write(format!("{fx}/streams/a85_flate.txt"), &a85z).unwrap();
    push(&mut streams, "chain_a85_flate", Some("streams/a85_flate.txt"), &a85z, vec![], &["ASCII85Decode", "FlateDecode"], None);
    push(&mut streams, "chain_flate_a85", Some("streams/a85_flate.txt"), &a85z, vec![], &["FlateDecode", "ASCII85Decode"], None);
    push(&mut streams, "filter_dct", None, b"abc", vec![], &["DCTDecode"], None);
    push(&mut streams, "filter_none", None, b"abc", vec![], &[], None);
    push(&mut streams, "filter_a85_short_name", None, b"abc", vec![], &["A85"], None);
    push(&mut streams, "filter_chain_dct_after", Some("streams/a85_flate.txt"), &a85z, vec![], &["ASCII85Decode", "FlateDecode", "DCTDecode"], None);
    // Predictors.
    let cols = 30usize;
    let rows: Vec<Vec<u8>> = (0..64).map(|r| (0..cols * 3).map(|c| ((r * 7 + c * 13 + (r * c) % 17) % 256) as u8).collect()).collect();
    let png = png_encode(&rows, 3);
    let zpng = zlib(&png, 6);
    std::fs::write(format!("{fx}/streams/png_rgb30.zlib"), &zpng).unwrap();
    let fp = |p: i64, c: i64, colors: i64, bits: i64| json!({"Predictor": p, "Columns": c, "Colors": colors, "BitsPerComponent": bits});
    for p in [10, 11, 12, 13, 14, 15] {
        push(&mut streams, &format!("pred_{p}"), Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(p, 30, 3, 8)));
    }
    push(&mut streams, "pred_2_passthrough", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(2, 30, 3, 8)));
    push(&mut streams, "pred_1", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(1, 30, 3, 8)));
    push(&mut streams, "pred_16", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(16, 30, 3, 8)));
    push(&mut streams, "pred_wrong_columns", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 29, 3, 8)));
    push(&mut streams, "pred_wrong_colors", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 30, 1, 8)));
    push(&mut streams, "pred_bits16", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 15, 3, 16)));
    push(&mut streams, "pred_bits1", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 30, 3, 1)));
    push(&mut streams, "pred_zero_columns", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 0, 3, 8)));
    push(&mut streams, "pred_neg", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, -5, -2, -8)));
    push(&mut streams, "pred_huge_columns", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(fp(15, 1 << 62, 3, 8)));
    push(&mut streams, "pred_no_columns", Some("streams/png_rgb30.zlib"), &zpng, vec![], &fl, Some(json!({"Predictor": 12})));
    // Bad filter byte, short last row (PNG raw through a stored zlib stream).
    let mut bad = png.clone();
    bad[(cols * 3 + 1) * 5] = 9;
    let zbad = zlib(&bad, 6);
    std::fs::write(format!("{fx}/streams/png_badfilter.zlib"), &zbad).unwrap();
    push(&mut streams, "pred_bad_filter", Some("streams/png_badfilter.zlib"), &zbad, vec![], &fl, Some(fp(15, 30, 3, 8)));
    let short = png[..png.len() - 7].to_vec();
    let zshort = zlib(&short, 6);
    std::fs::write(format!("{fx}/streams/png_short.zlib"), &zshort).unwrap();
    push(&mut streams, "pred_short_row", Some("streams/png_short.zlib"), &zshort, vec![], &fl, Some(fp(15, 30, 3, 8)));
    push(&mut streams, "pred_lzw", Some("streams/lzw_early.bin"), &lz1, vec![], &lw, Some(fp(12, 30, 3, 8)));

    let doc = json!({
        "generator": "tools/gen_pdf.rs, lopdf =0.42.0 default-features=false, flate2 =1.1.9, weezl =0.1.12, seed 0x5EED",
        "pdfs": pdfs, "contents": contents, "streams": streams, "errors": error_samples(),
    });
    let text = serde_json::to_string(&doc).unwrap();
    std::fs::write(format!("{fx}/pdf.json"), &text).unwrap();
    eprintln!("pdfs {} contents {} streams {} json {} bytes", pdfs_len(&doc), contents.len(), streams.len(), text.len());
}

fn pdfs_len(d: &Value) -> usize {
    d["pdfs"].as_array().unwrap().len()
}
