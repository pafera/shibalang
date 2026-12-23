//! Goldens from the real lopdf 0.42.0 / pdf-extract 0.12.0 for the encrypted-file
//! half of `packages/pdf` (fixtures/crypt.json, fixtures/crypt/).
//! A bin of a scratch crate (lopdf =0.42.0 and pdf-extract =0.12.0 default-features=false,
//! aes =0.8.4, cbc =0.1.2, ecb =0.1.2, md-5 =0.10.6, sha2 =0.10.9, serde_json):
//! `cargo run --release --offline --bin gen_pdf_crypt -- <package dir>`.
//! lopdf draws IVs and R5/R6 salts from the OS RNG, so a rerun writes other bytes
//! with the same meaning; the Lcg (seed 0x5EED) only picks the edits.
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter, Rc4CryptFilter};
use lopdf::encryption::PasswordAlgorithm;
use lopdf::{dictionary, Dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream, StringFormat};
use md5::{Digest as _, Md5};
use serde_json::{json, Value};
use sha2::{Sha256, Sha384};
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn sha(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn canon_dict(d: &Dictionary, decode: bool) -> String {
    let parts: Vec<String> = d.iter().map(|(k, v)| format!("{}={}", hex(k), canon(v, decode))).collect();
    format!("<<{}>>", parts.join(" "))
}

/// As in tools/gen_pdf.rs (`Object::canonical` in the package's tests).
fn canon(o: &Object, decode: bool) -> String {
    match o {
        Object::Null => "null".into(),
        Object::Boolean(b) => format!("{b}"),
        Object::Integer(i) => format!("{i}"),
        Object::Real(r) => format!("r{:08x}", r.to_bits()),
        Object::Name(n) => format!("n({})", hex(n)),
        Object::String(t, StringFormat::Literal) => format!("sL({})", hex(t)),
        Object::String(t, StringFormat::Hexadecimal) => format!("sH({})", hex(t)),
        Object::Array(a) => format!("[{}]", a.iter().map(|x| canon(x, decode)).collect::<Vec<_>>().join(" ")),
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

/// The document after a load or a decrypt: trailer, flags, objects, pages and their content.
fn doc_value(doc: &Document) -> Value {
    let objects: Vec<Value> =
        doc.objects.iter().map(|(id, o)| json!([format!("{} {}", id.0, id.1), canon(o, true)])).collect();
    let pages = doc.get_pages();
    let page_list: Vec<Value> = pages.iter().map(|(n, id)| json!([n, format!("{} {}", id.0, id.1)])).collect();
    let contents: Vec<Value> = pages
        .iter()
        .map(|(n, id)| match doc.get_page_content(*id) {
            Ok(c) => json!([n, sha(&c)]),
            Err(e) => json!([n, format!("ERR:{e}")]),
        })
        .collect();
    json!({
        "trailer": canon_dict(&doc.trailer, false),
        "encrypted": doc.is_encrypted(),
        "was_encrypted": doc.was_encrypted(),
        "objects": objects,
        "pages": page_list,
        "contents": contents,
    })
}

/// `load_mem` (or `load_mem_with_password`), then what pdf-extract's `maybe_decrypt` does.
fn expect(bytes: &[u8], password: Option<&str>) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let loaded = match password {
            None => Document::load_mem(bytes),
            Some(p) => Document::load_mem_with_password(bytes, p),
        };
        match loaded {
            Err(e) => json!({"err": e.to_string()}),
            Ok(mut doc) => {
                let load = doc_value(&doc);
                let decrypt = if doc.is_encrypted() {
                    match doc.decrypt("") {
                        Err(e) => json!({"err": e.to_string()}),
                        Ok(()) => json!({"ok": doc_value(&doc)}),
                    }
                } else {
                    Value::Null
                };
                json!({"ok": load, "decrypt": decrypt})
            }
        }
    }));
    r.unwrap_or_else(|_| json!({"panic": true}))
}

/// pdf-extract's `extract_text_from_mem_by_pages` (the tests check the errors
/// that come from loading or decrypting).
fn extract(bytes: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| match pdf_extract::extract_text_from_mem_by_pages(bytes) {
        Ok(pages) => json!({"pages": pages}),
        Err(e) => json!({"err": e.to_string()}),
    }));
    r.unwrap_or_else(|_| json!({"panic": true}))
}

