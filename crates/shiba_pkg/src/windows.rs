//! The `[windows]` table of `shiba.toml`: the icon, the version block and the manifest of a
//! Windows program, and the `.res` file that gives them to the linker (SPEC §12.2).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::semver::Version;
use shiba_span::Span;

/// The number of the icon in a program: `IDI_APPLICATION`, which a program loads from itself.
pub const ICON_ID: u16 = 32512;

/// The most UTF-16 units in one value of the version block, whose length is 16 bits.
const LONGEST: usize = 1000;
/// Windows starts no program with some 65000 resources.
const MOST_PICTURES: usize = 1000;
/// The longest side of a picture: Windows loads none of twice that.
const LONGEST_SIDE: u32 = 0x4000;
/// The largest icon or manifest read.
const LARGEST: u64 = 64 << 20;

/// The `[windows]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Windows {
    /// An `.ico` file, relative to the manifest, with its place there.
    pub icon: Option<(PathBuf, Span)>,
    /// The application manifest in place of the default one.
    pub manifest: Option<(PathBuf, Span)>,
    /// The package's name when absent.
    pub product_name: Option<(String, Span)>,
    /// What the Task Manager and Explorer call the program; the product's name when absent.
    pub file_description: Option<(String, Span)>,
    pub company_name: Option<(String, Span)>,
    pub copyright: Option<(String, Span)>,
}

/// What a build puts into its programs for Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsResources {
    pub table: Windows,
    /// The package's name and version.
    pub package: String,
    pub version: Version,
}

/// Why a program cannot have its resources, and the value at fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub span: Option<Span>,
    pub message: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Windows {
    /// The files it names, relative to the package.
    pub fn files(&self) -> impl Iterator<Item = &PathBuf> {
        [&self.icon, &self.manifest]
            .into_iter()
            .flatten()
            .map(|(path, _)| path)
    }
}

/// Why `value` cannot be a text of the version block, as in "is longer than".
pub fn check_text(value: &str) -> Result<(), String> {
    if value.chars().any(char::is_control) {
        return Err("has a control character".to_string());
    }
    if value.encode_utf16().count() > LONGEST {
        return Err(format!("is longer than {LONGEST} characters"));
    }
    Ok(())
}

/// Whether `path`, from the package at `root`, leads out of it.
pub(crate) fn leaves(root: &Path, path: &Path) -> bool {
    // On Windows `/etc` and `C:x` are not absolute, yet the one names
    // the current drive's root and the other a drive's current
    // directory: a root or a prefix leaves the package too.
    path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
        || root.join(path).canonicalize().is_ok_and(|real| {
            let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            !real.starts_with(base)
        })
}

impl WindowsResources {
    /// What is wrong in the table itself, whatever its files are.
    #[must_use]
    pub fn faults(&self) -> Vec<Fault> {
        let mut faults = Vec::new();
        let table = &self.table;
        for (key, value) in [
            ("product-name", &table.product_name),
            ("file-description", &table.file_description),
            ("company-name", &table.company_name),
            ("copyright", &table.copyright),
        ] {
            if let Some((Err(why), span)) =
                value.as_ref().map(|(text, span)| (check_text(text), span))
            {
                faults.push(Fault {
                    span: Some(*span),
                    message: format!("the `{key}` {why}"),
                });
            }
        }
        if let Err(why) = check_text(&self.version.to_string()) {
            faults.push(Fault {
                span: None,
                message: format!("the program's version {why}"),
            });
        }
        faults
    }

