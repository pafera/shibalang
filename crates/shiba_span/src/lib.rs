//! Spans, file ids and source maps for `shibac`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Index of a file inside a [`SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

/// A half-open byte range within one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: FileId,
    pub lo: u32,
    pub hi: u32,
}

impl Span {
    /// The placeholder span used where no source position is meaningful.
    pub const DUMMY: Span = Span {
        file: FileId(u32::MAX),
        lo: 0,
        hi: 0,
    };

    #[must_use]
    pub fn new(file: FileId, lo: u32, hi: u32) -> Span {
        Span { file, lo, hi }
    }

    #[must_use]
    pub fn dummy() -> Span {
        Span::DUMMY
    }

    #[must_use]
    pub fn is_dummy(self) -> bool {
        self.file == FileId(u32::MAX)
    }

    /// The smallest span covering both. `self` wins when the files differ.
    #[must_use]
    pub fn merge(self, other: Span) -> Span {
        if self.is_dummy() {
            return other;
        }
        if other.is_dummy() || other.file != self.file {
            return self;
        }
        Span {
            file: self.file,
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
        }
    }

    #[must_use]
    pub fn len(self) -> u32 {
        self.hi.saturating_sub(self.lo)
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.hi <= self.lo
    }
}

impl serde::Serialize for Span {
    /// Serialized as `file:lo..hi`, which keeps AST snapshots readable.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{}:{}..{}", self.file.0, self.lo, self.hi))
    }
}

/// A 1-based line and 1-based character column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Loc {
    pub line: u32,
    pub col: u32,
}

/// One source file and its line index.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub name: String,
    pub text: Arc<str>,
    /// Byte offset of the first character of each line; `line_starts[0] == 0`.
    pub line_starts: Arc<[u32]>,
}

impl SourceFile {
    fn new(path: PathBuf, text: Arc<str>, line_starts: Arc<[u32]>) -> SourceFile {
        let name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        SourceFile {
            path,
            name,
            text,
            line_starts,
        }
    }

    /// Byte offset of the first character of a 1-based line.
    #[must_use]
    pub fn line_start(&self, line: u32) -> Option<u32> {
        self.line_starts.get((line.max(1) - 1) as usize).copied()
    }

    /// Number of lines, counting a final line without a terminator.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }
}

/// [`SourceFile::line_starts`] of `text`.
#[must_use]
pub fn line_starts(text: &str) -> Arc<[u32]> {
    let mut starts = vec![0u32];
    for (i, b) in text.bytes().enumerate() {
        // `\r\n` is one break: only `\n` opens a line. A lone `\r` is lexer error E0008.
        if b == b'\n' {
            starts.push(i as u32 + 1);
        }
    }
    starts.into()
}

/// An item whose panic locations print `line` plus a line offset, the
/// line read at run time from `symbol`, which the locations unit defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineBase {
    pub lo: u32,
    pub hi: u32,
    pub line: u32,
    pub symbol: String,
}

/// Every file of one compilation, addressable by [`FileId`].
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
    /// Per file, the [`LineBase`]s by start; empty unless codegen
    /// emits relative lines.
    bases: Vec<Vec<LineBase>>,
    anchors: Anchors,
}

/// Where a path sits, so keys and panic locations do not name the
/// checkout: root files are root-relative, `std` files `std/...`, others
/// relative to the root (`../dep/src/x`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Anchors {
    pub root: PathBuf,
    pub std: Option<PathBuf>,
}

impl Anchors {
    #[must_use]
    pub fn portable(&self, path: &Path) -> PathBuf {
        if self.root.as_os_str().is_empty() {
            return path.to_path_buf();
        }
        if let Ok(rel) = path.strip_prefix(&self.root) {
            return rel.to_path_buf();
        }
        if let Some(rel) = self
            .std
            .as_ref()
            .and_then(|std| path.strip_prefix(std).ok())
        {
            return Path::new("std").join(rel);
        }
        if !(path.is_absolute() && self.root.is_absolute()) {
            return path.to_path_buf();
        }
        let a: Vec<_> = self.root.components().collect();
        let b: Vec<_> = path.components().collect();
        let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let mut out = PathBuf::new();
        for _ in same..a.len() {
            out.push("..");
        }
        out.extend(&b[same..]);
        out
    }
}

impl SourceMap {
    #[must_use]
    pub fn new() -> SourceMap {
        SourceMap::default()
    }