/// After `load_mem` with a wrong password the `/Encrypt` dictionary is all that is
/// loaded: `decrypt(pw)` with the right one, then `PasswordAlgorithm` keys per password.
fn with_password(bytes: &[u8], pw: &str) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let mut keys = Vec::new();
        let mut decrypt_raw = Value::Null;
        if let Ok(mut doc) = Document::load_mem(bytes) {
            if let Ok(alg) = PasswordAlgorithm::try_from(&doc) {
                for cand in ["", "secret", "owner", "wrong", "0123456789012345678901234567890123456789"] {
                    let k = match alg.compute_file_encryption_key(&doc, cand.as_bytes()) {
                        Ok(k) => hex(&k),
                        Err(e) => format!("ERR:{e}"),
                    };
                    let auth = match doc.authenticate_raw_password(cand.as_bytes()) {
                        Ok(()) => "ok".to_string(),
                        Err(e) => format!("ERR:{e}"),
                    };
                    keys.push(json!([cand, k, auth]));
                }
            }
            if doc.is_encrypted() {
                decrypt_raw = match doc.decrypt_raw(pw.as_bytes()) {
                    Ok(()) => json!({"ok": doc_value(&doc)}),
                    Err(e) => json!({"err": e.to_string()}),
                };
            }
        }
        json!({"password": pw, "load": expect(bytes, Some(pw)), "decrypt_raw": decrypt_raw, "keys": keys})
    }));
    r.unwrap_or_else(|_| json!({"panic": true}))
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

/// A small document: pages with text, an info dictionary with literal and hex strings, a
/// metadata stream, strings nested in arrays and dictionaries, and a stream with its own
/// `/Crypt` filter.
fn base_doc(pages: usize, compress: bool) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier"});
    let res = doc.add_object(dictionary! {"Font" => dictionary! {"F1" => font}});
    let mut kids = Vec::new();
    for i in 0..pages {
        let text = format!(
            "BT /F1 12 Tf 72 700 Td (Page {} secret text {}) Tj ET\nBT /F1 10 Tf 72 680 Td <48656c6c6f> Tj ET\n",
            i + 1,
            "lorem ipsum ".repeat(3 + 7 * i)
        );
        let c = doc.add_object(Stream::new(Dictionary::new(), text.into_bytes()));
        let p = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => c, "Resources" => res,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Dictionary(dictionary! {"Contents" => Object::string_literal(format!("note {i}"))})],
        });
        kids.push(Object::Reference(p));
    }
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! {"Type" => "Pages", "Kids" => kids, "Count" => pages as i64}));
    let meta = doc.add_object(Stream::new(
        dictionary! {"Type" => "Metadata", "Subtype" => "XML"},
        b"<x:xmpmeta xmlns:x='adobe:ns:meta/'>plain metadata</x:xmpmeta>".to_vec(),
    ));
    let cat = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id, "Metadata" => meta});
    let info = doc.add_object(dictionary! {
        "Title" => Object::string_literal("An encrypted title"),
        "Author" => Object::String(b"\xfe\xff\x00A\x00u".to_vec(), StringFormat::Hexadecimal),
        "Keywords" => vec![Object::string_literal("one"), Object::Array(vec![Object::string_literal("two")])],
        "Empty" => Object::string_literal(""),
    });
    doc.add_object(Stream::new(
        dictionary! {"Filter" => vec![Object::Name(b"Crypt".to_vec())], "DecodeParms" => dictionary! {"Type" => "CryptFilterDecodeParms", "Name" => "Identity"}},
        b"never encrypted".to_vec(),
    ));
    doc.trailer.set("Root", cat);
    doc.trailer.set("Info", info);
    doc.trailer.set(
        "ID",
        vec![
            Object::String(b"0123456789abcdef".to_vec(), StringFormat::Hexadecimal),
            Object::String(b"fedcba9876543210".to_vec(), StringFormat::Hexadecimal),
        ],
    );
    if compress {
        doc.compress();
    }
    doc
}

#[derive(Clone, Copy)]
enum Kind {
    V1,
    V2(usize),
    V4Rc4,
    V4Aes,
    R5,
    V5,
}