    /// The `.res` file for the program `<program>.exe` of the package at `root`.
    pub fn build(&self, root: &Path, program: &str) -> Result<Vec<u8>, Vec<Fault>> {
        let mut faults = Vec::new();
        let mut read = |key: &str, named: &Option<(PathBuf, Span)>| -> Option<(Vec<u8>, Span)> {
            let (path, span) = named.as_ref()?;
            match read_in(root, path) {
                Ok(bytes) => Some((bytes, *span)),
                Err(why) => {
                    faults.push(Fault {
                        span: Some(*span),
                        message: format!("the `{key}` `{}` {why}", path.display()),
                    });
                    None
                }
            }
        };
        let icon = read("icon", &self.table.icon);
        let manifest = read("manifest", &self.table.manifest);
        let mut wrong = |key: &str, span: Span, why: String| {
            faults.push(Fault {
                span: Some(span),
                message: format!("the `{key}` {why}"),
            });
        };
        let images = match &icon {
            Some((bytes, span)) => images(bytes).unwrap_or_else(|why| {
                wrong("icon", *span, why);
                Vec::new()
            }),
            None => Vec::new(),
        };
        let manifest = match &manifest {
            Some((bytes, span)) => {
                if let Err(why) = check_manifest(bytes) {
                    wrong("manifest", *span, why);
                }
                bytes.as_slice()
            }
            None => DEFAULT_MANIFEST.as_bytes(),
        };
        faults.extend(self.faults());
        if let Err(why) = check_text(program) {
            faults.push(Fault {
                span: None,
                message: format!("the program's name {why}"),
            });
        }
        if !faults.is_empty() {
            return Err(faults);
        }
        let mut out = Vec::new();
        // An empty entry says that the rest is a 32-bit resource file.
        entry(&mut out, 0, 0, 0, &[]);
        for (at, image) in images.iter().enumerate() {
            entry(&mut out, RT_ICON, at as u16 + 1, 0x1010, image.bytes);
        }
        if !images.is_empty() {
            entry(&mut out, RT_GROUP_ICON, ICON_ID, 0x1030, &group(&images));
        }
        entry(&mut out, RT_VERSION, 1, 0x30, &self.version_block(program));
        entry(&mut out, RT_MANIFEST, 1, 0x30, manifest);
        Ok(out)
    }

    /// `VS_VERSIONINFO` for `<program>.exe`.
    fn version_block(&self, program: &str) -> Vec<u8> {
        let version = self.version.to_string();
        // Windows has 16 bits for each number; the texts have the version as it is.
        let [major, minor, patch] = [self.version.major, self.version.minor, self.version.patch]
            .map(|number| u16::try_from(number).unwrap_or(u16::MAX));
        fn text(value: &Option<(String, Span)>) -> Option<&str> {
            value.as_ref().map(|(text, _)| &**text)
        }
        let table = &self.table;
        let product = text(&table.product_name).unwrap_or(&self.package);
        let file = format!("{program}.exe");
        let strings: Vec<(&str, &str)> = [
            ("CompanyName", text(&table.company_name)),
            (
                "FileDescription",
                Some(text(&table.file_description).unwrap_or(product)),
            ),
            ("FileVersion", Some(&version)),
            ("InternalName", Some(program)),
            ("LegalCopyright", text(&table.copyright)),
            ("OriginalFilename", Some(&file)),
            ("ProductName", Some(product)),
            ("ProductVersion", Some(&version)),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect();
        let high = u32::from(major) << 16 | u32::from(minor);
        let low = u32::from(patch) << 16;
        let prerelease = u32::from(!self.version.pre.is_empty()) << 1;
        let fixed: Vec<u8> = [
            0xFEEF_04BD, // the signature
            0x0001_0000, // of this structure's version 1.0
            high,
            low,
            high,
            low,
            0x3F, // the flags that are valid
            prerelease,
            0x0004_0004, // Windows NT, 32-bit API
            1,           // a program
            0,
            0,
            0,
        ]
        .iter()
        .flat_map(|word: &u32| word.to_le_bytes())
        .collect();
        let strings = strings
            .iter()
            .map(|(key, value)| {
                let value = utf16(value);
                block(key, (value.len() / 2) as u16, 1, &value, &[])
            })
            .collect::<Vec<_>>();
        // No language, in Unicode.
        let table = block("000004b0", 0, 1, &[], &strings);
        let translation = block("Translation", 4, 0, &[0, 0, 0xB0, 0x04], &[]);
        let children = [
            block("StringFileInfo", 0, 1, &[], &[table]),
            block("VarFileInfo", 0, 1, &[], &[translation]),
        ];
        let length = fixed.len() as u16;
        block("VS_VERSION_INFO", length, 0, &fixed, &children)
    }
}

/// Common Controls 6 (the current look, and `TaskDialog`), the user's own rights, and the
/// Windows versions that need no compatibility mode.
const DEFAULT_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

/// The bytes of the file `path` of the package at `root`.
fn read_in(root: &Path, path: &Path) -> Result<Vec<u8>, String> {
    // On Windows a name with it may be another stream of the file.
    if path.to_string_lossy().contains(':') && !leaves(root, path) {
        return Err("has a `:`, which no package may hold".to_string());
    }
    if leaves(root, path) {
        return Err("is outside the package".to_string());
    }
    let full = root.join(path);
    let meta = std::fs::metadata(&full).map_err(|why| format!("cannot be read: {why}"))?;
    if !meta.is_file() {
        return Err("is not a file".to_string());
    }
    small(meta.len())?;
    crate::files::read(&full).map_err(|why| format!("cannot be read: {why}"))
}

fn small(length: u64) -> Result<(), String> {
    if length > LARGEST {
        return Err(format!("is larger than {} MiB", LARGEST >> 20));
    }
    Ok(())
}

/// Why the `.ico` file `bytes` cannot be a program's `icon`, as in "is damaged".
pub fn check_icon(bytes: &[u8]) -> Result<(), String> {
    small(bytes.len() as u64)?;
    images(bytes).map(|_| ())
}

/// Why the text `bytes` cannot be a program's `manifest`. Windows does not start a program
/// whose manifest it cannot read.
pub fn check_manifest(bytes: &[u8]) -> Result<(), String> {
    small(bytes.len() as u64)?;
    crate::windows_xml::check(bytes)
}

/// One picture of an `.ico` file.
struct Image<'a> {
    width: u32,
    height: u32,
    bits: u16,
    bytes: &'a [u8],
}

