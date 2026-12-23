//! Goldens from the real cff-parser 0.2.0, type1-encoding-parser 0.1.1 and pdf-extract 0.12.0 for
//! the embedded-font reads of `packages/pdf` (fixtures/fonts.json). A bin of a scratch crate (see
//! gen_pdf_fonts.Cargo.toml): `cargo run --release --offline --bin gen_pdf_fonts -- <packages/pdf>`.
//! Three lists: `t1` (`get_encoding_map`), `cff` (`Table::parse` + code to SID table + names) and
//! `pdf` (whole PDFs with a FontFile / FontFile3 stream: pdf-extract's pages, error or panic).
//! A font is stored as hex or as a base case (by name) plus edit recipes (`["trunc",n]`,
//! `["set",pos,byte]`, `["xor",pos,byte]`, `["ins",pos,hex]`, `["del",pos,len]`).
use serde_json::{json, Value};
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
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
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

/// `{"ok": {"n": count, "sha": sha256 of "code name\n" lines, "list": [[code, name]] when short}}`.
fn summary(v: Vec<(u32, String)>) -> Value {
    use sha2::{Digest, Sha256};
    let mut text = String::new();
    for (c, n) in &v {
        text.push_str(&format!("{c} {n}\n"));
    }
    let sha = hex(&Sha256::digest(text.as_bytes()));
    let mut o = json!({"n": v.len(), "sha": sha});
    if v.len() <= 16 {
        o["list"] = json!(v.iter().map(|(c, n)| json!([c, n])).collect::<Vec<_>>());
    }
    json!({"ok": o})
}

// ---- the three crates ----
fn run_t1(b: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| type1_encoding_parser::get_encoding_map(b).expect("encoding")));
    match r {
        Ok(m) => {
            let mut v: Vec<(u32, Vec<u8>)> = m.into_iter().collect();
            v.sort();
            summary(v.iter().map(|(c, n)| (*c, hex(n))).collect())
        }
        Err(_) => json!({"panic": true}),
    }
}

fn run_cff(b: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let table = cff_parser::Table::parse(b).unwrap();
        let enc = table.encoding.get_code_to_sid_table(&table.charset);
        let mut v: Vec<(u8, String)> = enc
            .into_iter()
            .map(|(c, sid)| (c, cff_parser::string_by_id(&table, sid).unwrap().to_string()))
            .collect();
        v.sort();
        v
    }));
    match r {
        Ok(v) => summary(v.iter().map(|(c, n)| (*c as u32, hex(n.as_bytes()))).collect()),
        Err(_) => json!({"panic": true}),
    }
}

fn run_pdf(b: &[u8]) -> Value {
    let b = b.to_vec();
    let h = std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || {
            match catch_unwind(AssertUnwindSafe(|| pdf_extract::extract_text_from_mem_by_pages(&b))) {
                Ok(Ok(pages)) => json!({"ok": pages}),
                Ok(Err(e)) => json!({"err": e.to_string()}),
                Err(_) => json!({"panic": true}),
            }
        })
        .unwrap();
    h.join().unwrap()
}

// ---- CFF builder ----
fn be(v: usize, size: usize) -> Vec<u8> {
    (0..size).rev().map(|i| (v >> (8 * i)) as u8).collect()
}

fn index(items: &[Vec<u8>], osz: usize) -> Vec<u8> {
    if items.is_empty() {
        return vec![0, 0];
    }
    let mut out = be(items.len(), 2);
    out.push(osz as u8);
    let mut off = 1usize;
    out.extend(be(off, osz));
    for it in items {
        off += it.len();
        out.extend(be(off, osz));
    }
    for it in items {
        out.extend(it);
    }
    out
}

fn int5(v: i32) -> Vec<u8> {
    let mut o = vec![29];
    o.extend(v.to_be_bytes());
    o
}

fn real(s: &str) -> Vec<u8> {
    let mut nib: Vec<u8> = s
        .chars()
        .map(|c| match c {
            '0'..='9' => c as u8 - b'0',
            '.' => 10,
            'E' => 11,
            '-' => 14,
            _ => unreachable!(),
        })
        .collect();
    nib.push(15);
    if nib.len() % 2 == 1 {
        nib.push(15);
    }
    let mut o = vec![30];
    for p in nib.chunks(2) {
        o.push(p[0] << 4 | p[1]);
    }
    o
}

#[derive(Clone)]
enum Cs {
    Iso,
    Expert,
    Subset,
    F0(Vec<u16>),
    F1(Vec<(u16, u8)>),
    F2(Vec<(u16, u16)>),
    Raw(i32),
    Absent,
}

#[derive(Clone)]
enum En {
    Std,
    Expert,
    F0(Vec<u8>, Vec<(u8, u16)>),
    F1(Vec<(u8, u8)>, Vec<(u8, u16)>),
    Raw(i32),
    Absent,
}

