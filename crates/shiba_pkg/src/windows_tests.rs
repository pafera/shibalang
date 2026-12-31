use super::*;

/// The least that Windows takes.
const MANIFEST: &str =
    "<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\"/>";

fn said(text: &str) -> Option<(String, Span)> {
    Some((text.to_string(), Span::dummy()))
}

/// A PNG as far as the reader looks: a header, some pixels and an end.
fn a_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = PNG.to_vec();
    out.extend(13u32.to_be_bytes());
    out.extend(b"IHDR");
    out.extend(width.to_be_bytes());
    out.extend(height.to_be_bytes());
    out.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    out.extend([0, 0, 0, 1]);
    out.extend(b"IDAT\x01\0\0\0\0");
    out.extend([0, 0, 0, 0]);
    out.extend(b"IEND");
    out.extend([0; 4]);
    out
}

fn a_bitmap(side: u32, bits: u16) -> Vec<u8> {
    let mut out = Vec::new();
    for word in [40, side, side * 2] {
        out.extend(word.to_le_bytes());
    }
    out.extend(1u16.to_le_bytes());
    out.extend(bits.to_le_bytes());
    out.extend([0; 24]);
    let palette = if bits <= 8 { 4usize << bits } else { 0 };
    let row = |bits: u32| ((side * bits).div_ceil(32) * 4 * side) as usize;
    out.resize(out.len() + palette + row(u32::from(bits)) + row(1), 7);
    out
}

