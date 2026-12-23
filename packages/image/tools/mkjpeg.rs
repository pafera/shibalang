//! Writes the JPEG inputs into `<dir>`: cjpeg (libjpeg-turbo 3.2.1) and magick
//! encodes of synthetic pictures, then hand-patched variants of them.
//! `cargo run --release --offline --bin mkjpeg -- <dir>`
use std::process::Command;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
}

/// A picture with gradients, a wave, hard-edged tiles and noise of `noise` levels.
fn ppm(w: usize, h: usize, seed: u64, noise: i32) -> Vec<u8> {
    let mut v = format!("P6\n{w} {h}\n255\n").into_bytes();
    let mut rng = Lcg(seed);
    for y in 0..h {
        for x in 0..w {
            let tile = (x / 37 + y / 29) % 5 == 0;
            let wave = (((x + 2 * y) as f64) / 13.0).sin();
            let mut c = [
                (255 * x / w.max(1)) as i32,
                (255 * y / h.max(1)) as i32,
                (128.0 + 100.0 * wave) as i32,
            ];
            for (i, ch) in c.iter_mut().enumerate() {
                if tile {
                    *ch = 255 - *ch;
                }
                if noise > 0 {
                    *ch += (rng.next() % (2 * noise as u32 + 1)) as i32 - noise;
                }
                *ch += i as i32 * 3;
                *ch = (*ch).clamp(0, 255);
            }
            v.extend(c.iter().map(|&c| c as u8));
        }
    }
    v
}

fn run(cmd: &mut Command) {
    let st = cmd.status().unwrap();
    assert!(st.success(), "{cmd:?}");
}

fn cjpeg(dir: &str, src: &str, out: &str, args: &[&str]) -> Vec<u8> {
    let path = format!("{dir}/{out}");
    run(Command::new("cjpeg").args(args).arg("-outfile").arg(&path).arg(src));
    std::fs::read(&path).unwrap()
}

/// Offset of the first `FF m` marker after SOI (walking segments).
fn find(d: &[u8], m: u8) -> Option<usize> {
    let mut pos = 2;
    while pos + 4 <= d.len() {
        if d[pos] != 0xFF {
            return None;
        }
        let k = d[pos + 1];
        if k == m {
            return Some(pos);
        }
        if k == 0xDA {
            return None;
        }
        let len = u16::from_be_bytes([d[pos + 2], d[pos + 3]]) as usize;
        pos += 2 + len;
    }
    None
}

fn seg_end(d: &[u8], at: usize) -> usize {
    at + 2 + u16::from_be_bytes([d[at + 2], d[at + 3]]) as usize
}

fn seg(m: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, m];
    v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(body);
    v
}

fn insert(d: &[u8], at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut v = d[..at].to_vec();
    v.extend_from_slice(bytes);
    v.extend_from_slice(&d[at..]);
    v
}

fn remove_seg(d: &[u8], m: u8) -> Vec<u8> {
    let mut v = d.to_vec();
    while let Some(at) = find(&v, m) {
        let end = seg_end(&v, at);
        v.drain(at..end);
    }
    v
}

fn patch(d: &[u8], at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut v = d.to_vec();
    v[at..at + bytes.len()].copy_from_slice(bytes);
    v
}