#[derive(Clone, PartialEq)]
enum Pv {
    Absent,
    Plain,
    Subrs,
    BadSubrs,
}

#[derive(Clone)]
struct Spec {
    osz: usize,
    strings: Vec<String>,
    glyphs: usize,
    cs: Cs,
    en: En,
    pv: Pv,
    cid: Option<u8>, // FDSelect format
    matrix: Option<&'static str>,
    header: usize,
    gsubrs: usize,
    cs_off: Option<i32>,
    small: bool, // operands as `28 hi lo`
    cs_real: Option<&'static str>, // the charset operand as a real
}

impl Spec {
    fn new() -> Spec {
        Spec {
            osz: 2,
            strings: vec!["foo".into(), "bar.alt".into(), "uni20AC".into(), "Euro".into()],
            glyphs: 20,
            cs: Cs::Iso,
            en: En::Std,
            pv: Pv::Absent,
            cid: None,
            matrix: None,
            header: 4,
            gsubrs: 0,
            cs_off: None,
            small: false,
            cs_real: None,
        }
    }
}

struct Built {
    bytes: Vec<u8>,
    top: usize, // where the top dict data starts
}

fn build(sp: &Spec) -> Built {
    let num = |v: i32| -> Vec<u8> {
        if sp.small {
            vec![28, (v >> 8) as u8, v as u8]
        } else {
            int5(v)
        }
    };
    let name = index(&[b"TestFont".to_vec()], sp.osz);
    let strings = index(&sp.strings.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>(), sp.osz);
    let gsubrs = index(&(0..sp.gsubrs).map(|_| vec![11u8]).collect::<Vec<_>>(), sp.osz);
    let charstrings = index(&(0..sp.glyphs).map(|_| vec![14u8]).collect::<Vec<_>>(), sp.osz);
    let g1 = sp.glyphs.saturating_sub(1);
    let mut charset = vec![];
    match &sp.cs {
        Cs::F0(v) => {
            charset.push(0);
            for s in v {
                charset.extend(s.to_be_bytes());
            }
        }
        Cs::F1(v) => {
            charset.push(1);
            for (f, l) in v {
                charset.extend(f.to_be_bytes());
                charset.push(*l);
            }
        }
        Cs::F2(v) => {
            charset.push(2);
            for (f, l) in v {
                charset.extend(f.to_be_bytes());
                charset.extend(l.to_be_bytes());
            }
        }
        _ => {}
    }
    let _ = g1;
    let mut enc = vec![];
    let supp = |enc: &mut Vec<u8>, s: &Vec<(u8, u16)>| {
        enc.push(s.len() as u8);
        for (c, sid) in s {
            enc.push(*c);
            enc.extend(sid.to_be_bytes());
        }
    };
    match &sp.en {
        En::F0(codes, s) => {
            enc.push(if s.is_empty() { 0 } else { 0x80 });
            enc.push(codes.len() as u8);
            enc.extend(codes);
            if !s.is_empty() {
                supp(&mut enc, s);
            }
        }
        En::F1(r, s) => {
            enc.push(if s.is_empty() { 1 } else { 0x81 });
            enc.push(r.len() as u8);
            for (f, l) in r {
                enc.push(*f);
                enc.push(*l);
            }
            if !s.is_empty() {
                supp(&mut enc, s);
            }
        }
        _ => {}
    }
    let mut private = vec![];
    private.extend(int5(500));
    private.push(20);
    private.extend(real("612.5"));
    private.push(21);
    let psize = private.len() + num(0).len() + 1; // + the subrs operand and operator
    let subrs_off = match sp.pv {
        Pv::Subrs => psize as i32,
        Pv::BadSubrs => 0x10000,
        _ => -1,
    };
    if subrs_off >= 0 {
        private.extend(num(subrs_off));
        private.push(19);
    }
    let subrs = if sp.pv == Pv::Subrs { index(&[vec![11u8], vec![11u8, 11]], sp.osz) } else { vec![] };
    let fd_select = match sp.cid {
        Some(0) => {
            let mut v = vec![0u8];
            v.extend(vec![0u8; sp.glyphs]);
            v
        }
        Some(_) => {
            let mut v = vec![3u8, 0, 1, 0, 0, 0];
            v.extend(be(sp.glyphs, 2));
            v
        }
        None => vec![],
    };
    // top dict with fixed-size operands: the length is the same for any offsets
    let top_of = |offs: &[i32; 9]| -> Vec<u8> {
        let mut t = vec![];
        if let Some(m) = sp.matrix {
            for _ in 0..6 {
                t.extend(real(m));
            }
            t.extend([12, 7]);
        }
        if sp.cid.is_some() {
            t.extend(int5(391));
            t.extend(int5(392));
            t.extend(int5(0));
            t.extend([12, 30]);
        }
        if let Some(r) = sp.cs_real {
            t.extend(real(r));
            t.push(15);
        } else if !matches!(sp.cs, Cs::Absent) {
            t.extend(num(offs[0]));
            t.push(15);
        }
        if !matches!(sp.en, En::Absent) {
            t.extend(num(offs[1]));
            t.push(16);
        }
        t.extend(num(offs[2]));
        t.push(17);
        if sp.pv != Pv::Absent {
            t.extend(num(private.len() as i32));
            t.extend(num(offs[3]));
            t.push(18);
        }
        if sp.cid.is_some() {
            t.extend(num(offs[4]));
            t.extend([12, 36]);
            t.extend(num(offs[5]));
            t.extend([12, 37]);
        }
        t
    };
    let top_len = index(&[top_of(&[0; 9])], sp.osz).len();
    let mut pos = sp.header + name.len() + top_len + strings.len() + gsubrs.len();
    let mut offs = [0i32; 9];
    offs[2] = pos as i32;
    pos += charstrings.len();
    offs[0] = match &sp.cs {
        Cs::Iso => 0,
        Cs::Expert => 1,
        Cs::Subset => 2,
        Cs::Raw(v) => *v,
        _ => pos as i32,
    };
    pos += charset.len();
    offs[1] = match &sp.en {
        En::Std => 0,
        En::Expert => 1,
        En::Raw(v) => *v,
        _ => pos as i32,
    };
    pos += enc.len();
    offs[3] = pos as i32;
    if sp.pv != Pv::Absent {
        pos += private.len() + subrs.len();
    }
    // FDArray: one font dict naming the private dict
    let mut fdarray = vec![];
    if sp.cid.is_some() {
        let mut fd = vec![];
        fd.extend(num(private.len() as i32));
        fd.extend(num(offs[3]));
        fd.push(18);
        fdarray = index(&[fd], sp.osz);
        offs[4] = pos as i32;
        pos += fdarray.len();
        offs[5] = pos as i32;
    }
    if let Some(v) = sp.cs_off {
        offs[2] = v;
    }
    let top = top_of(&offs);
    let top_idx = index(&[top], sp.osz);
    let mut out = vec![1, 0, sp.header as u8, sp.osz as u8];
    out.resize(sp.header.max(4), 0);
    out.extend(&name);
    let top_at = out.len() + 3 + 2 * sp.osz;
    out.extend(&top_idx);
    out.extend(&strings);
    out.extend(&gsubrs);
    out.extend(&charstrings);
    out.extend(&charset);
    out.extend(&enc);
    if sp.pv != Pv::Absent {
        out.extend(&private);
        out.extend(&subrs);
    }
    out.extend(&fdarray);
    out.extend(&fd_select);
    Built { bytes: out, top: top_at }
}

