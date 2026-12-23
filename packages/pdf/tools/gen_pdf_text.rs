//! Goldens from the real pdf-extract 0.12.0 for `packages/pdf` text extraction
//! (fixtures/text.json). A bin of a scratch crate (see gen_pdf_text.Cargo.toml):
//! `cargo run --release --offline --bin gen_pdf_text -- <packages/pdf>`.
//! Each case records `extract_text_from_mem_by_pages` as `{"ok":[pages]}`, `{"err":text}`
//! or `{"panic":true}`; a PDF is stored as hex or as a base case plus edit recipes
//! (`["trunc",n]`, `["set",pos,byte]`, `["xor",pos,byte]`, `["ins",pos,hex]`, `["del",pos,len]`).
//! Every extraction runs in a child process (a stack overflow or runaway case is dropped).
use serde_json::{json, Value};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

fn run_extract(bytes: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| pdf_extract::extract_text_from_mem_by_pages(bytes)));
    match r {
        Ok(Ok(pages)) => json!({"ok": pages}),
        Ok(Err(e)) => json!({"err": e.to_string()}),
        Err(_) => json!({"panic": true}),
    }
}

fn run_cmap(kind: &str, bytes: &[u8]) -> Value {
    let r = catch_unwind(AssertUnwindSafe(|| match kind {
        "unicode" => adobe_cmap_parser::get_unicode_map(bytes).map(|m| {
            let mut v: Vec<(u32, Vec<u8>)> = m.into_iter().collect();
            v.sort();
            json!({"ok": v.iter().map(|(k, s)| json!([k, hex(s)])).collect::<Vec<_>>()})
        }),
        _ => adobe_cmap_parser::get_byte_mapping(bytes).map(|m| {
            json!({"ok": {
                "codespace": m.codespace.iter().map(|c| json!([c.width, c.start, c.end])).collect::<Vec<_>>(),
                "cid": m.cid.iter().map(|c| json!([c.src_code_lo, c.src_code_hi, c.dst_CID_lo])).collect::<Vec<_>>(),
            }})
        }),
    }));
    match r {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => json!({"err": e}),
        Err(_) => json!({"panic": true}),
    }
}

/// Child mode: `gen_pdf_text child <file>` or `child-cmap <kind> <file>` prints the record.
fn child(args: &[String]) {
    std::panic::set_hook(Box::new(|_| {}));
    if args[1] == "child-hash" {
        // `child-hash <file>`: one line `kind pages sha256` (used to compare real files)
        use sha2::{Digest, Sha256};
        let bytes = std::fs::read(&args[2]).unwrap();
        let r = catch_unwind(AssertUnwindSafe(|| pdf_extract::extract_text_from_mem_by_pages(&bytes)));
        match r {
            Ok(Ok(pages)) => {
                let mut h = Sha256::new();
                for p in &pages {
                    h.update(p.as_bytes());
                    h.update([0u8]);
                }
                println!("ok {} {}", pages.len(), hex(&h.finalize()));
            }
            Ok(Err(e)) => println!("err {}", e),
            Err(_) => println!("panic"),
        }
        return;
    }
    if args[1] == "child-bench" {
        // `child-bench`: the bench document of src/text_tests.shiba, MB/s of extraction
        let data = bench_pdf();
        let t = Instant::now();
        let mut n = 0;
        while t.elapsed() < Duration::from_secs(3) {
            let pages = pdf_extract::extract_text_from_mem_by_pages(&data).unwrap();
            n += pages.len();
        }
        let secs = t.elapsed().as_secs_f64();
        println!("rust: {:.2} MB/s of PDF ({} bytes, {} runs)", data.len() as f64 * (n as f64) / 1048576.0 / secs, data.len(), n);
        return;
    }
    let v = if args[1] == "child" {
        run_extract(&std::fs::read(&args[2]).unwrap())
    } else {
        run_cmap(&args[2], &std::fs::read(&args[3]).unwrap())
    };
    println!("{v}");
}