fn state_for(doc: &Document, kind: Kind, owner: &str, user: &str, meta: bool, stm: &[u8], key: &[u8; 32]) -> EncryptionState {
    let perms = Permissions::PRINTABLE | Permissions::COPYABLE | Permissions::COPYABLE_FOR_ACCESSIBILITY;
    let filters = |f: Arc<dyn CryptFilter>| BTreeMap::from([(b"StdCF".to_vec(), f)]);
    let version = match kind {
        Kind::V1 => EncryptionVersion::V1 { document: doc, owner_password: owner, user_password: user, permissions: perms },
        Kind::V2(n) => EncryptionVersion::V2 { document: doc, owner_password: owner, user_password: user, key_length: n, permissions: perms },
        Kind::V4Rc4 | Kind::V4Aes => {
            let f: Arc<dyn CryptFilter> = if matches!(kind, Kind::V4Rc4) { Arc::new(Rc4CryptFilter) } else { Arc::new(Aes128CryptFilter) };
            EncryptionVersion::V4 {
                document: doc,
                encrypt_metadata: meta,
                crypt_filters: filters(f),
                stream_filter: stm.to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner,
                user_password: user,
                permissions: perms,
            }
        }
        #[allow(deprecated)]
        Kind::R5 => EncryptionVersion::R5 {
            encrypt_metadata: meta,
            crypt_filters: filters(Arc::new(Aes256CryptFilter)),
            file_encryption_key: key,
            stream_filter: stm.to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: owner,
            user_password: user,
            permissions: perms,
        },
        Kind::V5 => EncryptionVersion::V5 {
            encrypt_metadata: meta,
            crypt_filters: filters(Arc::new(Aes256CryptFilter)),
            file_encryption_key: key,
            stream_filter: stm.to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: owner,
            user_password: user,
            permissions: perms,
        },
    };
    EncryptionState::try_from(version).unwrap()
}

/// Encrypt `doc`, let `edit` change the `/Encrypt` dictionary, and save.
fn encrypted(mut doc: Document, state: &EncryptionState, edit: &dyn Fn(&mut Dictionary, &mut Dictionary), modern: bool) -> Vec<u8> {
    doc.encrypt(state).unwrap();
    let id = doc.trailer.get(b"Encrypt").unwrap().as_reference().unwrap();
    let mut trailer = doc.trailer.clone();
    if let Some(Object::Dictionary(d)) = doc.objects.get_mut(&id) {
        edit(d, &mut trailer);
    }
    doc.trailer = trailer;
    let mut b = Vec::new();
    if modern {
        doc.save_modern(&mut b).unwrap();
    } else {
        doc.save_to(&mut b).unwrap();
    }
    b
}

/// A file with a cross-reference stream whose object stream (object 8, holding 9 and 10)
/// is encrypted as one stream, as the spec says; lopdf's writer cannot make one.
fn objstm_file(kind: Kind, key: &[u8; 32], user: &str, len_packed: bool) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    doc.trailer.set(
        "ID",
        vec![Object::String(b"objstm-id-000001".to_vec(), StringFormat::Hexadecimal), Object::String(b"objstm-id-000002".to_vec(), StringFormat::Hexadecimal)],
    );
    let state = state_for(&doc, kind, "owner", user, true, b"StdCF", key);
    let text = b"BT /F1 12 Tf 72 700 Td (Packed page text) Tj ET\n".to_vec();
    let mut objs: Vec<(u32, Object)> = vec![
        (1, Object::Dictionary(dictionary! {"Type" => "Catalog", "Pages" => (2, 0)})),
        (2, Object::Dictionary(dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference((9, 0))], "Count" => 1})),
        (4, Object::Stream(Stream::new(Dictionary::new(), text))),
        (5, Object::Dictionary(dictionary! {"Title" => Object::string_literal("objstm title")})),
    ];
    for (n, o) in objs.iter_mut() {
        lopdf::encryption::encrypt_object(&state, (*n, 0), o).unwrap();
    }
    // Optionally the content stream's /Length is object 3, packed in the object stream.
    let ct_len = objs[2].1.as_stream().unwrap().content.len();
    if len_packed {
        if let Object::Stream(st) = &mut objs[2].1 {
            st.dict.set("Length", Object::Reference((3, 0)));
        }
    }
    let inner_a = "<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<</Font<</F1 10 0 R>>>>/MediaBox[0 0 612 792]>>";
    let inner_b = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Name(inner string)>>";
    let inner_c = format!("{ct_len}");
    let hdr = format!("9 0 10 {} 3 {} ", inner_a.len() + 1, inner_a.len() + inner_b.len() + 2);
    let objstm_plain = format!("{hdr}{inner_a} {inner_b} {inner_c}").into_bytes();
    let mut packed = Object::Stream(Stream::new(dictionary! {"Type" => "ObjStm", "N" => 3, "First" => hdr.len() as i64}, objstm_plain));
    lopdf::encryption::encrypt_object(&state, (8, 0), &mut packed).unwrap();
    objs.push((8, packed));
    let enc = state.encode().unwrap();
    objs.push((6, Object::Dictionary(enc)));
    let mut out = b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offs: BTreeMap<u32, usize> = BTreeMap::new();
    for (n, o) in &objs {
        offs.insert(*n, out.len());
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(&serialize(o));
        out.extend_from_slice(b"\nendobj\n");
    }
    // Object 11: the xref stream (never encrypted).
    let xref_at = out.len();
    let mut rows = Vec::new();
    for n in 0..12u32 {
        let (t, f2, f3) = if n == 9 {
            (2u8, 8u32, 0u16)
        } else if n == 10 {
            (2, 8, 1)
        } else if n == 3 {
            (2, 8, 2)
        } else if n == 11 {
            (1, xref_at as u32, 0)
        } else if let Some(o) = offs.get(&n) {
            (1, *o as u32, 0)
        } else {
            (0, 0, if n == 0 { 65535 } else { 0 })
        };
        rows.push(t);
        rows.extend_from_slice(&f2.to_be_bytes());
        rows.extend_from_slice(&f3.to_be_bytes());
    }
    let xs = Object::Stream(Stream::new(
        dictionary! {
            "Type" => "XRef", "Size" => 12, "W" => vec![1.into(), 4.into(), 2.into()],
            "Root" => (1, 0), "Info" => (5, 0), "Encrypt" => (6, 0),
            "ID" => doc.trailer.get(b"ID").unwrap().clone(),
        },
        rows,
    ));
    out.extend_from_slice(b"11 0 obj\n");
    out.extend_from_slice(&serialize(&xs));
    out.extend_from_slice(format!("\nendobj\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    out
}

/// One object in PDF syntax (strings as hex, names with `#xx` escapes).
fn serialize(o: &Object) -> Vec<u8> {
    let mut out = Vec::new();
    write_obj(&mut out, o);
    out
}

fn write_obj(out: &mut Vec<u8>, o: &Object) {
    match o {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Boolean(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Object::Integer(i) => out.extend_from_slice(i.to_string().as_bytes()),
        Object::Real(r) => out.extend_from_slice(format!("{r}").as_bytes()),
        Object::Name(n) => write_name(out, n),
        Object::String(t, _) => out.extend_from_slice(format!("<{}>", hex(t)).as_bytes()),
        Object::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_obj(out, x);
            }
            out.push(b']');
        }
        Object::Dictionary(d) => write_dict(out, d),
        Object::Stream(st) => {
            write_dict(out, &st.dict);
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(&st.content);
            out.extend_from_slice(b"\nendstream");
        }
        Object::Reference(id) => out.extend_from_slice(format!("{} {} R", id.0, id.1).as_bytes()),
    }
}