// ---- random specs ----
fn rsid(r: &mut Lcg, nstr: usize) -> u16 {
    match r.below(100) {
        0..=69 => 1 + r.below(150) as u16,
        70..=89 => 150 + r.below(240) as u16,
        90..=97 => 391 + r.below(nstr) as u16,
        _ => (391 + nstr + r.below(5)) as u16, // dangling
    }
}

fn random_spec(r: &mut Lcg) -> Spec {
    let mut sp = Spec::new();
    sp.osz = 1 + r.below(4);
    let strs = ["alpha", "beta.sc", "x", "uni0041", "a b", "zapfdingbats", "a1", "a100", "ff", "Lslash"];
    sp.strings = (0..r.below(8)).map(|i| strs[(i + r.below(3)) % strs.len()].to_string()).collect();
    if r.chance(3) {
        sp.strings.push("\u{ff}bad".into());
    }
    let n = sp.strings.len();
    sp.glyphs = [1, 2, 5, 20, 40, 80, 130][r.below(7)] + r.below(3);
    sp.header = if r.chance(10) { 4 + r.below(6) } else { 4 };
    sp.gsubrs = if r.chance(20) { 1 + r.below(3) } else { 0 };
    sp.small = r.chance(25);
    sp.pv = [Pv::Absent, Pv::Plain, Pv::Subrs, Pv::Subrs, Pv::BadSubrs][r.below(5)].clone();
    let g1 = sp.glyphs - 1;
    let cid = r.chance(20);
    if cid {
        sp.cid = Some([0, 3][r.below(2)]);
    }
    if r.chance(30) {
        sp.matrix = Some(["0.001", "0.0005", "1E-3", "-1.5"][r.below(4)]);
    }
    // a charset: custom when CID (it has no predefined one)
    let kind = if cid { 3 + r.below(3) } else { r.below(7) };
    let cover = |r: &mut Lcg, total: usize, wide: bool| -> Vec<(u16, u16)> {
        let mut v = vec![];
        let mut left = total;
        while left > 0 {
            let take = 1 + r.below(left.min(if wide { 300 } else { 100 }));
            let take = if wide { take } else { take.min(256) };
            v.push((rsid(r, n.max(1)), (take - 1) as u16));
            left -= take;
        }
        if r.chance(5) && !v.is_empty() {
            v[0].1 = v[0].1.wrapping_add(1);
        }
        v
    };
    sp.cs = match kind {
        0 => Cs::Iso,
        1 => Cs::Expert,
        2 => Cs::Subset,
        3 => Cs::F0((0..g1 + if r.chance(5) { 1 } else { 0 }).map(|_| rsid(r, n.max(1))).collect()),
        4 => Cs::F1(cover(r, g1, false).into_iter().map(|(f, l)| (f, l as u8)).collect()),
        5 => Cs::F2(cover(r, g1, true)),
        _ => Cs::Absent,
    };
    // an encoding
    let supp = |r: &mut Lcg| -> Vec<(u8, u16)> {
        if r.chance(25) {
            (0..1 + r.below(3)).map(|_| (r.below(256) as u8, rsid(r, 3))).collect()
        } else {
            vec![]
        }
    };
    sp.en = match r.below(7) {
        0 => En::Std,
        1 => En::Expert,
        2 | 3 => {
            let k = r.below(g1.min(255) + 1);
            let s = supp(r);
            En::F0((0..k).map(|_| (32 + r.below(200)) as u8).collect(), s)
        }
        4 | 5 => {
            let mut rs = vec![];
            let mut total = 0;
            for _ in 0..1 + r.below(4) {
                let f = (32 + r.below(200)) as u8;
                let l = r.below(40) as u8;
                total += f.saturating_add(l) as usize - f as usize + 1;
                rs.push((f, l));
            }
            let _ = total;
            let s = supp(r);
            En::F1(rs, s)
        }
        _ => En::Absent,
    };
    sp
}