fn an_ico(images: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for number in [0, 1, images.len() as u16] {
        out.extend(number.to_le_bytes());
    }
    let mut at = 6 + 16 * images.len();
    for image in images {
        // The sizes are read from the pictures, not from here.
        out.extend([1, 1, 0, 0, 0, 0, 0, 0]);
        out.extend((image.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += image.len();
    }
    out.extend(images.concat());
    out
}

fn why(ico: &[u8]) -> String {
    images(ico).err().unwrap_or_else(|| "nothing".to_string())
}

fn resources(table: Windows) -> WindowsResources {
    WindowsResources {
        table,
        package: "app".to_string(),
        version: Version::parse("1.2.3").unwrap(),
    }
}

/// Every entry of a `.res` file as (type, name, data).
fn entries(res: &[u8]) -> Vec<(u16, u16, Vec<u8>)> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < res.len() {
        let size = u32_at(res, at).unwrap() as usize;
        assert_eq!(u32_at(res, at + 4), Some(32));
        let (kind, id) = (u16_at(res, at + 10), u16_at(res, at + 14));
        let data = res[at + 32..at + 32 + size].to_vec();
        found.push((kind.unwrap(), id.unwrap(), data));
        at = (at + 32 + size).next_multiple_of(4);
    }
    assert_eq!(at, res.len());
    found
}

/// The strings of the version block, read as Windows does: each block by its length.
fn strings(block: &[u8], found: &mut Vec<(String, String)>) {
    let length = usize::from(u16_at(block, 0).unwrap());
    let value = usize::from(u16_at(block, 2).unwrap());
    let is_text = u16_at(block, 4) == Some(1);
    let text = |at: usize| -> String {
        let units = (at..).step_by(2).map(|at| u16_at(block, at).unwrap());
        char::decode_utf16(units.take_while(|&unit| unit != 0))
            .map(Result::unwrap)
            .collect()
    };
    let key = text(6);
    let mut at = (6 + 2 * (key.encode_utf16().count() + 1)).next_multiple_of(4);
    if is_text && value > 0 {
        assert_eq!(at + 2 * value, length, "{key}");
        found.push((key, text(at)));
        return;
    }
    at = (at + value).next_multiple_of(4);
    while at < length {
        strings(&block[at..], found);
        at = (at + usize::from(u16_at(block, at).unwrap())).next_multiple_of(4);
    }
}

#[test]
fn the_icon_the_version_and_the_manifest_are_in_the_res_file() {
    let dir = tempfile::tempdir().unwrap();
    let pictures = [a_png(256, 256), a_bitmap(48, 32), a_bitmap(16, 4)];
    std::fs::write(dir.path().join("a.ico"), an_ico(&pictures)).unwrap();
    let xml = format!("\u{feff}{MANIFEST}");
    std::fs::write(dir.path().join("m.xml"), &xml).unwrap();
    let table = Windows {
        icon: Some(("a.ico".into(), Span::dummy())),
        manifest: Some(("m.xml".into(), Span::dummy())),
        product_name: said("Größe 😀"),
        copyright: said("© me"),
        ..Windows::default()
    };
    let found = entries(&resources(table).build(dir.path(), "tool").unwrap());
    let ids: Vec<(u16, u16)> = found.iter().map(|entry| (entry.0, entry.1)).collect();
    assert_eq!(
        ids,
        [
            (0, 0),
            (3, 1),
            (3, 2),
            (3, 3),
            (14, ICON_ID),
            (16, 1),
            (24, 1)
        ]
    );
    for (at, picture) in pictures.iter().enumerate() {
        assert_eq!(found[at + 1].2, *picture);
    }
    let group = &found[4].2;
    assert_eq!(group[..6], [0, 0, 1, 0, 3, 0]);
    let of = |at: usize| (&group[6 + 14 * at..], pictures[at].len() as u32);
    for (at, start, bits) in [
        (0, [0, 0, 0, 0], 32),
        (1, [48, 48, 0, 0], 32),
        (2, [16, 16, 16, 0], 4),
    ] {
        let (entry, size) = of(at);
        assert_eq!(entry[..4], start);
        assert_eq!(u16_at(entry, 6), Some(bits));
        assert_eq!(u32_at(entry, 8), Some(size));
        assert_eq!(u16_at(entry, 12), Some(at as u16 + 1));
    }
    let version = &found[5].2;
    assert_eq!(usize::from(u16_at(version, 0).unwrap()), version.len());
    let fixed = 40;
    assert_eq!(u32_at(version, fixed), Some(0xFEEF_04BD));
    assert_eq!(u32_at(version, fixed + 8), Some(0x0001_0002));
    assert_eq!(u32_at(version, fixed + 12), Some(0x0003_0000));
    let mut texts = Vec::new();
    strings(version, &mut texts);
    let texts: Vec<(&str, &str)> = texts.iter().map(|(a, b)| (&**a, &**b)).collect();
    assert_eq!(
        texts,
        [
            ("FileDescription", "Größe 😀"),
            ("FileVersion", "1.2.3"),
            ("InternalName", "tool"),
            ("LegalCopyright", "© me"),
            ("OriginalFilename", "tool.exe"),
            ("ProductName", "Größe 😀"),
            ("ProductVersion", "1.2.3"),
        ]
    );
    assert_eq!(found[6].2, xml.as_bytes());
}

#[test]
fn an_empty_table_gives_a_version_and_the_default_manifest() {
    let root = Path::new("no-such-directory");
    let found = entries(&resources(Windows::default()).build(root, "app").unwrap());
    let ids: Vec<(u16, u16)> = found.iter().map(|entry| (entry.0, entry.1)).collect();
    assert_eq!(ids, [(0, 0), (16, 1), (24, 1)]);
    let manifest = String::from_utf8(found[2].2.clone()).unwrap();
    for part in ["Common-Controls", "asInvoker", "supportedOS"] {
        assert!(manifest.contains(part), "{part}");
    }
}

#[test]
fn a_version_of_large_numbers_is_whole_in_the_texts() {
    let mut large = resources(Windows::default());
    large.version = Version::parse("1.70000.3-beta.1").unwrap();
    let found = entries(&large.build(Path::new("."), "app").unwrap());
    let version = &found[1].2;
    assert_eq!(u32_at(version, 48), Some(0x0001_FFFF));
    assert_eq!(u32_at(version, 52), Some(0x0003_0000));
    // It is a pre-release.
    assert_eq!(u32_at(version, 68), Some(2));
    let mut texts = Vec::new();
    strings(version, &mut texts);
    assert!(texts.contains(&("FileVersion".to_string(), "1.70000.3-beta.1".to_string())));
}

#[test]
fn a_damaged_ico_is_refused() {
    let whole = an_ico(&[a_png(32, 32), a_bitmap(16, 8), a_bitmap(16, 1)]);
    assert_eq!(why(&whole), "nothing");
    // Cut anywhere, some picture ends too early.
    for length in 0..whole.len() {
        assert_ne!(why(&whole[..length]), "nothing", "{length}");
    }
    // Any byte changed must not make it panic.
    for at in 0..whole.len().min(300) {
        for value in [0, 1, 0x7F, 0x80, 0xFF] {
            let mut other = whole.clone();
            other[at] = value;
            let _ = images(&other);
        }
    }
    assert_eq!(why(&a_png(1, 1)), "is not an `.ico` file");
    assert_eq!(why(b""), "is not an `.ico` file");
    assert_eq!(why(&an_ico(&[])), "has no picture");
    let mut cursor = whole.clone();
    cursor[2] = 2;
    assert_eq!(why(&cursor), "is not an `.ico` file");
    let mut far = whole.clone();
    far[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(why(&far).contains("picture 1 of 3 lies outside"));
    // Two entries with the bytes of one.
    let mut twice = whole.clone();
    let first: [u8; 16] = whole[22..38].try_into().unwrap();
    twice[38..54].copy_from_slice(&first);
    assert!(why(&twice).contains("overlaps"), "{}", why(&twice));
}

#[test]
fn a_bitmap_of_a_wrong_shape_is_refused() {
    let with = |at: usize, value: u32| {
        let mut picture = a_bitmap(16, 8);
        picture[at..at + 4].copy_from_slice(&value.to_le_bytes());
        why(&an_ico(&[picture]))
    };
    assert!(with(0, 12).contains("neither a PNG nor a bitmap"));
    assert!(with(4, 0).contains("has the size 0 x 16"));
    assert!(with(4, 0x3FFF).contains("ends too early"));
    assert!(with(4, u32::MAX).contains("has the size"));
    assert!(with(8, 33).contains("has the size"));
    assert!(with(16, 1).contains("compressed"));
    assert!(with(32, 257).contains("too many colours"));
    // Windows loads no picture with these, nor one without planes.
    assert!(with(0, 108).contains("newer header"));
    assert!(with(0, 124).contains("newer header"));
    assert!(with(12, 8 << 16).contains("neither a PNG nor a bitmap"));
    // Fewer colours than there could be.
    assert_eq!(with(32, 16), "nothing");
}

#[test]
fn a_file_that_cannot_be_used_is_named_with_its_place() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("bad"), [0xFF, 0xFE, b'<', 0]).unwrap();
    std::fs::write(dir.path().join("text"), "hello").unwrap();
    let at = Span::new(shiba_span::FileId(3), 5, 9);
    let fault = |icon: Option<&str>, manifest: Option<&str>| {
        let named = |path: Option<&str>| path.map(|path| (PathBuf::from(path), at));
        let table = Windows {
            icon: named(icon),
            manifest: named(manifest),
            ..Windows::default()
        };
        let faults = resources(table).build(dir.path(), "app").unwrap_err();
        assert!(faults.iter().all(|fault| fault.span == Some(at)));
        let messages: Vec<String> = faults.iter().map(ToString::to_string).collect();
        messages.join("; ")
    };
    assert!(fault(Some("none.ico"), None).starts_with("the `icon` `none.ico` cannot be read: "));
    for out in ["../a.ico", "/a.ico", "folder/../a.ico"] {
        assert!(fault(Some(out), None).ends_with("is outside the package"));
    }
    assert!(fault(Some("folder"), None).ends_with("is not a file"));
    assert_eq!(
        fault(Some("text"), Some("text")),
        "the `icon` is not an `.ico` file; the `manifest` is not whole XML: \
         it has text outside its element"
    );
    assert!(fault(None, Some("bad")).ends_with("is not UTF-8 text"));
}