fn write_name(out: &mut Vec<u8>, n: &[u8]) {
    out.push(b'/');
    for &c in n {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.extend_from_slice(format!("#{c:02X}").as_bytes());
        }
    }
}

fn write_dict(out: &mut Vec<u8>, d: &Dictionary) {
    out.extend_from_slice(b"<<");
    for (k, v) in d.iter() {
        write_name(out, k);
        out.push(b' ');
        write_obj(out, v);
    }
    out.extend_from_slice(b">>");
}

/// Known-answer vectors for the primitives against the RustCrypto crates.
fn crypto_vectors(rng: &mut Lcg) -> Value {
    let mut md5v = Vec::new();
    for len in (0..150).chain([255, 256, 1000, 4097]) {
        let data = rng.bytes(len);
        md5v.push(json!([hex(&data), hex(&Md5::digest(&data))]));
    }
    let mut sha384v = Vec::new();
    for len in [0usize, 1, 111, 112, 113, 127, 128, 129, 1000] {
        let data = rng.bytes(len);
        sha384v.push(json!([hex(&data), hex(&Sha384::digest(&data))]));
    }
    let mut aes_ecb = Vec::new();
    for i in 0..40 {
        let klen = if i % 2 == 0 { 16 } else { 32 };
        let key = rng.bytes(klen);
        let pt = rng.bytes(16);
        let mut b = aes::Block::clone_from_slice(&pt);
        let mut d = aes::Block::clone_from_slice(&pt);
        if klen == 16 {
            let c = aes::Aes128::new_from_slice(&key).unwrap();
            c.encrypt_block(&mut b);
            c.decrypt_block(&mut d);
        } else {
            let c = aes::Aes256::new_from_slice(&key).unwrap();
            c.encrypt_block(&mut b);
            c.decrypt_block(&mut d);
        }
        aes_ecb.push(json!([hex(&key), hex(&pt), hex(&b), hex(&d)]));
    }
    // The crypt filters: per-object keys and decryption of random data, padding errors included.
    let mut filters = Vec::new();
    for i in 0..60 {
        let (f, klen): (Arc<dyn CryptFilter>, usize) = match i % 3 {
            0 => (Arc::new(Rc4CryptFilter), 5 + rng.below(12)),
            1 => (Arc::new(Aes128CryptFilter), 5 + rng.below(28)),
            _ => (Arc::new(Aes256CryptFilter), 32),
        };
        let key = rng.bytes(klen);
        let id = (rng.next() as u32 & 0xffffff | if i % 5 == 0 { 0xff000000 } else { 0 }, rng.next() as u16);
        let obj_key = f.compute_key(&key, id).unwrap();
        let ct = if i % 4 == 0 {
            { let n = 16 * rng.below(6) + if i % 8 == 0 { 3 } else { 0 }; rng.bytes(n) }
        } else {
            let n = rng.below(100);
            let pt = rng.bytes(n);
            match f.encrypt(&obj_key, &pt) {
                Ok(c) => c,
                Err(_) => rng.bytes(48),
            }
        };
        let out = match f.decrypt(&obj_key, &ct) {
            Ok(p) => hex(&p),
            Err(e) => format!("ERR:{e}"),
        };
        filters.push(json!([String::from_utf8_lossy(f.method()), hex(&key), id.0, id.1, hex(&obj_key), hex(&ct), out]));
    }
    json!({"md5": md5v, "sha384": sha384v, "aes_ecb": aes_ecb, "filters": filters})
}