    /// Add a file and return its id. `path` is used for display and for the
    /// diagnostic `file` field.
    pub fn add_file(&mut self, path: impl Into<PathBuf>, text: impl Into<Arc<str>>) -> FileId {
        let id = FileId(self.files.len() as u32);
        let text = text.into();
        let lines = line_starts(&text);
        self.files.push(SourceFile::new(path.into(), text, lines));
        id
    }

    /// [`SourceMap::add_file`] for a text whose [`line_starts`] are known.
    pub fn add_file_shared(
        &mut self,
        path: impl Into<PathBuf>,
        text: Arc<str>,
        lines: Arc<[u32]>,
    ) -> FileId {
        let id = FileId(self.files.len() as u32);
        self.files.push(SourceFile::new(path.into(), text, lines));
        id
    }

    pub fn set_anchors(&mut self, root: &Path, std: Option<&Path>) {
        self.anchors = Anchors {
            root: root.to_path_buf(),
            std: std.map(Path::to_path_buf),
        };
    }

    #[must_use]
    pub fn anchors(&self) -> &Anchors {
        &self.anchors
    }

    /// The path of `id` without the checkout's location.
    #[must_use]
    pub fn portable(&self, id: FileId) -> PathBuf {
        match self.files.get(id.0 as usize) {
            Some(file) => self.anchors.portable(&file.path),
            None => PathBuf::new(),
        }
    }

    /// The file a panic location names, on either backend:
    /// root-relative, `std/...`, else as added (absolute), with `/` on Windows.
    #[must_use]
    pub fn panic_path(&self, id: FileId) -> String {
        let mut path = self.portable(id);
        if path.starts_with("..") {
            path = self.path(id).to_path_buf();
        }
        let file = path.to_string_lossy().into_owned();
        if cfg!(windows) {
            file.replace('\\', "/")
        } else {
            file
        }
    }

    /// Sets the line bases, which must not overlap.
    pub fn set_line_bases(&mut self, bases: Vec<(FileId, LineBase)>) {
        self.bases = vec![Vec::new(); self.files.len()];
        for (file, base) in bases {
            if let Some(list) = self.bases.get_mut(file.0 as usize) {
                list.push(base);
            }
        }
        for list in &mut self.bases {
            list.sort_by_key(|base| base.lo);
        }
    }

    /// The line base whose item holds `span`.
    #[must_use]
    pub fn line_base(&self, span: Span) -> Option<&LineBase> {
        let list = self.bases.get(span.file.0 as usize)?;
        let at = list
            .partition_point(|base| base.lo <= span.lo)
            .checked_sub(1)?;
        let base = &list[at];
        (span.hi <= base.hi).then_some(base)
    }

    #[must_use]
    pub fn file(&self, id: FileId) -> &SourceFile {
        &self.files[id.0 as usize]
    }

    #[must_use]
    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }

    #[must_use]
    pub fn path(&self, id: FileId) -> &Path {
        &self.file(id).path
    }

    #[must_use]
    pub fn text(&self, id: FileId) -> &str {
        &self.file(id).text
    }

    /// Display path of a file, or `"<unknown>"` for a dummy span.
    #[must_use]
    pub fn path_str(&self, id: FileId) -> String {
        if id.0 as usize >= self.files.len() {
            return "<unknown>".to_string();
        }
        self.file(id).path.to_string_lossy().into_owned()
    }

    /// 1-based line and character column of a span's start.
    #[must_use]
    pub fn lookup(&self, span: Span) -> Loc {
        let file = self.file(span.file);
        let lo = self.clamp(span.file, span.lo);
        let line_idx = match file.line_starts.binary_search(&lo) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = file.line_starts[line_idx] as usize;
        let col = file.text[start..lo as usize].chars().count() as u32 + 1;
        Loc {
            line: line_idx as u32 + 1,
            col,
        }
    }

    /// The source text of a span, clamped to the file and to char boundaries.
    #[must_use]
    pub fn snippet(&self, span: Span) -> &str {
        let file = self.file(span.file);
        let lo = self.clamp(span.file, span.lo) as usize;
        let hi = self.clamp(span.file, span.hi) as usize;
        let lo = floor_char_boundary(&file.text, lo);
        let hi = floor_char_boundary(&file.text, hi).max(lo);
        &file.text[lo..hi]
    }

    /// Text of a 1-based line without its line terminator.
    #[must_use]
    pub fn line_text(&self, file: FileId, line: u32) -> &str {
        let f = self.file(file);
        let Some(start) = f.line_start(line) else {
            return "";
        };
        let end = match f.line_starts.get(line as usize) {
            Some(&next) => next as usize,
            None => f.text.len(),
        };
        f.text[start as usize..end].trim_end_matches(['\n', '\r'])
    }

    fn clamp(&self, file: FileId, offset: u32) -> u32 {
        offset.min(self.file(file).text.len() as u32)
    }
}