#[test]
fn a_png_that_windows_does_not_show_is_refused() {
    let with = |at: usize, value: &[u8]| {
        let mut picture = a_png(32, 32);
        picture[at..at + value.len()].copy_from_slice(value);
        why(&an_ico(&[picture]))
    };
    assert_eq!(with(24, &[8, 6]), "nothing");
    assert!(with(24, &[1, 6]).contains("unknown kind"));
    assert!(with(24, &[16, 3]).contains("unknown kind"));
    assert!(with(16, &[0xFF; 4]).contains("has the size"));
    assert!(with(37, b"tEXt").contains("without pixels"));
    assert!(with(24, &[8, 3]).contains("without its colours"));
    assert!(with(28, &[8]).contains("unknown kind"));
    let many = vec![a_bitmap(1, 1); MOST_PICTURES + 1];
    assert!(images(&an_ico(&many[1..])).is_ok());
    assert!(why(&an_ico(&many)).contains("more than 1000"));
}

#[test]
fn a_manifest_that_would_keep_the_program_from_starting_is_refused() {
    let start = MANIFEST.trim_end_matches("/>");
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
    let prefixed =
        "<a:assembly xmlns:a='urn:schemas-microsoft-com:asm.v1' manifestVersion='1.0'>\n\
                    <!-- a > b </x> --><a:b c='>' /></a:assembly >\n<!-- end -->\n";
    for good in [
        MANIFEST,
        DEFAULT_MANIFEST,
        prefixed,
        &format!("\u{feff}{head}{start}>text</assembly>\r\n"),
        &format!("<?xml version='1.0'?>{MANIFEST}"),
        &format!("<?xml version='1.0'?>\n<?a b?>{MANIFEST}"),
        &format!("{start}><a b='&amp;&#38;&#x26;'><![CDATA[<&]]></a></assembly>"),
        &MANIFEST.replace("asm.v1", "asm.v3"),
        &format!("{start}><x:a/></assembly>"),
        &format!("{start}><:x/><q:\u{e44}\u{e21}\u{e49} a\u{b7}=''/></assembly>"),
        &MANIFEST.replace("asm.v1", "asm&#46;v&#x31;"),
        &format!("\n{head}{MANIFEST}"),
    ] {
        assert_eq!(check_manifest(good.as_bytes()), Ok(()), "{good}");
    }
    for bad in [
        "",
        "hello",
        "<html>assembly</html>",
        "<!-- assembly -->",
        "<assembly manifestVersion=\"1.0\"/>",
        "<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\"/>",
        &format!("{start}>"),
        &format!("{start}><a></assembly>"),
        &format!("{start}><a></b></assembly>"),
        &format!("{start}></assembly></assembly>"),
        &MANIFEST[..40],
        &format!("{MANIFEST}{MANIFEST}"),
        &format!("{MANIFEST}\0"),
        &format!("\u{feff}\u{feff}{MANIFEST}"),
        &format!("{}{MANIFEST}", head.replace("UTF-8", "UTF-16")),
        &format!("{start}><!-- </assembly>"),
        &format!("{start}><!-- a -- b --></assembly>"),
        &format!("{start}>a & b</assembly>"),
        &format!("{start}>&foo;&#0;</assembly>"),
        &format!("{start}><a b=c/></assembly>"),
        &format!("{start}><a b='1' b='2'/></assembly>"),
        &format!("{start}><a b='1'c='2'/></assembly>"),
        &format!("{start}><a b='<'/></assembly>"),
        &format!("{start}><a b/></assembly>"),
        &format!("{start}><></></assembly>"),
        &format!("{start}><a//></assembly>"),
        &format!("{start}>{}", "<a>".repeat(5000)),
        &format!("<!DOCTYPE assembly>{MANIFEST}"),
        &format!("<![CDATA[]]>{MANIFEST}"),
        &format!("\u{a0}{MANIFEST}"),
        &format!("{head}{head}{MANIFEST}"),
        &format!("<?xml encoding='utf-8' version='1.0'?>{MANIFEST}"),
        &format!("<?xml version='1.0' encoding='x-utf-8-x'?>{MANIFEST}"),
        &MANIFEST.replace("asm.v1", "asm.v10"),
        &MANIFEST.replace("asm.v1", "asm.v4"),
        &MANIFEST.replace("\"1.0\"", "\"2.0\""),
        &MANIFEST.replace("xmlns=", "xmlns:a="),
    ] {
        assert!(check_manifest(bad.as_bytes()).is_err(), "{bad}");
    }
}

#[test]
fn a_long_manifest_is_judged_soon_and_in_few_words() {
    let start = MANIFEST.trim_end_matches("/>");
    let many: String = (0..200_000).map(|at| format!(" a{at}=''")).collect();
    let long = format!("{start}><a{many}/></assembly>");
    let before = std::time::Instant::now();
    assert_eq!(check_manifest(long.as_bytes()), Ok(()));
    // Each against all others would take minutes.
    assert!(before.elapsed().as_secs() < 20);
    let name = "\u{e9}$".repeat(100_000);
    let why = check_manifest(format!("{start}><{name}/></assembly>").as_bytes());
    assert!(why.expect_err("no name").len() < 1000);
}