/// The `N` bytes at `at`.
fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes_at(bytes, at).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes_at(bytes, at).map(u32::from_le_bytes)
}

/// The pictures of an `.ico` file, each read as far as its size goes.
fn images(ico: &[u8]) -> Result<Vec<Image<'_>>, String> {
    let count = match (u16_at(ico, 0), u16_at(ico, 2), u16_at(ico, 4)) {
        (Some(0), Some(1), Some(count)) => usize::from(count),
        _ => return Err("is not an `.ico` file".to_string()),
    };
    if count == 0 {
        return Err("has no picture".to_string());
    }
    if count > MOST_PICTURES {
        return Err(format!("has more than {MOST_PICTURES} pictures"));
    }
    let table = 6 + 16 * count;
    let mut images = Vec::new();
    let mut total = table;
    for at in 0..count {
        let damaged = |why: &str| format!("is damaged: picture {} of {count} {why}", at + 1);
        let place = 6 + 16 * at;
        let (Some(size), Some(offset)) = (u32_at(ico, place + 8), u32_at(ico, place + 12)) else {
            return Err(damaged("is not in its table"));
        };
        let (size, offset) = (size as usize, offset as usize);
        let bytes = (offset.checked_add(size))
            .filter(|_| offset >= table)
            .and_then(|end| ico.get(offset..end))
            .ok_or_else(|| damaged("lies outside the file"))?;
        // Entries that share their bytes could ask for far more than the file has.
        total += size;
        if total > ico.len() {
            return Err(damaged("overlaps another"));
        }
        let image = if bytes.starts_with(PNG) {
            png(bytes)
        } else {
            bitmap(bytes)
        };
        images.push(image.map_err(|why| damaged(&why))?);
    }
    Ok(images)
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png(bytes: &[u8]) -> Result<Image<'_>, String> {
    let cut = || "is a PNG that ends too early".to_string();
    let number = |at: usize| bytes_at(bytes, at).map(u32::from_be_bytes);
    if number(8) != Some(13) || bytes.get(12..16) != Some(b"IHDR") {
        return Err("is a PNG without a header".to_string());
    }
    let (width, height) = (number(16).ok_or_else(cut)?, number(20).ok_or_else(cut)?);
    let [depth, colour] = bytes_at(bytes, 24).ok_or_else(cut)?;
    let channels = match (colour, depth) {
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return Err("is a PNG of an unknown kind".to_string()),
    };
    // Its compression, its filter, and in which order its rows are.
    if !matches!(bytes.get(26..29), Some([0, 0, 0 | 1])) {
        return Err("is a PNG of an unknown kind".to_string());
    }
    let side = 1..=LONGEST_SIDE;
    if !side.contains(&width) || !side.contains(&height) {
        return Err(format!("has the size {width} x {height}"));
    }
    // Each part: its length, its name, that many bytes and a checksum.
    let mut at = PNG.len();
    let mut has_pixels = false;
    let mut has_colours = colour != 3;
    loop {
        let length = number(at).ok_or_else(cut)? as usize;
        let name = bytes.get(at + 4..at + 8).ok_or_else(cut)?;
        let end = (at + 12).checked_add(length).ok_or_else(cut)?;
        if end > bytes.len() {
            return Err(cut());
        }
        if name == b"IEND" {
            break;
        }
        has_colours |= name == b"PLTE" && matches!(length, 3..=768);
        if name == b"IDAT" && !has_colours {
            return Err("is a PNG without its colours".to_string());
        }
        has_pixels |= name == b"IDAT" && length > 0;
        at = end;
    }
    if !has_pixels {
        return Err("is a PNG without pixels".to_string());
    }
    Ok(Image {
        width,
        height,
        bits: u16::from(depth) * channels,
        bytes,
    })
}