// ---- hand-built cases ----
fn hand_specs() -> Vec<(String, Spec)> {
    let mut v: Vec<(String, Spec)> = vec![];
    let mut add = |n: &str, f: &dyn Fn(&mut Spec)| {
        let mut s = Spec::new();
        f(&mut s);
        v.push((n.to_string(), s));
    };
    add("plain", &|_| {});
    add("expert_enc", &|s| s.en = En::Expert);
    add("expert_cs", &|s| s.cs = Cs::Expert);
    add("subset_cs_f0enc", &|s| {
        s.cs = Cs::Subset;
        s.en = En::F0(vec![65, 66, 67, 68, 69], vec![]);
    });
    add("iso_f0enc_long", &|s| {
        s.glyphs = 300;
        s.en = En::F0((0..255).map(|i| i as u8).collect(), vec![]);
    });
    add("f0_charset_f0_enc", &|s| {
        s.cs = Cs::F0((1..20).collect());
        s.en = En::F0((65..84).collect(), vec![]);
    });
    add("f0_charset_f1_enc", &|s| {
        s.cs = Cs::F0((20..39).collect());
        s.en = En::F1(vec![(65, 9), (97, 9)], vec![]);
    });
    add("f1_charset", &|s| {
        s.cs = Cs::F1(vec![(1, 9), (50, 8)]);
        s.en = En::F0((65..84).collect(), vec![]);
    });
    add("f2_charset", &|s| {
        s.cs = Cs::F2(vec![(1, 4), (100, 13)]);
        s.en = En::F0((65..84).collect(), vec![]);
    });
    add("f2_wrap", &|s| {
        s.glyphs = 4;
        s.cs = Cs::F2(vec![(65535, 0), (65535, 0), (65534, 0)]);
        s.en = En::F0(vec![65, 66, 67], vec![]);
    });
    add("f1_wrap", &|s| {
        s.glyphs = 4;
        s.cs = Cs::F1(vec![(65535, 1), (65534, 0)]);
        s.en = En::F0(vec![65, 66, 67], vec![]);
    });
    add("f2_wrap_long", &|s| {
        s.glyphs = 4;
        s.cs = Cs::F2(vec![(65535, 0), (1, 1)]);
        s.en = En::F0(vec![65, 66, 67], vec![]);
    });
    add("f2_wrap_late", &|s| {
        s.glyphs = 4;
        s.cs = Cs::F2(vec![(1, 1), (65535, 0)]);
        s.en = En::F0(vec![65, 66], vec![]);
    });
    add("f1_wrap_late", &|s| {
        s.glyphs = 5;
        s.cs = Cs::F1(vec![(1, 1), (65535, 1)]);
        s.en = En::F0(vec![65, 66], vec![]);
    });
    add("f1_wrap_late_3", &|s| {
        s.glyphs = 5;
        s.cs = Cs::F1(vec![(1, 1), (65535, 1)]);
        s.en = En::F0(vec![65, 66, 67], vec![]);
    });
    add("custom_strings", &|s| {
        s.cs = Cs::F0((391..410).collect());
        s.en = En::F0((65..84).collect(), vec![]);
    });
    add("dup_codes", &|s| {
        s.cs = Cs::F0((1..20).collect());
        s.en = En::F0(vec![65, 65, 66, 65], vec![]);
    });
    add("enc_f1_overlap", &|s| {
        s.cs = Cs::F0((1..20).collect());
        s.en = En::F1(vec![(250, 20), (0, 3)], vec![]);
    });
    add("supplement", &|s| s.en = En::F0(vec![65], vec![(200, 5), (201, 391)]));
    add("one_glyph", &|s| {
        s.glyphs = 1;
        s.cs = Cs::F0(vec![]);
    });
    add("cid_fd0", &|s| {
        s.cid = Some(0);
        s.cs = Cs::F0((1..20).collect());
    });
    add("cid_fd3", &|s| {
        s.cid = Some(3);
        s.cs = Cs::F1(vec![(1, 18)]);
        s.pv = Pv::Subrs;
    });
    add("cid_iso_charset", &|s| {
        s.cid = Some(0);
        s.cs = Cs::Iso;
    });
    add("cid_no_charset", &|s| {
        s.cid = Some(0);
        s.cs = Cs::Absent;
    });
    add("private", &|s| s.pv = Pv::Plain);
    add("subrs", &|s| s.pv = Pv::Subrs);
    add("bad_subrs", &|s| s.pv = Pv::BadSubrs);
    add("matrix", &|s| s.matrix = Some("0.001"));
    for (n, r) in [("zero", "0"), ("one", "1"), ("two", "2"), ("frac", "1.9"), ("neg", "-1"), ("tiny", "1E-999"), ("huge", "1E999"), ("nan_like", "E5"), ("dot", "."), ("exp", "2E0"), ("trail", "1.")] {
        add(&format!("real_cs_{n}"), &|s| s.cs_real = Some(r));
    }
    add("small_ints", &|s| s.small = true);
    add("small_ints_cid", &|s| {
        s.small = true;
        s.cid = Some(3);
        s.cs = Cs::F1(vec![(1, 18)]);
        s.pv = Pv::Subrs;
    });
    add("header_8", &|s| s.header = 8);
    add("header_255", &|s| s.header = 255);
    add("gsubrs", &|s| s.gsubrs = 3);
    add("no_charstrings", &|s| s.glyphs = 0);
    add("charstrings_off_huge", &|s| s.cs_off = Some(0x7fffffff));
    add("charstrings_off_neg", &|s| s.cs_off = Some(-5));
    add("charstrings_off_zero", &|s| s.cs_off = Some(0));
    add("charset_off_huge", &|s| s.cs = Cs::Raw(0x7ffffff0));
    add("charset_off_eof", &|s| s.cs = Cs::Raw(100000));
    add("enc_off_huge", &|s| s.en = En::Raw(0x7ffffff0));
    for osz in 1..=4 {
        add(&format!("osz{osz}"), &|s| s.osz = osz);
    }
    add("many_glyphs", &|s| {
        s.glyphs = 1000;
        s.cs = Cs::F0((0..999).map(|i| 1 + (i % 300) as u16).collect());
        s.en = En::F0((0..255).map(|i| i as u8).collect(), vec![]);
    });
    v
}