fn spawn_run(tmp: &str, mode: &[&str], bytes: &[u8]) -> Option<Value> {
    let path = format!("{tmp}/in.bin");
    std::fs::write(&path, bytes).unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    for m in mode {
        cmd.arg(m);
    }
    let mut c = cmd.arg(&path).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let t0 = Instant::now();
    loop {
        match c.try_wait().unwrap() {
            Some(st) => {
                if !st.success() {
                    return None;
                }
                break;
            }
            None => {
                if t0.elapsed() > Duration::from_secs(5) {
                    let _ = c.kill();
                    let _ = c.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    let mut out = String::new();
    use std::io::Read;
    c.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    serde_json::from_str(out.trim()).ok()
}

/// A classic PDF: `objs` are `(number, body)`; offsets are right.
fn build(objs: &[(u32, String)]) -> Vec<u8> {
    let mut out = "%PDF-1.4\n%\u{e2}\u{e3}\u{cf}\u{d3}\n".as_bytes().to_vec();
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
            Some(o) => out.extend_from_slice(format!("{:010} 00000 n \n", o.1).as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n", max + 1).as_bytes(),
    );
    out
}

/// The document the throughput bench reads: 6000 lines of kerned text, one page.
fn bench_pdf() -> Vec<u8> {
    let mut c = String::new();
    for i in 0..6000 {
        let y = 760 - (i % 60) * 12;
        c.push_str(&format!("BT /F1 10 Tf 72 {y} Td [(The quick brown fox ) -20 (jumps over ) 15 (the lazy dog {i})] TJ ET\n"));
    }
    Doc::new(&[&c]).font("F1", &t1("Helvetica", "/Encoding /WinAnsiEncoding")).bytes()
}

fn stream(extra: &str, data: &str) -> String {
    format!("<< {extra} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

/// One-page-per-content document. `fonts`: (resource name, font object body); `res_extra`:
/// more resource entries; `extra`: more objects; `pages_extra`: entries of the /Pages node.
struct Doc {
    fonts: Vec<(String, String)>,
    contents: Vec<String>,
    res_extra: String,
    page_extra: String,
    pages_extra: String,
    extra: Vec<(u32, String)>,
    no_media_box: bool,
    no_res: bool,
    media_box: String,
}

impl Doc {
    fn new(contents: &[&str]) -> Doc {
        Doc {
            fonts: vec![],
            contents: contents.iter().map(|s| s.to_string()).collect(),
            res_extra: String::new(),
            page_extra: String::new(),
            pages_extra: String::new(),
            extra: vec![],
            no_media_box: false,
            no_res: false,
            media_box: "[0 0 612 792]".into(),
        }
    }
    fn font(mut self, name: &str, body: &str) -> Doc {
        self.fonts.push((name.into(), body.into()));
        self
    }
    fn res(mut self, s: &str) -> Doc {
        self.res_extra.push_str(s);
        self
    }
    fn obj(mut self, n: u32, body: &str) -> Doc {
        self.extra.push((n, body.into()));
        self
    }
    fn page(mut self, s: &str) -> Doc {
        self.page_extra.push_str(s);
        self
    }
    fn pages(mut self, s: &str) -> Doc {
        self.pages_extra.push_str(s);
        self
    }
    fn bytes(&self) -> Vec<u8> {
        let mut objs: Vec<(u32, String)> = vec![];
        let kids: Vec<String> = (0..self.contents.len()).map(|i| format!("{} 0 R", 50 + i)).collect();
        objs.push((1, "<< /Type /Catalog /Pages 2 0 R >>".into()));
        let mb = if self.no_media_box { String::new() } else { format!("/MediaBox {}", self.media_box) };
        objs.push((
            2,
            format!("<< /Type /Pages /Kids [{}] /Count {} {mb} {} >>", kids.join(" "), kids.len(), self.pages_extra),
        ));
        let fonts: Vec<String> =
            self.fonts.iter().enumerate().map(|(i, f)| format!("/{} {} 0 R", f.0, 10 + i)).collect();
        for (i, f) in self.fonts.iter().enumerate() {
            objs.push((10 + i as u32, f.1.clone()));
        }
        let res = format!("<< /Font << {} >> {} >>", fonts.join(" "), self.res_extra);
        let on_pages = self.pages_extra.contains("@RES");
        let auto = !on_pages && !self.page_extra.contains("/Resources") && !self.no_res;
        let res_entry = if auto { format!("/Resources {res}") } else { String::new() };
        for (i, c) in self.contents.iter().enumerate() {
            objs.push((50 + i as u32, format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R {} {res_entry} >>", 100 + i, self.page_extra)));
            objs.push((100 + i as u32, stream("", c)));
        }
        if on_pages {
            objs[1].1 = objs[1].1.replace("@RES", &format!("/Resources {res}"));
        }
        objs.extend(self.extra.iter().cloned());
        build(&objs)
    }
}

const CORE: [&str; 14] = [
    "Courier-Bold", "Courier-BoldOblique", "Courier-Oblique", "Courier", "Helvetica-Bold",
    "Helvetica-BoldOblique", "Helvetica-Oblique", "Helvetica", "Symbol", "Times-Bold", "Times-BoldItalic",
    "Times-Italic", "Times-Roman", "ZapfDingbats",
];

fn t1(base: &str, enc: &str) -> String {
    format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} {enc} >>")
}

fn cmap_text(body: &str) -> String {
    format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n{body}\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    )
}

fn cid_font(enc: &str, tounicode: Option<u32>, desc_extra: &str) -> String {
    let tu = tounicode.map(|n| format!("/ToUnicode {n} 0 R")).unwrap_or_default();
    format!("<< /Type /Font /Subtype /Type0 /BaseFont /Test /Encoding {enc} /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Test /FontDescriptor << /Type /FontDescriptor /FontName /Test >> {desc_extra} >>] {tu} >>")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1].starts_with("child") {
        child(&args);
        return;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let out_dir = args[1].clone();
    let tmp = std::env::temp_dir().join("gen_pdf_text_tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let tmp = tmp.to_str().unwrap().to_string();
    let mut rng = Lcg(0x5EED);

    // (name, bytes, mutable)
    let mut bases: Vec<(String, Vec<u8>, bool)> = vec![];
    let txt = "(Hello, World! \\344\\366\\374 \\200\\201 \\377 fi \\(par\\) )";
    let show = |s: &str| format!("BT /F1 12 Tf 72 700 Td {s} Tj ET");

    // A. core fonts x encodings
    let encs = [
        ("none", String::new()),
        ("win", "/Encoding /WinAnsiEncoding".to_string()),
        ("mac", "/Encoding /MacRomanEncoding".to_string()),
        ("macexp", "/Encoding /MacExpertEncoding".to_string()),
        ("diff", "/Encoding << /Type /Encoding /Differences [65 /Aacute /B 200 /eacute /fi 97 /alpha /a1] >>".to_string()),
        ("diffwin", "/Encoding << /BaseEncoding /WinAnsiEncoding /Differences [32 /space 97 /Euro] >>".to_string()),
        ("std", "/Encoding /StandardEncoding".to_string()),
    ];
    for base in CORE {
        for (en, e) in &encs {
            let d = Doc::new(&[&show(txt)]).font("F1", &t1(base, e));
            bases.push((format!("core_{base}_{en}"), d.bytes(), true));
        }
    }

    // B. positioning and text state, Helvetica WinAnsi
    let hel = t1("Helvetica", "/Encoding /WinAnsiEncoding");
    let tj = [
        ("tj_kern", "BT /F1 12 Tf 72 700 Td [(He) -250 (llo) 120 (W) -1500 (orld) 3 (!)] TJ ET"),
        ("tj_real", "BT /F1 12 Tf 72 700 Td [(He) -250.5 (llo) 0.25 (W) 1e0 (orld)] TJ ET"),
        ("tj_lines", "BT /F1 12 Tf 14 TL 72 700 Td (line one) Tj T* (line two) Tj 0 -30 Td (line three) Tj ET"),
        ("tj_TD", "BT /F1 12 Tf 72 700 Td (a) Tj 0 -14 TD (b) Tj T* (c) Tj ET"),
        ("tj_Tm_rot", "BT /F1 12 Tf 0.7071 0.7071 -0.7071 0.7071 100 100 Tm (rotated text here) Tj ET"),
        ("tj_Tm_scale", "BT /F1 1 Tf 12 0 0 12 72 700 Tm (scaled via Tm) Tj 0 -2 Td (next) Tj ET"),
        ("tj_Tz", "BT /F1 12 Tf 50 Tz 72 700 Td (half width) Tj 200 Tz (double) Tj ET"),
        ("tj_Tc", "BT /F1 12 Tf 3 Tc 72 700 Td (spaced out) Tj -1 Tc (tight) Tj ET"),
        ("tj_Tw", "BT /F1 12 Tf 20 Tw 72 700 Td (word spacing here) Tj ET"),
        ("tj_Ts", "BT /F1 12 Tf 72 700 Td (base) Tj 5 Ts (up) Tj -5 Ts (down) Tj ET"),
        ("tj_cm", "q 2 0 0 2 10 10 cm BT /F1 12 Tf 72 300 Td (scaled by cm) Tj ET Q BT /F1 12 Tf 72 700 Td (plain) Tj ET"),
        ("tj_q_Q", "BT /F1 12 Tf 72 700 Td (a) Tj ET q 1 0 0 1 0 -20 cm BT /F1 10 Tf 72 700 Td (b) Tj ET Q BT 72 650 Td (c) Tj ET"),
        ("tj_Q_extra", "Q Q BT /F1 12 Tf 72 700 Td (extra Q) Tj ET"),
        ("tj_size0", "BT /F1 0 Tf 72 700 Td (zero size) Tj ET"),
        ("tj_negsize", "BT /F1 -12 Tf 72 700 Td (negative) Tj ET"),
        ("tj_big", "BT /F1 1e9 Tf 72 700 Td (huge) Tj (x) Tj ET"),
        ("tj_nofont", "BT 72 700 Td (no font) Tj ET"),
        ("tj_noop", "BT /F1 12 Tf 72 700 Td Tj ET"),
        ("tj_badtj", "BT /F1 12 Tf 72 700 Td 12 Tj ET"),
        ("tj_tjnum", "BT /F1 12 Tf 72 700 Td 5 TJ (x) Tj ET"),
        ("tj_tjmix", "BT /F1 12 Tf 72 700 Td [(a) /N true (b) 5 [ (c) ]] TJ ET"),
        ("tj_quote", "BT /F1 12 Tf 72 700 Td (a) ' (b) 1 2 (c) \" ET"),
        ("tj_tm_bad", "BT /F1 12 Tf 1 0 0 1 Tm (x) Tj ET"),
        ("tj_td_bad", "BT /F1 12 Tf 1 Td (x) Tj ET"),
        ("tj_cm_bad", "1 0 0 1 cm BT /F1 12 Tf (x) Tj ET"),
        ("tj_Tc_str", "BT /F1 12 Tf (s) Tc (x) Tj ET"),
        ("tj_unknown_op", "BT /F1 12 Tf 72 700 Td (a) Tj 1 2 foo (b) Tj /X BDC (c) Tj EMC ET"),
        ("tj_two_pages", "BT /F1 12 Tf 72 700 Td (page) Tj ET"),
        ("tj_wide_gap", "BT /F1 12 Tf 72 700 Td (left) Tj 300 0 Td (right) Tj ET"),
        ("tj_up_line", "BT /F1 12 Tf 72 700 Td (a) Tj 0 20 Td (b) Tj 0 -40 Td (c) Tj ET"),
        ("tj_back_left", "BT /F1 12 Tf 200 700 Td (right first) Tj -150 -8 Td (then left) Tj ET"),
        ("tj_empty", "BT /F1 12 Tf 72 700 Td () Tj [] TJ ET"),
        ("tj_nbsp", "BT /F1 12 Tf 72 700 Td (a b  c \\240 d) Tj ET"),
        ("tj_hexstr", "BT /F1 12 Tf 72 700 Td <48656c6c6f> Tj ET"),
        ("tj_octal", "BT /F1 12 Tf 72 700 Td (\\110\\145\\154\\154\\157\\1\\12\\377) Tj ET"),
        ("tj_comment", "BT /F1 12 Tf 72 700 Td % a comment\n(after comment) Tj ET"),
        ("tj_bt_nest", "BT BT /F1 12 Tf 72 700 Td (nested) Tj ET ET"),
        ("tj_et_reset", "BT /F1 12 Tf 72 700 Td (a) Tj ET 100 0 Td (b) Tj"),
    ];
    for (n, c) in tj {
        let mut d = Doc::new(&[c]).font("F1", &hel);
        if n == "tj_two_pages" {
            d = Doc::new(&[c, "BT /F1 12 Tf 72 700 Td (second) Tj ET", c]).font("F1", &hel);
        }
        bases.push((n.to_string(), d.bytes(), true));
    }
    // flate-compressed content streams are covered by the base files of gen_pdf.rs.

    // paths and colours
    let paths = [
        ("path_ok", "0 0 m 10 10 l 20 20 30 30 40 40 c 5 5 6 6 v 1 1 2 2 y h S 1 2 3 4 re f n BT /F1 12 Tf (x) Tj ET"),
        ("path_v_empty", "1 2 3 4 v BT /F1 12 Tf (x) Tj ET"),
        ("path_v_after_re", "1 2 3 4 re 1 2 3 4 v BT /F1 12 Tf (x) Tj ET"),
        ("path_v_after_h", "0 0 m h 1 2 3 4 v BT /F1 12 Tf (x) Tj ET"),
        ("path_m_bad", "1 m BT /F1 12 Tf (x) Tj ET"),
        ("path_w", "2 w BT /F1 12 Tf (x) Tj ET"),
        ("path_w_bad", "/a w BT /F1 12 Tf (x) Tj ET"),
        ("path_ignored", "0 J 1 j 10 M [3] 0 d /Perceptual ri 1 i W n W* f* B B* b s BT /F1 12 Tf (x) Tj ET"),
        ("path_c_short", "1 2 3 4 5 c BT /F1 12 Tf (x) Tj ET"),
        ("color_dev", "0.5 g 1 0 0 rg 0 0 0 1 k /DeviceRGB cs 1 0 0 sc /DeviceGray CS 0.5 SC /DeviceCMYK cs 0 0 0 1 scn BT /F1 12 Tf (x) Tj ET"),
        ("color_sc_bad", "/DeviceRGB cs /a 0 0 sc BT /F1 12 Tf (x) Tj ET"),
        ("color_pattern", "/Pattern cs /P1 scn BT /F1 12 Tf (x) Tj ET"),
        ("color_pattern_stroke", "/Pattern CS /P1 SCN BT /F1 12 Tf (x) Tj ET"),
        ("color_missing", "/Nope cs BT /F1 12 Tf (x) Tj ET"),
        ("color_named_icc", "/CS1 cs 0.1 0.2 0.3 sc BT /F1 12 Tf (x) Tj ET"),
        ("color_named_cal", "/CS2 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_named_calrgb", "/CS3 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_named_lab", "/CS4 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f2", "/CS5 cs 0.5 scn BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f0", "/CS6 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f0_bad", "/CS7 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f3", "/CS8 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f4", "/CS9 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f4_dict", "/CS10 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_f7", "/CS11 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_calgray", "/CS12 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_icc", "/CS13 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_sep_badalt", "/CS14 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_devicen", "/CS15 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_pattern_arr", "/CS16 cs 1 scn BT /F1 12 Tf (x) Tj ET"),
        ("color_name_dev", "/CS17 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_name_pattern", "/CS18 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_cal_short", "/CS19 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_cal_ref", "/CS20 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_unknown_arr", "/CS21 cs BT /F1 12 Tf (x) Tj ET"),
        ("color_int", "/CS22 cs BT /F1 12 Tf (x) Tj ET"),
    ];
    let cs_res = "/ColorSpace << /CS1 [/ICCBased 70 0 R] /CS2 [/CalGray << /WhitePoint [0.9 1 1.1] /Gamma 2.2 >>] \
/CS3 [/CalRGB << /WhitePoint [0.9 1 1.1] /BackPoint [0 0 0] /Gamma [1 1 1] /Matrix [1 0 0 0 1 0 0 0 1] >>] \
/CS4 [/Lab << /WhitePoint [0.9 1 1.1] /Range [-100 100 -100 100] >>] \
/CS5 [/Separation /Spot /DeviceRGB 71 0 R] /CS6 [/Separation /Spot /DeviceGray 72 0 R] /CS7 [/Separation /Spot /DeviceGray 73 0 R] \
/CS8 [/Separation /Spot /DeviceCMYK << /FunctionType 3 /Domain [0 1] >>] /CS9 [/Separation /Spot /DeviceCMYK 74 0 R] \
/CS10 [/Separation /Spot /DeviceCMYK << /FunctionType 4 >>] /CS11 [/Separation /Spot /DeviceCMYK << /FunctionType 7 >>] \
/CS12 [/Separation /Spot [/CalGray << /WhitePoint [1 1 1] >>] 71 0 R] /CS13 [/Separation /Spot [/ICCBased 70 0 R] 71 0 R] \
/CS14 [/Separation /Spot /Weird 71 0 R] /CS15 [/DeviceN] /CS16 [/Pattern] /CS17 /DeviceRGB /CS18 /Pattern \
/CS19 [/CalRGB << /WhitePoint [1 1] >>] /CS20 [/CalGray 75 0 R] /CS21 [/Wat] /CS22 5 >>";
    let cs_objs = [
        (70u32, stream("/N 3", "icc data")),
        (71, "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0] /C1 [1 1 1] /N 1 >>".to_string()),
        (72, stream("/FunctionType 0 /Domain [0 1] /Range [0 1] /Size [2] /BitsPerSample 8", "\x00\x01")),
        (73, stream("/FunctionType 0 /Domain [0 1] /Range [0 1]", "ab")),
        (74, stream("/FunctionType 4 /Domain [0 1] /Range [0 1]", "{ 2 mul }")),
        (75, "<< /WhitePoint [1 1 1] >>".to_string()),
    ];
    for (n, c) in paths {
        let mut d = Doc::new(&[c]).font("F1", &hel).res(cs_res);
        for (i, o) in cs_objs.iter() {
            d = d.obj(*i, o);
        }
        bases.push((n.to_string(), d.bytes(), true));
    }

    // ExtGState
    let gs = [
        ("gs_none", "<< /Type /ExtGState /SMask /None /LW 2 >>"),
        ("gs_smask_dict", "<< /SMask << /S /Alpha /G 7 0 R >> >>"),
        ("gs_smask_name", "<< /SMask /Other >>"),
        ("gs_smask_int", "<< /SMask 5 >>"),
        ("gs_type_ok", "<< /Type /ExtGState >>"),
        ("gs_type_bad", "<< /Type /Other >>"),
        ("gs_type_int", "<< /Type 4 >>"),
        ("gs_font", "<< /Font [10 0 R 12] >>"),
        ("gs_ref_smask", "<< /SMask 80 0 R >>"),
    ];
    for (n, g) in gs {
        let d = Doc::new(&["/G1 gs BT /F1 12 Tf 72 700 Td (gs) Tj ET"])
            .font("F1", &hel)
            .res(&format!("/ExtGState << /G1 {g} >>"))
            .obj(80, "<< /S /Alpha >>");
        bases.push((n.to_string(), d.bytes(), true));
    }
    bases.push((
        "gs_missing".into(),
        Doc::new(&["/G9 gs BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).bytes(),
        true,
    ));

    // forms
    let form = |extra: &str, body: &str| stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] {extra}"), body);
    let forms: Vec<(&str, Doc)> = vec![
        (
            "form_basic",
            Doc::new(&["q 1 0 0 1 0 -20 cm /Fm1 Do Q BT /F1 12 Tf 72 700 Td (page) Tj ET"])
                .font("F1", &hel)
                .res("/XObject << /Fm1 90 0 R >>")
                .obj(90, &form("", "BT /F1 12 Tf 72 700 Td (inside form) Tj ET")),
        ),
        (
            "form_own_resources",
            Doc::new(&["/Fm1 Do"]).res("/XObject << /Fm1 90 0 R >>").obj(
                90,
                &form("/Resources << /Font << /F9 91 0 R >> >>", "BT /F9 10 Tf 72 700 Td (own font) Tj ET"),
            ).obj(91, &hel),
        ),
        (
            "form_nested",
            Doc::new(&["/Fm1 Do BT /F1 12 Tf 72 600 Td (end) Tj ET"])
                .font("F1", &hel)
                .res("/XObject << /Fm1 90 0 R >>")
                .obj(90, &form("/Resources << /XObject << /Fm2 91 0 R >> /Font << /F1 10 0 R >> >>", "/Fm2 Do BT /F1 12 Tf 72 700 Td (outer) Tj ET"))
                .obj(91, &form("/Resources << /Font << /F1 10 0 R >> >>", "BT /F1 12 Tf 72 680 Td (inner) Tj ET")),
        ),
        (
            "form_twice",
            Doc::new(&["/Fm1 Do 0 -30 Td /Fm1 Do"])
                .font("F1", &hel)
                .res("/XObject << /Fm1 90 0 R >>")
                .obj(90, &form("", "BT /F1 12 Tf 72 700 Td (repeat) Tj ET")),
        ),
        ("form_missing", Doc::new(&["/Nope Do"]).font("F1", &hel).res("/XObject << /Fm1 90 0 R >>")),
        (
            "form_not_stream",
            Doc::new(&["/Fm1 Do"]).font("F1", &hel).res("/XObject << /Fm1 << /A 1 >> >>"),
        ),
        ("form_no_xobject", Doc::new(&["/Fm1 Do"]).font("F1", &hel)),
        (
            "form_image",
            Doc::new(&["/Im1 Do BT /F1 12 Tf 72 700 Td (after image) Tj ET"])
                .font("F1", &hel)
                .res("/XObject << /Im1 90 0 R >>")
                .obj(90, &stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray", "x")),
        ),
        (
            "form_bad_content",
            Doc::new(&["/Fm1 Do"]).font("F1", &hel).res("/XObject << /Fm1 90 0 R >>").obj(90, &form("", "BT (unclosed")),
        ),
        (
            "form_state_reset",
            Doc::new(&["BT /F1 12 Tf 72 700 Td /Fm1 Do (back) Tj ET"])
                .font("F1", &hel)
                .res("/XObject << /Fm1 90 0 R >>")
                .obj(90, &form("", "BT /F1 6 Tf (small) Tj ET")),
        ),
        (
            "form_resources_ref_bad",
            Doc::new(&["/Fm1 Do"]).res("/XObject << /Fm1 90 0 R >>").obj(90, &form("/Resources 99 0 R", "BT (x) Tj ET")),
        ),
        (
            "form_resources_not_dict",
            Doc::new(&["/Fm1 Do"]).font("F1", &hel).res("/XObject << /Fm1 90 0 R >>").obj(90, &form("/Resources 5", "BT /F1 12 Tf (x) Tj ET")),
        ),
    ];
    for (n, d) in forms {
        bases.push((n.to_string(), d.bytes(), true));
    }
    // 40 nested forms: inside the depth cap
    {
        let mut d = Doc::new(&["/Fm0 Do"]).font("F1", &hel).res("/XObject << /Fm0 90 0 R >>");
        for i in 0..40u32 {
            let next = if i + 1 < 40 { format!("/Fm{} Do", i + 1) } else { "BT /F1 12 Tf 72 700 Td (deep) Tj ET".to_string() };
            d = d.obj(
                90 + i,
                &form(&format!("/Resources << /XObject << /Fm{} {} 0 R >> /Font << /F1 10 0 R >> >>", i + 1, 91 + i), &next),
            );
        }
        bases.push(("form_deep40".into(), d.bytes(), false));
    }

    // inherited resources and boxes
    let inh = [
        (
            "inherit_res",
            { let mut d = Doc::new(&["BT /F1 12 Tf 72 700 Td (inherited) Tj ET"]).font("F1", &hel).pages("@RES"); d.page_extra.clear(); d },
        ),
        ("inherit_nobox", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.no_media_box = true; d }),
        ("inherit_box_page", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).page("/MediaBox [0 0 100 200]"); d.no_media_box = true; d }),
        ("inherit_box_short", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.media_box = "[0 0 100]".into(); d }),
        ("inherit_box_long", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.media_box = "[0 0 100 200 300]".into(); d }),
        ("inherit_box_real", { let mut d = Doc::new(&["BT /F1 12 Tf 72 10.5 Td (x) Tj ET"]).font("F1", &hel); d.media_box = "[10.5 20.25 600.5 800.125]".into(); d }),
        ("inherit_box_name", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.media_box = "[0 0 /a 5]".into(); d }),
        ("inherit_box_ref", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.media_box = "81 0 R".into(); d.extra.push((81, "[0 0 612 792]".into())); d }),
        ("inherit_box_refnum", { let mut d = Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel); d.media_box = "[0 0 82 0 R 5]".into(); d.extra.push((82, "100".into())); d }),
        ("inherit_artbox", Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).page("/ArtBox [0 0 10 10]")),
        ("inherit_artbox_short", Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).page("/ArtBox [0 0 10]")),
        ("inherit_artbox_bad", Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).page("/ArtBox [0 0 /a 10]")),
        ("inherit_no_resources", { let mut d = Doc::new(&["q Q BT (x) Tj ET"]); d.no_res = true; d }),
        ("inherit_res_notdict", Doc::new(&["q Q"]).page("/Resources 5")),
        ("inherit_font_notdict", Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).page("/Resources << /Font 5 >>")),
        ("inherit_font_missing", Doc::new(&["BT /F9 12 Tf (x) Tj ET"]).font("F1", &hel)),
        ("inherit_contents_array", Doc::new(&["BT /F1 12 Tf (x) Tj ET"]).font("F1", &hel).page("/Contents [100 0 R 100 0 R]")),
        ("inherit_empty_content", Doc::new(&[""]).font("F1", &hel)),
    ];
    for (n, d) in inh {
        bases.push((n.to_string(), d.bytes(), true));
    }

    // simple font widths and ToUnicode
    let tu_simple = |body: &str| cmap_text(body);
    let sf = [
        ("sf_widths", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 32 /LastChar 34 /Widths [250 333 408] /Encoding /WinAnsiEncoding >>".to_string()),
        ("sf_widths_assert", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 32 /LastChar 40 /Widths [250 333 408] >>".to_string()),
        ("sf_widths_real", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 65 /LastChar 66 /Widths [500.5 600.25] /MissingWidth 300 >>".to_string()),
        ("sf_widths_bad_elem", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 65 /LastChar 66 /Widths [500 /a] >>".to_string()),
        ("sf_widths_ref_elem", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 65 /LastChar 66 /Widths [500 95 0 R] >>".to_string()),
        ("sf_widths_ref_arr", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 65 /LastChar 66 /Widths 94 0 R >>".to_string()),
        ("sf_firstchar_ref", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar 96 0 R /LastChar 66 /Widths [1 2] >>".to_string()),
        ("sf_no_first", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /LastChar 66 /Widths [1 2] >>".to_string()),
        ("sf_widths_neg_first", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FirstChar -1 /LastChar 0 /Widths [1 2] >>".to_string()),
        ("sf_widths_override_core", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 72 /LastChar 72 /Widths [2000] /Encoding /WinAnsiEncoding >>".to_string()),
        ("sf_missing_width", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /MissingWidth 400 >>".to_string()),
        ("sf_missing_width_ref", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /MissingWidth 96 0 R >>".to_string()),
        ("sf_truetype", "<< /Type /Font /Subtype /TrueType /BaseFont /Arial >>".to_string()),
        ("sf_truetype_enc", "<< /Type /Font /Subtype /TrueType /BaseFont /Arial /Encoding /MacRomanEncoding /FirstChar 32 /LastChar 32 /Widths [278] >>".to_string()),
        ("sf_truetype_desc", "<< /Type /Font /Subtype /TrueType /BaseFont /Arial /FontDescriptor << /FontName /Arial /FontFile2 97 0 R /CharSet (/a/b) >> >>".to_string()),
        ("sf_type1_desc_nofile", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor << /FontName /Foo /Flags 32 >> >>".to_string()),
        ("sf_type1_desc_filenotstream", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor << /FontName /Foo /FontFile 5 >> >>".to_string()),
        ("sf_desc_ref_bad", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor 99 0 R >>".to_string()),
        ("sf_desc_notdict", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor 5 >>".to_string()),
        ("sf_ff3_no_subtype", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor << /FontFile3 98 0 R >> >>".to_string()),
        ("sf_ff3_other", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /FontDescriptor << /FontFile3 99 0 R >> >>".to_string()),
        ("sf_no_basefont", "<< /Type /Font /Subtype /Type1 >>".to_string()),
        ("sf_no_subtype", "<< /Type /Font /BaseFont /Helvetica >>".to_string()),
        ("sf_basefont_utf16", "<< /Type /Font /Subtype /Type1 /BaseFont /#fe#ff#00A#00B >>".to_string()),
        ("sf_basefont_utf16_bad", "<< /Type /Font /Subtype /Type1 /BaseFont /#fe#ff#d8#00#00A >>".to_string()),
        ("sf_basefont_odd", "<< /Type /Font /Subtype /Type1 /BaseFont /#fe#ff#00A#00 >>".to_string()),
        ("sf_enc_int", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 5 >>".to_string()),
        ("sf_enc_ref", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 95 0 R >>".to_string()),
        ("sf_enc_missing_ref", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 99 0 R >>".to_string()),
        ("sf_enc_diff_neg", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [-1 /A] >> >>".to_string()),
        ("sf_enc_diff_big", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [256 /A] >> >>".to_string()),
        ("sf_enc_diff_255", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [255 /A /B] >> >>".to_string()),
        ("sf_enc_diff_unknown", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [65 /nosuchglyph /B] >> >>".to_string()),
        ("sf_enc_diff_unknown_big", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [300 /nosuchglyph] >> >>".to_string()),
        ("sf_enc_diff_ref", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [65 93 0 R] >> >>".to_string()),
        ("sf_enc_diff_ref_arr", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences 92 0 R >> >>".to_string()),
        ("sf_enc_diff_real", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [65.5 /B] >> >>".to_string()),
        ("sf_enc_diff_str", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [65 (B)] >> >>".to_string()),
        ("sf_enc_base_std", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /BaseEncoding /StandardEncoding >> >>".to_string()),
        ("sf_enc_base_nonname", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /BaseEncoding 5 /Differences [65 /B] >> >>".to_string()),
        ("sf_enc_diff_utf16name", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [65 /uni0042 /u0043 /g12 /Euro] >> >>".to_string()),
        ("sf_unknown_core_enc", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacExpertEncoding >>".to_string()),
        ("sf_noncore", "<< /Type /Font /Subtype /Type1 /BaseFont /ArialMT /Encoding /WinAnsiEncoding >>".to_string()),
        ("sf_noncore_noenc", "<< /Type /Font /Subtype /Type1 /BaseFont /ArialMT >>".to_string()),
        ("sf_mmtype1", "<< /Type /Font /Subtype /MMType1 /BaseFont /Helvetica >>".to_string()),
        ("sf_to_unicode", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 60 0 R >>".to_string()),
        ("sf_to_unicode_diff", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Differences [72 /Euro /eacute] >> /ToUnicode 60 0 R >>".to_string()),
        ("sf_to_unicode_noenc", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /ToUnicode 60 0 R >>".to_string()),
        ("sf_to_unicode_only_some", "<< /Type /Font /Subtype /Type1 /BaseFont /Foo /Encoding /WinAnsiEncoding /ToUnicode 61 0 R >>".to_string()),
        ("sf_to_unicode_name", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode /Identity-H >>".to_string()),
        ("sf_to_unicode_name_bad", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode /Other >>".to_string()),
        ("sf_to_unicode_int", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 5 >>".to_string()),
        ("sf_to_unicode_dict", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode << /A 1 >> >>".to_string()),
        ("sf_to_unicode_empty", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 62 0 R >>".to_string()),
        ("sf_to_unicode_surrogate", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 63 0 R >>".to_string()),
        ("sf_to_unicode_lone", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 64 0 R >>".to_string()),
        ("sf_to_unicode_badpair", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 65 0 R >>".to_string()),
        ("sf_to_unicode_odd", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 66 0 R >>".to_string()),
        ("sf_fontawesome", "<< /Type /Font /Subtype /Type1 /BaseFont /FontAwesome5 /Encoding << /Differences [65 /nosuch /B] >> /ToUnicode 60 0 R >>".to_string()),
        ("sf_fontawesome_occupied", "<< /Type /Font /Subtype /Type1 /BaseFont /FontAwesome5 /Encoding << /Differences [72 /nosuch] >> /ToUnicode 60 0 R >>".to_string()),
        ("sf_fontawesome_nomap", "<< /Type /Font /Subtype /Type1 /BaseFont /FontAwesome5 /Encoding << /Differences [65 /nosuch /B] >> >>".to_string()),
    ];
    let tu_objs = [
        (60u32, stream("", &tu_simple("2 beginbfchar\n<48> <0058>\n<49> <0059>\nendbfchar"))),
        (61, stream("", &tu_simple("1 beginbfrange\n<41> <43> <0061>\nendbfrange"))),
        (62, stream("", "")),
        (63, stream("", &tu_simple("1 beginbfchar\n<48> <D83DDE00>\nendbfchar"))),
        (64, stream("", &tu_simple("1 beginbfchar\n<48> <D800>\nendbfchar"))),
        (65, stream("", &tu_simple("1 beginbfchar\n<48> <D8000041>\nendbfchar"))),
        (66, stream("", &tu_simple("1 beginbfchar\n<48> <004>\nendbfchar"))),
        (92, "[ 66 /B ]".to_string()),
        (93, "/C".to_string()),
        (94, "[ 500 600 ]".to_string()),
        (95, "/WinAnsiEncoding".to_string()),
        (96, "65".to_string()),
        (97, stream("", "font bytes")),
        (98, stream("/Length1 1", "cff data")),
        (99, stream("/Subtype /Other", "other font")),
    ];
    for (n, f) in sf {
        let mut d = Doc::new(&[&show("(HI ABC hello \\344 \\200)")]).font("F1", &f);
        for (i, o) in tu_objs.iter() {
            if f.contains(&format!("{i} 0 R")) && !((n == "sf_desc_ref_bad" || n == "sf_enc_missing_ref") && *i == 99) {
                d = d.obj(*i, o);
            }
        }
        bases.push((n.to_string(), d.bytes(), true));
    }

    // Type 3
    let t3 = [
        ("t3_basic", "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << >> /Encoding << /Type /Encoding /Differences [65 /A /B] >> /FirstChar 65 /LastChar 66 /Widths [600 700] >>"),
        ("t3_no_encoding", "<< /Type /Font /Subtype /Type3 /FirstChar 65 /LastChar 66 /Widths [600 700] >>"),
        ("t3_enc_name", "<< /Type /Font /Subtype /Type3 /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 255 /Widths 50 0 R >>"),
        ("t3_missing_width", "<< /Type /Font /Subtype /Type3 /Encoding /WinAnsiEncoding /FirstChar 72 /LastChar 72 /Widths [600] >>"),
        ("t3_no_widths", "<< /Type /Font /Subtype /Type3 /Encoding /WinAnsiEncoding /FirstChar 72 /LastChar 72 >>"),
        ("t3_no_first", "<< /Type /Font /Subtype /Type3 /Encoding /WinAnsiEncoding /LastChar 72 /Widths [1] >>"),
        ("t3_assert", "<< /Type /Font /Subtype /Type3 /Encoding /WinAnsiEncoding /FirstChar 72 /LastChar 80 /Widths [1] >>"),
        ("t3_diff_ref", "<< /Type /Font /Subtype /Type3 /Encoding << /Differences [65 93 0 R] >> /FirstChar 65 /LastChar 65 /Widths [1] >>"),
        ("t3_diff_neg", "<< /Type /Font /Subtype /Type3 /Encoding << /Differences [-5 /A] >> /FirstChar 65 /LastChar 65 /Widths [1] >>"),
        ("t3_to_unicode", "<< /Type /Font /Subtype /Type3 /Encoding << /Differences [72 /H] >> /ToUnicode 60 0 R /FirstChar 72 /LastChar 73 /Widths [500 500] >>"),
        ("t3_encoding_ref", "<< /Type /Font /Subtype /Type3 /Encoding 95 0 R /FirstChar 72 /LastChar 72 /Widths [500] >>"),
    ];
    for (n, f) in t3 {
        let mut d = Doc::new(&[&show("(HI AB)")]).font("F1", f);
        if f.contains("50 0 R") {
            d = d.obj(50, &format!("[{}]", vec!["500"; 224].join(" ")));
        }
        for (i, o) in tu_objs.iter() {
            if f.contains(&format!("{i} 0 R")) {
                d = d.obj(*i, o);
            }
        }
        bases.push((n.to_string(), d.bytes(), true));
    }

    // CID fonts (not mutated: a mutated CMap range can be 2^32 codes)
    let cmap_cid = |codespace: &str, ranges: &str| {
        format!("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapName /Test def\n/CMapType 1 def\n{codespace}\n{ranges}\nendcmap\nend\nend\n")
    };
    let cid_cases: Vec<(&str, String, Vec<(u32, String)>, &str)> = vec![
        ("cid_identity", cid_font("/Identity-H", Some(60), ""), vec![], "<00480049> Tj"),
        ("cid_identity_v", cid_font("/Identity-V", Some(60), ""), vec![], "<0048> Tj"),
        ("cid_identity_nounicode", cid_font("/Identity-H", None, ""), vec![], "<00480049> Tj"),
        ("cid_identity_odd", cid_font("/Identity-H", Some(60), ""), vec![], "<004800> Tj"),
        ("cid_bad_name", cid_font("/Other-H", Some(60), ""), vec![], "<0048> Tj"),
        ("cid_enc_int", cid_font("5", Some(60), ""), vec![], "<0048> Tj"),
        ("cid_w_array", cid_font("/Identity-H", Some(60), "/DW 500 /W [72 [600 700] 80 [1000]]"), vec![], "<004800490050> Tj"),
        ("cid_w_range", cid_font("/Identity-H", Some(60), "/DW 500 /W [1 5 300 72 [600]]"), vec![], "<00480049> Tj"),
        ("cid_w_short", cid_font("/Identity-H", Some(60), "/W [72]"), vec![], "<0048> Tj"),
        ("cid_w_bad_id", cid_font("/Identity-H", Some(60), "/W [/a [600]]"), vec![], "<0048> Tj"),
        ("cid_w_bad_width", cid_font("/Identity-H", Some(60), "/W [72 [/a]]"), vec![], "<0048> Tj"),
        ("cid_w_ref_elem", cid_font("/Identity-H", Some(60), "/W [72 [97 0 R]]"), vec![(97, "600".into())], "<0048> Tj"),
        ("cid_w_ref_arr", cid_font("/Identity-H", Some(60), "/W [72 98 0 R]"), vec![(98, "[600 700]".into())], "<0048> Tj"),
        ("cid_w_real", cid_font("/Identity-H", Some(60), "/W [72 [600.5]] /DW 250"), vec![], "<00480049> Tj"),
        ("cid_dw_real", cid_font("/Identity-H", Some(60), "/DW 250.5"), vec![], "<0048> Tj"),
        ("cid_no_desc", "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /Identity-H /DescendantFonts [<< /Type /Font >>] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_no_descendants", "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /Identity-H >>".to_string(), vec![], "<0048> Tj"),
        ("cid_empty_descendants", "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /Identity-H /DescendantFonts [] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_no_encoding", "<< /Type /Font /Subtype /Type0 /BaseFont /T /DescendantFonts [<< /FontDescriptor << >> >>] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_no_basefont", "<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /DescendantFonts [<< /FontDescriptor << >> >>] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_desc_notdict", "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /Identity-H /DescendantFonts [5] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_fd_notdict", "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /Identity-H /DescendantFonts [<< /FontDescriptor 5 >>] >>".to_string(), vec![], "<0048> Tj"),
        ("cid_cmap_stream", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange", "1 begincidrange\n<0000> <FFFF> 0\nendcidrange")))], "<00480049> Tj"),
        ("cid_cmap_1byte", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<00> <FF>\nendcodespacerange", "1 begincidrange\n<00> <FF> 0\nendcidrange")))], "<48 49> Tj"),
        ("cid_cmap_2range", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("2 begincodespacerange\n<00> <7F>\n<8000> <FFFF>\nendcodespacerange", "1 begincidrange\n<0000> <FFFF> 10\nendcidrange")))], "<48 8049 49> Tj"),
        ("cid_cmap_nocid", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange", "")))], "<0048> Tj"),
        ("cid_cmap_nospace", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("", "1 begincidrange\n<0000> <FFFF> 0\nendcidrange")))], "<0048> Tj"),
        ("cid_cmap_bad", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", "begincodespacerange"))], "<0048> Tj"),
        ("cid_cmap_empty", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", ""))], "<0048> Tj"),
        ("cid_cmap_2cid", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange", "2 begincidrange\n<0000> <00FF> 0\n<0100> <FFFF> 5\nendcidrange")))], "<0048> Tj"),
        ("cid_cmap_1cid", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange", "1 begincidrange\n<0000> <FFFF> 5\nendcidrange")))], "<0048> Tj"),
        ("cid_cmap_len_mismatch", cid_font("67 0 R", Some(60), ""), vec![(67, stream("", &cmap_cid("1 begincodespacerange\n<00> <FFFF>\nendcodespacerange", "")))], "<0048> Tj"),
        ("cid_to_unicode_range", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0045> <0061>\nendbfrange\n1 beginbfrange\n<0050> <0052> [<0058> <0059> <D83DDE00>]\nendbfrange")))], "<004100420050> Tj"),
        ("cid_to_unicode_range2", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0043> <00610062>\nendbfrange")))], "<00410042> Tj"),
        ("cid_to_unicode_range_bad", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0043> <006100>\nendbfrange")))], "<0041> Tj"),
        ("cid_to_unicode_array_short", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0043> [<0061>]\nendbfrange")))], "<0041> Tj"),
        ("cid_to_unicode_surrogate", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfchar\n<0041> <D83DDE00>\n<0042> <D800>\nendbfchar")))], "<00410042> Tj"),
        ("cid_to_unicode_comments", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &format!("%!PS-Adobe-3.0 Resource-CMap\n%%Title: (x)\n{}", cmap_text("2 beginbfchar\n<0041> <0061> % tail\n<0042> <0062>\nendbfchar"))))], "<00410042> Tj"),
        ("cid_to_unicode_dict", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("/Info << /Registry (Adobe) /Order (UCS) /Supplement 0 >> def\n1 beginbfchar\n<0041> <0061>\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_dict_badkey", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", "<< /A#ff 1 >> 1 beginbfchar <0041> <0061> endbfchar"))], "<0041> Tj"),
        ("cid_to_unicode_nums", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1.5 true false 99999999999999999999 -7 +3 /N#41me [1 (a) <4142>] (str\\)ing\\101) 1 beginbfchar\n<0041> <0061>\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_no_count", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", "beginbfchar <0041> <0061> endbfchar"))], "<0041> Tj"),
        ("cid_to_unicode_count_big", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("5 beginbfchar\n<0041> <0061>\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_neg_count", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("-1 beginbfchar\n<0041> <0061>\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_not_hex", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfchar\n/A <0061>\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_literal", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfchar\n(\\000A) (\\000a)\nendbfchar")))], "<0041> Tj"),
        ("cid_to_unicode_trailing_junk", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &format!("{} -junk 1 beginbfchar <0042> <0062> endbfchar", cmap_text("1 beginbfchar\n<0041> <0061>\nendbfchar"))))], "<00410042> Tj"),
        ("cid_to_unicode_wrap", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0043> <FFFE>\nendbfrange")))], "<0041> Tj"),
        ("cid_to_unicode_wrap32", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0041> <0043> <D83DFFFF>\nendbfrange")))], "<0041> Tj"),
        ("cid_to_unicode_name_ok", cid_font("/Identity-H", Some(68), ""), vec![(68, "/Identity-H".to_string())], "<0041> Tj"),
        ("cid_to_unicode_name_bad", cid_font("/Identity-H", Some(68), ""), vec![(68, "/Other".to_string())], "<0041> Tj"),
        ("cid_to_unicode_swap", cid_font("/Identity-H", Some(68), ""), vec![(68, stream("", &cmap_text("1 beginbfrange\n<0045> <0041> <0061>\nendbfrange")))], "<0041> Tj"),
        ("cid_spaces", cid_font("/Identity-H", Some(68), "/DW 1000"), vec![(68, stream("", &cmap_text("2 beginbfchar\n<0020> <0020>\n<0041> <0041>\nendbfchar")))], "<00410020004100200041> Tj 10 Tw <00410020> Tj"),
        ("cid_tj_array", cid_font("/Identity-H", Some(60), "/DW 500"), vec![], "[<0048> -500 <0049> 30 <0048>] TJ"),
    ];
    for (n, f, extra, content) in cid_cases {
        let c = if content.ends_with("TJ") || content.contains(" Tj ") || content.contains(" TJ") {
            format!("BT /F1 12 Tf 72 700 Td {content} ET")
        } else {
            format!("BT /F1 12 Tf 72 700 Td {content} ET")
        };
        let mut d = Doc::new(&[&c]).font("F1", &f);
        if f.contains("60 0 R") {
            d = d.obj(60, &tu_objs[0].1);
        }
        for (i, o) in extra {
            d = d.obj(i, &o);
        }
        bases.push((n.to_string(), d.bytes(), false));
    }

    // the files of gen_pdf.rs
    let k_dir = format!("{out_dir}/fixtures/pdf");
    let mut k_files: Vec<String> = std::fs::read_dir(&k_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".pdf"))
        .collect();
    k_files.sort();

    // run
    let mut cases: Vec<Value> = vec![];
    let mut dropped = 0;
    let mut counts = [0usize; 3];
    let record = |v: &Value, counts: &mut [usize; 3]| {
        if v.get("ok").is_some() {
            counts[0] += 1
        } else if v.get("err").is_some() {
            counts[1] += 1
        } else {
            counts[2] += 1
        }
    };
    for (name, bytes, _) in &bases {
        match spawn_run(&tmp, &["child"], bytes) {
            Some(v) => {
                record(&v, &mut counts);
                match std::str::from_utf8(bytes) {
                    Ok(t) => cases.push(json!({"name": name, "txt": t, "expect": v})),
                    Err(_) => cases.push(json!({"name": name, "pdf": hex(bytes), "expect": v})),
                }
            }
            None => {
                dropped += 1;
                eprintln!("dropped {name}");
            }
        }
    }
    for f in &k_files {
        let bytes = std::fs::read(format!("{k_dir}/{f}")).unwrap();
        match spawn_run(&tmp, &["child"], &bytes) {
            Some(v) => {
                record(&v, &mut counts);
                cases.push(json!({"name": format!("k_{f}"), "file": format!("pdf/{f}"), "expect": v}));
            }
            None => {
                dropped += 1;
                eprintln!("dropped k_{f}");
            }
        }
    }
    let base_count = cases.len();
    // 300 corrupted variants of the mutable bases
    let pool: Vec<&(String, Vec<u8>, bool)> = bases.iter().filter(|b| b.2).collect();
    let mut muts = 0;
    let mut tries = 0;
    while muts < 320 && tries < 2000 {
        tries += 1;
        let (name, bytes, _) = pool[rng.below(pool.len())];
        let len = bytes.len();
        let mut edits: Vec<Value> = vec![];
        for _ in 0..1 + rng.below(2) {
            match rng.below(6) {
                0 => edits.push(json!(["trunc", 1 + rng.below(len - 1)])),
                1 | 2 => edits.push(json!(["xor", rng.below(len), 1 + rng.below(255)])),
                3 => edits.push(json!(["set", rng.below(len), b"0123456789"[rng.below(10)]])),
                4 => edits.push(json!(["del", rng.below(len), 1 + rng.below(8)])),
                _ => edits.push(json!(["ins", rng.below(len), hex(&[b"()<>[]/ 0"[rng.below(9)]])])),
            }
        }
        let mutated = apply(bytes.clone(), &edits);
        match spawn_run(&tmp, &["child"], &mutated) {
            Some(v) => {
                record(&v, &mut counts);
                cases.push(json!({"name": format!("mut{muts:03}_{name}"), "base": name, "mut": edits, "expect": v}));
                muts += 1;
            }
            None => {
                dropped += 1;
            }
        }
    }

    // CMap-level cases
    let seeds: Vec<String> = vec![
        cmap_text("2 beginbfchar\n<0041> <0061>\n<0042> <0062>\nendbfchar"),
        cmap_text("1 beginbfrange\n<0041> <0045> <0061>\nendbfrange"),
        cmap_text("1 beginbfrange\n<0041> <0043> [<0061> <0062> <0063>]\nendbfrange"),
        cmap_text("1 beginbfrange\n<0041> <0043> <00610062>\nendbfrange 1 beginbfchar <D83D> <D83DDE00> endbfchar"),
        cmap_cid("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange", "1 begincidrange\n<0000> <FFFF> 0\nendcidrange"),
        cmap_cid("2 begincodespacerange\n<00> <7F>\n<8000> <FFFF>\nendcodespacerange", "2 begincidrange\n<0000> <00FF> 0\n<0100> <FFFF> 5\nendcidrange"),
        "%!PS\n%%x\n/A#42 (a\\051b\\(c\\)) <</K [1 2.5 -3 +4 true false null foo' bar\"] >> 99999999999999999999 1 beginbfchar <41> <0061> endbfchar".into(),
        "1 beginbfchar <0041> <0061> endbfchar % tail".into(),
        "1 begincodespacerange <00> <FF> endcodespacerange 1 begincidrange <00> <FF> 7 endcidrange".into(),
    ];
    let mut cmap_cases: Vec<Value> = vec![];
    let mut cmap_counts = [0usize; 3];
    let mut cm = 0;
    let mut tries = 0;
    while cm < 260 && tries < 5000 {
        tries += 1;
        let seed = &seeds[rng.below(seeds.len())];
        let bytes = seed.as_bytes();
        let mut edits: Vec<Value> = vec![];
        let nmut = if tries <= seeds.len() { 0 } else { 1 + rng.below(3) };
        for _ in 0..nmut {
            let len = bytes.len();
            match rng.below(7) {
                0 => edits.push(json!(["trunc", 1 + rng.below(len - 1)])),
                1 | 2 => edits.push(json!(["xor", rng.below(len), 1 + rng.below(255)])),
                3 => {
                    let set = b"0123456789<>()[]/%\\ #-+.eEFfx";
                    let byte = set[rng.below(set.len())];
                    edits.push(json!(["set", rng.below(len), byte]))
                }
                4 => edits.push(json!(["del", rng.below(len), 1 + rng.below(6)])),
                5 => edits.push(json!(["ins", rng.below(len), hex(&[b"()<>[]/ 0\\#%"[rng.below(12)]])])),
                _ => edits.push(json!(["ins", rng.below(len), hex(b" beginbfchar ")])),
            }
        }
        let mutated = apply(bytes.to_vec(), &edits);
        // skip huge bfrange expansions (the crate would allocate 2^32 entries)
        let parsed = catch_unwind(AssertUnwindSafe(|| adobe_cmap_parser::parse(&mutated)));
        if let Ok(Ok(toks)) = parsed {
            let mut big = false;
            for (i, t) in toks.iter().enumerate() {
                if let adobe_cmap_parser::Value::Operator(o) = t {
                    if o == "beginbfrange" {
                        let mut j = i + 1;
                        while j + 1 < toks.len() {
                            if let (adobe_cmap_parser::Value::LiteralString(a), adobe_cmap_parser::Value::LiteralString(b)) = (&toks[j], &toks[j + 1]) {
                                let f = |s: &Vec<u8>| s.iter().fold(0u32, |c, x| (c << 8) | *x as u32);
                                if f(b).wrapping_sub(f(a)) > 1_000_000 && f(b) >= f(a) {
                                    big = true;
                                }
                                j += 3;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            if big {
                continue;
            }
        }
        for kind in ["unicode", "byte"] {
            if let Some(v) = spawn_run(&tmp, &["child-cmap", kind], &mutated) {
                record(&v, &mut cmap_counts);
                match std::str::from_utf8(&mutated) {
                    Ok(t) => cmap_cases.push(json!({"name": format!("cmap{cm:03}_{kind}"), "kind": kind, "txt": t, "expect": v})),
                    Err(_) => cmap_cases.push(json!({"name": format!("cmap{cm:03}_{kind}"), "kind": kind, "text": hex(&mutated), "expect": v})),
                }
            } else {
                dropped += 1;
            }
        }
        cm += 1;
    }

    let doc = json!({"cases": cases, "cmap": cmap_cases});
    let text = serde_json::to_string(&doc).unwrap();
    std::fs::write(format!("{out_dir}/fixtures/text.json"), &text).unwrap();
    let mut f = std::io::stdout();
    writeln!(
        f,
        "cases {} ({} base, {} mutations) ok/err/panic {:?}; cmap cases {} {:?}; dropped {dropped}; {} bytes",
        cases.len(),
        base_count,
        muts,
        counts,
        cmap_cases.len(),
        cmap_counts,
        text.len()
    )
    .unwrap();
}