/// A `BITMAPINFOHEADER`, the colours, the rows, and one bit a pixel for what shows through.
fn bitmap(bytes: &[u8]) -> Result<Image<'_>, String> {
    let wrong = || "is neither a PNG nor a bitmap".to_string();
    let word = |at: usize| u32_at(bytes, at).ok_or_else(wrong);
    let header = word(0)?;
    let (width, doubled) = (word(4)?, word(8)?);
    let (planes, bits) = (u16_at(bytes, 12), u16_at(bytes, 14).ok_or_else(wrong)?);
    let (packing, colours) = (word(16)?, word(32)?);
    if matches!(header, 108 | 124) {
        return Err("is a bitmap with a newer header, which Windows does not show".to_string());
    }
    if header != 40 || planes != Some(1) || !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(wrong());
    }
    // Both halves count: the picture and what shows through.
    let height = doubled / 2;
    let side = 1..=LONGEST_SIDE;
    if !side.contains(&width) || !side.contains(&height) || doubled % 2 != 0 {
        return Err(format!("has the size {width} x {}", doubled / 2));
    }
    let masks = match packing {
        0 => 0,
        3 if matches!(bits, 16 | 32) => 12,
        _ => return Err("is a compressed bitmap".to_string()),
    };
    let most = if bits <= 8 { 1u64 << bits } else { 0 };
    let palette = match u64::from(colours) {
        0 => most,
        _ if bits > 8 => u64::from(colours),
        used if used <= most => used,
        _ => return Err("has too many colours".to_string()),
    };
    let rows = |bits: u64| (u64::from(width) * bits).div_ceil(32) * 4 * u64::from(height);
    // With 32 bits the picture itself says what shows through, and some tools leave the rest out.
    let through = if bits == 32 { 0 } else { rows(1) };
    let needs = u64::from(header) + masks + palette * 4 + rows(u64::from(bits)) + through;
    if needs > bytes.len() as u64 {
        return Err("is a bitmap that ends too early".to_string());
    }
    Ok(Image {
        width,
        height,
        bits,
        bytes,
    })
}

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;

/// Add one resource: a header of 32 bytes, then `data`, filled up to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    // A number for the type and one for the name, each after 0xFFFF.
    for number in [0xFFFF, kind, 0xFFFF, id] {
        out.extend(number.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    // No language.
    out.extend(flags.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend([0; 8]);
    out.extend(data);
    fill(out);
}

fn fill(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// The `GRPICONDIR` that lists `images`, the first as icon 1.
fn group(images: &[Image<'_>]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for number in [0, 1, images.len() as u16] {
        out.extend(number.to_le_bytes());
    }
    for (at, image) in images.iter().enumerate() {
        // 0 is 256 or more.
        let side = |pixels: u32| u8::try_from(pixels).unwrap_or(0);
        let colours = if image.bits < 8 { 1u8 << image.bits } else { 0 };
        out.extend([side(image.width), side(image.height), colours, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(image.bits.to_le_bytes());
        out.extend((image.bytes.len() as u32).to_le_bytes());
        out.extend((at as u16 + 1).to_le_bytes());
    }
    out
}

/// `text` with its end, as the version block has it.
fn utf16(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

/// One block of the version block: lengths, kind, key, value and the blocks inside.
fn block(key: &str, length: u16, kind: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0, 0];
    out.extend(length.to_le_bytes());
    out.extend(kind.to_le_bytes());
    out.extend(utf16(key));
    for part in std::iter::once(value).chain(children.iter().map(Vec::as_slice)) {
        if !part.is_empty() {
            fill(&mut out);
            out.extend(part);
        }
    }
    // Eight values of at most `LONGEST` units fit.
    let size = (out.len() as u16).to_le_bytes();
    out[..2].copy_from_slice(&size);
    out
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