fn main() {
    let dir = std::env::args().nth(1).expect("package dir");
    let fx = format!("{dir}/fixtures");
    std::fs::create_dir_all(format!("{fx}/crypt")).unwrap();
    std::panic::set_hook(Box::new(|i| {
        if std::env::var("GEN_DEBUG").is_ok() {
            eprintln!("{i}")
        }
    }));
    let mut rng = Lcg(0x5EED);
    let mut key = [0u8; 32];
    key.copy_from_slice(&rng.bytes(32));
    let none = |_: &mut Dictionary, _: &mut Dictionary| {};

    // Bases: (name, bytes, the password that opens it if not empty).
    let mut bases: Vec<(String, Vec<u8>, Option<&str>)> = Vec::new();
    let kinds: Vec<(&str, Kind)> = vec![
        ("v1", Kind::V1),
        ("v2_40", Kind::V2(40)),
        ("v2_64", Kind::V2(64)),
        ("v2_128", Kind::V2(128)),
        ("v4_rc4", Kind::V4Rc4),
        ("v4_aes", Kind::V4Aes),
        ("r5", Kind::R5),
        ("v5", Kind::V5),
    ];
    for (name, kind) in &kinds {
        for (pw_name, owner, user) in [("empty", "owner", ""), ("secret", "owner", "secret"), ("ownerempty", "", "secret")] {
            let doc = base_doc(2, true);
            let st = state_for(&doc, *kind, owner, user, true, b"StdCF", &key);
            let b = encrypted(doc, &st, &none, false);
            bases.push((format!("{name}_{pw_name}"), b, if user.is_empty() { None } else { Some(user) }));
        }
    }
    for (name, kind) in [("v4_aes", Kind::V4Aes), ("v4_rc4", Kind::V4Rc4), ("v5", Kind::V5), ("r5", Kind::R5)] {
        let doc = base_doc(1, true);
        let st = state_for(&doc, kind, "owner", "", false, b"StdCF", &key);
        bases.push((format!("{name}_nometa"), encrypted(doc, &st, &none, false), None));
    }
    {
        let doc = base_doc(1, false);
        let st = state_for(&doc, Kind::V4Aes, "owner", "", true, b"Identity", &key);
        bases.push(("v4_stmf_identity".into(), encrypted(doc, &st, &none, false), None));
        let doc = base_doc(3, false);
        let st = state_for(&doc, Kind::V2(128), "owner", "", true, b"StdCF", &key);
        bases.push(("v2_128_uncompressed".into(), encrypted(doc, &st, &none, false), None));
        let doc = base_doc(2, true);
        let st = state_for(&doc, Kind::V4Aes, "owner", "", true, b"StdCF", &key);
        bases.push(("v4_aes_modern".into(), encrypted(doc, &st, &none, true), None));
        let doc = base_doc(2, true);
        let st = state_for(&doc, Kind::V5, "owner", "", true, b"StdCF", &key);
        bases.push(("v5_modern".into(), encrypted(doc, &st, &none, true), None));
    }
    for (name, kind) in [("objstm_rc4", Kind::V2(128)), ("objstm_aes", Kind::V4Aes), ("objstm_aes256", Kind::V5)] {
        bases.push((name.into(), objstm_file(kind, &key, "", false), None));
        bases.push((format!("{name}_secret"), objstm_file(kind, &key, "secret", false), Some("secret")));
        bases.push((format!("{name}_packed_length"), objstm_file(kind, &key, "", true), None));
    }
    // Edited /Encrypt dictionaries and trailers.
    type Edit = Box<dyn Fn(&mut Dictionary, &mut Dictionary)>;
    let edits: Vec<(&str, Kind, Edit)> = vec![
        ("u_short", Kind::V2(128), Box::new(|d, _| d.set("U", Object::string_literal(vec![1u8; 31])))),
        ("u_long", Kind::V2(128), Box::new(|d, _| d.set("U", Object::string_literal(vec![1u8; 33])))),
        ("o_short", Kind::V1, Box::new(|d, _| d.set("O", Object::string_literal(vec![1u8; 16])))),
        ("u_name", Kind::V1, Box::new(|d, _| d.set("U", Object::Name(b"U".to_vec())))),
        ("o_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"O"); })),
        ("u_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"U"); })),
        ("p_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"P"); })),
        ("p_real", Kind::V4Aes, Box::new(|d, _| d.set("P", Object::Real(1.5)))),
        ("v_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"V"); })),
        ("r_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"R"); })),
        ("v0", Kind::V2(40), Box::new(|d, _| d.set("V", 0))),
        ("v3", Kind::V2(40), Box::new(|d, _| d.set("V", 3))),
        ("v6", Kind::V2(40), Box::new(|d, _| d.set("V", 6))),
        ("v_neg", Kind::V2(40), Box::new(|d, _| d.set("V", -1))),
        ("v_name", Kind::V2(40), Box::new(|d, _| d.set("V", Object::Name(b"V".to_vec())))),
        ("r1", Kind::V2(40), Box::new(|d, _| d.set("R", 1))),
        ("r7", Kind::V2(40), Box::new(|d, _| d.set("R", 7))),
        ("r_str", Kind::V2(40), Box::new(|d, _| d.set("R", Object::string_literal("3")))),
        ("len7", Kind::V2(40), Box::new(|d, _| d.set("Length", 7))),
        ("len41", Kind::V2(40), Box::new(|d, _| d.set("Length", 41))),
        ("len136", Kind::V2(128), Box::new(|d, _| d.set("Length", 136))),
        ("len_neg", Kind::V2(128), Box::new(|d, _| d.set("Length", -8))),
        ("len_name", Kind::V2(128), Box::new(|d, _| d.set("Length", Object::Name(b"L".to_vec())))),
        ("len256_v4", Kind::V4Aes, Box::new(|d, _| d.set("Length", 256))),
        ("len_v1_128", Kind::V1, Box::new(|d, _| d.set("Length", 128))),
        ("v5_r3", Kind::V5, Box::new(|d, _| d.set("R", 3))),
        ("v5_r4_len", Kind::V5, Box::new(|d, _| { d.set("R", 4); d.set("O", Object::string_literal(vec![2u8; 32])); d.set("U", Object::string_literal(vec![2u8; 32])); })),
        ("v2_r6", Kind::V2(128), Box::new(|d, _| d.set("R", 6))),
        ("r6_short_u", Kind::V5, Box::new(|d, _| d.set("U", Object::string_literal(vec![3u8; 47])))),
        ("r6_long_u", Kind::V5, Box::new(|d, _| {
            let mut u = d.get(b"U").unwrap().as_str().unwrap().to_vec();
            u.extend_from_slice(&[0u8; 79]);
            d.set("U", Object::string_literal(u));
        })),
        ("r6_long_o", Kind::V5, Box::new(|d, _| {
            let mut o = d.get(b"O").unwrap().as_str().unwrap().to_vec();
            o.extend_from_slice(&[0u8; 16]);
            d.set("O", Object::string_literal(o));
        })),
        ("r6_short_o", Kind::V5, Box::new(|d, _| d.set("O", Object::string_literal(vec![3u8; 40])))),
        ("r6_ue_missing", Kind::V5, Box::new(|d, _| { d.remove(b"UE"); })),
        ("r6_oe_short", Kind::V5, Box::new(|d, _| d.set("OE", Object::string_literal(vec![3u8; 31])))),
        ("r6_perms_missing", Kind::V5, Box::new(|d, _| { d.remove(b"Perms"); })),
        ("r6_perms_bad", Kind::V5, Box::new(|d, _| d.set("Perms", Object::string_literal(vec![9u8; 16])))),
        ("r6_p_changed", Kind::V5, Box::new(|d, _| d.set("P", -1))),
        ("r6_meta_flip", Kind::V5, Box::new(|d, _| d.set("EncryptMetadata", false))),
        ("r6_ue_bad", Kind::V5, Box::new(|d, _| d.set("UE", Object::string_literal(vec![7u8; 32])))),
        ("r5_as_r6", Kind::R5, Box::new(|d, _| d.set("R", 6))),
        ("r6_as_r5", Kind::V5, Box::new(|d, _| d.set("R", 5))),
        ("meta_int", Kind::V4Aes, Box::new(|d, _| d.set("EncryptMetadata", 1))),
        ("meta_false_r4", Kind::V4Aes, Box::new(|d, _| d.set("EncryptMetadata", false))),
        ("filter_foo", Kind::V4Aes, Box::new(|d, _| d.set("Filter", "Foo"))),
        ("filter_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"Filter"); })),
        ("filter_string", Kind::V4Aes, Box::new(|d, _| d.set("Filter", Object::string_literal("Standard")))),
        ("cf_unknown", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"CFM" => "Foo"}}))),
        ("cf_v2", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"CFM" => "V2"}}))),
        ("cf_identity", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"CFM" => "Identity"}}))),
        ("cf_no_cfm", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"Type" => "CryptFilter"}}))),
        ("cf_wrong_type", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"Type" => "Foo", "CFM" => "AESV2"}}))),
        ("cf_aesv3", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => dictionary! {"CFM" => "AESV3"}}))),
        ("cf_ref", Kind::V4Aes, Box::new(|d, _| d.set("CF", dictionary! {"StdCF" => Object::Reference((1, 0))}))),
        ("cf_missing", Kind::V4Aes, Box::new(|d, _| { d.remove(b"CF"); })),
        ("stmf_other", Kind::V4Aes, Box::new(|d, _| d.set("StmF", "Other"))),
        ("strf_identity", Kind::V4Aes, Box::new(|d, _| d.set("StrF", "Identity"))),
        ("stmf_string", Kind::V4Aes, Box::new(|d, _| d.set("StmF", Object::string_literal("StdCF")))),
        ("v2_with_cf", Kind::V2(128), Box::new(|d, _| { d.set("CF", dictionary! {"StdCF" => dictionary! {"CFM" => "AESV2"}}); d.set("StmF", "StdCF"); })),
        ("id_missing", Kind::V2(128), Box::new(|_, t| { t.remove(b"ID"); })),
        ("id_empty", Kind::V2(128), Box::new(|_, t| t.set("ID", Vec::<Object>::new()))),
        ("id_name", Kind::V2(128), Box::new(|_, t| t.set("ID", vec![Object::Name(b"x".to_vec())]))),
        ("id_string", Kind::V2(128), Box::new(|_, t| t.set("ID", Object::string_literal("x")))),
        ("id_changed", Kind::V2(128), Box::new(|_, t| t.set("ID", vec![Object::string_literal("another id......"), Object::string_literal("x")]))),
        ("id_missing_r6", Kind::V5, Box::new(|_, t| { t.remove(b"ID"); })),
        ("encrypt_direct", Kind::V4Aes, Box::new(|d, t| t.set("Encrypt", Object::Dictionary(d.clone())))),
        ("encrypt_dangling", Kind::V4Aes, Box::new(|_, t| t.set("Encrypt", Object::Reference((999, 0))))),
        ("encrypt_to_int", Kind::V4Aes, Box::new(|_, t| t.set("Encrypt", Object::Reference((1, 0))))),
    ];
    for (name, kind, edit) in &edits {
        let doc = base_doc(1, true);
        let st = state_for(&doc, *kind, "owner", "", true, b"StdCF", &key);
        bases.push((format!("edit_{name}"), encrypted(doc, &st, edit.as_ref(), false), None));
    }
    // Hand-made files for the raw-object pass of `load_encrypted_document`.
    {
        let head = "%PDF-1.4\n1 0 obj\n<</Type/Catalog>>\nendobj\n";
        let f = format!("{head}xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<</Size 2/Root 1 0 R/Encrypt 1 0 R>>\nstartxref\n{}\n%%EOF\n", head.len());
        bases.push(("hand_encrypt_is_catalog".into(), f.into_bytes(), None));
        let f = format!("{head}xref\n0 2\n0000000000 65535 f \n0000000009 00000 f \ntrailer\n<</Size 2/Root 1 0 R/Encrypt 1 0 R>>\nstartxref\n{}\n%%EOF\n", head.len());
        bases.push(("hand_encrypt_no_objects".into(), f.into_bytes(), None));
        let f = format!("{head}xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<</Size 2/Root 1 0 R/Encrypt 5 0 R>>\nstartxref\n{}\n%%EOF\n", head.len());
        bases.push(("hand_encrypt_missing".into(), f.into_bytes(), None));
        // A real file with an extra stream whose bytes hold "endobj", a duplicated header,
        // and a header without "obj".
        let doc = base_doc(1, false);
        let st = state_for(&doc, Kind::V2(128), "owner", "", true, b"StdCF", &key);
        let mut b = encrypted(doc, &st, &none, false);
        let at = b.windows(7).position(|w| w == b"stream\n").unwrap() + 7;
        b[at..at + 6].copy_from_slice(b"endobj");
        bases.push(("hand_endobj_in_stream".into(), b, None));
        let doc = base_doc(1, false);
        let st = state_for(&doc, Kind::V4Aes, "owner", "", true, b"StdCF", &key);
        let mut b = encrypted(doc, &st, &none, false);
        let at = b.windows(8).position(|w| w == b"\n3 0 obj").unwrap() + 1;
        b[at] = b'2';
        bases.push(("hand_duplicate_header".into(), b.clone(), None));
        b[at + 4] = b'X';
        bases.push(("hand_header_no_obj".into(), b, None));
    }
    for (n, b, _) in &bases {
        std::fs::write(format!("{fx}/crypt/{n}.pdf"), b).unwrap();
    }

    let mut cases: Vec<Value> = Vec::new();
    for (n, b, pw) in &bases {
        let mut c = json!({"name": n, "base": format!("crypt/{n}.pdf"), "mut": [], "expect": expect(b, None), "extract": extract(b)});
        if let Some(p) = pw {
            c["with_password"] = with_password(b, p);
        }
        cases.push(c);
    }
    // Byte edits on the encrypted bases: stream bytes (bad padding, garbage), the end of a
    // string, truncation, bit flips anywhere.
    let small: Vec<&(String, Vec<u8>, Option<&str>)> =
        bases.iter().filter(|(n, _, pw)| pw.is_none() && !n.starts_with("edit_")).collect();
    let mut count = 0;
    while count < 200 {
        let (n, b, _) = small[rng.below(small.len())];
        let kind = count % 6;
        let mut muts: Vec<Value> = Vec::new();
        let streams: Vec<usize> = b.windows(7).enumerate().filter(|(_, w)| *w == b"stream\n").map(|(i, _)| i + 7).collect();
        match kind {
            0 | 1 => {
                // A byte inside a stream body: the last block (padding) or anywhere.
                if streams.is_empty() {
                    continue;
                }
                let st = streams[rng.below(streams.len())];
                let end = b[st..].windows(9).position(|w| w == b"endstream").map(|p| st + p).unwrap_or(b.len());
                if end <= st + 1 {
                    continue;
                }
                let at = if kind == 0 { end - 2 - rng.below(2.min(end - st - 1)) } else { st + rng.below(end - st) };
                muts.push(json!(["xor", at, 1 + rng.below(255)]));
            }
            2 => muts.push(json!(["trunc", 1 + rng.below(b.len() - 1)])),
            3 => {
                let at = rng.below(b.len());
                muts.push(json!(["xor", at, 1 << rng.below(8)]));
            }
            4 => {
                // Drop bytes from a stream body (wrong ciphertext length).
                if streams.is_empty() {
                    continue;
                }
                let st = streams[rng.below(streams.len())];
                muts.push(json!(["del", st + rng.below(8), 1 + rng.below(15)]));
            }
            _ => {
                for _ in 0..3 {
                    let at = rng.below(b.len());
                    muts.push(json!(["set", at, rng.below(256)]));
                }
            }
        }
        let input = apply(b.clone(), &muts);
        cases.push(json!({"name": format!("{n}~{count:03}"), "base": format!("crypt/{n}.pdf"), "mut": muts, "expect": expect(&input, None), "extract": extract(&input)}));
        count += 1;
    }
    let doc = json!({
        "generator": "tools/gen_pdf_crypt.rs, lopdf =0.42.0, pdf-extract =0.12.0 (default-features=false), seed 0x5EED",
        "cases": cases,
        "vectors": crypto_vectors(&mut rng),
    });
    let text = serde_json::to_string(&doc).unwrap();
    std::fs::write(format!("{fx}/crypt.json"), &text).unwrap();
    eprintln!("bases {} cases {} json {} bytes", bases.len(), doc["cases"].as_array().unwrap().len(), text.len());
}