fn main() {
    let dir = std::env::args().nth(1).expect("out dir");
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = std::env::temp_dir().join(format!("mkjpeg-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = |w: usize, h: usize, seed: u64, noise: i32| -> String {
        let p = tmp.join(format!("s{w}x{h}_{seed}_{noise}.ppm"));
        std::fs::write(&p, ppm(w, h, seed, noise)).unwrap();
        p.to_str().unwrap().to_string()
    };
    let d = dir.as_str();
    let put = |name: &str, bytes: &[u8]| std::fs::write(format!("{d}/{name}"), bytes).unwrap();

    // ---- encoder matrix on 64x48 ----
    let s64 = src(64, 48, 1, 10);
    let samp = [
        ("444", "1x1"),
        ("422", "2x1"),
        ("420", "2x2"),
        ("440", "1x2"),
        ("411", "4x1"),
        ("410", "4x2"),
        ("y1x3", "1x3"),
        ("c2x2_y1x1", "1x1,2x2,2x2"),
        ("y2x2_cb1x1_cr1x2", "2x2,1x1,1x2"),
        ("y2x1_cb1x2_cr1x1", "2x1,1x2,1x1"),
    ];
    for (tag, s) in samp {
        cjpeg(d, &s64, &format!("ok_b{tag}_q75.jpg"), &["-quality", "75", "-sample", s]);
        cjpeg(d, &s64, &format!("ok_p{tag}_q75.jpg"), &["-quality", "75", "-sample", s, "-progressive"]);
    }
    cjpeg(d, &s64, "bad_b3x1.jpg", &["-quality", "75", "-sample", "3x1"]);
    for q in ["10", "50", "100"] {
        cjpeg(d, &s64, &format!("ok_b420_q{q}.jpg"), &["-quality", q, "-sample", "2x2"]);
        cjpeg(d, &s64, &format!("ok_p420_q{q}.jpg"), &["-quality", q, "-sample", "2x2", "-progressive"]);
    }
    cjpeg(d, &s64, "ok_b420_opt.jpg", &["-optimize", "-sample", "2x2"]);
    cjpeg(d, &s64, "ok_b444_opt_q95.jpg", &["-optimize", "-quality", "95", "-sample", "1x1"]);
    cjpeg(d, &s64, "ok_b420_rst1.jpg", &["-restart", "1", "-sample", "2x2"]);
    cjpeg(d, &s64, "ok_b444_rst3b.jpg", &["-restart", "3B", "-sample", "1x1"]);
    cjpeg(d, &s64, "ok_b420_rst1b.jpg", &["-restart", "1B", "-sample", "2x2"]);
    cjpeg(d, &s64, "ok_p420_rst2b.jpg", &["-restart", "2B", "-sample", "2x2", "-progressive"]);
    cjpeg(d, &s64, "ok_p444_rst1.jpg", &["-restart", "1", "-sample", "1x1", "-progressive"]);
    cjpeg(d, &s64, "ok_bgray.jpg", &["-grayscale"]);
    cjpeg(d, &s64, "ok_pgray.jpg", &["-grayscale", "-progressive"]);
    cjpeg(d, &s64, "ok_bgray_2x2.jpg", &["-grayscale", "-sample", "2x2"]);
    cjpeg(d, &s64, "ok_pgray_2x2.jpg", &["-grayscale", "-sample", "2x2", "-progressive"]);
    cjpeg(d, &s64, "ok_bgray_rst1.jpg", &["-grayscale", "-restart", "1"]);
    cjpeg(d, &s64, "ok_brgb.jpg", &["-rgb", "-quality", "90"]);
    cjpeg(d, &s64, "ok_prgb.jpg", &["-rgb", "-quality", "90", "-progressive"]);
    cjpeg(d, &s64, "ok_arith.jpg", &["-arithmetic"]);
    cjpeg(d, &s64, "ok_arith_prog.jpg", &["-arithmetic", "-progressive"]);
    cjpeg(d, &s64, "ok_12bit.jpg", &["-precision", "12"]);
    cjpeg(d, &s64, "ok_lossless.jpg", &["-lossless", "1"]);
    // Multi-scan sequential: one scan per component (baseline with !all_components_in_first_scan).
    let scans = tmp.join("seq.scans");
    std::fs::write(&scans, "0;\n1;\n2;\n").unwrap();
    cjpeg(d, &s64, "ok_bseq_3scans_444.jpg", &["-sample", "1x1", "-scans", scans.to_str().unwrap()]);
    cjpeg(d, &s64, "ok_bseq_3scans_420.jpg", &["-sample", "2x2", "-scans", scans.to_str().unwrap()]);
    let scans2 = tmp.join("seq2.scans");
    std::fs::write(&scans2, "0;\n1 2;\n").unwrap();
    cjpeg(d, &s64, "ok_bseq_2scans_420.jpg", &["-sample", "2x2", "-scans", scans2.to_str().unwrap()]);
    // Progressive with a custom script: separate DC per component, refinements.
    let pscans = tmp.join("prog.scans");
    std::fs::write(
        &pscans,
        "0: 0 0 0 1;\n1: 0 0 0 1;\n2: 0 0 0 1;\n0: 1 5 0 2;\n0: 6 63 0 2;\n1: 1 63 0 1;\n2: 1 63 0 1;\n0: 1 63 2 1;\n0: 1 63 1 0;\n1: 1 63 1 0;\n2: 1 63 1 0;\n0: 0 0 1 0;\n1: 0 0 1 0;\n2: 0 0 1 0;\n",
    )
    .unwrap();
    cjpeg(d, &s64, "ok_pscript_420.jpg", &["-sample", "2x2", "-scans", pscans.to_str().unwrap()]);
    cjpeg(d, &s64, "ok_pscript_444.jpg", &["-sample", "1x1", "-scans", pscans.to_str().unwrap()]);

    // ---- odd sizes ----
    for (w, h) in [(1, 1), (7, 9), (17, 33), (33, 17), (2, 2), (9, 1), (1, 17)] {
        let s = src(w, h, 2, 20);
        for (tag, smp) in [("444", "1x1"), ("420", "2x2"), ("422", "2x1"), ("411", "4x1")] {
            cjpeg(d, &s, &format!("ok_size_{w}x{h}_b{tag}.jpg"), &["-sample", smp]);
            cjpeg(d, &s, &format!("ok_size_{w}x{h}_p{tag}.jpg"), &["-sample", smp, "-progressive"]);
        }
        cjpeg(d, &s, &format!("ok_size_{w}x{h}_gray.jpg"), &["-grayscale"]);
    }
    let s1001 = src(1001, 667, 3, 4);
    cjpeg(d, &s1001, "ok_size_1001x667_b420.jpg", &["-quality", "70", "-sample", "2x2"]);
    cjpeg(d, &s1001, "ok_size_1001x667_p444.jpg", &["-quality", "60", "-sample", "1x1", "-progressive"]);

    // ---- CMYK / YCCK via magick ----
    let cmyk = tmp.join("cmyk.jpg");
    run(Command::new("magick").arg(&s64).args(["-colorspace", "CMYK", "-quality", "80"]).arg(&cmyk));
    let cmyk_b = std::fs::read(&cmyk).unwrap();
    put("ok_cmyk.jpg", &cmyk_b);
    let cmykp = tmp.join("cmykp.jpg");
    run(Command::new("magick").arg(&s64).args(["-colorspace", "CMYK", "-quality", "80", "-interlace", "JPEG"]).arg(&cmykp));
    put("ok_cmyk_prog.jpg", &std::fs::read(&cmykp).unwrap());
    let a14 = find(&cmyk_b, 0xEE).expect("APP14 in magick CMYK");
    // Adobe transform byte is the last byte of the 12-byte APP14 body.
    put("ok_ycck.jpg", &patch(&cmyk_b, a14 + 4 + 11, &[2]));
    put("bad_adobe_transform9.jpg", &patch(&cmyk_b, a14 + 4 + 11, &[9]));
    put("ok_cmyk_no_app14.jpg", &remove_seg(&cmyk_b, 0xEE));
    let m420 = cjpeg(&tmp.to_string_lossy(), &s64, "m420.jpg", &["-sample", "2x2"]);
    let adobe = |t: u8| seg(0xEE, &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, t]);
    put("ok_adobe_ycc_3c.jpg", &insert(&m420, 2, &adobe(1)));
    put("ok_adobe_cmyk_3c.jpg", &insert(&m420, 2, &adobe(0)));
    put("ok_adobe_ycck_3c.jpg", &insert(&m420, 2, &adobe(2)));
    put("bad_adobe_short.jpg", &insert(&m420, 2, &seg(0xEE, b"Adobe\0\x64")));
    put("ok_app14_not_adobe.jpg", &insert(&m420, 2, &seg(0xEE, b"Other data")));
    let gray = std::fs::read(format!("{d}/ok_bgray.jpg")).unwrap();
    let sof = find(&gray, 0xC0).unwrap();
    put("ok_gray_adobe_after_sof.jpg", &insert(&gray, seg_end(&gray, sof), &adobe(1)));
    put("ok_gray_adobe_cmyk_after_sof.jpg", &insert(&gray, seg_end(&gray, sof), &adobe(0)));
    let sof420 = find(&m420, 0xC0).unwrap();
    put("ok_420_adobe_cmyk_after_sof.jpg", &insert(&m420, seg_end(&m420, sof420), &adobe(0)));

    // ---- metadata segments ----
    let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec();
    exif.extend_from_slice(&[0; 8]);
    put("ok_exif.jpg", &insert(&m420, 2, &seg(0xE1, &exif)));
    put("ok_xmp.jpg", &insert(&m420, 2, &seg(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>")));
    let ext = |off: u32, total: u32, guid: u8, data: &[u8]| {
        let mut b = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        b.extend_from_slice(&[guid; 32]);
        b.extend_from_slice(&total.to_be_bytes());
        b.extend_from_slice(&off.to_be_bytes());
        b.extend_from_slice(data);
        seg(0xE1, &b)
    };
    let mut two = ext(0, 8, b'A', b"abcd");
    two.extend(ext(4, 8, b'A', b"efgh"));
    put("ok_ext_xmp.jpg", &insert(&m420, 2, &two));
    let mut bad = ext(0, 8, b'A', b"abcd");
    bad.extend(ext(4, 8, b'B', b"efgh"));
    put("ok_ext_xmp_mismatch.jpg", &insert(&m420, 2, &bad));
    put("ok_ext_xmp_overflow.jpg", &insert(&m420, 2, &ext(0, 2, b'A', b"abcd")));
    put("bad_ext_xmp_short.jpg", &insert(&m420, 2, &seg(0xE1, b"http://ns.adobe.com/xmp/extension/\0short")));
    let icc = |seq: u8, n: u8, body: &[u8]| {
        let mut b = b"ICC_PROFILE\0".to_vec();
        b.push(seq);
        b.push(n);
        b.extend_from_slice(body);
        seg(0xE2, &b)
    };
    let mut icc2 = icc(1, 2, &[1; 40]);
    icc2.extend(icc(2, 2, &[2; 40]));
    put("ok_icc.jpg", &insert(&m420, 2, &icc2));
    put("ok_mpf.jpg", &insert(&m420, 2, &seg(0xE2, b"MPF\0MM\0*\0\0\0\x08")));
    put("ok_gainmap4.jpg", &insert(&m420, 2, &seg(0xE2, b"urn:iso:std:iso:ts:21496:-1\0\0\0\0\0")));
    put("ok_gainmap_data.jpg", &insert(&m420, 2, &seg(0xE2, b"urn:iso:std:iso:ts:21496:-1\0\0\0\0\0\x01\x02")));
    put("ok_iptc.jpg", &insert(&m420, 2, &seg(0xED, b"Photoshop 3.0\08BIM\x04\x04\0\0\0\0\0\0")));
    put("ok_com_app15.jpg", &insert(&m420, 2, &[seg(0xFE, b"a comment"), seg(0xEF, b"app15")].concat()));
    put("ok_app1_other.jpg", &insert(&m420, 2, &seg(0xE1, b"Other")));
    put("ok_app0_avi1.jpg", &insert(&m420, 2, &seg(0xE0, b"AVI1\0\0\0\0")));
    put("ok_mjpeg_no_dht.jpg", &insert(&remove_seg(&m420, 0xC4), 2, &seg(0xE0, b"AVI1\0\0\0\0")));
    put("bad_no_dht.jpg", &remove_seg(&m420, 0xC4));
    put("bad_no_dqt.jpg", &remove_seg(&m420, 0xDB));
    put("ok_fill_ff_before_marker.jpg", &insert(&m420, 2, &[0xFF, 0xFF, 0xFF]));
    put("ok_garbage_between_markers.jpg", &insert(&m420, find(&m420, 0xDB).unwrap(), &[1, 2, 3, 4, 5, 6]));
    put("ok_zero_stuff_before_marker.jpg", &insert(&m420, find(&m420, 0xDB).unwrap() + 1, &[0, 0xFF]));
    put("bad_unknown_marker_len1.jpg", &insert(&m420, 2, &[0xFF, 0xF0, 0, 1]));
    put("bad_app0_len1.jpg", &insert(&m420, 2, &[0xFF, 0xE0, 0, 1]));
    put("bad_app1_len1.jpg", &insert(&m420, 2, &[0xFF, 0xE1, 0, 1]));
    put("bad_app2_len0.jpg", &insert(&m420, 2, &[0xFF, 0xE2, 0, 0]));
    put("bad_app13_len1.jpg", &insert(&m420, 2, &[0xFF, 0xED, 0, 1]));
    put("bad_app14_len1.jpg", &insert(&m420, 2, &[0xFF, 0xEE, 0, 1]));
    put("bad_com_len0.jpg", &insert(&m420, 2, &[0xFF, 0xFE, 0, 0]));
    put("bad_dac.jpg", &insert(&m420, 2, &seg(0xCC, &[0, 0x11])));
    put("bad_dnl.jpg", &insert(&m420, 2, &seg(0xDC, &[0, 1])));
    put("bad_eoi_early.jpg", &insert(&m420, 2, &[0xFF, 0xD9]));
    put("bad_sof3.jpg", &insert(&m420, 2, &seg(0xC3, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0])));
    put("ok_rst_in_headers.jpg", &insert(&m420, 2, &[0xFF, 0xD0]));
    put("bad_soi_twice.jpg", &insert(&m420, 2, &[0xFF, 0xD8]));

    // ---- DRI / DQT / DHT ----
    put("bad_dri_len.jpg", &insert(&m420, 2, &seg(0xDD, &[0, 1, 0])));
    put("ok_dri_zero.jpg", &insert(&m420, 2, &seg(0xDD, &[0, 0])));
    put("ok_dri_wrong_interval.jpg", &insert(&m420, find(&m420, 0xDA).unwrap(), &seg(0xDD, &[0, 3])));
    let dqt = find(&m420, 0xDB).unwrap();
    put("bad_dqt_precision2.jpg", &patch(&m420, dqt + 4, &[0x20]));
    put("bad_dqt_position5.jpg", &patch(&m420, dqt + 4, &[0x05]));
    put("bad_dqt_len2.jpg", &insert(&m420, 2, &seg(0xDB, &[])));
    put("bad_dqt_len1.jpg", &insert(&m420, 2, &[0xFF, 0xDB, 0, 1]));
    put("bad_dqt_short.jpg", &insert(&m420, 2, &seg(0xDB, &[0, 1, 2, 3])));
    let mut q16 = vec![0x10u8];
    for i in 0..64u16 {
        q16.extend_from_slice(&(1 + i * 3).to_be_bytes());
    }
    put("ok_dqt16.jpg", &insert(&m420, dqt, &seg(0xDB, &q16)));
    let dht = find(&m420, 0xC4).unwrap();
    put("bad_dht_index5.jpg", &patch(&m420, dht + 4, &[0x05]));
    put("bad_dht_class2.jpg", &patch(&m420, dht + 4, &[0x20]));
    put("bad_dht_len1.jpg", &insert(&m420, 2, &[0xFF, 0xC4, 0, 1]));
    let mut over = vec![0x00u8];
    over.extend_from_slice(&[0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    over.extend_from_slice(&[0, 1, 2]);
    put("bad_dht_overfull.jpg", &insert(&m420, 2, &seg(0xC4, &over)));
    let mut excess = vec![0x00u8];
    excess.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 200]);
    excess.extend_from_slice(&[0; 10]);
    put("bad_dht_excess.jpg", &insert(&m420, 2, &seg(0xC4, &excess)));
    let mut big = vec![0x10u8];
    big.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 0, 0]);
    put("bad_dht_sum_over_256.jpg", &insert(&m420, 2, &seg(0xC4, &big)));
    let mut dcbig = vec![0x00u8];
    dcbig.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    dcbig.push(16);
    put("bad_dht_dc_symbol16.jpg", &insert(&m420, 2, &seg(0xC4, &dcbig)));
    let mut trail = seg(0xC4, &[0x00, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 7]);
    trail[3] = 21;
    put("bad_dht_trailing.jpg", &insert(&m420, 2, &trail));

    // ---- SOF ----
    let sof = find(&m420, 0xC0).unwrap();
    put("bad_sof_width0.jpg", &patch(&m420, sof + 7, &[0, 0]));
    put("bad_sof_height0.jpg", &patch(&m420, sof + 5, &[0, 0]));
    put("bad_sof_huge.jpg", &patch(&m420, sof + 5, &[0xFF, 0xFF, 0xFF, 0xFF]));
    put("ok_sof_bigger_than_data.jpg", &patch(&m420, sof + 5, &[0, 200, 0, 200]));
    put("ok_sof_smaller_than_data.jpg", &patch(&m420, sof + 5, &[0, 20, 0, 30]));
    put("bad_sof_ncomp0.jpg", &patch(&m420, sof + 9, &[0]));
    put("bad_sof_len.jpg", &patch(&m420, sof + 2, &[0, 18]));
    put("bad_sof_precision12.jpg", &patch(&m420, sof + 4, &[12]));
    put("bad_sof_h0.jpg", &patch(&m420, sof + 11, &[0x02]));
    put("bad_sof_v0.jpg", &patch(&m420, sof + 11, &[0x20]));
    put("bad_sof_h5.jpg", &patch(&m420, sof + 11, &[0x52]));
    put("bad_sof_v5.jpg", &patch(&m420, sof + 11, &[0x25]));
    put("bad_sof_qt4.jpg", &patch(&m420, sof + 12, &[4]));
    put("bad_sof_qt3.jpg", &patch(&m420, sof + 12, &[3]));
    put("bad_sof_twice.jpg", &insert(&m420, sof, &m420[sof..seg_end(&m420, sof)].to_vec()));
    put("bad_sof1_12bit.jpg", &patch(&m420, sof + 1, &[0xC1]));
    put("ok_sof1.jpg", &patch(&m420, sof + 1, &[0xC1]));
    put("bad_sof9.jpg", &patch(&m420, sof + 1, &[0xC9]));
    put("bad_sof2_with_baseline_scan.jpg", &patch(&m420, sof + 1, &[0xC2]));
    let mut five = m420[..sof].to_vec();
    five.extend_from_slice(&seg(0xC0, &[8, 0, 8, 0, 8, 5, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0, 5, 0x11, 0]));
    five.extend_from_slice(&m420[seg_end(&m420, sof)..]);
    put("bad_sof_5comp.jpg", &five);
    let mut two = m420[..sof].to_vec();
    two.extend_from_slice(&seg(0xC0, &[8, 0, 16, 0, 16, 2, 1, 0x11, 0, 2, 0x11, 1]));
    two.extend_from_slice(&m420[seg_end(&m420, sof)..]);
    put("ok_sof_2comp.jpg", &two);
    let mut dup = m420[..sof].to_vec();
    dup.extend_from_slice(&seg(0xC0, &[8, 0, 48, 0, 64, 3, 1, 0x22, 0, 1, 0x11, 1, 3, 0x11, 1]));
    dup.extend_from_slice(&m420[seg_end(&m420, sof)..]);
    put("ok_sof_dup_ids.jpg", &dup);

    // ---- SOS ----
    let sos = find(&m420, 0xDA).unwrap();
    put("bad_sos_len.jpg", &patch(&m420, sos + 2, &[0, 13]));
    put("bad_sos_ns0.jpg", &patch(&m420, sos + 2, &[0, 6, 0]));
    put("bad_sos_ns5.jpg", &patch(&m420, sos + 2, &[0, 16, 5]));
    put("bad_sos_dup_id.jpg", &patch(&m420, sos + 7, &[1]));
    put("bad_sos_unknown_id.jpg", &patch(&m420, sos + 7, &[9]));
    put("bad_sos_se64.jpg", &patch(&m420, sos + 12, &[0, 64, 0]));
    put("bad_sos_ss64.jpg", &patch(&m420, sos + 12, &[64, 63, 0]));
    put("bad_sos_ah14.jpg", &patch(&m420, sos + 12, &[0, 63, 0xE0]));
    put("bad_sos_al14.jpg", &patch(&m420, sos + 12, &[0, 63, 0x0E]));
    put("bad_sos_dc_table3.jpg", &patch(&m420, sos + 6, &[0x33]));
    put("bad_sos_dc_table9.jpg", &patch(&m420, sos + 6, &[0x99]));
    put("bad_sos_before_sof.jpg", &insert(&m420, 2, &m420[sos..sos + 14].to_vec()));

    // ---- entropy data ----
    let data_start = seg_end(&m420, sos);
    let mid = data_start + (m420.len() - data_start) / 2;
    put("bad_scan_unknown_marker.jpg", &insert(&m420, mid, &[0xFF, 0x05]));
    put("bad_scan_rst_unexpected.jpg", &insert(&m420, mid, &[0xFF, 0xD3]));
    put("bad_scan_sof_inside.jpg", &insert(&m420, mid, &m420[sof..seg_end(&m420, sof)].to_vec()));
    put("bad_scan_dht_inside.jpg", &insert(&m420, mid, &m420[dht..seg_end(&m420, dht)].to_vec()));
    put("bad_scan_eoi_mid.jpg", &insert(&m420, mid, &[0xFF, 0xD9]));
    put("bad_scan_ff_fill.jpg", &insert(&m420, mid, &[0xFF, 0xFF, 0xFF, 0x00]));
    put("bad_scan_zeroed.jpg", &{
        let mut v = m420.clone();
        for b in &mut v[data_start..mid] {
            *b = 0;
        }
        v
    });
    put("bad_scan_ones.jpg", &{
        let mut v = m420.clone();
        for (i, b) in v[data_start + 10..mid].iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0xFF } else { 0x00 };
        }
        v
    });
    put("ok_trailing_garbage.jpg", &[m420.clone(), vec![1, 2, 3, 0xFF, 0xD9, 9]].concat());
    put("ok_two_images.jpg", &[m420.clone(), m420.clone()].concat());
    put("ok_no_eoi.jpg", &m420[..m420.len() - 2]);
    let n = m420.len();
    for (tag, at) in [
        ("soi", 2),
        ("in_dqt", dqt + 10),
        ("in_sof", sof + 6),
        ("after_sof", seg_end(&m420, sof)),
        ("in_dht", dht + 8),
        ("in_sos", sos + 5),
        ("after_sos", data_start),
        ("scan_10", data_start + (n - data_start) / 10),
        ("scan_50", mid),
        ("scan_90", data_start + (n - data_start) * 9 / 10),
        ("before_eoi_1", n - 1),
    ] {
        put(&format!("trunc_b420_{tag}.jpg"), &m420[..at]);
    }
    let p420 = std::fs::read(format!("{d}/ok_p420_q75.jpg")).unwrap();
    let pn = p420.len();
    for pct in [5, 20, 35, 50, 65, 80, 95] {
        put(&format!("trunc_p420_{pct}.jpg"), &p420[..pn * pct / 100]);
    }
    let pseq = std::fs::read(format!("{d}/ok_bseq_3scans_420.jpg")).unwrap();
    put("trunc_bseq_3scans_60.jpg", &pseq[..pseq.len() * 6 / 10]);
    let psos = find(&p420, 0xDA).unwrap();
    put("bad_prog_merge_dc_ac.jpg", &patch(&p420, psos + 4 + 1 + 2 * p420[psos + 4] as usize, &[0, 5, 0]));
    put("ok_rst1_cut_marker.jpg", &{
        let r = std::fs::read(format!("{d}/ok_b420_rst1.jpg")).unwrap();
        let p = r.windows(2).position(|w| w == [0xFF, 0xD1]).unwrap();
        [&r[..p], &r[p + 2..]].concat()
    });

    // ---- bench and large ----
    let s2000 = src(2000, 1000, 7, 3);
    cjpeg(d, &s2000, "bench_2000x1000_b420.jpg", &["-quality", "75", "-sample", "2x2"]);
    cjpeg(d, &s2000, "bench_2000x1000_p420.jpg", &["-quality", "75", "-sample", "2x2", "-progressive"]);
    std::fs::remove_dir_all(&tmp).unwrap();
}