fn floor_char_boundary(text: &str, mut i: usize) -> usize {
    if i >= text.len() {
        return text.len();
    }
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `create_dir_all(dir)`, where a shiba home (`$SHIBA_HOME` or a `.shiba`) it
/// has to create is `0700` whatever the umask. An existing one keeps its mode.
pub fn create_dir_all(dir: &std::path::Path) -> std::io::Result<()> {
    let named = std::env::var_os("SHIBA_HOME");
    let home = dir.ancestors().find(|path| {
        path.file_name().is_some_and(|name| name == ".shiba")
            || named.as_deref().map(std::path::Path::new) == Some(path)
    });
    if let Some(home) = home {
        if let Some(parent) = home.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if builder.create(home).is_ok() {
            #[cfg(unix)]
            std::fs::set_permissions(home, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        }
    }
    std::fs::create_dir_all(dir)
}

/// `bytes` as lowercase hex, two digits a byte.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_is_twelve_bytes_and_copy() {
        fn assert_copy<T: Copy>(_: T) {}
        assert_copy(Span::dummy());
        assert_eq!(std::mem::size_of::<Span>(), 12);
    }

    #[test]
    fn lookup_at_file_start() {
        let mut map = SourceMap::new();
        let f = map.add_file("a.shiba", "fn main() {}\n");
        assert_eq!(map.lookup(Span::new(f, 0, 0)), Loc { line: 1, col: 1 });
        assert_eq!(map.lookup(Span::new(f, 3, 3)), Loc { line: 1, col: 4 });
    }

    #[test]
    fn lookup_after_multibyte_chars() {
        let mut map = SourceMap::new();
        // 'h' 1 byte, 'é' 2 bytes, 'l' 'l' 'o'.
        let f = map.add_file("b.shiba", "héllo\nwörld\n");
        let offset = "héllo\n".len() as u32;
        assert_eq!(
            map.lookup(Span::new(f, offset, offset)),
            Loc { line: 2, col: 1 }
        );
        // 'l' at byte 3 is the third character of line 1.
        assert_eq!(map.lookup(Span::new(f, 3, 3)), Loc { line: 1, col: 3 });
        // second line: 'ö' is 2 bytes, so 'r' is char 3.
        assert_eq!(
            map.lookup(Span::new(f, offset + 3, offset + 3)),
            Loc { line: 2, col: 3 }
        );
    }

    #[test]
    fn lookup_at_eof() {
        let mut map = SourceMap::new();
        let f = map.add_file("c.shiba", "abc\ndef");
        let eof = 7;
        assert_eq!(map.lookup(Span::new(f, eof, eof)), Loc { line: 2, col: 4 });
        // Past the end clamps to EOF rather than panicking.
        assert_eq!(map.lookup(Span::new(f, 99, 99)), Loc { line: 2, col: 4 });
    }

    #[test]
    fn crlf_is_one_line_break_and_cr_stays() {
        let mut map = SourceMap::new();
        let f = map.add_file("d.shiba", "a\r\nb\r\n");
        assert_eq!(&*map.file(f).line_starts, &[0, 3, 6]);
        assert_eq!(map.lookup(Span::new(f, 3, 3)), Loc { line: 2, col: 1 });
        assert_eq!(map.snippet(Span::new(f, 1, 2)), "\r");
        assert_eq!(map.line_text(f, 1), "a");
        assert_eq!(map.line_text(f, 2), "b");
        assert_eq!(map.line_text(f, 3), "");
    }

    #[test]
    fn snippet_and_line_text() {
        let mut map = SourceMap::new();
        let f = map.add_file("e.shiba", "let x = 1\nlet y = 2\n");
        assert_eq!(map.snippet(Span::new(f, 0, 3)), "let");
        assert_eq!(map.line_text(f, 2), "let y = 2");
        assert_eq!(map.line_text(f, 9), "");
    }

    #[test]
    fn merge_and_dummy() {
        let f = FileId(0);
        let a = Span::new(f, 2, 5);
        let b = Span::new(f, 4, 9);
        assert_eq!(a.merge(b), Span::new(f, 2, 9));
        assert_eq!(Span::dummy().merge(a), a);
        assert_eq!(a.merge(Span::dummy()), a);
        assert!(Span::dummy().is_dummy());
        assert!(!a.is_dummy());
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn spans_in_different_files_stay_apart() {
        let a = Span::new(FileId(0), 1, 4);
        let b = Span::new(FileId(1), 0, 9);
        assert_eq!(a.merge(b), a);
        assert_eq!(b.merge(a), b);
        // An empty span has zero length and `is_empty`.
        let empty = Span::new(FileId(0), 5, 5);
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(!a.is_empty());
        // `len` saturates when `hi < lo`.
        assert_eq!(Span::new(FileId(0), 8, 2).len(), 0);
    }

    #[test]
    fn snippet_clamps_to_char_boundaries() {
        let mut map = SourceMap::new();
        let f = map.add_file("u.shiba", "aébc");
        // 'é' occupies bytes 1..3.
        assert_eq!(map.snippet(Span::new(f, 0, 5)), "aébc");
        // A start inside 'é' floors to its first byte, so the span still
        // begins on a character boundary.
        assert_eq!(map.snippet(Span::new(f, 2, 5)), "ébc");
        assert_eq!(map.snippet(Span::new(f, 3, 5)), "bc");
        assert_eq!(map.snippet(Span::new(f, 0, 99)), "aébc");
        assert_eq!(map.snippet(Span::new(f, 4, 2)), "");
    }

    #[test]
    fn line_base_lookup_respects_bounds() {
        let mut map = SourceMap::new();
        let f = map.add_file("b.shiba", "one\ntwo\nthree\n");
        map.set_line_bases(vec![
            (
                f,
                LineBase {
                    lo: 14,
                    hi: 20,
                    line: 100,
                    symbol: "b".to_string(),
                },
            ),
            (
                f,
                LineBase {
                    lo: 4,
                    hi: 8,
                    line: 10,
                    symbol: "a".to_string(),
                },
            ),
        ]);
        let base = |lo, hi| map.line_base(Span::new(f, lo, hi)).map(|base| base.line);
        assert_eq!(base(4, 7), Some(10));
        assert_eq!(base(4, 8), Some(10));
        // Past the end of a base: no line base.
        assert_eq!(base(8, 9), None);
        // Before any base.
        assert_eq!(base(0, 3), None);
        // The second base holds up to its own `hi`.
        assert_eq!(base(14, 20), Some(100));
        assert_eq!(base(15, 21), None);
        // The bases are sorted by `lo`, not by insertion order.
        assert_eq!(
            map.line_base(Span::new(f, 5, 6)).map(|base| &base.symbol),
            Some(&"a".to_string())
        );
    }

    #[test]
    fn portable_paths_are_relative_to_the_root_or_std() {
        // An absolute path on Windows starts with a drive.
        let at =
            |path: &str| PathBuf::from(format!("{}{path}", if cfg!(windows) { "C:" } else { "" }));
        let anchors = Anchors {
            root: at("/repo"),
            std: Some(at("/repo/std")),
        };
        assert_eq!(
            anchors.portable(&at("/repo/src/main.shiba")),
            PathBuf::from("src/main.shiba")
        );
        assert_eq!(
            anchors.portable(&at("/repo/std/src/lib.shiba")),
            PathBuf::from("std/src/lib.shiba")
        );
        assert_eq!(
            anchors.portable(&at("/other/pkg/x.shiba")),
            PathBuf::from("../other/pkg/x.shiba")
        );
        // Relative paths and an unset root pass through unchanged.
        assert_eq!(
            anchors.portable(Path::new("src/x.shiba")),
            PathBuf::from("src/x.shiba")
        );
        assert_eq!(
            Anchors::default().portable(&at("/abs/x.shiba")),
            at("/abs/x.shiba")
        );

        let mut map = SourceMap::new();
        let f = map.add_file(at("/repo/src/x.shiba"), "fn x() {}\n");
        map.set_anchors(&at("/repo"), Some(&at("/repo/std")));
        assert_eq!(map.portable(f), PathBuf::from("src/x.shiba"));
        assert_eq!(map.portable(FileId(9)), PathBuf::new());
        assert_eq!(map.path_str(FileId(9)), "<unknown>");
    }

    #[test]
    fn hex_is_lowercase_two_digits_a_byte() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0xff, 0x0a]), "00ff0a");
        assert_eq!(hex(&[0; 32]).len(), 64);
    }
}