fn mutate(r: &mut Lcg, len: usize, head: usize) -> Vec<Value> {
    let mut e = vec![];
    for _ in 0..1 + r.below(3) {
        let pos = if r.chance(70) { r.below(head.min(len)) } else { r.below(len) };
        match r.below(7) {
            0 => e.push(json!(["trunc", 1 + r.below(len - 1)])),
            1 | 2 => e.push(json!(["xor", pos, 1 + r.below(255)])),
            3 => {
                let b = [0u8, 1, 2, 3, 4, 0x7f, 0x80, 0xff][r.below(8)];
                e.push(json!(["set", pos, b]))
            }
            4 => e.push(json!(["del", pos, 1 + r.below(8)])),
            5 => {
                let b = [0u8, 1, 4, 0xff][r.below(4)];
                e.push(json!(["ins", pos, hex(&[b])]))
            }
            _ => e.push(json!(["set", pos, r.below(256)])),
        }
    }
    e
}

// ---- Type 1 ----
fn t1_bases(r: &mut Lcg) -> Vec<(String, Vec<u8>)> {
    let head = "%!PS-AdobeFont-1.0: TestFont 001.000\n%%CreationDate: Mon Jan 1 2024\n%%Copyright: none\n11 dict begin\n/FontInfo 5 dict dup begin\n/version (001.000) readonly def\n/FullName (Test Font) readonly def\nend readonly def\n/FontName /TestFont def\n/PaintType 0 def\n/FontType 1 def\n/FontMatrix [0.001 0 0 0.001 0 0] readonly def\n";
    let tail = "/FontBBox{-168 -218 1000 898}readonly def\ncurrentdict end\ncurrentfile eexec\n";
    let junk = |r: &mut Lcg, n: usize| -> Vec<u8> { (0..n).map(|_| r.below(256) as u8).collect() };
    let names = ["space", "exclam", "A", "B", "a", "b", "Euro", "uni20AC", "foo", ".notdef", "a#41", "fi", "bullet", "zero", "one", "a1", "g2"];
    let mut v: Vec<(String, Vec<u8>)> = vec![];
    let mut add = |n: &str, s: String, bin: Vec<u8>| {
        let mut b = s.into_bytes();
        b.extend(bin);
        v.push((n.to_string(), b));
    };
    add("std", format!("{head}/Encoding StandardEncoding def\n{tail}"), junk(r, 40));
    let mut custom = String::from("/Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\n");
    for (i, n) in names.iter().enumerate() {
        custom.push_str(&format!("dup {} /{} put\n", 32 + i * 3, n));
    }
    custom.push_str("readonly def\n");
    add("custom", format!("{head}{custom}{tail}"), junk(r, 64));
    add("remap", format!("{head}/Encoding 256 array\ndup 65 /B put\ndup 66 /A put\ndup 200 /Euro put\ndup 201 /uni20AC put\ndup 202 /fi put\ndup 100 /bullet put\nreadonly def\n{tail}"), junk(r, 20));
    add("custom_ws", format!("{head}%c\n  /Encoding\t256 array\r\n0 1 255 {{1 index exch /.notdef put}} for\r%x\ndup 65/A put\ndup 66 /B put dup 67 /C put\n readonly def\n{tail}"), vec![]);
    add("custom_text_after", format!("{head}/Encoding 256 array\ndup 65 /A put\nreadonly def\n{tail}dup 66 /B put\n/Subrs 5 array\n"), vec![]);
    add("dup_put", format!("{head}/Encoding 256 array\ndup 65 /A put\ndup 65 /B put\ndup -1 /C put\ndup 4294967297 /D put\nreadonly def\n{tail}"), vec![]);
    add("two_encodings", format!("{head}/Encoding 256 array\ndup 65 /A put\ndef /Encoding 10 array\ndup 66 /B put\ndef\n{tail}"), vec![]);
    add("def_missing", format!("{head}/Encoding 256 array\ndup 65 /A put\ndup 66 /B put\n"), vec![]);
    add("subrs_first", format!("{head}/Subrs 5 array\ndup 0 15 RD xxxxxxxxxxxxxxx NP\n/Encoding 256 array\ndup 65 /A put\nreadonly def\n"), vec![]);
    add("array_no_name", "256 array dup 65 /A put def".into(), vec![]);
    add("array_name_not_int", "/Encoding /x array dup 65 /A put def".into(), vec![]);
    add("array_prev_not_name", "1 2 array".into(), vec![]);
    add("put_not_name", "/Encoding 3 array dup /A 65 put def".into(), vec![]);
    add("put_not_int", "/Encoding 3 array dup /A /B put def".into(), vec![]);
    add("put_first", "/Encoding 3 array put".into(), vec![]);
    add("hex_string", format!("{head}/UniqueID <1A2b> def /Encoding 256 array dup 65 /A put def\n"), vec![]);
    add("hex_spaced", format!("{head}/X <1A 2b> def /Encoding 256 array dup 65 /A put def\n"), vec![]);
    add("literal_strings", format!("{head}/N (a(b)c\\)\\n\\101\\\n) def /Encoding 256 array dup 65 /A put def\n"), vec![]);
    add("dict_value", format!("{head}/D << /A 1 /B (x) >> def /Encoding 256 array dup 65 /A put def\n"), vec![]);
    add("dict_bad_key", b"/D << /\xff 1 >> def /Encoding 256 array dup 65 /A put def".iter().map(|b| *b as char).collect::<String>(), vec![]);
    add("proc_nested", format!("{head}/P {{ {{ {{ dup /A put }} }} }} def /Encoding 256 array dup 65 /A put def\n"), vec![]);
    add("numbers", "/N 1.5 def /M .5 def /K 99999999999999999999 def /Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("true_false", "true false /Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("array_value", "[ 1 2 /A ] /Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("unterminated_array", "[ 1 2 /Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("binary_start", String::new(), vec![0x80, 0x01, 0x02]);
    add("empty", String::new(), vec![]);
    add("only_comment", "% hello\n".into(), vec![]);
    add("comment_no_eol", "% hello".into(), vec![]);
    add("space_comments", "  %a\n  %b\n\t%c\r\n/Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("op_chars", "foo* bar' baz\" /Encoding 256 array dup 65 /A put def".into(), vec![]);
    add("name_hash", "/Encoding 256 array dup 65 /A#42 put dup 66 /#4a put dup 67 /C#zz put def".into(), vec![]);
    add("utf8_names", "/Encoding 256 array dup 65 /\u{e9}t\u{e9} put def".into(), vec![]);
    add("plus_minus", "/Encoding 256 array dup +65 /A put dup -66 /B put dup 1+2 /C put def".into(), vec![]);
    add("array_i_lt_2", "/E 256 array".into(), vec![]);
    v
}

// ---- PDF wrapper ----
fn pdf_with_font(font_file_key: &str, file_dict: &str, font: &[u8], subtype: &str, extra: &str) -> Vec<u8> {
    let mut shown = String::new();
    for c in (32..=126u32).chain(160..=175).chain(200..=215) {
        shown.push_str(&format!("\\{:03o}", c));
    }
    let content = format!("BT /F1 12 Tf 72 700 Td ({shown}) Tj ET");
    let objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec()),
        (3, b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec()),
        (4, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes()),
        (
            5,
            format!("<< /Type /Font /Subtype /{subtype} /BaseFont /TestFont /FontDescriptor 6 0 R {extra} >>")
                .into_bytes(),
        ),
        (6, format!("<< /Type /FontDescriptor /FontName /TestFont /Flags 4 /{font_file_key} 7 0 R >>").into_bytes()),
        (7, {
            let mut o = format!("<< /Length {} {file_dict} >>\nstream\n", font.len()).into_bytes();
            o.extend(font);
            o.extend(b"\nendstream");
            o
        }),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = vec![];
    for (n, body) in &objs {
        offs.push(out.len());
        out.extend(format!("{n} 0 obj\n").into_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).into_bytes());
    for o in &offs {
        out.extend(format!("{o:010} 00000 n \n").into_bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).into_bytes());
    out
}

fn main() {
    if std::env::var("GEN_DEBUG").is_err() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let root = std::env::args().nth(1).expect("packages/pdf dir");
    let mut r = Lcg(0x5EED);

    // ---- cff ----
    let mut cff: Vec<Value> = vec![];
    let mut bases: Vec<(String, Vec<u8>)> = vec![];
    for (name, sp) in hand_specs() {
        let b = build(&sp);
        let name = format!("h_{name}");
        cff.push(json!({"name": name, "hex": hex(&b.bytes), "expect": run_cff(&b.bytes)}));
        bases.push((name, b.bytes));
    }
    // hand pokes into a plain font's top dict (operands are int5: 4 value bytes after the 29)
    let plain = build(&{
        let mut s = Spec::new();
        s.pv = Pv::Subrs;
        s.matrix = Some("0.001");
        s
    });
    let mut pokes: Vec<(String, Vec<Value>)> = vec![];
    let tdict = plain.top;
    // top dict layout: matrix (6 reals + op) then charset, encoding, charstrings, private(size, off)
    let _ = tdict;
    for (i, name) in ["huge", "neg", "zero", "max"].iter().enumerate() {
        let val = [0x7ffffff0u32, 0xfffffff0, 0, 0x7fffffff][i];
        // find every `1d` operand by scanning the top dict region
        let mut at = plain.top;
        let mut n = 0;
        while at + 5 < plain.bytes.len().min(plain.top + 80) {
            if plain.bytes[at] == 29 {
                let mut e = vec![];
                for (k, b) in val.to_be_bytes().iter().enumerate() {
                    e.push(json!(["set", at + 1 + k, b]));
                }
                pokes.push((format!("poke_{name}_{n}"), e));
                n += 1;
                at += 5;
            } else {
                at += 1;
            }
        }
    }
    bases.push(("plain_sub".into(), plain.bytes.clone()));
    cff.push(json!({"name": "plain_sub", "hex": hex(&plain.bytes), "expect": run_cff(&plain.bytes)}));
    for (name, e) in pokes {
        let b = apply(plain.bytes.clone(), &e);
        cff.push(json!({"name": name, "base": "plain_sub", "mut": e, "expect": run_cff(&b)}));
    }
    // random specs
    for i in 0..170 {
        let sp = random_spec(&mut r);
        let b = build(&sp);
        let name = format!("r_{i}");
        cff.push(json!({"name": name, "hex": hex(&b.bytes), "expect": run_cff(&b.bytes)}));
        bases.push((name, b.bytes));
    }
    // mutants of the first 60 bases after the hand ones, plus the hand ones
    for i in 0..bases.len().min(70) + 0 {
        let (bn, bb) = (bases[i].0.clone(), bases[i].1.clone());
        if bb.len() < 8 {
            continue;
        }
        for k in 0..6 {
            let e = mutate(&mut r, bb.len(), 120);
            let b = apply(bb.clone(), &e);
            cff.push(json!({"name": format!("m_{bn}_{k}"), "base": bn, "mut": e, "expect": run_cff(&b)}));
        }
    }
    for i in 70..bases.len() {
        if r.chance(60) {
            let (bn, bb) = (bases[i].0.clone(), bases[i].1.clone());
            let e = mutate(&mut r, bb.len(), 120);
            let b = apply(bb.clone(), &e);
            cff.push(json!({"name": format!("m_{bn}"), "base": bn, "mut": e, "expect": run_cff(&b)}));
        }
    }

    // ---- type 1 ----
    let mut t1: Vec<Value> = vec![];
    let tb = t1_bases(&mut r);
    for (n, b) in &tb {
        t1.push(json!({"name": format!("t_{n}"), "hex": hex(b), "expect": run_t1(b)}));
    }
    for (n, b) in &tb {
        if b.len() < 8 {
            continue;
        }
        for k in 0..12 {
            let e = mutate(&mut r, b.len(), b.len());
            let m = apply(b.clone(), &e);
            t1.push(json!({"name": format!("tm_{n}_{k}"), "base": format!("t_{n}"), "mut": e, "expect": run_t1(&m)}));
        }
    }

    // ---- whole PDFs ----
    let mut pdf: Vec<Value> = vec![];
    let mut add_cff = |name: String, font: &[u8], extra: &str| {
        let extra = if extra.is_empty() { "/Encoding /WinAnsiEncoding" } else { extra };
        let p = pdf_with_font("FontFile3", "/Subtype /Type1C", font, "Type1", extra);
        pdf.push(json!({"name": name, "hex": hex(&p), "expect": run_pdf(&p)}));
    };
    for (n, b) in bases.iter().filter(|b| b.0.starts_with("h_")).take(30) {
        add_cff(format!("p_{n}"), b, "");
    }
    for i in 0..10 {
        let sp = random_spec(&mut r);
        let b = build(&sp);
        add_cff(format!("p_r{i}"), &b.bytes, "");
    }
    let sub = build(&Spec::new());
    add_cff("p_enc_name".into(), &sub.bytes, "/Encoding /WinAnsiEncoding");
    add_cff("p_enc_diff".into(), &sub.bytes, "/Encoding << /Differences [65 /Z /Y] >>");
    let mut tomap = Spec::new();
    tomap.cs = Cs::F0((1..20).collect());
    tomap.en = En::F0((65..84).collect(), vec![]);
    let tb2 = build(&tomap);
    add_cff("p_f0".into(), &tb2.bytes, "");
    let mut add_t1 = |name: String, font: &[u8], extra: &str| {
        let p = pdf_with_font("FontFile", "/Length1 100 /Length2 0 /Length3 0", font, "Type1", extra);
        pdf.push(json!({"name": name, "hex": hex(&p), "expect": run_pdf(&p)}));
    };
    for (n, b) in tb.iter().filter(|b| b.1.len() > 8) {
        add_t1(format!("p_t_{n}"), b, "");
    }
    for (n, b) in tb.iter().take(4) {
        add_t1(format!("p_te_{n}"), b, "/Encoding /MacRomanEncoding");
    }
    // the same fonts as a TrueType/other subtype: no embedded read
    let p = pdf_with_font("FontFile", "/Length1 1", &tb[1].1, "TrueType", "");
    pdf.push(json!({"name": "p_t1_as_truetype", "hex": hex(&p), "expect": run_pdf(&p)}));

    let out = json!({
        "generator": "tools/gen_pdf_fonts.rs (cff-parser 0.2.0, type1-encoding-parser 0.1.1, pdf-extract 0.12.0)",
        "cff": cff, "t1": t1, "pdf": pdf,
    });
    let text = serde_json::to_string(&out).unwrap();
    std::fs::write(format!("{root}/fixtures/fonts.json"), &text).unwrap();
    eprintln!("cff {} t1 {} pdf {} bytes {}", out["cff"].as_array().unwrap().len(), out["t1"].as_array().unwrap().len(), out["pdf"].as_array().unwrap().len(), text.len());
    let ok = |l: &str, k: &str| out[l].as_array().unwrap().iter().filter(|c| c["expect"].get(k).is_some()).count();
    eprintln!("cff ok {} panic {} ; t1 ok {} panic {} ; pdf ok {} err {} panic {}", ok("cff", "ok"), ok("cff", "panic"), ok("t1", "ok"), ok("t1", "panic"), ok("pdf", "ok"), ok("pdf", "err"), ok("pdf", "panic"));
}
